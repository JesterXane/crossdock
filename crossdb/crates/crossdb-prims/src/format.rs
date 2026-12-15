//! The format policy's shared framing (rule 14; DB 10, JAM-737). Specified on the wiki page
//! CrossDB-Storage-Format, section "Format policy".
//!
//! - [`FilePrefix`]: the first 32 bytes of every CrossDB file: magic, checksum, file version, header length, write
//!   epoch.
//! - [`PagePrefix`]: the first 16 bytes of every page: checksum, page type ID, page version, page length.
//! - [`Checksum`]: the 8-byte checksum slot, `crc32c/1` (low 4 bytes, high 4 zero) or `xxh3-64/1` (all 8 bytes),
//!   computed over every byte of the unit except the slot.
//! - [`EPOCHS`] and [`access`]: which versions a binary writes, and when it may open a file for writing.
//! - [`VersionTable`]: dispatch from a stored version to that version's decoder.
//! - [`count`] and [`stats`]: per-thread counters of units read and written per format and version, and of
//!   upgrades.
//!
//! Every decoder here rejects bad input with a [`FormatError`] naming the byte offset and the field; none panics.
#![forbid(unsafe_code)]

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::crc32c;
use crate::xxhash::Xxh3;

/// Length of the [`FilePrefix`].
pub const FILE_PREFIX_LEN: usize = 32;
/// Length of the [`PagePrefix`].
pub const PAGE_PREFIX_LEN: usize = 16;
/// Length of every checksum slot.
pub const CHECKSUM_LEN: usize = 8;
/// Offset of the checksum slot in a file header.
pub const FILE_CHECKSUM_AT: usize = 8;
/// Offset of the checksum slot in a page.
pub const PAGE_CHECKSUM_AT: usize = 0;

/// What is wrong with the bytes, at [`FormatError::offset`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// The input ends before the field does.
    Truncated { needed: u64, available: u64 },
    /// The magic is not the file type's.
    BadMagic { expected: [u8; 8], found: [u8; 8] },
    /// A length that must be a multiple of 8 is not.
    NotMultipleOf8 { value: u64 },
    /// A value below its minimum.
    TooSmall { value: u64, minimum: u64 },
    /// A reserved byte, or a reserved checksum half, that is not zero.
    NonZeroReserved { value: u64 },
    /// The stored checksum is not the checksum of the bytes.
    ChecksumMismatch { stored: u64, computed: u64 },
    /// A version this binary has no decoder for.
    UnknownVersion { version: u64, newest: u64 },
    /// A file written by a newer epoch than this binary knows.
    EpochTooNew { file: u32, binary: u32 },
    /// A value outside the set the field allows (an unknown enum code, for example).
    NotAllowed { value: u64 },
    /// Text that is not UTF-8; the bytes before `valid_up_to` are.
    NotUtf8 { valid_up_to: u64 },
    /// A unit whose stored length differs from the length its fields give.
    LengthMismatch { stored: u64, computed: u64 },
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Problem::Truncated { needed, available } => {
                write!(f, "truncated: needs {needed} bytes, {available} available")
            }
            Problem::BadMagic { expected, found } => write!(
                f,
                "magic is {}, expected {}",
                show_magic(&found),
                show_magic(&expected)
            ),
            Problem::NotMultipleOf8 { value } => write!(f, "{value} is not a multiple of 8"),
            Problem::TooSmall { value, minimum } => {
                write!(f, "{value} is below the minimum {minimum}")
            }
            Problem::NonZeroReserved { value } => {
                write!(f, "reserved bytes are {value:#x}, must be zero")
            }
            Problem::ChecksumMismatch { stored, computed } => {
                write!(
                    f,
                    "checksum is {stored:#018x}, the bytes give {computed:#018x}"
                )
            }
            Problem::UnknownVersion { version, newest } => {
                write!(
                    f,
                    "version {version} is unknown; this binary reads versions 1 to {newest}"
                )
            }
            Problem::EpochTooNew { file, binary } => write!(
                f,
                "the file's write epoch is {file}, newer than this binary's epoch {binary}"
            ),
            Problem::NotAllowed { value } => write!(f, "{value} is not a value this field allows"),
            Problem::NotUtf8 { valid_up_to } => {
                write!(f, "not UTF-8: only the first {valid_up_to} bytes are valid")
            }
            Problem::LengthMismatch { stored, computed } => write!(
                f,
                "the stored length is {stored}, the fields give {computed}"
            ),
        }
    }
}

fn show_magic(m: &[u8; 8]) -> String {
    if m.iter().all(|b| b.is_ascii_graphic()) {
        format!("\"{}\"", String::from_utf8_lossy(m))
    } else {
        format!("{m:02x?}")
    }
}

/// A rejected input: the byte offset (in the file or stream, where the caller says the unit starts), the field and
/// the problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatError {
    pub offset: u64,
    pub field: &'static str,
    pub problem: Problem,
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "offset {} ({}): {}",
            self.offset, self.field, self.problem
        )
    }
}

impl std::error::Error for FormatError {}

fn err(base: u64, at: usize, field: &'static str, problem: Problem) -> FormatError {
    FormatError {
        offset: base + at as u64,
        field,
        problem,
    }
}

fn need(bytes: &[u8], len: usize, base: u64, field: &'static str) -> Result<(), FormatError> {
    if bytes.len() < len {
        return Err(err(
            base,
            bytes.len(),
            field,
            Problem::Truncated {
                needed: len as u64,
                available: bytes.len() as u64,
            },
        ));
    }
    Ok(())
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(w)
}

/// The checksum algorithm of a format version. It never changes within a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checksum {
    /// `crc32c/1`, stored as a little-endian `u32` in the slot's low 4 bytes; the high 4 bytes are zero.
    Crc32c,
    /// `xxh3-64/1` with seed 0, stored as a little-endian `u64` in all 8 bytes.
    Xxh3_64,
}

impl Checksum {
    /// The checksum of `unit` with the 8-byte slot at `slot_at` left out.
    pub fn compute(self, unit: &[u8], slot_at: usize) -> u64 {
        let (head, rest) = unit.split_at(slot_at);
        let tail = &rest[CHECKSUM_LEN..];
        match self {
            // A page's slot is at 0: one CRC call over the tail, not a second call over an empty head.
            Checksum::Crc32c if head.is_empty() => u64::from(crc32c::crc32c(tail)),
            Checksum::Crc32c => u64::from(crc32c::append(crc32c::crc32c(head), tail)),
            Checksum::Xxh3_64 => {
                let mut h = Xxh3::new(0);
                h.update(head);
                h.update(tail);
                h.digest64()
            }
        }
    }

    /// Computes the checksum of `unit` and writes it into the slot at `slot_at`.
    pub fn seal(self, unit: &mut [u8], slot_at: usize) {
        let value = self.compute(unit, slot_at);
        unit[slot_at..slot_at + CHECKSUM_LEN].copy_from_slice(&value.to_le_bytes());
    }

    /// Checks the slot at `slot_at` against the bytes of `unit`, which starts at byte `base` of its file.
    pub fn verify(self, unit: &[u8], slot_at: usize, base: u64) -> Result<(), FormatError> {
        need(unit, slot_at + CHECKSUM_LEN, base, "checksum")?;
        let stored = u64_at(unit, slot_at);
        if self == Checksum::Crc32c && stored >> 32 != 0 {
            return Err(err(
                base,
                slot_at + 4,
                "checksum",
                Problem::NonZeroReserved {
                    value: stored >> 32,
                },
            ));
        }
        let computed = self.compute(unit, slot_at);
        if stored != computed {
            return Err(err(
                base,
                slot_at,
                "checksum",
                Problem::ChecksumMismatch { stored, computed },
            ));
        }
        Ok(())
    }
}

/// The first 32 bytes of every CrossDB file (wiki: CrossDB-Storage-Format, "File prefix").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilePrefix {
    /// 8 ASCII bytes naming the file type.
    pub magic: [u8; 8],
    /// The file-format version, from 1.
    pub version: u16,
    /// The length of the whole header, a multiple of 8, at least 32.
    pub header_len: u16,
    /// The file's write epoch, from 1.
    pub write_epoch: u32,
}

impl FilePrefix {
    /// Writes the prefix into `header` (exactly `header_len` bytes, whose bytes from 32 on the caller has already
    /// filled) and seals the header's checksum.
    pub fn write(&self, header: &mut [u8], checksum: Checksum) {
        assert_eq!(header.len(), usize::from(self.header_len), "header length");
        assert!(self.header_len >= FILE_PREFIX_LEN as u16 && self.header_len.is_multiple_of(8));
        header[0..8].copy_from_slice(&self.magic);
        header[8..16].fill(0);
        header[16..18].copy_from_slice(&self.version.to_le_bytes());
        header[18..20].copy_from_slice(&self.header_len.to_le_bytes());
        header[20..24].copy_from_slice(&self.write_epoch.to_le_bytes());
        header[24..32].fill(0);
        checksum.seal(header, FILE_CHECKSUM_AT);
    }

    /// Reads and checks the prefix of a header that starts at byte `base` of its file. `bytes` holds at least the
    /// whole header; the checksum covers `bytes[..header_len]`.
    pub fn read(
        bytes: &[u8],
        magic: &[u8; 8],
        checksum: Checksum,
        base: u64,
    ) -> Result<FilePrefix, FormatError> {
        need(bytes, FILE_PREFIX_LEN, base, "file prefix")?;
        let mut found = [0u8; 8];
        found.copy_from_slice(&bytes[0..8]);
        if &found != magic {
            return Err(err(
                base,
                0,
                "magic",
                Problem::BadMagic {
                    expected: *magic,
                    found,
                },
            ));
        }
        let version = u16_at(bytes, 16);
        if version == 0 {
            return Err(err(
                base,
                16,
                "file version",
                Problem::TooSmall {
                    value: 0,
                    minimum: 1,
                },
            ));
        }
        let header_len = u16_at(bytes, 18);
        if usize::from(header_len) < FILE_PREFIX_LEN {
            return Err(err(
                base,
                18,
                "header_len",
                Problem::TooSmall {
                    value: header_len.into(),
                    minimum: FILE_PREFIX_LEN as u64,
                },
            ));
        }
        if !header_len.is_multiple_of(8) {
            return Err(err(
                base,
                18,
                "header_len",
                Problem::NotMultipleOf8 {
                    value: header_len.into(),
                },
            ));
        }
        need(bytes, header_len.into(), base, "header")?;
        let write_epoch = u32_at(bytes, 20);
        if write_epoch == 0 {
            return Err(err(
                base,
                20,
                "write epoch",
                Problem::TooSmall {
                    value: 0,
                    minimum: 1,
                },
            ));
        }
        let reserved = u64_at(bytes, 24);
        if reserved != 0 {
            return Err(err(
                base,
                24,
                "reserved",
                Problem::NonZeroReserved { value: reserved },
            ));
        }
        checksum.verify(&bytes[..header_len.into()], FILE_CHECKSUM_AT, base)?;
        Ok(FilePrefix {
            magic: found,
            version,
            header_len,
            write_epoch,
        })
    }
}

/// The first 16 bytes of every page (wiki: CrossDB-Storage-Format, "Page prefix").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PagePrefix {
    /// The page type ID.
    pub page_type: u16,
    /// The page type's version, from 1.
    pub version: u16,
    /// The page's length in bytes, a multiple of 8, at least 16.
    pub len: u32,
}

impl PagePrefix {
    /// Writes the prefix into `page` (exactly `len` bytes, whose bytes from 16 on the caller has already filled) and
    /// seals the page's checksum.
    pub fn write(&self, page: &mut [u8], checksum: Checksum) {
        assert_eq!(page.len() as u64, u64::from(self.len), "page length");
        assert!(self.len >= PAGE_PREFIX_LEN as u32 && self.len.is_multiple_of(8));
        page[0..8].fill(0);
        page[8..10].copy_from_slice(&self.page_type.to_le_bytes());
        page[10..12].copy_from_slice(&self.version.to_le_bytes());
        page[12..16].copy_from_slice(&self.len.to_le_bytes());
        checksum.seal(page, PAGE_CHECKSUM_AT);
    }

    /// Reads and checks the prefix of a page that starts at byte `base` of its file. `bytes` holds at least the whole
    /// page; the checksum covers `bytes[..len]`.
    ///
    /// The fast path reads the prefix as two words, checks every field with one combined branch and compares the
    /// checksum. Only a page that fails goes to [`PagePrefix::read_reference`], which finds the first problem and
    /// builds its error, so the result is always the reference's (tested against it on random and damaged pages).
    #[inline]
    pub fn read(bytes: &[u8], checksum: Checksum, base: u64) -> Result<PagePrefix, FormatError> {
        match Self::read_fast(bytes, checksum) {
            Some(prefix) => Ok(prefix),
            None => Self::read_reference(bytes, checksum, base),
        }
    }

    #[inline(always)]
    fn read_fast(bytes: &[u8], checksum: Checksum) -> Option<PagePrefix> {
        let head = bytes.first_chunk::<PAGE_PREFIX_LEN>()?;
        let stored = u64_at(head, 0);
        let fields = u64_at(head, 8);
        let (page_type, version, len) =
            (fields as u16, (fields >> 16) as u16, (fields >> 32) as u32);
        // `|` on bools does not short-circuit: one branch for every field check.
        let bad = (version == 0)
            | (len < PAGE_PREFIX_LEN as u32)
            | (len & 7 != 0)
            | (len as usize > bytes.len());
        if bad {
            return None;
        }
        // A `crc32c/1` slot with a non-zero high half never equals the zero-extended CRC, so it fails here too.
        // When `bytes` is exactly the page (a buffer pool's frame), the CRC's length comes from the slice, not from
        // the loaded `page_len`, so the CRC need not wait for that load; the branch is predicted.
        let page = if len as usize == bytes.len() {
            bytes
        } else {
            &bytes[..len as usize]
        };
        let computed = match checksum {
            Checksum::Crc32c => u64::from(crc32c::crc32c(&page[CHECKSUM_LEN..])),
            Checksum::Xxh3_64 => checksum.compute(page, PAGE_CHECKSUM_AT),
        };
        (stored == computed).then_some(PagePrefix {
            page_type,
            version,
            len,
        })
    }

    /// The reference reader: checks each field in order and returns the first problem with its offset and field.
    /// [`PagePrefix::read`] gives the same result; it calls this only for a page that fails.
    #[cold]
    #[inline(never)]
    pub fn read_reference(
        bytes: &[u8],
        checksum: Checksum,
        base: u64,
    ) -> Result<PagePrefix, FormatError> {
        need(bytes, PAGE_PREFIX_LEN, base, "page prefix")?;
        let page_type = u16_at(bytes, 8);
        let version = u16_at(bytes, 10);
        if version == 0 {
            return Err(err(
                base,
                10,
                "page version",
                Problem::TooSmall {
                    value: 0,
                    minimum: 1,
                },
            ));
        }
        let len = u32_at(bytes, 12);
        if (len as usize) < PAGE_PREFIX_LEN {
            return Err(err(
                base,
                12,
                "page_len",
                Problem::TooSmall {
                    value: len.into(),
                    minimum: PAGE_PREFIX_LEN as u64,
                },
            ));
        }
        if !len.is_multiple_of(8) {
            return Err(err(
                base,
                12,
                "page_len",
                Problem::NotMultipleOf8 { value: len.into() },
            ));
        }
        need(bytes, len as usize, base, "page")?;
        checksum.verify(&bytes[..len as usize], PAGE_CHECKSUM_AT, base)?;
        Ok(PagePrefix {
            page_type,
            version,
            len,
        })
    }
}

/// A decoder for one version of a format: the unit's bytes and its offset in the file.
pub type Decoder<T> = fn(&[u8], u64) -> Result<T, FormatError>;

/// Dispatch from a stored version to its decoder: entry `v - 1` decodes version `v`.
pub struct VersionTable<T: 'static> {
    /// The name of the version field, for errors.
    pub field: &'static str,
    /// One decoder per version, from version 1.
    pub decoders: &'static [Decoder<T>],
}

impl<T> VersionTable<T> {
    /// Decodes `bytes` (at offset `base`) with the decoder of `version`. `version_at` is the version field's offset
    /// within the unit, for the error when the version is unknown.
    pub fn decode(
        &self,
        version: u16,
        bytes: &[u8],
        base: u64,
        version_at: usize,
    ) -> Result<T, FormatError> {
        match usize::from(version)
            .checked_sub(1)
            .and_then(|i| self.decoders.get(i))
        {
            Some(decode) => decode(bytes, base),
            None => Err(err(
                base,
                version_at,
                self.field,
                Problem::UnknownVersion {
                    version: version.into(),
                    newest: self.decoders.len() as u64,
                },
            )),
        }
    }
}

/// A write epoch: the version of every format that a file of this epoch is written in.
#[derive(Debug)]
pub struct Epoch {
    pub number: u32,
    /// `(format ID, version)`, one entry per registered format.
    pub versions: &'static [(&'static str, u16)],
}

/// Every registered format ID, in the order of `crossdb/formats.txt`. The index is the format's [`FormatKey`].
pub const FORMATS: &[&str] = &[
    "crc32c",
    "xxh64",
    "xxh3-64",
    "xxh3-128",
    "siphash-c-d",
    "leb128",
    "zigzag",
    "fastlanes-pack",
    "fastlanes-transpose",
    "seq-pack",
    "runtime-trace",
    "probe-journal",
    "bench-result",
    "bench-accepts",
    "lock-holder",
    "crossql-corpus",
    "row-record",
    "row-key",
    "quarantine-log",
    "otlp-file",
    "page-row",
    "data-file",
    "doublewrite",
    "uca-sortkey",
    "wal-segment",
    "wal-control",
    "spill",
    "crossdb-ir-text",
    "version-record",
    "page-btree",
    "page-alloc",
    "page-locator",
    "page-anchor",
    "crossdb-plan",
    "c-abi",
    "lz4-block",
    "exec-spill",
    "page-doc",
    "doc-binary",
    "page-csr",
];

/// The table of write epochs (wiki: CrossDB-Storage-Format, "Epochs"). Epoch `n` is entry `n - 1`.
pub const EPOCHS: &[Epoch] = &[Epoch {
    number: 1,
    versions: &[
        ("crc32c", 1),
        ("xxh64", 1),
        ("xxh3-64", 1),
        ("xxh3-128", 1),
        ("siphash-c-d", 1),
        ("leb128", 1),
        ("zigzag", 1),
        ("fastlanes-pack", 1),
        ("fastlanes-transpose", 1),
        ("seq-pack", 1),
        ("runtime-trace", 1),
        ("probe-journal", 1),
        ("bench-result", 1),
        ("bench-accepts", 1),
        ("lock-holder", 1),
        // DB 27 (JAM-754): before the first release, epoch 1 writes the corpus's version 2, as DB 17 did for the WAL.
        ("crossql-corpus", 2),
        // DB 18 (JAM-745, decisions 188 and 191): epoch 1 writes version 2 of the row record, as with the WAL below.
        ("row-record", 2),
        // DB 18 (decision 209): version 2 sorts every DECIMAL in an ANY column by value.
        ("row-key", 2),
        ("quarantine-log", 1),
        ("otlp-file", 1),
        ("page-row", 1),
        ("data-file", 1),
        ("doublewrite", 1),
        ("uca-sortkey", 1),
        // DB 17 (JAM-744, decision 19): before the first release, epoch 1 writes the WAL's version 2; DB 18 (JAM-745,
        // decision 66) moves the segments on to version 3 the same way.
        ("wal-segment", 3),
        ("wal-control", 2),
        ("spill", 1),
        // DB 41 (JAM-768, decision 55): before the first release, epoch 1 writes the IR text's version 2.
        ("crossdb-ir-text", 2),
        // DB 18 (JAM-745, decision 95): epoch 1 writes version 2 of the version record, as with the WAL above.
        ("version-record", 2),
        ("page-btree", 1),
        ("page-alloc", 1),
        ("page-locator", 1),
        ("page-anchor", 1),
        // DB 42 (JAM-769, decision 16): before the first release, epoch 1 writes the plan rows' version 2; DB 18
        // (JAM-745, decision 282) moves it on to version 3, and JAM-1057 (decision 25bs) to version 4, the same way.
        ("crossdb-plan", 4),
        ("c-abi", 1),
        ("lz4-block", 1),
        ("exec-spill", 1),
        ("page-doc", 1),
        ("doc-binary", 1),
        ("page-csr", 1),
    ],
}];

/// The newest epoch this binary knows.
pub const CURRENT_EPOCH: u32 = EPOCHS.len() as u32;

/// The version of format `id` that files of write epoch `epoch` are written in.
pub fn writable_version(epoch: u32, id: &str) -> Option<u16> {
    let e = EPOCHS.get(usize::try_from(epoch).ok()?.checked_sub(1)?)?;
    e.versions.iter().find(|(f, _)| *f == id).map(|&(_, v)| v)
}

/// How a binary of epoch `binary` may open a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// The file's epoch is the binary's or the one before: read, and write in the file's epoch's versions.
    ReadWrite,
    /// The file's epoch is older than `binary - 1`: read only, until it is finalized.
    ReadOnlyUntilFinalized,
}

/// The access a binary of epoch `binary` has to a file of write epoch `file` (the file prefix's field at byte 20 of
/// a header starting at `base`).
pub fn access(file: u32, binary: u32, base: u64) -> Result<Access, FormatError> {
    if file == 0 {
        return Err(err(
            base,
            20,
            "write epoch",
            Problem::TooSmall {
                value: 0,
                minimum: 1,
            },
        ));
    }
    if file > binary {
        return Err(err(
            base,
            20,
            "write epoch",
            Problem::EpochTooNew { file, binary },
        ));
    }
    if file + 1 >= binary {
        Ok(Access::ReadWrite)
    } else {
        Ok(Access::ReadOnlyUntilFinalized)
    }
}

/// A registered format, as an index into [`FORMATS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatKey(u16);

impl FormatKey {
    /// The key of format `id`. In a `const`, an unregistered ID fails the build.
    pub const fn of(id: &str) -> FormatKey {
        let mut i = 0;
        while i < FORMATS.len() {
            if eq(FORMATS[i].as_bytes(), id.as_bytes()) {
                return FormatKey(i as u16);
            }
            i += 1;
        }
        panic!("format ID is not in crossdb_prims::format::FORMATS");
    }

    /// The format's ID.
    pub fn id(self) -> &'static str {
        FORMATS[usize::from(self.0)]
    }
}

const fn eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// What a counter counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A unit read and decoded.
    Read = 0,
    /// A unit written.
    Write = 1,
    /// A unit rewritten from an older version to this one.
    Upgrade = 2,
}

/// Versions 1 to `VERSION_SLOTS - 1` are counted on their own; later versions share the last slot.
pub const VERSION_SLOTS: usize = 16;

const NFORMATS: usize = FORMATS.len();

struct Block {
    counts: [[[AtomicU64; 3]; VERSION_SLOTS]; NFORMATS],
}

static BLOCKS: Mutex<Vec<Arc<Block>>> = Mutex::new(Vec::new());

thread_local! {
    static MINE: Arc<Block> = {
        let block = Arc::new(Block {
            counts: [const { [const { [const { AtomicU64::new(0) }; 3] }; VERSION_SLOTS] }; NFORMATS],
        });
        BLOCKS.lock().unwrap_or_else(|p| p.into_inner()).push(Arc::clone(&block));
        block
    };
}

fn slot(version: u16) -> usize {
    usize::from(version).min(VERSION_SLOTS - 1)
}

/// Counts one `event` for `version` of `format`. Each thread has its own counters and is their only writer, so the
/// hot path is a load and a store, with no locked instruction. A block outlives its thread, so no count is lost.
#[inline]
pub fn count(format: FormatKey, version: u16, event: Event) {
    MINE.with(|b| {
        let c = &b.counts[usize::from(format.0)][slot(version)][event as usize];
        c.store(c.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
    });
}

/// The counts of one version of one format, summed over every thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatStats {
    pub format: &'static str,
    /// The version; `VERSION_SLOTS - 1` stands for that version and every later one.
    pub version: u16,
    pub reads: u64,
    pub writes: u64,
    pub upgrades: u64,
}

impl FormatStats {
    /// One `key=value` line, the form of the runtime's metrics.
    pub fn kv_line(&self) -> String {
        let plus = if usize::from(self.version) == VERSION_SLOTS - 1 {
            "+"
        } else {
            ""
        };
        format!(
            "format={}/{}{plus} reads={} writes={} upgrades={}",
            self.format, self.version, self.reads, self.writes, self.upgrades
        )
    }
}

/// A snapshot of every non-zero counter, by format then version.
pub fn stats() -> Vec<FormatStats> {
    let blocks = BLOCKS.lock().unwrap_or_else(|p| p.into_inner());
    let mut out = Vec::new();
    for (f, id) in FORMATS.iter().enumerate() {
        for v in 0..VERSION_SLOTS {
            let mut sum = [0u64; 3];
            for b in blocks.iter() {
                for (e, s) in sum.iter_mut().enumerate() {
                    *s = s.wrapping_add(b.counts[f][v][e].load(Ordering::Relaxed));
                }
            }
            if sum != [0; 3] {
                out.push(FormatStats {
                    format: id,
                    version: v as u16,
                    reads: sum[0],
                    writes: sum[1],
                    upgrades: sum[2],
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `read` (fast path, then the reference on failure) and `read_reference` agree on random pages and on pages
    /// with damaged prefixes, bodies, slots and lengths.
    #[test]
    fn the_fast_page_read_agrees_with_the_reference() {
        let mut rng = crate::rng::SplitMix64::new(0xDB10);
        let mut fails = 0;
        for i in 0..20_000u32 {
            let checksum = if i % 2 == 0 {
                Checksum::Crc32c
            } else {
                Checksum::Xxh3_64
            };
            let len = 16 + 8 * (rng.next_u64() % 64) as usize;
            let mut page = vec![0u8; len];
            for b in &mut page[16..] {
                *b = rng.next_u64() as u8;
            }
            PagePrefix {
                page_type: rng.next_u64() as u16,
                version: 1 + (rng.next_u64() % 3) as u16,
                len: len as u32,
            }
            .write(&mut page, checksum);
            let mut bytes = page.clone();
            match rng.next_u64() % 6 {
                0 => {}
                1 => {
                    let at = (rng.next_u64() % 16) as usize;
                    bytes[at] ^= 1 << (rng.next_u64() % 8);
                }
                2 => {
                    let at = (rng.next_u64() % len as u64) as usize;
                    bytes[at] ^= 1 << (rng.next_u64() % 8);
                }
                3 => bytes.truncate((rng.next_u64() % (len as u64 + 1)) as usize),
                4 => bytes.extend_from_slice(&[0xAB; 24]),
                _ => {
                    let v = rng.next_u64() as u32;
                    bytes[12..16].copy_from_slice(&v.to_le_bytes());
                }
            }
            let base = rng.next_u64() % 1_000_000;
            let fast = PagePrefix::read(&bytes, checksum, base);
            assert_eq!(
                fast,
                PagePrefix::read_reference(&bytes, checksum, base),
                "case {i}"
            );
            fails += usize::from(fast.is_err());
        }
        assert!(
            fails > 5_000,
            "the damage reaches both paths: {fails} failures"
        );
    }

    const MAGIC: [u8; 8] = *b"CDBTEST1";

    fn header(len: u16, checksum: Checksum) -> Vec<u8> {
        let mut h = vec![0u8; len.into()];
        for (i, b) in h.iter_mut().enumerate().skip(FILE_PREFIX_LEN) {
            *b = i as u8;
        }
        FilePrefix {
            magic: MAGIC,
            version: 3,
            header_len: len,
            write_epoch: 1,
        }
        .write(&mut h, checksum);
        h
    }

    #[test]
    fn file_prefix_round_trips_with_both_checksums() {
        for c in [Checksum::Crc32c, Checksum::Xxh3_64] {
            let h = header(48, c);
            let p = FilePrefix::read(&h, &MAGIC, c, 0).unwrap();
            assert_eq!((p.version, p.header_len, p.write_epoch), (3, 48, 1));
        }
        let h = header(32, Checksum::Crc32c);
        assert_eq!(
            &h[12..16],
            &[0; 4],
            "crc32c leaves the slot's high half zero"
        );
    }

    fn reject(bytes: &[u8], base: u64) -> FormatError {
        FilePrefix::read(bytes, &MAGIC, Checksum::Crc32c, base).unwrap_err()
    }

    #[test]
    fn file_prefix_rejections_name_offset_and_field() {
        let good = header(40, Checksum::Crc32c);
        let e = reject(&good[..20], 4096);
        assert_eq!((e.offset, e.field), (4096 + 20, "file prefix"));

        let mut b = good.clone();
        b[3] = b'X';
        assert_eq!(reject(&b, 0).field, "magic");

        let mut b = good.clone();
        b[16..18].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(
            (reject(&b, 0).offset, reject(&b, 0).field),
            (16, "file version")
        );

        let mut b = good.clone();
        b[18..20].copy_from_slice(&36u16.to_le_bytes());
        assert_eq!(reject(&b, 0).problem, Problem::NotMultipleOf8 { value: 36 });

        let mut b = good.clone();
        b[18..20].copy_from_slice(&24u16.to_le_bytes());
        assert_eq!(reject(&b, 0).field, "header_len");

        let mut b = good.clone();
        b[18..20].copy_from_slice(&64u16.to_le_bytes());
        assert_eq!(reject(&b, 0).field, "header");

        let mut b = good.clone();
        b[20..24].fill(0);
        assert_eq!(
            (reject(&b, 0).offset, reject(&b, 0).field),
            (20, "write epoch")
        );

        let mut b = good.clone();
        b[30] = 1;
        assert_eq!(
            (reject(&b, 0).offset, reject(&b, 0).field),
            (24, "reserved")
        );

        let mut b = good.clone();
        b[12] = 1;
        assert_eq!(
            (reject(&b, 0).offset, reject(&b, 0).field),
            (12, "checksum")
        );

        let mut b = good.clone();
        b[35] ^= 0x40;
        let e = reject(&b, 8192);
        assert_eq!((e.offset, e.field), (8192 + 8, "checksum"));
        assert!(matches!(e.problem, Problem::ChecksumMismatch { .. }));
        assert!(
            e.to_string()
                .starts_with("offset 8200 (checksum): checksum is"),
            "{e}"
        );
    }

    #[test]
    fn every_single_bit_flip_of_a_header_is_rejected() {
        let good = header(48, Checksum::Crc32c);
        for bit in 0..good.len() * 8 {
            let mut b = good.clone();
            b[bit / 8] ^= 1 << (bit % 8);
            // A flip that lengthens header_len is reported at the end of the input (offset 48).
            assert!(reject(&b, 0).offset <= 48, "bit {bit}");
        }
    }

    fn page(len: u32) -> Vec<u8> {
        let mut p = vec![0xA5u8; len as usize];
        PagePrefix {
            page_type: 7,
            version: 2,
            len,
        }
        .write(&mut p, Checksum::Crc32c);
        p
    }

    #[test]
    fn page_prefix_round_trips_and_rejects() {
        let mut big = page(4096);
        big.extend_from_slice(&[0xFF; 100]);
        let p = PagePrefix::read(&big, Checksum::Crc32c, 0).unwrap();
        assert_eq!((p.page_type, p.version, p.len), (7, 2, 4096));

        let read = |b: &[u8]| PagePrefix::read(b, Checksum::Crc32c, 65536).unwrap_err();
        assert_eq!(read(&big[..10]).field, "page prefix");
        let mut b = page(64);
        b[10..12].fill(0);
        assert_eq!(
            (read(&b).offset, read(&b).field),
            (65536 + 10, "page version")
        );
        let mut b = page(64);
        b[12..16].copy_from_slice(&60u32.to_le_bytes());
        assert_eq!(read(&b).problem, Problem::NotMultipleOf8 { value: 60 });
        let mut b = page(64);
        b[12..16].copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(read(&b).field, "page_len");
        let mut b = page(64);
        b[12..16].copy_from_slice(&72u32.to_le_bytes());
        assert_eq!(read(&b).field, "page");
        let mut b = page(64);
        b[40] ^= 1;
        assert_eq!((read(&b).offset, read(&b).field), (65536, "checksum"));
    }

    fn v1(b: &[u8], _: u64) -> Result<u32, FormatError> {
        Ok(u32::from(b[0]))
    }
    fn v2(b: &[u8], _: u64) -> Result<u32, FormatError> {
        Ok(u32::from(b[0]) * 2)
    }
    static TABLE: VersionTable<u32> = VersionTable {
        field: "page version",
        decoders: &[v1, v2],
    };

    #[test]
    fn version_table_dispatches_and_rejects_unknown_versions() {
        assert_eq!(TABLE.decode(1, &[5], 0, 10), Ok(5));
        assert_eq!(TABLE.decode(2, &[5], 0, 10), Ok(10));
        for v in [0, 3, u16::MAX] {
            let e = TABLE.decode(v, &[5], 100, 10).unwrap_err();
            assert_eq!((e.offset, e.field), (110, "page version"));
            assert_eq!(
                e.problem,
                Problem::UnknownVersion {
                    version: v.into(),
                    newest: 2
                }
            );
        }
    }

    #[test]
    fn epochs_cover_every_format_and_access_follows_one_release_back() {
        for (i, e) in EPOCHS.iter().enumerate() {
            assert_eq!(e.number as usize, i + 1);
            let ids: Vec<&str> = e.versions.iter().map(|&(id, _)| id).collect();
            assert_eq!(
                ids, FORMATS,
                "epoch {} lists every format in order",
                e.number
            );
        }
        assert_eq!(writable_version(1, "seq-pack"), Some(1));
        assert_eq!(writable_version(0, "seq-pack"), None);
        assert_eq!(writable_version(CURRENT_EPOCH + 1, "seq-pack"), None);
        assert_eq!(access(5, 5, 0), Ok(Access::ReadWrite));
        assert_eq!(access(4, 5, 0), Ok(Access::ReadWrite));
        assert_eq!(access(3, 5, 0), Ok(Access::ReadOnlyUntilFinalized));
        let e = access(6, 5, 4096).unwrap_err();
        assert_eq!((e.offset, e.field), (4096 + 20, "write epoch"));
        assert_eq!(e.problem, Problem::EpochTooNew { file: 6, binary: 5 });
        assert_eq!(access(0, 5, 0).unwrap_err().field, "write epoch");
    }

    #[test]
    fn counters_sum_over_threads_and_keep_counts_of_ended_threads() {
        const KEY: FormatKey = FormatKey::of("probe-journal");
        assert_eq!(KEY.id(), "probe-journal");
        let before = |v: u16| {
            stats()
                .into_iter()
                .find(|s| s.format == "probe-journal" && s.version == v)
                .map_or((0, 0, 0), |s| (s.reads, s.writes, s.upgrades))
        };
        let (r0, w0, u0) = before(1);
        let (r9, _, _) = before(VERSION_SLOTS as u16 - 1);
        let threads: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..1000 {
                        count(KEY, 1, Event::Read);
                    }
                    count(KEY, 1, Event::Write);
                    count(KEY, 1, Event::Upgrade);
                    count(KEY, 40, Event::Read);
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let (r1, w1, u1) = before(1);
        assert_eq!((r1 - r0, w1 - w0, u1 - u0), (4000, 4, 4));
        assert_eq!(before(VERSION_SLOTS as u16 - 1).0 - r9, 4);
        let line = stats()
            .into_iter()
            .find(|s| s.format == "probe-journal" && s.version == 15)
            .unwrap()
            .kv_line();
        assert!(
            line.starts_with("format=probe-journal/15+ reads="),
            "{line}"
        );
    }
}
