//! The write-ahead log's formats, `wal-segment/1` to `/3` and `wal-control/1` and `/2` (wiki: CrossDB-Storage-Format,
//! "Write-ahead log (DB 16)"): the segment header, batches, records, change bodies (`ROW`, and `BTREE` from DB 18),
//! checkpoint bodies (DB 17) and the control file. Every decoder returns a
//! [`FormatError`] naming the field and its byte offset, and never panics. In batches and records the offset is the
//! LSN: the byte's position in the log's stream.

use crossdb_page::alloc;
use crossdb_page::anchor::{AnchorField, anchor_id};
use crossdb_page::btree::{Delta, HIGH_INFINITE, LOW_INFINITE, NO_PAGE};
use crossdb_page::csr;
use crossdb_page::doc;
use crossdb_page::header::HEADER_LEN;
use crossdb_page::locator::{self, LOCATOR_CLASS};
use crossdb_page::row::check_tuple;
use crossdb_page::{LeafKind, NodeKind, NodeSpec, PageId};
use crossdb_prims::format::{CURRENT_EPOCH, Checksum, FilePrefix, FormatError, Problem};
use crossdb_prims::xxhash::xxh3_64;

/// The magic of segment files.
pub const SEGMENT_MAGIC: &[u8; 8] = b"CDBWAL01";
/// The magic of the control file.
pub const CONTROL_MAGIC: &[u8; 8] = b"CDBWCTL1";
/// The newest segment file version, `wal-segment/3` (DB 18 decision 66): the one this binary writes. Versions 1 and 2
/// are still read; a checkpoint record is valid only in a batch that starts in a version 2 or later segment (DB 17
/// decision 17), and a change to a page type other than `ROW` only in one that starts in a version 3 segment.
pub const SEGMENT_VERSION: u16 = 3;
/// The first segment version whose batches may hold checkpoint records (DB 17).
pub const CHECKPOINT_SEGMENT_VERSION: u16 = 2;
/// The first segment version whose change bodies may name `BTREE` pages (DB 18).
pub const BTREE_SEGMENT_VERSION: u16 = 3;
/// The newest control file version, `wal-control/2` (DB 17 decision 10): the one this binary writes. Version 1 is
/// still read, as "no checkpoint".
pub const CONTROL_VERSION: u16 = 2;
/// The control file's fixed part in version 1 and version 2.
const CONTROL_FIXED_V1: usize = 64;
const CONTROL_FIXED_V2: usize = 80;
/// A checkpoint body's fixed part, one transaction entry and one dirty-page entry (DB 17).
pub const CHECKPOINT_FIXED_LEN: usize = 16;
pub const CHECKPOINT_TXN_LEN: usize = 32;
pub const CHECKPOINT_PAGE_LEN: usize = 16;
/// The checksum of both files' headers.
pub const HEADER_CHECKSUM: Checksum = Checksum::Crc32c;
/// The segment header's length in its file prefix.
pub const SEGMENT_HEADER_LEN: u16 = 56;
/// Where a segment's log bytes start in its file.
pub const SEGMENT_DATA_AT: u64 = 4096;
/// Batches start on, and are padded to, multiples of this.
pub const BLOCK: u64 = 4096;
/// The smallest segment size.
pub const MIN_SEGMENT_SIZE: u64 = 64 * 1024;
/// The segment size CrossDB creates (decision 7).
pub const DEFAULT_SEGMENT_SIZE: u64 = 64 * 1024 * 1024;
/// A batch header's length.
pub const BATCH_HEADER_LEN: usize = 40;
/// A record header's length.
pub const RECORD_HEADER_LEN: usize = 32;
/// A change body's fixed part (decision 30).
pub const CHANGE_FIXED_LEN: usize = 32;
/// The shortest batch: a header and one record with no body.
pub const MIN_BATCH_LEN: u64 = (BATCH_HEADER_LEN + RECORD_HEADER_LEN) as u64;
/// The most retention holds a log keeps.
pub const MAX_HOLDS: usize = 64;
/// One hold's length in the control file.
pub const HOLD_LEN: usize = 80;
/// The longest hold name.
pub const MAX_HOLD_NAME: usize = 64;
/// The page type ID of `ROW` pages, the only one versions 1 and 2 log.
pub const ROW_PAGE_TYPE: u16 = 1;
/// The page type ID of `BTREE` pages, logged from `wal-segment/3` (DB 18).
pub const BTREE_PAGE_TYPE: u16 = 7;
/// The page type ID of `ALLOC` pages, logged from `wal-segment/3` (DB 18).
pub const ALLOC_PAGE_TYPE: u16 = 10;
/// The page type ID of `LOCATOR` pages, logged from `wal-segment/3` (DB 18).
pub const LOCATOR_PAGE_TYPE: u16 = 8;
/// The page type ID of the `ANCHOR` page, logged from `wal-segment/3` (DB 18).
pub const ANCHOR_PAGE_TYPE: u16 = 11;
/// The page type ID of `DOC` pages, logged from `wal-segment/3` (DB 18).
pub const DOC_PAGE_TYPE: u16 = 5;
/// The page type ID of `CSR` pages, logged from `wal-segment/3` (DB 18).
pub const CSR_PAGE_TYPE: u16 = 9;
/// A logged node header's fixed part (wiki: "BTREE operations").
pub const NODE_HEADER_FIXED_LEN: usize = 40;
/// The record version this binary writes and reads.
pub const RECORD_VERSION: u8 = 1;

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    let mut w = [0u8; 4];
    w.copy_from_slice(&b[at..at + 4]);
    u32::from_le_bytes(w)
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(w)
}

fn put_u32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_u64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn fail(base: u64, at: usize, field: &'static str, problem: Problem) -> FormatError {
    FormatError {
        offset: base + at as u64,
        field,
        problem,
    }
}

fn need(b: &[u8], len: usize, base: u64, field: &'static str) -> Result<(), FormatError> {
    if b.len() < len {
        return Err(fail(
            base,
            b.len(),
            field,
            Problem::Truncated {
                needed: len as u64,
                available: b.len() as u64,
            },
        ));
    }
    Ok(())
}

/// Checks that `b[from..to]` is zero; the error names the first byte that is not.
fn zero(
    b: &[u8],
    from: usize,
    to: usize,
    base: u64,
    field: &'static str,
) -> Result<(), FormatError> {
    match b[from..to].iter().position(|&x| x != 0) {
        None => Ok(()),
        Some(i) => Err(fail(
            base,
            from + i,
            field,
            Problem::NonZeroReserved {
                value: u64::from(b[from + i]),
            },
        )),
    }
}

fn round8(n: usize) -> usize {
    n.next_multiple_of(8)
}

/// Rounds `n` up to the next multiple of [`BLOCK`]: where the batch after one of length `n` starts.
pub fn padded(n: u64) -> u64 {
    n.next_multiple_of(BLOCK)
}

/// A segment file's name: `crossdb.wal.<start LSN as 16 lowercase hex digits>`.
pub fn segment_name(start: u64) -> String {
    format!("crossdb.wal.{start:016x}")
}

/// The start LSN a segment file's name gives: the inverse of [`segment_name`].
pub fn segment_start(name: &str) -> Option<u64> {
    let hex = name.strip_prefix("crossdb.wal.")?;
    if hex.len() != 16 || !hex.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

/// The fields of a segment's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentHeader {
    pub start: u64,
    pub size: u64,
    pub log_id: u64,
    /// The file version: 1 or 2 ([`SEGMENT_VERSION`]).
    pub version: u16,
}

fn check_size(size: u64, base: u64, at: usize) -> Result<(), FormatError> {
    if size < MIN_SEGMENT_SIZE {
        return Err(fail(
            base,
            at,
            "segment size",
            Problem::TooSmall {
                value: size,
                minimum: MIN_SEGMENT_SIZE,
            },
        ));
    }
    if !size.is_power_of_two() {
        return Err(fail(
            base,
            at,
            "segment size",
            Problem::NotAllowed { value: size },
        ));
    }
    Ok(())
}

/// The first 4096 bytes of a segment file.
pub fn encode_segment_header(h: &SegmentHeader) -> Vec<u8> {
    assert!(h.size >= MIN_SEGMENT_SIZE && h.size.is_power_of_two());
    assert!(h.start.is_multiple_of(h.size));
    assert!((1..=SEGMENT_VERSION).contains(&h.version));
    let mut out = vec![0u8; SEGMENT_DATA_AT as usize];
    put_u64(&mut out, 32, h.start);
    put_u64(&mut out, 40, h.size);
    put_u64(&mut out, 48, h.log_id);
    FilePrefix {
        magic: *SEGMENT_MAGIC,
        version: h.version,
        header_len: SEGMENT_HEADER_LEN,
        write_epoch: CURRENT_EPOCH,
    }
    .write(&mut out[..usize::from(SEGMENT_HEADER_LEN)], HEADER_CHECKSUM);
    out
}

/// Reads a file prefix whose version is 1 to `newest`.
fn check_prefix(bytes: &[u8], magic: &[u8; 8], newest: u16) -> Result<FilePrefix, FormatError> {
    let prefix = FilePrefix::read(bytes, magic, HEADER_CHECKSUM, 0)?;
    if !(1..=newest).contains(&prefix.version) {
        return Err(fail(
            0,
            16,
            "file version",
            Problem::UnknownVersion {
                version: prefix.version.into(),
                newest: newest.into(),
            },
        ));
    }
    Ok(prefix)
}

/// Checks a segment's header (its first 4096 bytes).
pub fn decode_segment_header(bytes: &[u8]) -> Result<SegmentHeader, FormatError> {
    let prefix = check_prefix(bytes, SEGMENT_MAGIC, SEGMENT_VERSION)?;
    if prefix.header_len != SEGMENT_HEADER_LEN {
        return Err(fail(
            0,
            18,
            "header_len",
            Problem::LengthMismatch {
                stored: prefix.header_len.into(),
                computed: SEGMENT_HEADER_LEN.into(),
            },
        ));
    }
    need(bytes, SEGMENT_DATA_AT as usize, 0, "header")?;
    let h = SegmentHeader {
        start: u64_at(bytes, 32),
        size: u64_at(bytes, 40),
        log_id: u64_at(bytes, 48),
        version: prefix.version,
    };
    check_size(h.size, 0, 40)?;
    if !h.start.is_multiple_of(h.size) {
        return Err(fail(
            0,
            32,
            "start LSN",
            Problem::NotAllowed { value: h.start },
        ));
    }
    zero(
        bytes,
        usize::from(SEGMENT_HEADER_LEN),
        SEGMENT_DATA_AT as usize,
        0,
        "padding",
    )?;
    Ok(h)
}

/// A `ROW` page operation with the bytes to redo and undo it (wiki: "ROW operations"). Tuples are whole: their
/// 8-byte header included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowOp {
    /// Make the page an empty `ROW` page. Its slot is 0.
    Format,
    /// Put `new` in the slot.
    Insert { new: Vec<u8> },
    /// Mark the slot dead; `old` is the tuple it held.
    Delete { old: Vec<u8> },
    /// Put `new` in the slot in place of `old`.
    Replace { old: Vec<u8>, new: Vec<u8> },
}

impl RowOp {
    /// The operation's code in the change body.
    pub fn code(&self) -> u8 {
        match self {
            RowOp::Format => 1,
            RowOp::Insert { .. } => 2,
            RowOp::Delete { .. } => 3,
            RowOp::Replace { .. } => 4,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            RowOp::Format => "format",
            RowOp::Insert { .. } => "insert",
            RowOp::Delete { .. } => "delete",
            RowOp::Replace { .. } => "replace",
        }
    }

    fn old_tuple(&self) -> &[u8] {
        match self {
            RowOp::Delete { old } | RowOp::Replace { old, .. } => old,
            _ => &[],
        }
    }

    fn new_tuple(&self) -> &[u8] {
        match self {
            RowOp::Insert { new } | RowOp::Replace { new, .. } => new,
            _ => &[],
        }
    }
}

/// A `BTREE` page operation with the bytes to redo and undo it (wiki: "BTREE operations (DB 18)"). Keys are whole,
/// prefix included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BtreeOp {
    /// Make the page an empty node with this header. Its slot is 0.
    Format { spec: NodeSpec },
    /// Insert the entry at the slot, shifting the slots from it up.
    Insert { key: Vec<u8>, value: Vec<u8> },
    /// Remove the entry at the slot; it held `key` and `value`.
    Delete { key: Vec<u8>, value: Vec<u8> },
    /// Put `new` in the slot's entry, whose key is `key`, in place of `old`.
    Replace {
        key: Vec<u8>,
        old: Vec<u8>,
        new: Vec<u8>,
    },
    /// Make the page's bytes `72..page_len` `new` in place of `old`. Its slot is 0.
    Rewrite { old: Vec<u8>, new: Vec<u8> },
    /// Append the delta to a compressed leaf (decision 135). Its slot is 0.
    AppendDelta { delta: Delta },
    /// Remove a compressed leaf's last delta, which is this one: how a rollback undoes an append. Its slot is 0.
    RemoveDelta { delta: Delta },
}

impl BtreeOp {
    pub fn code(&self) -> u8 {
        match self {
            BtreeOp::Format { .. } => 1,
            BtreeOp::Insert { .. } => 2,
            BtreeOp::Delete { .. } => 3,
            BtreeOp::Replace { .. } => 4,
            BtreeOp::Rewrite { .. } => 5,
            BtreeOp::AppendDelta { .. } => 6,
            BtreeOp::RemoveDelta { .. } => 7,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            BtreeOp::Format { .. } => "format",
            BtreeOp::Insert { .. } => "insert",
            BtreeOp::Delete { .. } => "delete",
            BtreeOp::Replace { .. } => "replace",
            BtreeOp::Rewrite { .. } => "rewrite",
            BtreeOp::AppendDelta { .. } => "append delta",
            BtreeOp::RemoveDelta { .. } => "remove delta",
        }
    }
}

/// An `ALLOC` page operation (wiki: "ALLOC operations (DB 18)"). The change's slot is the bit; no bytes are logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocOp {
    /// Make the page an empty `ALLOC` page. Its slot is 0.
    Format,
    /// Set the slot's bit, which is clear.
    Set,
    /// Clear the slot's bit, which is set.
    Clear,
}

impl AllocOp {
    pub fn code(&self) -> u8 {
        match self {
            AllocOp::Format => 1,
            AllocOp::Set => 2,
            AllocOp::Clear => 3,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            AllocOp::Format => "format",
            AllocOp::Set => "set",
            AllocOp::Clear => "clear",
        }
    }
}

/// A `LOCATOR` page operation (wiki: "LOCATOR operations (DB 18)"). The change's slot is the entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocatorOp {
    /// Make the page an empty `LOCATOR` page of this level covering UIDs from `first`. Its slot is 0.
    Format { level: u8, first: u64 },
    /// Set the slot's entry from `old` to `new`, which is not empty.
    Set { old: u64, new: u64 },
    /// Make the slot's entry, which holds `old` (not empty), empty.
    Clear { old: u64 },
}

impl LocatorOp {
    pub fn code(&self) -> u8 {
        match self {
            LocatorOp::Format { .. } => 1,
            LocatorOp::Set { .. } => 2,
            LocatorOp::Clear { .. } => 3,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            LocatorOp::Format { .. } => "format",
            LocatorOp::Set { .. } => "set",
            LocatorOp::Clear { .. } => "clear",
        }
    }
}

/// An `ANCHOR` page operation (wiki: "ANCHOR operations (DB 18)"). A set field's slot is the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorOp {
    /// Make page `12:1` the formatted anchor. Its slot is 0.
    Format,
    /// Set the slot's field from `old` to `new`.
    Set { old: u64, new: u64 },
}

impl AnchorOp {
    pub fn code(&self) -> u8 {
        match self {
            AnchorOp::Format => 1,
            AnchorOp::Set { .. } => 2,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            AnchorOp::Format => "format",
            AnchorOp::Set { .. } => "set field",
        }
    }
}

/// A `DOC` page operation (wiki: "DOC operations (DB 18)"). The change's slot is 0. A body is bytes `72..96 + chunk
/// length` of the page ([`crossdb_page::doc::encode_body`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocOp {
    /// Make the page a `DOC` page with this body.
    Format { body: Vec<u8> },
    /// Replace the page's body, which is `old`, with `new`.
    Rewrite { old: Vec<u8>, new: Vec<u8> },
}

impl DocOp {
    pub fn code(&self) -> u8 {
        match self {
            DocOp::Format { .. } => 1,
            DocOp::Rewrite { .. } => 2,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            DocOp::Format { .. } => "format",
            DocOp::Rewrite { .. } => "rewrite",
        }
    }
}

/// A `CSR` page operation (wiki: "CSR operations (DB 18)"). The change's slot is 0. A body is bytes
/// `72..72 + body_len(n, m)` of the page ([`crossdb_page::csr::encode_body`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CsrOp {
    /// Make the page a `CSR` page with this body.
    Format { body: Vec<u8> },
    /// Replace the page's body, which is `old`, with `new`.
    ReplaceBody { old: Vec<u8>, new: Vec<u8> },
}

impl CsrOp {
    pub fn code(&self) -> u8 {
        match self {
            CsrOp::Format { .. } => 1,
            CsrOp::ReplaceBody { .. } => 2,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            CsrOp::Format { .. } => "format",
            CsrOp::ReplaceBody { .. } => "replace body",
        }
    }
}

/// An operation on a page of one type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageOp {
    Row(RowOp),
    Alloc(AllocOp),
    Btree(BtreeOp),
    Locator(LocatorOp),
    Anchor(AnchorOp),
    Doc(DocOp),
    Csr(CsrOp),
}

impl From<CsrOp> for PageOp {
    fn from(op: CsrOp) -> PageOp {
        PageOp::Csr(op)
    }
}

impl From<DocOp> for PageOp {
    fn from(op: DocOp) -> PageOp {
        PageOp::Doc(op)
    }
}

impl From<LocatorOp> for PageOp {
    fn from(op: LocatorOp) -> PageOp {
        PageOp::Locator(op)
    }
}

impl From<AnchorOp> for PageOp {
    fn from(op: AnchorOp) -> PageOp {
        PageOp::Anchor(op)
    }
}

impl From<RowOp> for PageOp {
    fn from(op: RowOp) -> PageOp {
        PageOp::Row(op)
    }
}

impl From<AllocOp> for PageOp {
    fn from(op: AllocOp) -> PageOp {
        PageOp::Alloc(op)
    }
}

impl From<BtreeOp> for PageOp {
    fn from(op: BtreeOp) -> PageOp {
        PageOp::Btree(op)
    }
}

impl PageOp {
    /// The page type ID the change body names.
    pub fn page_type(&self) -> u16 {
        match self {
            PageOp::Row(_) => ROW_PAGE_TYPE,
            PageOp::Btree(_) => BTREE_PAGE_TYPE,
            PageOp::Alloc(_) => ALLOC_PAGE_TYPE,
            PageOp::Locator(_) => LOCATOR_PAGE_TYPE,
            PageOp::Anchor(_) => ANCHOR_PAGE_TYPE,
            PageOp::Doc(_) => DOC_PAGE_TYPE,
            PageOp::Csr(_) => CSR_PAGE_TYPE,
        }
    }

    pub fn code(&self) -> u8 {
        match self {
            PageOp::Row(o) => o.code(),
            PageOp::Btree(o) => o.code(),
            PageOp::Alloc(o) => o.code(),
            PageOp::Locator(o) => o.code(),
            PageOp::Anchor(o) => o.code(),
            PageOp::Doc(o) => o.code(),
            PageOp::Csr(o) => o.code(),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            PageOp::Row(o) => o.name(),
            PageOp::Btree(o) => o.name(),
            PageOp::Alloc(o) => o.name(),
            PageOp::Locator(o) => o.name(),
            PageOp::Anchor(o) => o.name(),
            PageOp::Doc(o) => o.name(),
            PageOp::Csr(o) => o.name(),
        }
    }

    /// The first segment version whose batches may hold it.
    pub fn min_segment_version(&self) -> u16 {
        match self {
            PageOp::Row(_) => 1,
            PageOp::Btree(_)
            | PageOp::Alloc(_)
            | PageOp::Locator(_)
            | PageOp::Anchor(_)
            | PageOp::Doc(_)
            | PageOp::Csr(_) => BTREE_SEGMENT_VERSION,
        }
    }

    /// The change body's old bytes.
    pub fn old_bytes(&self) -> Vec<u8> {
        match self {
            PageOp::Row(o) => o.old_tuple().to_vec(),
            PageOp::Btree(BtreeOp::Delete { key, value }) => encode_entry(key, value),
            PageOp::Btree(BtreeOp::Replace { key, old, .. }) => encode_entry(key, old),
            PageOp::Btree(BtreeOp::Rewrite { old, .. }) => old.clone(),
            PageOp::Btree(BtreeOp::RemoveDelta { delta }) => delta.encode(),
            PageOp::Btree(
                BtreeOp::Format { .. } | BtreeOp::Insert { .. } | BtreeOp::AppendDelta { .. },
            ) => Vec::new(),
            PageOp::Alloc(_) => Vec::new(),
            PageOp::Locator(LocatorOp::Set { old, .. } | LocatorOp::Clear { old }) => {
                old.to_le_bytes().to_vec()
            }
            PageOp::Anchor(AnchorOp::Set { old, .. }) => old.to_le_bytes().to_vec(),
            PageOp::Locator(LocatorOp::Format { .. }) | PageOp::Anchor(AnchorOp::Format) => {
                Vec::new()
            }
            PageOp::Doc(DocOp::Format { .. }) => Vec::new(),
            PageOp::Doc(DocOp::Rewrite { old, .. }) => old.clone(),
            PageOp::Csr(CsrOp::Format { .. }) => Vec::new(),
            PageOp::Csr(CsrOp::ReplaceBody { old, .. }) => old.clone(),
        }
    }

    /// The change body's new bytes.
    pub fn new_bytes(&self) -> Vec<u8> {
        match self {
            PageOp::Row(o) => o.new_tuple().to_vec(),
            PageOp::Btree(BtreeOp::Format { spec }) => encode_node_header(spec),
            PageOp::Btree(BtreeOp::Insert { key, value }) => encode_entry(key, value),
            PageOp::Btree(BtreeOp::Replace { key, new, .. }) => encode_entry(key, new),
            PageOp::Btree(BtreeOp::Rewrite { new, .. }) => new.clone(),
            PageOp::Btree(BtreeOp::AppendDelta { delta }) => delta.encode(),
            PageOp::Btree(BtreeOp::Delete { .. } | BtreeOp::RemoveDelta { .. }) => Vec::new(),
            PageOp::Alloc(_) => Vec::new(),
            PageOp::Locator(LocatorOp::Format { level, first }) => {
                locator::encode_format(*level, *first).to_vec()
            }
            PageOp::Locator(LocatorOp::Set { new, .. })
            | PageOp::Anchor(AnchorOp::Set { new, .. }) => new.to_le_bytes().to_vec(),
            PageOp::Locator(LocatorOp::Clear { .. }) | PageOp::Anchor(AnchorOp::Format) => {
                Vec::new()
            }
            PageOp::Doc(DocOp::Format { body } | DocOp::Rewrite { new: body, .. }) => body.clone(),
            PageOp::Csr(CsrOp::Format { body } | CsrOp::ReplaceBody { new: body, .. }) => {
                body.clone()
            }
        }
    }

    fn old_len(&self) -> usize {
        match self {
            PageOp::Row(o) => o.old_tuple().len(),
            PageOp::Btree(BtreeOp::Delete { key, value }) => entry_len(key, value),
            PageOp::Btree(BtreeOp::Replace { key, old, .. }) => entry_len(key, old),
            PageOp::Btree(BtreeOp::Rewrite { old, .. }) => old.len(),
            PageOp::Btree(BtreeOp::RemoveDelta { delta }) => delta_len(delta),
            PageOp::Btree(
                BtreeOp::Format { .. } | BtreeOp::Insert { .. } | BtreeOp::AppendDelta { .. },
            ) => 0,
            PageOp::Alloc(_) => 0,
            PageOp::Locator(LocatorOp::Set { .. } | LocatorOp::Clear { .. })
            | PageOp::Anchor(AnchorOp::Set { .. }) => 8,
            PageOp::Locator(LocatorOp::Format { .. }) | PageOp::Anchor(AnchorOp::Format) => 0,
            PageOp::Doc(DocOp::Format { .. }) => 0,
            PageOp::Doc(DocOp::Rewrite { old, .. }) => old.len(),
            PageOp::Csr(CsrOp::Format { .. }) => 0,
            PageOp::Csr(CsrOp::ReplaceBody { old, .. }) => old.len(),
        }
    }

    fn new_len(&self) -> usize {
        match self {
            PageOp::Row(o) => o.new_tuple().len(),
            PageOp::Btree(BtreeOp::Format { spec }) => node_header_len(spec),
            PageOp::Btree(BtreeOp::Insert { key, value }) => entry_len(key, value),
            PageOp::Btree(BtreeOp::Replace { key, new, .. }) => entry_len(key, new),
            PageOp::Btree(BtreeOp::Rewrite { new, .. }) => new.len(),
            PageOp::Btree(BtreeOp::AppendDelta { delta }) => delta_len(delta),
            PageOp::Btree(BtreeOp::Delete { .. } | BtreeOp::RemoveDelta { .. }) => 0,
            PageOp::Alloc(_) => 0,
            PageOp::Locator(LocatorOp::Format { .. }) => locator::FORMAT_PAYLOAD_LEN,
            PageOp::Locator(LocatorOp::Set { .. }) | PageOp::Anchor(AnchorOp::Set { .. }) => 8,
            PageOp::Locator(LocatorOp::Clear { .. }) | PageOp::Anchor(AnchorOp::Format) => 0,
            PageOp::Doc(DocOp::Format { body } | DocOp::Rewrite { new: body, .. }) => body.len(),
            PageOp::Csr(CsrOp::Format { body } | CsrOp::ReplaceBody { new: body, .. }) => {
                body.len()
            }
        }
    }
}

fn entry_len(key: &[u8], value: &[u8]) -> usize {
    8 + round8(key.len()) + round8(value.len())
}

/// A logged `BTREE` entry: key length, value length, the whole key and the value, each padded to 8.
pub fn encode_entry(key: &[u8], value: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; entry_len(key, value)];
    put_u32(&mut out, 0, key.len() as u32);
    put_u32(&mut out, 4, value.len() as u32);
    out[8..8 + key.len()].copy_from_slice(key);
    let v = 8 + round8(key.len());
    out[v..v + value.len()].copy_from_slice(value);
    out
}

/// Decodes a logged entry: exactly `b`, at `base`.
fn decode_entry(b: &[u8], base: u64) -> Result<(Vec<u8>, Vec<u8>), FormatError> {
    need(b, 8, base, "entry")?;
    let k = u32_at(b, 0) as usize;
    let v = u32_at(b, 4) as usize;
    let computed = 8 + round8(k) as u64 + round8(v) as u64;
    if b.len() as u64 != computed {
        return Err(fail(
            base,
            0,
            "entry length",
            Problem::LengthMismatch {
                stored: b.len() as u64,
                computed,
            },
        ));
    }
    let v_at = 8 + round8(k);
    zero(b, 8 + k, v_at, base, "padding")?;
    zero(b, v_at + v, b.len(), base, "padding")?;
    Ok((b[8..8 + k].to_vec(), b[v_at..v_at + v].to_vec()))
}

fn node_header_len(spec: &NodeSpec) -> usize {
    NODE_HEADER_FIXED_LEN
        + round8(spec.low.as_ref().map_or(0, Vec::len))
        + round8(spec.high.as_ref().map_or(0, Vec::len))
}

/// A logged node header (the `BTREE` format operation).
pub fn encode_node_header(spec: &NodeSpec) -> Vec<u8> {
    let mut out = vec![0u8; node_header_len(spec)];
    let (level, kind) = match spec.kind {
        NodeKind::Inner { level } => (level, 0),
        NodeKind::Leaf(k) => (0, k as u8),
    };
    out[0] = level;
    out[1] = kind;
    out[2] = if spec.low.is_none() { LOW_INFINITE } else { 0 }
        | if spec.high.is_none() {
            HIGH_INFINITE
        } else {
            0
        };
    let raw = |p: Option<PageId>| p.map_or(NO_PAGE, PageId::raw);
    put_u64(&mut out, 8, raw(spec.left));
    put_u64(&mut out, 16, raw(spec.right));
    put_u64(&mut out, 24, spec.first_child.map_or(0, PageId::raw));
    let low = spec.low.as_deref().unwrap_or(&[]);
    let high = spec.high.as_deref().unwrap_or(&[]);
    put_u32(&mut out, 32, low.len() as u32);
    put_u32(&mut out, 36, high.len() as u32);
    let at = NODE_HEADER_FIXED_LEN;
    out[at..at + low.len()].copy_from_slice(low);
    let at = at + round8(low.len());
    out[at..at + high.len()].copy_from_slice(high);
    out
}

/// Decodes a logged node header for a page of size class `class`: exactly `b`, at `base`.
fn decode_node_header(b: &[u8], class: u8, base: u64) -> Result<NodeSpec, FormatError> {
    need(b, NODE_HEADER_FIXED_LEN, base, "node header")?;
    let level = b[0];
    let kind = match (level, LeafKind::from_u8(b[1])) {
        (0, Some(k)) => NodeKind::Leaf(k),
        (1.., None) if b[1] == 0 => NodeKind::Inner { level },
        _ => {
            return Err(fail(
                base,
                1,
                "leaf kind",
                Problem::NotAllowed { value: b[1].into() },
            ));
        }
    };
    let flags = b[2];
    if flags & !(LOW_INFINITE | HIGH_INFINITE) != 0 {
        return Err(fail(
            base,
            2,
            "node flags",
            Problem::NonZeroReserved {
                value: flags.into(),
            },
        ));
    }
    zero(b, 3, 8, base, "reserved")?;
    let page = |at: usize, field: &'static str| -> Result<Option<PageId>, FormatError> {
        let raw = u64_at(b, at);
        if raw == NO_PAGE {
            return Ok(None);
        }
        match PageId::from_raw(raw) {
            Some(p) if p.class() == class => Ok(Some(p)),
            _ => Err(fail(base, at, field, Problem::NotAllowed { value: raw })),
        }
    };
    let left = page(8, "left sibling")?;
    let right = page(16, "right sibling")?;
    let first_raw = u64_at(b, 24);
    let first_child = match kind {
        NodeKind::Leaf(_) if first_raw == 0 => None,
        NodeKind::Inner { .. } if first_raw != NO_PAGE => page(24, "first child")?,
        _ => {
            return Err(fail(
                base,
                24,
                "first child",
                Problem::NotAllowed { value: first_raw },
            ));
        }
    };
    let l = u32_at(b, 32) as usize;
    let h = u32_at(b, 36) as usize;
    for (bit, at, n, field) in [
        (LOW_INFINITE, 32, l, "low fence length"),
        (HIGH_INFINITE, 36, h, "high fence length"),
    ] {
        if flags & bit != 0 && n != 0 {
            return Err(fail(
                base,
                at,
                field,
                Problem::NotAllowed { value: n as u64 },
            ));
        }
    }
    let computed = NODE_HEADER_FIXED_LEN as u64 + round8(l) as u64 + round8(h) as u64;
    if b.len() as u64 != computed {
        return Err(fail(
            base,
            32,
            "node header length",
            Problem::LengthMismatch {
                stored: b.len() as u64,
                computed,
            },
        ));
    }
    let low_at = NODE_HEADER_FIXED_LEN;
    let high_at = low_at + round8(l);
    zero(b, low_at + l, high_at, base, "padding")?;
    zero(b, high_at + h, b.len(), base, "padding")?;
    let low = (flags & LOW_INFINITE == 0).then(|| b[low_at..low_at + l].to_vec());
    let high = (flags & HIGH_INFINITE == 0).then(|| b[high_at..high_at + h].to_vec());
    if let (Some(lo), Some(hi)) = (&low, &high)
        && lo >= hi
    {
        return Err(fail(
            base,
            low_at,
            "low fence",
            Problem::NotAllowed { value: l as u64 },
        ));
    }
    Ok(NodeSpec {
        kind,
        low,
        high,
        left,
        right,
        first_child,
    })
}

/// One change to one page (a change body).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageChange {
    pub page: PageId,
    pub slot: u32,
    pub op: PageOp,
}

/// What a record says (its kind and body).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordBody {
    /// Kind 1: a change to a page.
    Change(PageChange),
    /// Kind 2: the transaction committed.
    Commit,
    /// Kind 3: the transaction's rollback is complete.
    Abort,
    /// Kind 4: a compensation record (CLR): `change` undid one earlier change; `undo_next` is the next record of the
    /// transaction still to undo (0 when none is left).
    Clr { undo_next: u64, change: PageChange },
    /// Kind 5 (DB 17): a checkpoint. Its record has transaction ID 0 and previous LSN 0.
    Checkpoint(Checkpoint),
}

/// One active transaction in a checkpoint (DB 17 decisions 4 and 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CheckpointTxn {
    pub txn: u64,
    /// Its first record.
    pub first_lsn: u64,
    /// Its latest record.
    pub last_lsn: u64,
    /// The next of its records still to undo: the last LSN, or, while it rolls back, its latest CLR's undo-next LSN.
    pub undo_next: u64,
}

/// One dirty page in a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DirtyPage {
    pub page: PageId,
    /// The LSN of the batch that holds the page's first change since it was last written (decision 18).
    pub rec_lsn: u64,
}

/// A checkpoint body (wiki: "Checkpoint records (DB 17)").
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Checkpoint {
    /// The LSN of the batch open when the checkpoint began (decision 18).
    pub begin_lsn: u64,
    /// Sorted by transaction ID.
    pub txns: Vec<CheckpointTxn>,
    /// Sorted by page ID.
    pub pages: Vec<DirtyPage>,
}

impl RecordBody {
    pub fn kind(&self) -> u8 {
        match self {
            RecordBody::Change(_) => 1,
            RecordBody::Commit => 2,
            RecordBody::Abort => 3,
            RecordBody::Clr { .. } => 4,
            RecordBody::Checkpoint(_) => 5,
        }
    }

    pub fn kind_name(&self) -> &'static str {
        match self {
            RecordBody::Change(_) => "change",
            RecordBody::Commit => "commit",
            RecordBody::Abort => "abort",
            RecordBody::Clr { .. } => "clr",
            RecordBody::Checkpoint(_) => "checkpoint",
        }
    }

    /// The page change it carries, for a change or a CLR.
    pub fn change(&self) -> Option<&PageChange> {
        match self {
            RecordBody::Change(c) | RecordBody::Clr { change: c, .. } => Some(c),
            RecordBody::Commit | RecordBody::Abort | RecordBody::Checkpoint(_) => None,
        }
    }
}

/// A decoded record and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub lsn: u64,
    /// The record's length in the log, header included.
    pub len: u64,
    pub txn: u64,
    /// The LSN of the same transaction's previous record; 0 for its first.
    pub prev_lsn: u64,
    pub body: RecordBody,
}

fn change_len(c: &PageChange) -> usize {
    CHANGE_FIXED_LEN + round8(c.op.old_len()) + round8(c.op.new_len())
}

/// The length a record with `body` takes in the log, header included.
pub fn record_len(body: &RecordBody) -> usize {
    RECORD_HEADER_LEN
        + match body {
            RecordBody::Change(c) => change_len(c),
            RecordBody::Commit | RecordBody::Abort => 0,
            RecordBody::Clr { change, .. } => 8 + change_len(change),
            RecordBody::Checkpoint(c) => {
                CHECKPOINT_FIXED_LEN
                    + CHECKPOINT_TXN_LEN * c.txns.len()
                    + CHECKPOINT_PAGE_LEN * c.pages.len()
            }
        }
}

fn encode_change(out: &mut Vec<u8>, c: &PageChange) {
    let at = out.len();
    out.resize(at + CHANGE_FIXED_LEN, 0);
    let b = &mut out[at..];
    put_u64(b, 0, c.page.raw());
    b[8..10].copy_from_slice(&c.op.page_type().to_le_bytes());
    b[10] = c.op.code();
    put_u32(b, 12, c.slot);
    put_u32(b, 16, c.op.old_len() as u32);
    put_u32(b, 20, c.op.new_len() as u32);
    for bytes in [c.op.old_bytes(), c.op.new_bytes()] {
        out.extend_from_slice(&bytes);
        out.resize(round8(out.len()), 0);
    }
}

/// Appends a record to `out`, which must end on a multiple of 8. Tuples are assumed valid; [`check_change`] checks
/// one before it is logged. A checkpoint is written with transaction ID 0 and previous LSN 0, whatever is passed.
pub fn encode_record(out: &mut Vec<u8>, txn: u64, prev_lsn: u64, body: &RecordBody) {
    debug_assert!(out.len().is_multiple_of(8));
    let (txn, prev_lsn) = match body {
        RecordBody::Checkpoint(_) => (0, 0),
        _ => (txn, prev_lsn),
    };
    let start = out.len();
    let len = record_len(body);
    out.resize(start + RECORD_HEADER_LEN, 0);
    {
        let h = &mut out[start..];
        h[0] = body.kind();
        h[1] = RECORD_VERSION;
        put_u64(h, 8, len as u64);
        put_u64(h, 16, txn);
        put_u64(h, 24, prev_lsn);
    }
    match body {
        RecordBody::Change(c) => encode_change(out, c),
        RecordBody::Commit | RecordBody::Abort => {}
        RecordBody::Clr { undo_next, change } => {
            out.extend_from_slice(&undo_next.to_le_bytes());
            encode_change(out, change);
        }
        RecordBody::Checkpoint(c) => encode_checkpoint(out, c),
    }
    debug_assert_eq!(out.len() - start, len);
}

/// Checks a page change before it is logged, with the same rules a reader of the newest segment version applies.
pub fn check_change(c: &PageChange) -> Result<(), FormatError> {
    let mut b = Vec::with_capacity(change_len(c));
    encode_change(&mut b, c);
    decode_change(&b, 0, SEGMENT_VERSION).map(|_| ())
}

/// Decodes a change body: exactly `b`, which starts at LSN `base`, in a batch that starts in a segment of version
/// `segment_version`.
fn decode_change(b: &[u8], base: u64, segment_version: u16) -> Result<PageChange, FormatError> {
    need(b, CHANGE_FIXED_LEN, base, "change body")?;
    let raw = u64_at(b, 0);
    // `from_raw` refuses class bits past size class 31; every class from 12 is a valid page size.
    let Some(page) = PageId::from_raw(raw) else {
        return Err(fail(base, 0, "page ID", Problem::NotAllowed { value: raw }));
    };
    let page_type = u16_at(b, 8);
    match page_type {
        ROW_PAGE_TYPE => decode_row_change(b, base, page),
        BTREE_PAGE_TYPE if segment_version >= BTREE_SEGMENT_VERSION => {
            decode_btree_change(b, base, page)
        }
        ALLOC_PAGE_TYPE if segment_version >= BTREE_SEGMENT_VERSION => {
            decode_alloc_change(b, base, page)
        }
        LOCATOR_PAGE_TYPE if segment_version >= BTREE_SEGMENT_VERSION => {
            decode_locator_change(b, base, page)
        }
        ANCHOR_PAGE_TYPE if segment_version >= BTREE_SEGMENT_VERSION => {
            decode_anchor_change(b, base, page)
        }
        DOC_PAGE_TYPE if segment_version >= BTREE_SEGMENT_VERSION => {
            decode_doc_change(b, base, page)
        }
        CSR_PAGE_TYPE if segment_version >= BTREE_SEGMENT_VERSION => {
            decode_csr_change(b, base, page)
        }
        _ => Err(fail(
            base,
            8,
            "page type",
            Problem::NotAllowed {
                value: page_type.into(),
            },
        )),
    }
}

/// The fixed part's slot and lengths, checked against `b`'s length and its reserved bytes and padding; returns the
/// slot and the old and new bytes.
fn change_parts(b: &[u8], base: u64) -> Result<(u32, &[u8], &[u8]), FormatError> {
    zero(b, 11, 12, base, "reserved")?;
    let slot = u32_at(b, 12);
    let old_len = u32_at(b, 16) as usize;
    let new_len = u32_at(b, 20) as usize;
    zero(b, 24, CHANGE_FIXED_LEN, base, "reserved")?;
    let computed = CHANGE_FIXED_LEN as u64 + round8(old_len) as u64 + round8(new_len) as u64;
    if b.len() as u64 != computed {
        return Err(fail(
            base,
            16,
            "change length",
            Problem::LengthMismatch {
                stored: b.len() as u64,
                computed,
            },
        ));
    }
    let old_at = CHANGE_FIXED_LEN;
    let new_at = old_at + round8(old_len);
    zero(b, old_at + old_len, new_at, base, "padding")?;
    zero(b, new_at + new_len, b.len(), base, "padding")?;
    Ok((
        slot,
        &b[old_at..old_at + old_len],
        &b[new_at..new_at + new_len],
    ))
}

/// The length of a delta's encoding.
fn delta_len(d: &Delta) -> usize {
    let (k, v) = match d {
        Delta::Put { key, value } => (key.len(), value.len()),
        Delta::Delete { key } => (key.len(), 0),
    };
    crossdb_page::btree::DELTA_HEADER_LEN + round8(k) + round8(v)
}

/// Decodes a delta that must take exactly `b`, read from byte `base`.
fn decode_delta(b: &[u8], base: u64) -> Result<Delta, FormatError> {
    let (delta, len) = Delta::decode(b, base)?;
    if len != b.len() {
        return Err(fail(
            base,
            0,
            "delta",
            Problem::LengthMismatch {
                stored: b.len() as u64,
                computed: len as u64,
            },
        ));
    }
    Ok(delta)
}

/// Decodes a `BTREE` change body (wiki: "BTREE operations (DB 18)").
fn decode_btree_change(b: &[u8], base: u64, page: PageId) -> Result<PageChange, FormatError> {
    let op = b[10];
    if !(1..=7).contains(&op) {
        return Err(fail(
            base,
            10,
            "operation",
            Problem::NotAllowed { value: op.into() },
        ));
    }
    let (slot, old, new) = change_parts(b, base)?;
    let old_at = base + CHANGE_FIXED_LEN as u64;
    let new_at = old_at + round8(old.len()) as u64;
    let len_fail = |at: usize, field: &'static str, n: usize| {
        fail(base, at, field, Problem::NotAllowed { value: n as u64 })
    };
    // Format has only a header, insert only a new entry, delete only an old one; format and rewrite are slot 0.
    if matches!(op, 1 | 2 | 6) && !old.is_empty() {
        return Err(len_fail(16, "old length", old.len()));
    }
    if matches!(op, 3 | 7) && !new.is_empty() {
        return Err(len_fail(20, "new length", new.len()));
    }
    if matches!(op, 1 | 5 | 6 | 7) && slot != 0 {
        return Err(len_fail(12, "slot", slot as usize));
    }
    let op = match op {
        1 => BtreeOp::Format {
            spec: decode_node_header(new, page.class(), new_at)?,
        },
        2 => {
            let (key, value) = decode_entry(new, new_at)?;
            BtreeOp::Insert { key, value }
        }
        3 => {
            let (key, value) = decode_entry(old, old_at)?;
            BtreeOp::Delete { key, value }
        }
        4 => {
            let (key, old) = decode_entry(old, old_at)?;
            let (new_key, new) = decode_entry(new, new_at)?;
            if new_key != key {
                return Err(fail(
                    new_at,
                    8,
                    "replaced key",
                    Problem::NotAllowed {
                        value: new_key.len() as u64,
                    },
                ));
            }
            BtreeOp::Replace { key, old, new }
        }
        6 => BtreeOp::AppendDelta {
            delta: decode_delta(new, new_at)?,
        },
        7 => BtreeOp::RemoveDelta {
            delta: decode_delta(old, old_at)?,
        },
        _ => {
            let body = page.size() - HEADER_LEN;
            if old.len() != body {
                return Err(fail(
                    base,
                    16,
                    "old length",
                    Problem::LengthMismatch {
                        stored: old.len() as u64,
                        computed: body as u64,
                    },
                ));
            }
            if new.len() != body {
                return Err(fail(
                    base,
                    20,
                    "new length",
                    Problem::LengthMismatch {
                        stored: new.len() as u64,
                        computed: body as u64,
                    },
                ));
            }
            BtreeOp::Rewrite {
                old: old.to_vec(),
                new: new.to_vec(),
            }
        }
    };
    Ok(PageChange {
        page,
        slot,
        op: PageOp::Btree(op),
    })
}

/// Decodes an `ALLOC` change body (wiki: "ALLOC operations (DB 18)").
fn decode_alloc_change(b: &[u8], base: u64, page: PageId) -> Result<PageChange, FormatError> {
    let code = b[10];
    let op = match code {
        1 => AllocOp::Format,
        2 => AllocOp::Set,
        3 => AllocOp::Clear,
        _ => {
            return Err(fail(
                base,
                10,
                "operation",
                Problem::NotAllowed { value: code.into() },
            ));
        }
    };
    let (slot, old, new) = change_parts(b, base)?;
    if !old.is_empty() {
        return Err(fail(
            base,
            16,
            "old length",
            Problem::NotAllowed {
                value: old.len() as u64,
            },
        ));
    }
    if !new.is_empty() {
        return Err(fail(
            base,
            20,
            "new length",
            Problem::NotAllowed {
                value: new.len() as u64,
            },
        ));
    }
    let bits = alloc::bits_per_page(page.class());
    let ok = match op {
        AllocOp::Format => slot == 0,
        AllocOp::Set | AllocOp::Clear => slot != 0 && u64::from(slot) < bits,
    };
    if !ok {
        return Err(fail(
            base,
            12,
            "slot",
            Problem::NotAllowed { value: slot.into() },
        ));
    }
    if !alloc::is_alloc_place(page) {
        return Err(fail(
            base,
            0,
            "page ID",
            Problem::NotAllowed { value: page.raw() },
        ));
    }
    Ok(PageChange {
        page,
        slot,
        op: PageOp::Alloc(op),
    })
}

/// The lengths an operation needs: `(old, new)`. A mismatch fails on the first length that differs.
fn exact_lengths(
    base: u64,
    old: &[u8],
    new: &[u8],
    want_old: usize,
    want_new: usize,
) -> Result<(), FormatError> {
    let check = |at: usize, field: &'static str, got: usize, want: usize| {
        if got == want {
            Ok(())
        } else {
            Err(fail(
                base,
                at,
                field,
                Problem::LengthMismatch {
                    stored: got as u64,
                    computed: want as u64,
                },
            ))
        }
    };
    check(16, "old length", old.len(), want_old)?;
    check(20, "new length", new.len(), want_new)
}

fn u64_of(b: &[u8]) -> u64 {
    u64::from_le_bytes(b.try_into().expect("8 bytes"))
}

/// Decodes a `LOCATOR` change body (wiki: "LOCATOR operations (DB 18)").
fn decode_locator_change(b: &[u8], base: u64, page: PageId) -> Result<PageChange, FormatError> {
    let code = b[10];
    if !(1..=3).contains(&code) {
        return Err(fail(
            base,
            10,
            "operation",
            Problem::NotAllowed { value: code.into() },
        ));
    }
    let (slot, old, new) = change_parts(b, base)?;
    if page.class() != LOCATOR_CLASS {
        return Err(fail(
            base,
            0,
            "page ID",
            Problem::NotAllowed { value: page.raw() },
        ));
    }
    let slot_ok = if code == 1 {
        slot == 0
    } else {
        u64::from(slot) < locator::K
    };
    if !slot_ok {
        return Err(fail(
            base,
            12,
            "slot",
            Problem::NotAllowed { value: slot.into() },
        ));
    }
    let op = match code {
        1 => {
            exact_lengths(base, old, new, 0, locator::FORMAT_PAYLOAD_LEN)?;
            let new_at = base + CHANGE_FIXED_LEN as u64;
            let (level, first) = locator::decode_format(new).map_err(|(at, field)| {
                fail(
                    new_at,
                    at,
                    field,
                    Problem::NotAllowed {
                        value: new[at].into(),
                    },
                )
            })?;
            LocatorOp::Format { level, first }
        }
        2 => {
            exact_lengths(base, old, new, 8, 8)?;
            LocatorOp::Set {
                old: u64_of(old),
                new: u64_of(new),
            }
        }
        _ => {
            exact_lengths(base, old, new, 8, 0)?;
            LocatorOp::Clear { old: u64_of(old) }
        }
    };
    Ok(PageChange {
        page,
        slot,
        op: PageOp::Locator(op),
    })
}

/// Decodes an `ANCHOR` change body (wiki: "ANCHOR operations (DB 18)").
fn decode_anchor_change(b: &[u8], base: u64, page: PageId) -> Result<PageChange, FormatError> {
    let code = b[10];
    if !(1..=2).contains(&code) {
        return Err(fail(
            base,
            10,
            "operation",
            Problem::NotAllowed { value: code.into() },
        ));
    }
    let (slot, old, new) = change_parts(b, base)?;
    if page != anchor_id() {
        return Err(fail(
            base,
            0,
            "page ID",
            Problem::NotAllowed { value: page.raw() },
        ));
    }
    let slot_ok = if code == 1 {
        slot == 0
    } else {
        AnchorField::from_slot(slot).is_some()
    };
    if !slot_ok {
        return Err(fail(
            base,
            12,
            "slot",
            Problem::NotAllowed { value: slot.into() },
        ));
    }
    let op = if code == 1 {
        exact_lengths(base, old, new, 0, 0)?;
        AnchorOp::Format
    } else {
        exact_lengths(base, old, new, 8, 8)?;
        AnchorOp::Set {
            old: u64_of(old),
            new: u64_of(new),
        }
    };
    Ok(PageChange {
        page,
        slot,
        op: PageOp::Anchor(op),
    })
}

/// Decodes a `DOC` change body (wiki: "DOC operations (DB 18)").
fn decode_doc_change(b: &[u8], base: u64, page: PageId) -> Result<PageChange, FormatError> {
    let (code, old, new) =
        decode_body_change(b, base, page, doc::class_allowed, doc::check_record_body)?;
    let op = match (code, old) {
        (1, _) => DocOp::Format { body: new },
        (_, old) => DocOp::Rewrite { old, new },
    };
    Ok(PageChange {
        page,
        slot: 0,
        op: PageOp::Doc(op),
    })
}

/// Decodes a `CSR` change body (wiki: "CSR operations (DB 18)").
fn decode_csr_change(b: &[u8], base: u64, page: PageId) -> Result<PageChange, FormatError> {
    let (code, old, new) =
        decode_body_change(b, base, page, csr::class_allowed, csr::check_record_body)?;
    let op = match (code, old) {
        (1, _) => CsrOp::Format { body: new },
        (_, old) => CsrOp::ReplaceBody { old, new },
    };
    Ok(PageChange {
        page,
        slot: 0,
        op: PageOp::Csr(op),
    })
}

/// A page format's record-body check: the problem's offset within the body and its field.
type BodyCheck = fn(&[u8], PageId) -> Result<(), (usize, &'static str)>;

/// Decodes a change body of a page type whose operations are 1 format (a whole body) and 2 replace (old and new
/// bodies), at slot 0: `DOC` and `CSR`. Returns the operation code and the checked old and new bodies.
fn decode_body_change(
    b: &[u8],
    base: u64,
    page: PageId,
    class_allowed: fn(u8) -> bool,
    check: BodyCheck,
) -> Result<(u8, Vec<u8>, Vec<u8>), FormatError> {
    let code = b[10];
    if !(1..=2).contains(&code) {
        return Err(fail(
            base,
            10,
            "operation",
            Problem::NotAllowed { value: code.into() },
        ));
    }
    let (slot, old, new) = change_parts(b, base)?;
    if !class_allowed(page.class()) {
        return Err(fail(
            base,
            0,
            "page ID",
            Problem::NotAllowed { value: page.raw() },
        ));
    }
    if slot != 0 {
        return Err(fail(
            base,
            12,
            "slot",
            Problem::NotAllowed { value: slot.into() },
        ));
    }
    let old_at = base + CHANGE_FIXED_LEN as u64;
    let new_at = old_at + round8(old.len()) as u64;
    let body = |bytes: &[u8], at: u64| {
        check(bytes, page)
            .map(|()| bytes.to_vec())
            .map_err(|(o, field)| {
                fail(
                    at,
                    o,
                    field,
                    Problem::NotAllowed {
                        value: bytes.get(o).copied().unwrap_or(0).into(),
                    },
                )
            })
    };
    if code == 1 {
        if !old.is_empty() {
            return Err(fail(
                base,
                16,
                "old length",
                Problem::NotAllowed {
                    value: old.len() as u64,
                },
            ));
        }
        Ok((1, Vec::new(), body(new, new_at)?))
    } else {
        Ok((2, body(old, old_at)?, body(new, new_at)?))
    }
}

/// Decodes a `ROW` change body (wiki: "ROW operations").
fn decode_row_change(b: &[u8], base: u64, page: PageId) -> Result<PageChange, FormatError> {
    let op = b[10];
    if !(1..=4).contains(&op) {
        return Err(fail(
            base,
            10,
            "operation",
            Problem::NotAllowed { value: op.into() },
        ));
    }
    zero(b, 11, 12, base, "reserved")?;
    let slot = u32_at(b, 12);
    let old_len = u32_at(b, 16) as usize;
    let new_len = u32_at(b, 20) as usize;
    zero(b, 24, CHANGE_FIXED_LEN, base, "reserved")?;
    // Format has no tuples; insert only a new one, delete only an old one, replace both.
    let old_ok = match op {
        1 | 2 => old_len == 0,
        _ => old_len >= 8,
    };
    let new_ok = match op {
        1 | 3 => new_len == 0,
        _ => new_len >= 8,
    };
    if !old_ok {
        return Err(fail(
            base,
            16,
            "old length",
            Problem::NotAllowed {
                value: old_len as u64,
            },
        ));
    }
    if !new_ok {
        return Err(fail(
            base,
            20,
            "new length",
            Problem::NotAllowed {
                value: new_len as u64,
            },
        ));
    }
    if op == 1 && slot != 0 {
        return Err(fail(
            base,
            12,
            "slot",
            Problem::NotAllowed { value: slot.into() },
        ));
    }
    let computed = CHANGE_FIXED_LEN + round8(old_len) + round8(new_len);
    if b.len() != computed {
        return Err(fail(
            base,
            16,
            "change length",
            Problem::LengthMismatch {
                stored: b.len() as u64,
                computed: computed as u64,
            },
        ));
    }
    let old_at = CHANGE_FIXED_LEN;
    let new_at = old_at + round8(old_len);
    let old = &b[old_at..old_at + old_len];
    let new = &b[new_at..new_at + new_len];
    zero(b, old_at + old_len, new_at, base, "padding")?;
    zero(b, new_at + new_len, computed, base, "padding")?;
    if old_len > 0 {
        check_tuple(old, base + old_at as u64)?;
    }
    if new_len > 0 {
        check_tuple(new, base + new_at as u64)?;
    }
    let op = match op {
        1 => RowOp::Format,
        2 => RowOp::Insert { new: new.to_vec() },
        3 => RowOp::Delete { old: old.to_vec() },
        _ => RowOp::Replace {
            old: old.to_vec(),
            new: new.to_vec(),
        },
    };
    Ok(PageChange {
        page,
        slot,
        op: PageOp::Row(op),
    })
}

fn encode_checkpoint(out: &mut Vec<u8>, c: &Checkpoint) {
    out.extend_from_slice(&c.begin_lsn.to_le_bytes());
    out.extend_from_slice(&(c.txns.len() as u32).to_le_bytes());
    out.extend_from_slice(&(c.pages.len() as u32).to_le_bytes());
    let mut txns = c.txns.clone();
    txns.sort();
    for t in &txns {
        for v in [t.txn, t.first_lsn, t.last_lsn, t.undo_next] {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    let mut pages = c.pages.clone();
    pages.sort();
    for p in &pages {
        out.extend_from_slice(&p.page.raw().to_le_bytes());
        out.extend_from_slice(&p.rec_lsn.to_le_bytes());
    }
}

/// Decodes a checkpoint body: exactly `b`, which starts at LSN `base`; `lsn` is its record's LSN.
fn decode_checkpoint(b: &[u8], base: u64, lsn: u64) -> Result<Checkpoint, FormatError> {
    need(b, CHECKPOINT_FIXED_LEN, base, "checkpoint body")?;
    let begin_lsn = u64_at(b, 0);
    if !begin_lsn.is_multiple_of(BLOCK) || begin_lsn >= lsn {
        return Err(fail(
            base,
            0,
            "begin LSN",
            Problem::NotAllowed { value: begin_lsn },
        ));
    }
    let t = u32_at(b, 8) as usize;
    let p = u32_at(b, 12) as usize;
    let computed = (CHECKPOINT_FIXED_LEN as u64)
        + (CHECKPOINT_TXN_LEN as u64) * t as u64
        + (CHECKPOINT_PAGE_LEN as u64) * p as u64;
    if b.len() as u64 != computed {
        return Err(fail(
            base,
            8,
            "checkpoint length",
            Problem::LengthMismatch {
                stored: b.len() as u64,
                computed,
            },
        ));
    }
    let mut txns: Vec<CheckpointTxn> = Vec::with_capacity(t);
    for i in 0..t {
        let at = CHECKPOINT_FIXED_LEN + i * CHECKPOINT_TXN_LEN;
        let e = CheckpointTxn {
            txn: u64_at(b, at),
            first_lsn: u64_at(b, at + 8),
            last_lsn: u64_at(b, at + 16),
            undo_next: u64_at(b, at + 24),
        };
        if e.txn == 0 || txns.last().is_some_and(|prev| prev.txn >= e.txn) {
            return Err(fail(
                base,
                at,
                "checkpoint transaction ID",
                Problem::NotAllowed { value: e.txn },
            ));
        }
        if e.first_lsn > e.last_lsn {
            return Err(fail(
                base,
                at + 8,
                "first LSN",
                Problem::NotAllowed { value: e.first_lsn },
            ));
        }
        if e.undo_next > e.last_lsn {
            return Err(fail(
                base,
                at + 24,
                "undo-next LSN",
                Problem::NotAllowed { value: e.undo_next },
            ));
        }
        txns.push(e);
    }
    let mut pages: Vec<DirtyPage> = Vec::with_capacity(p);
    for i in 0..p {
        let at = CHECKPOINT_FIXED_LEN + t * CHECKPOINT_TXN_LEN + i * CHECKPOINT_PAGE_LEN;
        let raw = u64_at(b, at);
        let Some(page) = PageId::from_raw(raw) else {
            return Err(fail(
                base,
                at,
                "page ID",
                Problem::NotAllowed { value: raw },
            ));
        };
        if pages.last().is_some_and(|prev| prev.page >= page) {
            return Err(fail(
                base,
                at,
                "dirty page order",
                Problem::NotAllowed { value: raw },
            ));
        }
        let rec_lsn = u64_at(b, at + 8);
        if !rec_lsn.is_multiple_of(BLOCK) {
            return Err(fail(
                base,
                at + 8,
                "recovery LSN",
                Problem::NotAllowed { value: rec_lsn },
            ));
        }
        pages.push(DirtyPage { page, rec_lsn });
    }
    Ok(Checkpoint {
        begin_lsn,
        txns,
        pages,
    })
}

/// The length a record's header gives, after checking the header's length field: `b` holds at least the record
/// header, at LSN `lsn`; `room` is how many bytes the record may use (the rest of its batch).
pub fn record_header_len(b: &[u8], lsn: u64, room: u64) -> Result<u64, FormatError> {
    need(b, RECORD_HEADER_LEN, lsn, "record header")?;
    let len = u64_at(b, 8);
    if len < RECORD_HEADER_LEN as u64 {
        return Err(fail(
            lsn,
            8,
            "record length",
            Problem::TooSmall {
                value: len,
                minimum: RECORD_HEADER_LEN as u64,
            },
        ));
    }
    if !len.is_multiple_of(8) {
        return Err(fail(
            lsn,
            8,
            "record length",
            Problem::NotMultipleOf8 { value: len },
        ));
    }
    if len > room {
        return Err(fail(
            lsn,
            8,
            "record length",
            Problem::Truncated {
                needed: len,
                available: room,
            },
        ));
    }
    Ok(len)
}

/// Decodes the record at LSN `lsn`: `b` starts with it and holds at least its whole length; `room` is how many bytes
/// it may use (the rest of its batch). `segment_version` is the version of the segment its batch starts in: a
/// checkpoint record (kind 5) is valid from version 2 (DB 17 decision 17), and a change to a `BTREE` page from
/// version 3 (DB 18 decision 66).
pub fn decode_record(
    b: &[u8],
    lsn: u64,
    room: u64,
    segment_version: u16,
) -> Result<Record, FormatError> {
    let checkpoints = segment_version >= CHECKPOINT_SEGMENT_VERSION;
    let len = record_header_len(b, lsn, room)?;
    need(b, len as usize, lsn, "record")?;
    let b = &b[..len as usize];
    let kind = b[0];
    if !(1..=4).contains(&kind) && !(checkpoints && kind == 5) {
        // Kind 5 (checkpoint) is valid only in a batch that starts in a `wal-segment/2` segment.
        return Err(fail(
            lsn,
            0,
            "record kind",
            Problem::NotAllowed { value: kind.into() },
        ));
    }
    if b[1] != RECORD_VERSION {
        return Err(fail(
            lsn,
            1,
            "record version",
            Problem::UnknownVersion {
                version: b[1].into(),
                newest: RECORD_VERSION.into(),
            },
        ));
    }
    zero(b, 2, 8, lsn, "reserved")?;
    let txn = u64_at(b, 16);
    let prev_lsn = u64_at(b, 24);
    if kind == 5 {
        // A checkpoint belongs to no transaction.
        if txn != 0 {
            return Err(fail(
                lsn,
                16,
                "transaction ID",
                Problem::NotAllowed { value: txn },
            ));
        }
        if prev_lsn != 0 {
            return Err(fail(
                lsn,
                24,
                "previous LSN",
                Problem::NotAllowed { value: prev_lsn },
            ));
        }
        let body = decode_checkpoint(&b[RECORD_HEADER_LEN..], lsn + RECORD_HEADER_LEN as u64, lsn)?;
        return Ok(Record {
            lsn,
            len,
            txn,
            prev_lsn,
            body: RecordBody::Checkpoint(body),
        });
    }
    if txn == 0 {
        return Err(fail(
            lsn,
            16,
            "transaction ID",
            Problem::TooSmall {
                value: 0,
                minimum: 1,
            },
        ));
    }
    let body_at = RECORD_HEADER_LEN;
    let body = match kind {
        1 => RecordBody::Change(decode_change(
            &b[body_at..],
            lsn + body_at as u64,
            segment_version,
        )?),
        2 | 3 => {
            if len != RECORD_HEADER_LEN as u64 {
                return Err(fail(
                    lsn,
                    8,
                    "record length",
                    Problem::LengthMismatch {
                        stored: len,
                        computed: RECORD_HEADER_LEN as u64,
                    },
                ));
            }
            if kind == 2 {
                RecordBody::Commit
            } else {
                RecordBody::Abort
            }
        }
        _ => {
            need(b, body_at + 8, lsn, "undo-next LSN")?;
            let undo_next = u64_at(b, body_at);
            let change =
                decode_change(&b[body_at + 8..], lsn + body_at as u64 + 8, segment_version)?;
            RecordBody::Clr { undo_next, change }
        }
    };
    Ok(Record {
        lsn,
        len,
        txn,
        prev_lsn,
        body,
    })
}

/// A batch header's fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchHeader {
    pub checksum: u64,
    pub lsn: u64,
    /// The header and records, without the padding.
    pub len: u64,
    pub prev_checksum: u64,
    pub count: u32,
}

/// Fills in the header of a batch: `batch` holds the 40-byte header (to be filled) and the records, with no padding.
/// Returns the batch's checksum.
pub fn seal_batch(batch: &mut [u8], lsn: u64, prev_checksum: u64, count: u32) -> u64 {
    assert!(batch.len() as u64 >= MIN_BATCH_LEN && count >= 1);
    let len = batch.len() as u64;
    put_u64(batch, 8, lsn);
    put_u64(batch, 16, len);
    put_u64(batch, 24, prev_checksum);
    put_u32(batch, 32, count);
    put_u32(batch, 36, 0);
    let checksum = xxh3_64(&batch[8..], 0);
    put_u64(batch, 0, checksum);
    checksum
}

/// Reads a batch header at LSN `lsn` and checks what it can alone: its LSN is its position and its length is at
/// least the minimum and at most `room` (the bytes the log has from `lsn`).
pub fn decode_batch_header(b: &[u8], lsn: u64, room: u64) -> Result<BatchHeader, FormatError> {
    need(b, BATCH_HEADER_LEN, lsn, "batch header")?;
    let h = BatchHeader {
        checksum: u64_at(b, 0),
        lsn: u64_at(b, 8),
        len: u64_at(b, 16),
        prev_checksum: u64_at(b, 24),
        count: u32_at(b, 32),
    };
    if h.lsn != lsn {
        return Err(fail(
            lsn,
            8,
            "batch LSN",
            Problem::NotAllowed { value: h.lsn },
        ));
    }
    if h.len < MIN_BATCH_LEN {
        return Err(fail(
            lsn,
            16,
            "batch length",
            Problem::TooSmall {
                value: h.len,
                minimum: MIN_BATCH_LEN,
            },
        ));
    }
    if h.len > room {
        return Err(fail(
            lsn,
            16,
            "batch length",
            Problem::Truncated {
                needed: h.len,
                available: room,
            },
        ));
    }
    if h.count == 0 {
        return Err(fail(
            lsn,
            32,
            "record count",
            Problem::TooSmall {
                value: 0,
                minimum: 1,
            },
        ));
    }
    zero(b, 36, 40, lsn, "reserved")?;
    Ok(h)
}

/// Checks a whole batch at LSN `lsn`: `b` holds it with its padding (a multiple of 4096 bytes). `prev` is the
/// checksum of the batch accepted before it, or `None` when it is the first read (the scan start or a reader's
/// start), whose previous checksum cannot be checked. `segment_version` is the version of the segment the batch
/// starts in ([`decode_record`]). Returns its header and records.
pub fn check_batch(
    b: &[u8],
    lsn: u64,
    prev: Option<u64>,
    segment_version: u16,
) -> Result<(BatchHeader, Vec<Record>), FormatError> {
    let h = decode_batch_header(b, lsn, b.len() as u64)?;
    let len = h.len as usize;
    let computed = xxh3_64(&b[8..len], 0);
    if computed != h.checksum {
        return Err(fail(
            lsn,
            0,
            "batch checksum",
            Problem::ChecksumMismatch {
                stored: h.checksum,
                computed,
            },
        ));
    }
    if let Some(prev) = prev
        && prev != h.prev_checksum
    {
        return Err(fail(
            lsn,
            24,
            "previous checksum",
            Problem::ChecksumMismatch {
                stored: h.prev_checksum,
                computed: prev,
            },
        ));
    }
    let end = padded(h.len) as usize;
    need(b, end, lsn, "batch padding")?;
    zero(b, len, end, lsn, "batch padding")?;
    let mut records = Vec::with_capacity(h.count as usize);
    let mut at = BATCH_HEADER_LEN;
    for _ in 0..h.count {
        let r = decode_record(
            &b[at..len],
            lsn + at as u64,
            (len - at) as u64,
            segment_version,
        )?;
        at += r.len as usize;
        records.push(r);
    }
    if at != len {
        return Err(fail(
            lsn,
            16,
            "batch length",
            Problem::LengthMismatch {
                stored: h.len,
                computed: at as u64,
            },
        ));
    }
    Ok((h, records))
}

/// A retention hold: the log is kept from `lsn` onward for `name`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hold {
    pub name: String,
    pub lsn: u64,
}

/// Whether `name` can name a hold: 1 to 64 bytes of ASCII letters, digits, `.`, `_` and `-`.
pub fn valid_hold_name(name: &str) -> bool {
    (1..=MAX_HOLD_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// The control file's fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Control {
    pub log_id: u64,
    pub segment_size: u64,
    /// The LSN of a batch from which the log can be read to its end; 0 for a new log.
    pub scan_start: u64,
    /// The LSN of the latest complete checkpoint record; 0 when there is none (always 0 in version 1).
    pub checkpoint: u64,
    /// Sorted by name.
    pub holds: Vec<Hold>,
}

/// The control file's bytes, in the newest version ([`CONTROL_VERSION`]).
pub fn encode_control(c: &Control) -> Vec<u8> {
    encode_control_version(c, CONTROL_VERSION)
}

/// The control file's bytes in `version` (1 or 2). Version 1 has no checkpoint field, so `c.checkpoint` must be 0;
/// it is written only for golden files and tests.
pub fn encode_control_version(c: &Control, version: u16) -> Vec<u8> {
    assert!(c.holds.len() <= MAX_HOLDS);
    let fixed = match version {
        1 => {
            assert_eq!(c.checkpoint, 0, "wal-control/1 has no checkpoint");
            CONTROL_FIXED_V1
        }
        2 => CONTROL_FIXED_V2,
        _ => panic!("no wal-control/{version}"),
    };
    let len = fixed + HOLD_LEN * c.holds.len();
    let mut out = vec![0u8; len];
    put_u64(&mut out, 32, c.log_id);
    put_u64(&mut out, 40, c.segment_size);
    put_u64(&mut out, 48, c.scan_start);
    put_u32(&mut out, 56, c.holds.len() as u32);
    if version == 2 {
        put_u64(&mut out, 64, c.checkpoint);
    }
    let mut holds = c.holds.clone();
    holds.sort_by(|a, b| a.name.cmp(&b.name));
    for (i, h) in holds.iter().enumerate() {
        assert!(valid_hold_name(&h.name));
        let at = fixed + i * HOLD_LEN;
        put_u64(&mut out, at, h.lsn);
        out[at + 8] = h.name.len() as u8;
        out[at + 16..at + 16 + h.name.len()].copy_from_slice(h.name.as_bytes());
    }
    FilePrefix {
        magic: *CONTROL_MAGIC,
        version,
        header_len: len as u16,
        write_epoch: CURRENT_EPOCH,
    }
    .write(&mut out, HEADER_CHECKSUM);
    out
}

/// Checks and decodes the control file, version 1 or 2. Version 1 reads as "no checkpoint".
pub fn decode_control(bytes: &[u8]) -> Result<Control, FormatError> {
    let prefix = check_prefix(bytes, CONTROL_MAGIC, CONTROL_VERSION)?;
    let fixed = if prefix.version == 1 {
        CONTROL_FIXED_V1
    } else {
        CONTROL_FIXED_V2
    };
    need(bytes, fixed, 0, "control header")?;
    let count = u32_at(bytes, 56) as usize;
    if count > MAX_HOLDS {
        return Err(fail(
            0,
            56,
            "hold count",
            Problem::NotAllowed {
                value: count as u64,
            },
        ));
    }
    let len = fixed + HOLD_LEN * count;
    if usize::from(prefix.header_len) != len {
        return Err(fail(
            0,
            18,
            "header_len",
            Problem::LengthMismatch {
                stored: prefix.header_len.into(),
                computed: len as u64,
            },
        ));
    }
    if bytes.len() != len {
        return Err(fail(
            0,
            bytes.len().min(len),
            "control file",
            Problem::LengthMismatch {
                stored: bytes.len() as u64,
                computed: len as u64,
            },
        ));
    }
    let segment_size = u64_at(bytes, 40);
    check_size(segment_size, 0, 40)?;
    zero(bytes, 60, 64, 0, "reserved")?;
    let checkpoint = if prefix.version == 1 {
        0
    } else {
        zero(bytes, 72, 80, 0, "reserved")?;
        u64_at(bytes, 64)
    };
    let mut holds: Vec<Hold> = Vec::with_capacity(count);
    for i in 0..count {
        let at = fixed + i * HOLD_LEN;
        let name_len = bytes[at + 8] as usize;
        if !(1..=MAX_HOLD_NAME).contains(&name_len) {
            return Err(fail(
                0,
                at + 8,
                "hold name length",
                Problem::NotAllowed {
                    value: name_len as u64,
                },
            ));
        }
        zero(bytes, at + 9, at + 16, 0, "reserved")?;
        let raw = &bytes[at + 16..at + 16 + name_len];
        zero(
            bytes,
            at + 16 + name_len,
            at + HOLD_LEN,
            0,
            "hold name padding",
        )?;
        let name = match std::str::from_utf8(raw) {
            Ok(n) if valid_hold_name(n) => n.to_string(),
            _ => {
                return Err(fail(
                    0,
                    at + 16,
                    "hold name",
                    Problem::NotAllowed {
                        value: u64::from(raw[0]),
                    },
                ));
            }
        };
        if let Some(prev) = holds.last()
            && prev.name >= name
        {
            return Err(fail(
                0,
                at + 16,
                "hold order",
                Problem::NotAllowed { value: i as u64 },
            ));
        }
        holds.push(Hold {
            name,
            lsn: u64_at(bytes, at),
        });
    }
    Ok(Control {
        log_id: u64_at(bytes, 32),
        segment_size,
        scan_start: u64_at(bytes, 48),
        checkpoint,
        holds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn tuple(flags: u16, body: &[u8]) -> Vec<u8> {
        let mut t = vec![0u8; 8 + body.len()];
        t[0..2].copy_from_slice(&flags.to_le_bytes());
        t[2] = 1;
        t[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
        t[8..].copy_from_slice(body);
        t
    }

    fn page() -> PageId {
        PageId::new(16, 3).unwrap()
    }

    fn bodies() -> Vec<RecordBody> {
        let change = |slot, op: RowOp| PageChange {
            page: page(),
            slot,
            op: op.into(),
        };
        vec![
            RecordBody::Change(change(0, RowOp::Format)),
            RecordBody::Change(change(
                1,
                RowOp::Insert {
                    new: tuple(0, b"order 1000"),
                },
            )),
            RecordBody::Change(change(
                1,
                RowOp::Delete {
                    old: tuple(1, b"abc"),
                },
            )),
            RecordBody::Change(change(
                2,
                RowOp::Replace {
                    old: tuple(0, b"x"),
                    new: tuple(0, b"a longer tuple body"),
                },
            )),
            RecordBody::Commit,
            RecordBody::Abort,
            RecordBody::Clr {
                undo_next: 4136,
                change: change(
                    1,
                    RowOp::Delete {
                        old: tuple(0, b"order 1000"),
                    },
                ),
            },
        ]
    }

    fn encode(body: &RecordBody) -> Vec<u8> {
        let mut out = Vec::new();
        encode_record(&mut out, 7, 4096 + 40, body);
        out
    }

    #[test]
    fn every_record_kind_and_row_operation_round_trips_8_byte_aligned() {
        for body in bodies() {
            let b = encode(&body);
            assert_eq!(b.len(), record_len(&body));
            assert!(b.len().is_multiple_of(8), "{body:?}");
            let r = decode_record(&b, 8192, b.len() as u64, 1).unwrap();
            assert_eq!(
                (r.lsn, r.len, r.txn, r.prev_lsn, &r.body),
                (8192, b.len() as u64, 7, 4136, &body)
            );
        }
        // Old bytes start at the change body's offset 32 (decision 30).
        let b = encode(&bodies()[2]);
        assert_eq!(&b[32 + 32..32 + 32 + 11], &tuple(1, b"abc")[..]);
    }

    /// The (offset, field) of the error decoding `b` with one change made.
    fn field(body: &RecordBody, change: impl Fn(&mut Vec<u8>)) -> (u64, &'static str) {
        let mut b = encode(body);
        change(&mut b);
        let e = decode_record(&b, 0, b.len() as u64, 2).unwrap_err();
        (e.offset, e.field)
    }

    #[test]
    fn a_reader_rejects_each_broken_record_field_with_its_offset() {
        let insert = &bodies()[1];
        let commit = &RecordBody::Commit;
        assert_eq!(field(commit, |b| b[0] = 0), (0, "record kind"));
        assert_eq!(field(commit, |b| b[0] = 6), (0, "record kind"));
        // Kind 5 outside a version 2 segment's batch.
        let mut five = encode(commit);
        five[0] = 5;
        assert_eq!(
            decode_record(&five, 0, 32, 1).unwrap_err().field,
            "record kind"
        );
        assert_eq!(field(commit, |b| b[1] = 2), (1, "record version"));
        assert_eq!(field(commit, |b| b[5] = 1), (5, "reserved"));
        assert_eq!(field(commit, |b| b[16..24].fill(0)), (16, "transaction ID"));
        assert_eq!(field(commit, |b| b[8] = 33), (8, "record length"));
        assert_eq!(field(commit, |b| b[8] = 24), (8, "record length"));
        assert_eq!(field(commit, |b| b[8] = 64), (8, "record length"));
        assert_eq!(field(insert, |b| b[32 + 7] = 0xf8), (32, "page ID"));
        assert_eq!(field(insert, |b| b[32 + 8] = 2), (40, "page type"));
        assert_eq!(field(insert, |b| b[32 + 10] = 9), (42, "operation"));
        assert_eq!(field(insert, |b| b[32 + 11] = 1), (43, "reserved"));
        assert_eq!(field(insert, |b| b[32 + 16] = 8), (48, "old length"));
        assert_eq!(field(insert, |b| b[32 + 28] = 1), (60, "reserved"));
        assert_eq!(field(insert, |b| b[32 + 20] = 7), (52, "new length"));
        // A tuple's own header is checked: its record version is at the tuple's byte 2.
        assert_eq!(field(insert, |b| b[64 + 2] = 9), (66, "record version"));
        // Padding after the tuple is zero.
        let last = encode(insert).len() - 1;
        assert_eq!(field(insert, |b| b[last] = 1), (last as u64, "padding"));
        // Format names slot 0 only.
        assert_eq!(field(&bodies()[0], |b| b[32 + 12] = 1), (44, "slot"));
        // A commit has no body.
        let mut long = encode(commit);
        long[8] = 40;
        long.extend_from_slice(&[0; 8]);
        let e = decode_record(&long, 0, 40, 1).unwrap_err();
        assert_eq!((e.offset, e.field), (8, "record length"));
    }

    #[test]
    fn check_change_refuses_what_a_reader_would() {
        let bad = PageChange {
            page: page(),
            slot: 0,
            op: RowOp::Insert { new: vec![1, 2, 3] }.into(),
        };
        assert_eq!(check_change(&bad).unwrap_err().field, "new length");
        let ok = bodies()[3].change().unwrap().clone();
        assert!(check_change(&ok).is_ok());
    }

    fn batch(lsn: u64, prev: u64, bodies: &[RecordBody]) -> (Vec<u8>, u64) {
        let mut b = vec![0u8; BATCH_HEADER_LEN];
        for body in bodies {
            encode_record(&mut b, 3, 0, body);
        }
        let checksum = seal_batch(&mut b, lsn, prev, bodies.len() as u32);
        b.resize(padded(b.len() as u64) as usize, 0);
        (b, checksum)
    }

    #[test]
    fn a_batch_checks_its_checksum_chain_padding_and_records() {
        let (b, sum) = batch(8192, 77, &bodies());
        assert_eq!(b.len() % 4096, 0);
        let (h, records) = check_batch(&b, 8192, Some(77), 1).unwrap();
        assert_eq!((h.checksum, h.count, records.len()), (sum, 7, 7));
        assert_eq!(records[0].lsn, 8192 + 40);
        // The first batch read has no previous checksum to check.
        assert!(check_batch(&b, 8192, None, 1).is_ok());
        let err = |b: &[u8], lsn, prev| {
            let e = check_batch(b, lsn, prev, 1).unwrap_err();
            (e.offset, e.field)
        };
        assert_eq!(err(&b, 4096, Some(77)), (4096 + 8, "batch LSN"));
        assert_eq!(err(&b, 8192, Some(78)), (8192 + 24, "previous checksum"));
        let mut flipped = b.clone();
        flipped[100] ^= 1;
        assert_eq!(err(&flipped, 8192, Some(77)), (8192, "batch checksum"));
        let mut padding = b.clone();
        *padding.last_mut().unwrap() = 1;
        assert_eq!(err(&padding, 8192, Some(77)).1, "batch padding");
        // A count that does not match the records: sealed honestly, still refused.
        let mut short = vec![0u8; BATCH_HEADER_LEN];
        encode_record(&mut short, 3, 0, &RecordBody::Commit);
        encode_record(&mut short, 3, 0, &RecordBody::Commit);
        seal_batch(&mut short, 0, 0, 1);
        short.resize(4096, 0);
        assert_eq!(err(&short, 0, None), (16, "batch length"));
        let mut zero = b.clone();
        zero[16..24].fill(0);
        assert_eq!(err(&zero, 8192, None), (8192 + 16, "batch length"));
    }

    #[test]
    fn segment_headers_and_names_round_trip_and_reject_bad_fields() {
        let h = SegmentHeader {
            start: 3 << 16,
            size: 1 << 16,
            log_id: 0xfeed,
            version: 2,
        };
        let b = encode_segment_header(&h);
        // Version 1 is still read, and written for the golden files.
        let v1 = SegmentHeader { version: 1, ..h };
        assert_eq!(
            decode_segment_header(&encode_segment_header(&v1)).unwrap(),
            v1
        );
        assert_eq!(b.len(), 4096);
        assert_eq!(&b[..8], b"CDBWAL01");
        assert_eq!(decode_segment_header(&b).unwrap(), h);
        let resealed = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = b.clone();
            f(&mut b);
            HEADER_CHECKSUM.seal(&mut b[..56], 8);
            let e = decode_segment_header(&b).unwrap_err();
            (e.offset, e.field)
        };
        assert_eq!(
            resealed(&|b| b[40..48].copy_from_slice(&(3u64 << 15).to_le_bytes())),
            (40, "segment size")
        );
        assert_eq!(
            resealed(&|b| b[40..48].copy_from_slice(&(1u64 << 15).to_le_bytes())),
            (40, "segment size")
        );
        assert_eq!(resealed(&|b| b[32] = 1), (32, "start LSN"));
        let mut pad = b.clone();
        pad[4000] = 1;
        assert_eq!(decode_segment_header(&pad).unwrap_err().field, "padding");
        assert_eq!(segment_name(0x400_0000), "crossdb.wal.0000000004000000");
        assert_eq!(
            segment_start("crossdb.wal.0000000004000000"),
            Some(0x400_0000)
        );
        assert_eq!(segment_start("crossdb.wal.000000000400000A"), None);
        assert_eq!(segment_start("crossdb.wal.4000000"), None);
        assert_eq!(segment_start("crossdb.walctl"), None);
    }

    #[test]
    fn the_control_file_round_trips_its_holds_sorted_and_rejects_bad_ones() {
        let c = Control {
            log_id: 42,
            segment_size: 1 << 26,
            scan_start: 1 << 26,
            checkpoint: (1 << 26) + 4136,
            holds: vec![
                Hold {
                    name: "cdc.orders".into(),
                    lsn: 4096,
                },
                Hold {
                    name: "backup-1".into(),
                    lsn: 8192,
                },
            ],
        };
        let b = encode_control(&c);
        assert_eq!(b.len(), 80 + 160);
        assert_eq!(u16::from_le_bytes([b[16], b[17]]), 2);
        let d = decode_control(&b).unwrap();
        assert_eq!(d.holds[0].name, "backup-1");
        assert_eq!(d.holds[1].name, "cdc.orders");
        assert_eq!(
            (d.log_id, d.segment_size, d.scan_start, d.checkpoint),
            (42, 1 << 26, 1 << 26, (1 << 26) + 4136)
        );
        // Version 1: no checkpoint field, holds from byte 64; it reads as "no checkpoint".
        let v1 = Control {
            checkpoint: 0,
            ..c.clone()
        };
        let b1 = encode_control_version(&v1, 1);
        assert_eq!(b1.len(), 64 + 160);
        assert_eq!(decode_control(&b1).unwrap().checkpoint, 0);
        assert_eq!(decode_control(&b1).unwrap().holds, d.holds);
        let resealed = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = b.clone();
            f(&mut b);
            HEADER_CHECKSUM.seal(&mut b, 8);
            let e = decode_control(&b).unwrap_err();
            (e.offset, e.field)
        };
        // Swap the two names: no longer sorted.
        assert_eq!(
            resealed(&|b| {
                let (a, c) = (b[96..160].to_vec(), b[176..240].to_vec());
                b[96..160].copy_from_slice(&c);
                b[176..240].copy_from_slice(&a);
                b[88] = 10;
                b[168] = 8;
            }),
            (80 + 80 + 16, "hold order")
        );
        assert_eq!(resealed(&|b| b[96] = b' '), (96, "hold name"));
        assert_eq!(resealed(&|b| b[88] = 0), (88, "hold name length"));
        assert_eq!(resealed(&|b| b[56] = 65), (56, "hold count"));
        assert_eq!(resealed(&|b| b[75] = 1), (75, "reserved"));
        // An unknown version.
        assert_eq!(resealed(&|b| b[16] = 3), (16, "file version"));
        assert!(valid_hold_name("cdc.orders_v2-a"));
        assert!(!valid_hold_name(""));
        assert!(!valid_hold_name("a b"));
        assert!(!valid_hold_name(&"x".repeat(65)));
    }

    fn checkpoint() -> Checkpoint {
        Checkpoint {
            begin_lsn: 8192,
            txns: vec![
                CheckpointTxn {
                    txn: 4,
                    first_lsn: 4136,
                    last_lsn: 8232,
                    undo_next: 8232,
                },
                CheckpointTxn {
                    txn: 9,
                    first_lsn: 8272,
                    last_lsn: 8400,
                    undo_next: 8272,
                },
            ],
            pages: vec![
                DirtyPage {
                    page: PageId::new(16, 3).unwrap(),
                    rec_lsn: 4096,
                },
                DirtyPage {
                    page: PageId::new(17, 0).unwrap(),
                    rec_lsn: 8192,
                },
            ],
        }
    }

    #[test]
    fn a_checkpoint_round_trips_with_transaction_0_in_a_version_2_batch_only() {
        let body = RecordBody::Checkpoint(checkpoint());
        let mut b = Vec::new();
        // The transaction and previous LSN passed are ignored: a checkpoint belongs to no transaction.
        encode_record(&mut b, 7, 99, &body);
        assert_eq!(b.len(), 32 + 16 + 2 * 32 + 2 * 16);
        assert_eq!(b.len(), record_len(&body));
        assert_eq!(&b[16..32], &[0u8; 16]);
        let r = decode_record(&b, 12288, b.len() as u64, 2).unwrap();
        assert_eq!((r.txn, r.prev_lsn, &r.body), (0, 0, &body));
        assert_eq!(r.body.kind_name(), "checkpoint");
        // In a batch that starts in a version 1 segment, kind 5 is rejected (decision 17).
        let e = decode_record(&b, 12288, b.len() as u64, 1).unwrap_err();
        assert_eq!((e.offset, e.field), (12288, "record kind"));
        // Entries are written sorted, whatever order they were given in.
        let mut shuffled = checkpoint();
        shuffled.txns.reverse();
        shuffled.pages.reverse();
        let mut b2 = Vec::new();
        encode_record(&mut b2, 0, 0, &RecordBody::Checkpoint(shuffled));
        assert_eq!(b2, b);
        // An empty checkpoint: no transactions, no pages.
        let empty = RecordBody::Checkpoint(Checkpoint {
            begin_lsn: 0,
            ..Checkpoint::default()
        });
        let mut b3 = Vec::new();
        encode_record(&mut b3, 0, 0, &empty);
        assert_eq!(decode_record(&b3, 40, 48, 2).unwrap().body, empty);
    }

    #[test]
    fn a_reader_rejects_each_broken_checkpoint_field_with_its_offset() {
        let body = RecordBody::Checkpoint(checkpoint());
        let err = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = Vec::new();
            encode_record(&mut b, 0, 0, &body);
            f(&mut b);
            let e = decode_record(&b, 12288, b.len() as u64, 2).unwrap_err();
            (e.offset - 12288, e.field)
        };
        let put =
            |b: &mut Vec<u8>, at: usize, v: u64| b[at..at + 8].copy_from_slice(&v.to_le_bytes());
        assert_eq!(err(&|b| b[16] = 1), (16, "transaction ID"));
        assert_eq!(err(&|b| b[24] = 8), (24, "previous LSN"));
        // The begin LSN: a batch LSN below the record's.
        assert_eq!(err(&|b| put(b, 32, 8200)), (32, "begin LSN"));
        assert_eq!(err(&|b| put(b, 32, 12288)), (32, "begin LSN"));
        assert_eq!(err(&|b| b[40] = 3), (40, "checkpoint length"));
        // Transactions: sorted, unique, at least 1; first <= last; undo-next <= last.
        assert_eq!(err(&|b| put(b, 48, 0)), (48, "checkpoint transaction ID"));
        assert_eq!(err(&|b| put(b, 80, 4)), (80, "checkpoint transaction ID"));
        assert_eq!(err(&|b| put(b, 56, 9000)), (56, "first LSN"));
        assert_eq!(err(&|b| put(b, 72, 9000)), (72, "undo-next LSN"));
        // Pages: valid IDs, sorted, unique; recovery LSNs are batch LSNs.
        assert_eq!(err(&|b| b[112 + 7] = 0xf8), (112, "page ID"));
        assert_eq!(
            err(&|b| {
                let first = b[112..120].to_vec();
                b[128..136].copy_from_slice(&first);
            }),
            (128, "dirty page order")
        );
        assert_eq!(err(&|b| put(b, 120, 4100)), (120, "recovery LSN"));
    }

    fn btree(slot: u32, op: BtreeOp) -> PageChange {
        PageChange {
            page: PageId::new(12, 9).unwrap(),
            slot,
            op: PageOp::Btree(op),
        }
    }

    fn btree_ops() -> Vec<PageChange> {
        let spec = NodeSpec {
            kind: NodeKind::Inner { level: 1 },
            low: Some(b"apple".to_vec()),
            high: None,
            left: Some(PageId::new(12, 1).unwrap()),
            right: None,
            first_child: Some(PageId::new(12, 2).unwrap()),
        };
        let body = vec![5u8; 4096 - HEADER_LEN];
        vec![
            btree(0, BtreeOp::Format { spec }),
            btree(
                3,
                BtreeOp::Insert {
                    key: b"key".to_vec(),
                    value: vec![1; 9],
                },
            ),
            btree(
                3,
                BtreeOp::Delete {
                    key: Vec::new(),
                    value: Vec::new(),
                },
            ),
            btree(
                1,
                BtreeOp::Replace {
                    key: b"k".to_vec(),
                    old: vec![1; 8],
                    new: vec![2; 16],
                },
            ),
            btree(
                0,
                BtreeOp::Rewrite {
                    old: body.clone(),
                    new: body,
                },
            ),
            btree(
                0,
                BtreeOp::AppendDelta {
                    delta: Delta::Put {
                        key: b"k".to_vec(),
                        value: vec![3; 8],
                    },
                },
            ),
            btree(
                0,
                BtreeOp::RemoveDelta {
                    delta: Delta::Delete { key: b"k".to_vec() },
                },
            ),
        ]
    }

    #[test]
    fn btree_changes_round_trip_only_from_segment_version_3() {
        for c in btree_ops() {
            check_change(&c).unwrap();
            let mut b = Vec::new();
            encode_change(&mut b, &c);
            assert_eq!(decode_change(&b, 0, 3).unwrap(), c, "{}", c.op.name());
            assert_eq!(decode_change(&b, 0, 2).unwrap_err().field, "page type");
            let rec = RecordBody::Change(c.clone());
            let mut r = Vec::new();
            encode_record(&mut r, 1, 0, &rec);
            assert_eq!(decode_record(&r, 0, r.len() as u64, 3).unwrap().body, rec);
            assert_eq!(c.op.min_segment_version(), 3);
        }
    }

    #[test]
    fn every_btree_rule_is_checked_with_its_offset_and_field() {
        let enc = |c: &PageChange| {
            let mut b = Vec::new();
            encode_change(&mut b, c);
            b
        };
        let err = |b: &[u8]| {
            let e = decode_change(b, 0, 3).unwrap_err();
            (e.offset, e.field)
        };
        let ops = btree_ops();
        let mut b = enc(&ops[1]);
        b[10] = 8;
        assert_eq!(err(&b), (10, "operation"));
        // An append-delta with old bytes, a remove-delta with new bytes, either at a slot other than 0.
        let mut b = enc(&ops[5]);
        b[16] = 8;
        b.splice(32..32, [0u8; 8]);
        assert_eq!(err(&b), (16, "old length"));
        let mut b = enc(&ops[6]);
        b[20] = 8;
        b.extend_from_slice(&[0u8; 8]);
        assert_eq!(err(&b), (20, "new length"));
        for n in [5, 6] {
            let mut b = enc(&ops[n]);
            b[12] = 1;
            assert_eq!(err(&b), (12, "slot"));
        }
        // A delta whose fields disagree with its length, a bad delta operation, a delete with a value.
        let mut b = enc(&ops[5]);
        b[32 + 4] = 9; // key length 9: 16 + 16 + 8 bytes, but 40 are logged
        assert_eq!(err(&b), (32 + 4, "delta"));
        let mut b = enc(&ops[5]);
        b[32] = 3;
        assert_eq!(err(&b), (32, "delta operation"));
        let mut b = enc(&ops[6]);
        b[32 + 8] = 8;
        assert_eq!(err(&b), (32 + 8, "delta value length"));
        // An insert with old bytes.
        let mut b = enc(&ops[1]);
        b[16] = 8;
        b.splice(32..32, [0u8; 8]);
        assert_eq!(err(&b), (16, "old length"));
        // Format and rewrite are slot 0.
        let mut b = enc(&ops[0]);
        b[12] = 1;
        assert_eq!(err(&b), (12, "slot"));
        let mut b = enc(&ops[4]);
        b[12] = 1;
        assert_eq!(err(&b), (12, "slot"));
        // The node header: kind, flags, siblings, first child, fence lengths, padding.
        let h = 32; // the header starts at the new bytes
        let mut b = enc(&ops[0]);
        b[h + 1] = 1;
        assert_eq!(err(&b), (h as u64 + 1, "leaf kind"));
        let mut b = enc(&ops[0]);
        b[h + 2] = 4;
        assert_eq!(err(&b), (h as u64 + 2, "node flags"));
        let mut b = enc(&ops[0]);
        b[h + 8..h + 16].copy_from_slice(&PageId::new(13, 1).unwrap().raw().to_le_bytes());
        assert_eq!(err(&b), (h as u64 + 8, "left sibling"));
        let mut b = enc(&ops[0]);
        b[h + 24..h + 32].copy_from_slice(&NO_PAGE.to_le_bytes());
        assert_eq!(err(&b), (h as u64 + 24, "first child"));
        let mut b = enc(&ops[0]);
        b[h + 2] = LOW_INFINITE;
        assert_eq!(err(&b), (h as u64 + 32, "low fence length"));
        let mut b = enc(&ops[0]);
        b[h + 46] = 1; // after "apple", in its padding
        assert_eq!(err(&b), (h as u64 + 46, "padding"));
        // An entry whose length disagrees with its fields, or whose padding is dirty.
        let mut b = enc(&ops[1]);
        b[h] = 9;
        assert_eq!(err(&b), (h as u64, "entry length"));
        let mut b = enc(&ops[1]);
        b[h + 12] = 1;
        assert_eq!(err(&b), (h as u64 + 12, "padding"));
        // A replace that changes the key.
        let mut b = enc(&ops[3]);
        let new_at = h + 24; // after the old entry: 8 + 8 (key "k") + 8 (value)
        b[new_at + 8] = b'x';
        assert_eq!(err(&b), (new_at as u64 + 8, "replaced key"));
        // A rewrite of the wrong length.
        let mut c = ops[4].clone();
        if let PageOp::Btree(BtreeOp::Rewrite { new, .. }) = &mut c.op {
            new.pop();
        }
        assert_eq!(err(&enc(&c)), (20, "new length"));
    }

    #[test]
    fn alloc_changes_round_trip_only_from_segment_version_3() {
        let page = PageId::new(14, 130_368).unwrap();
        for (slot, op) in [
            (0, AllocOp::Format),
            (7, AllocOp::Set),
            (130_367, AllocOp::Clear),
        ] {
            let c = PageChange {
                page,
                slot,
                op: op.into(),
            };
            check_change(&c).unwrap();
            let mut b = Vec::new();
            encode_change(&mut b, &c);
            assert_eq!(b.len(), CHANGE_FIXED_LEN);
            assert_eq!(decode_change(&b, 0, 3).unwrap(), c, "{}", c.op.name());
            assert_eq!(decode_change(&b, 0, 2).unwrap_err().field, "page type");
            assert_eq!(c.op.min_segment_version(), 3);
        }
    }

    #[test]
    fn every_alloc_rule_is_checked_with_its_offset_and_field() {
        let page = PageId::new(14, 0).unwrap();
        let enc = |slot: u32, op: AllocOp, page: PageId| {
            let mut b = Vec::new();
            encode_change(
                &mut b,
                &PageChange {
                    page,
                    slot,
                    op: op.into(),
                },
            );
            b
        };
        let err = |b: &[u8]| {
            let e = decode_change(b, 0, 3).unwrap_err();
            (e.offset, e.field)
        };
        let mut b = enc(1, AllocOp::Set, page);
        b[10] = 4;
        assert_eq!(err(&b), (10, "operation"));
        assert_eq!(err(&enc(1, AllocOp::Format, page)), (12, "slot"));
        assert_eq!(err(&enc(0, AllocOp::Set, page)), (12, "slot"));
        assert_eq!(err(&enc(130_368, AllocOp::Clear, page)), (12, "slot"));
        let off = PageId::new(14, 5).unwrap();
        assert_eq!(err(&enc(1, AllocOp::Set, off)), (0, "page ID"));
        let mut b = enc(1, AllocOp::Set, page);
        b[16] = 8;
        b.extend_from_slice(&[0u8; 8]);
        assert_eq!(err(&b), (16, "old length"));
        let mut b = enc(1, AllocOp::Set, page);
        b[20] = 8;
        b.extend_from_slice(&[0u8; 8]);
        assert_eq!(err(&b), (20, "new length"));
    }

    #[test]
    fn locator_and_anchor_changes_round_trip_only_from_segment_version_3() {
        let loc = PageId::new(16, 4).unwrap();
        let anchor = anchor_id();
        let cases: Vec<(PageId, u32, PageOp, usize)> = vec![
            (loc, 0, LocatorOp::Format { level: 2, first: 0 }.into(), 16),
            (
                loc,
                0,
                LocatorOp::Format {
                    level: 0,
                    first: 3 * locator::K,
                }
                .into(),
                16,
            ),
            (
                loc,
                8_179,
                LocatorOp::Set {
                    old: u64::MAX,
                    new: 9,
                }
                .into(),
                16,
            ),
            (loc, 5, LocatorOp::Clear { old: 9 }.into(), 8),
            (anchor, 0, AnchorOp::Format.into(), 0),
            (anchor, 3, AnchorOp::Set { old: 1, new: 2 }.into(), 16),
        ];
        for (page, slot, op, bytes) in cases {
            let c = PageChange { page, slot, op };
            check_change(&c).unwrap();
            let mut b = Vec::new();
            encode_change(&mut b, &c);
            assert_eq!(b.len(), CHANGE_FIXED_LEN + bytes, "{}", c.op.name());
            assert_eq!(decode_change(&b, 0, 3).unwrap(), c, "{}", c.op.name());
            assert_eq!(decode_change(&b, 0, 2).unwrap_err().field, "page type");
            assert_eq!(c.op.min_segment_version(), 3);
        }
    }

    #[test]
    fn every_locator_and_anchor_rule_is_checked_with_its_offset_and_field() {
        let enc = |page: PageId, slot: u32, op: PageOp| {
            let mut b = Vec::new();
            encode_change(&mut b, &PageChange { page, slot, op });
            b
        };
        let err = |b: &[u8]| {
            let e = decode_change(b, 0, 3).unwrap_err();
            (e.offset, e.field)
        };
        let loc = PageId::new(16, 4).unwrap();
        let set: PageOp = LocatorOp::Set { old: 1, new: 2 }.into();
        let mut b = enc(loc, 1, set.clone());
        b[10] = 4;
        assert_eq!(err(&b), (10, "operation"));
        assert_eq!(
            err(&enc(PageId::new(14, 4).unwrap(), 1, set.clone())),
            (0, "page ID")
        );
        assert_eq!(err(&enc(loc, 8_180, set.clone())), (12, "slot"));
        let format: PageOp = LocatorOp::Format { level: 1, first: 0 }.into();
        assert_eq!(err(&enc(loc, 1, format.clone())), (12, "slot"));
        let mut b = enc(loc, 0, format.clone());
        b[CHANGE_FIXED_LEN] = 3;
        assert_eq!(err(&b), (CHANGE_FIXED_LEN as u64, "level"));
        let mut b = enc(loc, 0, format);
        b[CHANGE_FIXED_LEN + 2] = 1;
        assert_eq!(err(&b), (CHANGE_FIXED_LEN as u64 + 2, "reserved"));
        // A clear with new bytes, a set with none.
        let mut b = enc(loc, 1, set.clone());
        b[10] = 3;
        assert_eq!(err(&b), (20, "new length"));
        let mut b = enc(loc, 1, LocatorOp::Clear { old: 1 }.into());
        b[10] = 2;
        assert_eq!(err(&b), (20, "new length"));

        let anchor = anchor_id();
        let field: PageOp = AnchorOp::Set { old: 1, new: 2 }.into();
        assert_eq!(
            err(&enc(PageId::new(12, 2).unwrap(), 0, field.clone())),
            (0, "page ID")
        );
        assert_eq!(err(&enc(anchor, 4, field.clone())), (12, "slot"));
        assert_eq!(err(&enc(anchor, 1, AnchorOp::Format.into())), (12, "slot"));
        let mut b = enc(anchor, 0, field);
        b[10] = 1;
        assert_eq!(err(&b), (16, "old length"));
        let mut b = enc(anchor, 0, AnchorOp::Format.into());
        b[10] = 3;
        assert_eq!(err(&b), (10, "operation"));
    }
    #[test]
    fn doc_changes_round_trip_only_from_segment_version_3_and_check_their_bodies() {
        use crossdb_page::doc::{DocFields, encode_body};
        let page = PageId::new(12, 9).unwrap();
        let fields = DocFields {
            next: None,
            first: page,
            sequence: 0,
        };
        let a = encode_body(&fields, b"abc");
        let b = encode_body(&fields, b"a longer chunk");
        for op in [
            DocOp::Format { body: a.clone() },
            DocOp::Rewrite {
                old: a.clone(),
                new: b.clone(),
            },
        ] {
            let c = PageChange {
                page,
                slot: 0,
                op: op.into(),
            };
            check_change(&c).unwrap();
            let mut bytes = Vec::new();
            encode_change(&mut bytes, &c);
            assert_eq!(decode_change(&bytes, 0, 3).unwrap(), c, "{}", c.op.name());
            assert_eq!(decode_change(&bytes, 0, 2).unwrap_err().field, "page type");
            assert_eq!(c.op.min_segment_version(), 3);
        }
        let enc = |page: PageId, slot: u32, op: DocOp| {
            let mut b = Vec::new();
            encode_change(
                &mut b,
                &PageChange {
                    page,
                    slot,
                    op: op.into(),
                },
            );
            b
        };
        let err = |b: &[u8]| {
            let e = decode_change(b, 0, 3).unwrap_err();
            (e.offset, e.field)
        };
        let format = DocOp::Format { body: a.clone() };
        assert_eq!(err(&enc(page, 1, format.clone())), (12, "slot"));
        // A 128 KiB page is no table's node class; the body's first page must be the page itself at sequence 0.
        let big = PageId::new(17, 1).unwrap();
        assert_eq!(err(&enc(big, 0, format.clone())), (0, "page ID"));
        let other = PageId::new(12, 10).unwrap();
        assert_eq!(
            err(&enc(other, 0, format.clone())),
            (CHANGE_FIXED_LEN as u64 + 8, "first page")
        );
        let mut bad = a.clone();
        bad[20..24].copy_from_slice(&9u32.to_le_bytes());
        let at = CHANGE_FIXED_LEN as u64 + round8(a.len()) as u64;
        assert_eq!(
            err(&enc(
                page,
                0,
                DocOp::Rewrite {
                    old: a.clone(),
                    new: bad
                }
            )),
            (at + 20, "chunk length")
        );
        let mut b2 = enc(page, 0, format);
        b2[10] = 3;
        assert_eq!(err(&b2), (10, "operation"));
        let mut b3 = enc(
            page,
            0,
            DocOp::Rewrite {
                old: a.clone(),
                new: b,
            },
        );
        b3[10] = 1;
        assert_eq!(err(&b3), (16, "old length"));
    }

    #[test]
    fn csr_changes_round_trip_only_from_segment_version_3_and_check_their_bodies() {
        use crossdb_page::csr::{CsrHead, Direction, Neighbour, encode_body};
        let page = PageId::new(12, 9).unwrap();
        let head = CsrHead {
            first_source: 1,
            first_index: 0,
            edge_table: 4,
            direction: Direction::Out,
            continues: false,
        };
        let nb = |target, edge| Neighbour { target, edge };
        let a = encode_body(&head, &[vec![nb(2, 20)]]);
        let b = encode_body(&head, &[vec![nb(2, 20), nb(3, 21)]]);
        for op in [
            CsrOp::Format { body: a.clone() },
            CsrOp::ReplaceBody {
                old: a.clone(),
                new: b.clone(),
            },
        ] {
            let c = PageChange {
                page,
                slot: 0,
                op: op.into(),
            };
            check_change(&c).unwrap();
            let mut bytes = Vec::new();
            encode_change(&mut bytes, &c);
            assert_eq!(decode_change(&bytes, 0, 3).unwrap(), c, "{}", c.op.name());
            assert_eq!(decode_change(&bytes, 0, 2).unwrap_err().field, "page type");
        }
        let enc = |page: PageId, slot: u32, op: CsrOp| {
            let mut b = Vec::new();
            encode_change(
                &mut b,
                &PageChange {
                    page,
                    slot,
                    op: op.into(),
                },
            );
            b
        };
        let err = |b: &[u8]| {
            let e = decode_change(b, 0, 3).unwrap_err();
            (e.offset, e.field)
        };
        let format = CsrOp::Format { body: a.clone() };
        assert_eq!(err(&enc(page, 1, format.clone())), (12, "slot"));
        let big = PageId::new(17, 1).unwrap();
        assert_eq!(err(&enc(big, 0, format.clone())), (0, "page ID"));
        // A direction of 3 in the new body.
        let mut bad = a.clone();
        bad[28] = 3;
        assert_eq!(
            err(&enc(page, 0, CsrOp::Format { body: bad })),
            (CHANGE_FIXED_LEN as u64 + 28, "direction")
        );
        let mut b2 = enc(page, 0, format);
        b2[10] = 3;
        assert_eq!(err(&b2), (10, "operation"));
    }
}
