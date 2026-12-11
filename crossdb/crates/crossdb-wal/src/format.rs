//! The write-ahead log's formats, `wal-segment/1` and `/2` and `wal-control/1` and `/2` (wiki: CrossDB-Storage-Format,
//! "Write-ahead log (DB 16)"): the segment header, batches, records, change bodies, checkpoint bodies (DB 17) and the
//! control file. Every decoder returns a
//! [`FormatError`] naming the field and its byte offset, and never panics. In batches and records the offset is the
//! LSN: the byte's position in the log's stream.

use crossdb_page::PageId;
use crossdb_page::row::check_tuple;
use crossdb_prims::format::{CURRENT_EPOCH, Checksum, FilePrefix, FormatError, Problem};
use crossdb_prims::xxhash::xxh3_64;

/// The magic of segment files.
pub const SEGMENT_MAGIC: &[u8; 8] = b"CDBWAL01";
/// The magic of the control file.
pub const CONTROL_MAGIC: &[u8; 8] = b"CDBWCTL1";
/// The newest segment file version, `wal-segment/2` (DB 17 decision 15): the one this binary writes. Version 1 is
/// still read; a checkpoint record is valid only in a batch that starts in a version 2 segment (decision 17).
pub const SEGMENT_VERSION: u16 = 2;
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
/// The page type ID of `ROW` pages, the only one version 1 logs.
pub const ROW_PAGE_TYPE: u16 = 1;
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

/// One change to one page (a change body).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageChange {
    pub page: PageId,
    pub slot: u32,
    pub op: RowOp,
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
    CHANGE_FIXED_LEN + round8(c.op.old_tuple().len()) + round8(c.op.new_tuple().len())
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
    b[8..10].copy_from_slice(&ROW_PAGE_TYPE.to_le_bytes());
    b[10] = c.op.code();
    put_u32(b, 12, c.slot);
    put_u32(b, 16, c.op.old_tuple().len() as u32);
    put_u32(b, 20, c.op.new_tuple().len() as u32);
    for bytes in [c.op.old_tuple(), c.op.new_tuple()] {
        out.extend_from_slice(bytes);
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

/// Checks a page change before it is logged, with the same rules a reader applies.
pub fn check_change(c: &PageChange) -> Result<(), FormatError> {
    let mut b = Vec::with_capacity(change_len(c));
    encode_change(&mut b, c);
    decode_change(&b, 0).map(|_| ())
}

/// Decodes a change body: exactly `b`, which starts at LSN `base`.
fn decode_change(b: &[u8], base: u64) -> Result<PageChange, FormatError> {
    need(b, CHANGE_FIXED_LEN, base, "change body")?;
    let raw = u64_at(b, 0);
    // `from_raw` refuses class bits past size class 31; every class from 12 is a valid page size.
    let Some(page) = PageId::from_raw(raw) else {
        return Err(fail(base, 0, "page ID", Problem::NotAllowed { value: raw }));
    };
    let page_type = u16_at(b, 8);
    if page_type != ROW_PAGE_TYPE {
        return Err(fail(
            base,
            8,
            "page type",
            Problem::NotAllowed {
                value: page_type.into(),
            },
        ));
    }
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
    Ok(PageChange { page, slot, op })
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
/// it may use (the rest of its batch). `checkpoints` says whether its batch starts in a `wal-segment/2` segment,
/// where a checkpoint record (kind 5) is valid (DB 17 decision 17).
pub fn decode_record(
    b: &[u8],
    lsn: u64,
    room: u64,
    checkpoints: bool,
) -> Result<Record, FormatError> {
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
        1 => RecordBody::Change(decode_change(&b[body_at..], lsn + body_at as u64)?),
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
            let change = decode_change(&b[body_at + 8..], lsn + body_at as u64 + 8)?;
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
/// start), whose previous checksum cannot be checked. `checkpoints` says whether the batch starts in a
/// `wal-segment/2` segment (decision 17). Returns its header and records.
pub fn check_batch(
    b: &[u8],
    lsn: u64,
    prev: Option<u64>,
    checkpoints: bool,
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
        let r = decode_record(&b[at..len], lsn + at as u64, (len - at) as u64, checkpoints)?;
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
        let change = |slot, op| PageChange {
            page: page(),
            slot,
            op,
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
            let r = decode_record(&b, 8192, b.len() as u64, false).unwrap();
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
        let e = decode_record(&b, 0, b.len() as u64, true).unwrap_err();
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
            decode_record(&five, 0, 32, false).unwrap_err().field,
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
        let e = decode_record(&long, 0, 40, false).unwrap_err();
        assert_eq!((e.offset, e.field), (8, "record length"));
    }

    #[test]
    fn check_change_refuses_what_a_reader_would() {
        let bad = PageChange {
            page: page(),
            slot: 0,
            op: RowOp::Insert { new: vec![1, 2, 3] },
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
        let (h, records) = check_batch(&b, 8192, Some(77), false).unwrap();
        assert_eq!((h.checksum, h.count, records.len()), (sum, 7, 7));
        assert_eq!(records[0].lsn, 8192 + 40);
        // The first batch read has no previous checksum to check.
        assert!(check_batch(&b, 8192, None, false).is_ok());
        let err = |b: &[u8], lsn, prev| {
            let e = check_batch(b, lsn, prev, false).unwrap_err();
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
        let r = decode_record(&b, 12288, b.len() as u64, true).unwrap();
        assert_eq!((r.txn, r.prev_lsn, &r.body), (0, 0, &body));
        assert_eq!(r.body.kind_name(), "checkpoint");
        // In a batch that starts in a version 1 segment, kind 5 is rejected (decision 17).
        let e = decode_record(&b, 12288, b.len() as u64, false).unwrap_err();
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
        assert_eq!(decode_record(&b3, 40, 48, true).unwrap().body, empty);
    }

    #[test]
    fn a_reader_rejects_each_broken_checkpoint_field_with_its_offset() {
        let body = RecordBody::Checkpoint(checkpoint());
        let err = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = Vec::new();
            encode_record(&mut b, 0, 0, &body);
            f(&mut b);
            let e = decode_record(&b, 12288, b.len() as u64, true).unwrap_err();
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
}
