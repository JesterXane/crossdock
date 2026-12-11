//! Spill files, `spill/1` (wiki: CrossDB-Storage-Format, "Spill files (DB 14)"; DB 14 decisions 5, 6, 10 and 11).
//!
//! `spill/txn-<t>.<n>` holds write transaction `t`'s private pages of size class `n` (kind 1); `spill/versions.<n>`
//! holds old committed versions of pages of size class `n` (kind 2). The first 4 KiB are the header: DB 10's file
//! prefix (magic `CDBSPIL1`, `crc32c/1`, file version 1, header length 48), the size class (`u8`), the kind (`u8`), 6
//! reserved bytes, the owner (`u64`: the transaction ID, or 0) and zero padding to 4096. Slot `i` starts at
//! `4096 + i × 2^n` and holds one sealed page exactly as it would be written in place. Which slot holds which page is
//! kept in memory only. Spill files are scratch: the whole `spill/` directory is emptied at open and at close.

use std::io;
use std::sync::Arc;

use crossdb_io::{DurableFile, Storage};
use crossdb_page::header::{FIRST_PAGE_AT, MAX_CLASS, MIN_CLASS};
use crossdb_page::{PageError, PageId, RowPage};
use crossdb_prims::format::{CURRENT_EPOCH, Checksum, FilePrefix, FormatError, Problem};
use crossdb_sys::{Create, FileIo, OpenOptions};

/// The subdirectory of the data directory that holds the spill files.
pub const DIR: &str = "spill";
/// The magic of spill files.
pub const MAGIC: &[u8; 8] = b"CDBSPIL1";
/// The file version this binary writes and reads.
pub const VERSION: u16 = 1;
/// The header's checksum.
pub const CHECKSUM: Checksum = Checksum::Crc32c;
/// The header length in the file prefix: the prefix, the class, the kind, 6 reserved bytes and the owner.
pub const HEADER_LEN: u16 = 48;

/// What a spill file holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// A write transaction's private pages (kind 1).
    Private,
    /// Old committed versions (kind 2).
    Versions,
}

impl Kind {
    pub fn byte(self) -> u8 {
        match self {
            Kind::Private => 1,
            Kind::Versions => 2,
        }
    }

    pub fn from_byte(b: u8) -> Option<Kind> {
        match b {
            1 => Some(Kind::Private),
            2 => Some(Kind::Versions),
            _ => None,
        }
    }
}

/// The name of a spill file inside [`DIR`]: `txn-<owner>.<class>` for private pages, `versions.<class>` for versions.
pub fn file_name(kind: Kind, owner: u64, class: u8) -> String {
    match kind {
        Kind::Private => format!("txn-{owner}.{class}"),
        Kind::Versions => format!("versions.{class}"),
    }
}

fn fail(at: usize, field: &'static str, problem: Problem) -> FormatError {
    FormatError {
        offset: at as u64,
        field,
        problem,
    }
}

/// The 4 KiB header of a spill file.
pub fn encode_header(class: u8, kind: Kind, owner: u64) -> Vec<u8> {
    assert!((MIN_CLASS..=MAX_CLASS).contains(&class), "size class");
    let mut out = vec![0u8; FIRST_PAGE_AT as usize];
    out[32] = class;
    out[33] = kind.byte();
    out[40..48].copy_from_slice(&owner.to_le_bytes());
    FilePrefix {
        magic: *MAGIC,
        version: VERSION,
        header_len: HEADER_LEN,
        write_epoch: CURRENT_EPOCH,
    }
    .write(&mut out[..usize::from(HEADER_LEN)], CHECKSUM);
    out
}

/// What a spill file's header says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub class: u8,
    pub kind: Kind,
    pub owner: u64,
}

/// Checks a spill file's header (its first 4096 bytes) and returns its fields.
pub fn decode_header(bytes: &[u8]) -> Result<Header, FormatError> {
    let prefix = FilePrefix::read(bytes, MAGIC, CHECKSUM, 0)?;
    if prefix.version != VERSION {
        return Err(fail(
            16,
            "file version",
            Problem::UnknownVersion {
                version: prefix.version.into(),
                newest: VERSION.into(),
            },
        ));
    }
    if prefix.header_len != HEADER_LEN {
        return Err(fail(
            18,
            "header_len",
            Problem::LengthMismatch {
                stored: prefix.header_len.into(),
                computed: HEADER_LEN.into(),
            },
        ));
    }
    if bytes.len() < FIRST_PAGE_AT as usize {
        return Err(fail(
            bytes.len(),
            "header",
            Problem::Truncated {
                needed: FIRST_PAGE_AT,
                available: bytes.len() as u64,
            },
        ));
    }
    let class = bytes[32];
    if !(MIN_CLASS..=MAX_CLASS).contains(&class) {
        return Err(fail(
            32,
            "size class",
            Problem::NotAllowed {
                value: class.into(),
            },
        ));
    }
    let kind = Kind::from_byte(bytes[33]).ok_or_else(|| {
        fail(
            33,
            "kind",
            Problem::NotAllowed {
                value: bytes[33].into(),
            },
        )
    })?;
    if let Some(i) = bytes[34..40].iter().position(|&b| b != 0) {
        return Err(fail(
            34 + i,
            "reserved",
            Problem::NotAllowed {
                value: bytes[34 + i].into(),
            },
        ));
    }
    let owner = u64::from_le_bytes(bytes[40..48].try_into().expect("8 bytes"));
    if (kind == Kind::Versions) != (owner == 0) {
        return Err(fail(
            40,
            "owner",
            Problem::NotAllowed {
                value: owner,
            },
        ));
    }
    if let Some(i) = bytes[48..FIRST_PAGE_AT as usize]
        .iter()
        .position(|&b| b != 0)
    {
        return Err(fail(
            48 + i,
            "padding",
            Problem::NotAllowed {
                value: bytes[48 + i].into(),
            },
        ));
    }
    Ok(Header { class, kind, owner })
}

/// Where slot `slot` of a spill file of size class `class` starts.
pub fn slot_offset(class: u8, slot: u64) -> u64 {
    FIRST_PAGE_AT + (slot << class)
}

/// Checks the page in a slot for page `id`, as a page read from a data file is checked (wiki: CrossDB-Storage-Format,
/// "Reading a page"): the page prefix, the checksum, the page ID and the size class.
pub fn check_slot(bytes: &[u8], id: PageId, at: u64) -> Result<(), PageError> {
    RowPage::open(bytes, id, at).map(|_| ())
}

/// One open spill file: its slots, which are in use, and which are free for reuse.
pub(crate) struct SpillFile {
    name: String,
    file: Arc<DurableFile>,
    class: u8,
    /// How many slots the file has: slot `next` is the first never used.
    next: u64,
    free: Vec<u64>,
    used: u64,
}

impl SpillFile {
    /// Creates `spill/<name>` with its header. Not flushed: a spill file is never read after a crash.
    pub(crate) fn create(
        storage: &Storage,
        kind: Kind,
        owner: u64,
        class: u8,
    ) -> io::Result<SpillFile> {
        let name = file_name(kind, owner, class);
        let file = storage.open_file(
            &format!("{DIR}/{name}"),
            &OpenOptions::read_write().create(Create::Truncate),
        )?;
        file.write_all_at(&encode_header(class, kind, owner), 0)?;
        Ok(SpillFile {
            name,
            file: Arc::new(file),
            class,
            next: 0,
            free: Vec::new(),
            used: 0,
        })
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// How many slots hold a page.
    pub(crate) fn used(&self) -> u64 {
        self.used
    }

    /// Writes `page` (sealed, `2^class` bytes) to a free slot, or a new one, and returns the slot.
    pub(crate) fn write(&mut self, page: &[u8]) -> io::Result<u64> {
        debug_assert_eq!(page.len(), 1usize << self.class);
        let slot = self.free.pop().unwrap_or(self.next);
        self.file
            .write_all_at(page, slot_offset(self.class, slot))?;
        if slot == self.next {
            self.next += 1;
        }
        self.used += 1;
        Ok(slot)
    }

    /// The file, to read a slot with [`read_slot`] while the pool's mutex is released.
    pub(crate) fn handle(&self) -> Arc<DurableFile> {
        Arc::clone(&self.file)
    }

    /// Marks slot `slot` free for reuse.
    pub(crate) fn free(&mut self, slot: u64) {
        self.free.push(slot);
        self.used -= 1;
    }
}

/// Reads slot `slot` of a spill file of size class `class`, which holds page `id`, and checks it.
pub(crate) fn read_slot(
    file: &DurableFile,
    class: u8,
    slot: u64,
    id: PageId,
) -> Result<Vec<u8>, PageError> {
    let at = slot_offset(class, slot);
    let mut page = vec![0u8; 1usize << class];
    file.read_exact_at(&mut page, at)?;
    check_slot(&page, id, at)?;
    Ok(page)
}

/// Creates `spill/` if needed and deletes every file in it: spill files are never read after the engine that wrote
/// them closes or crashes.
pub(crate) fn empty_dir(storage: &Storage) -> io::Result<()> {
    storage.create_subdir(DIR)?;
    for entry in std::fs::read_dir(storage.dir().join(DIR))? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Deletes `spill/<name>`.
pub(crate) fn remove(storage: &Storage, name: &str) -> io::Result<()> {
    match std::fs::remove_file(storage.dir().join(DIR).join(name)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_round_trip() {
        let h = encode_header(16, Kind::Private, 4097);
        assert_eq!(h.len(), 4096);
        assert_eq!(&h[..8], b"CDBSPIL1");
        assert_eq!(
            decode_header(&h).unwrap(),
            Header {
                class: 16,
                kind: Kind::Private,
                owner: 4097
            }
        );
        let v = encode_header(17, Kind::Versions, 0);
        assert_eq!(decode_header(&v).unwrap().kind, Kind::Versions);
        assert_eq!(file_name(Kind::Private, 4097, 16), "txn-4097.16");
        assert_eq!(file_name(Kind::Versions, 0, 16), "versions.16");
    }

    #[test]
    fn every_header_rule_is_checked() {
        let h = encode_header(16, Kind::Private, 7);
        let field = |b: &[u8]| decode_header(b).unwrap_err().field;
        let resealed = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = h.clone();
            f(&mut b);
            Checksum::Crc32c.seal(&mut b[..48], 8);
            b
        };
        let mut b = h.clone();
        b[0] = b'X';
        assert_eq!(field(&b), "magic");
        let mut b = h.clone();
        b[33] = 2;
        assert_eq!(field(&b), "checksum");
        let mut b = h.clone();
        b[100] = 1;
        assert_eq!(field(&b), "padding");
        assert_eq!(field(&h[..1000]), "header");
        assert_eq!(field(&resealed(&|b| b[32] = 11)), "size class");
        assert_eq!(field(&resealed(&|b| b[33] = 3)), "kind");
        assert_eq!(field(&resealed(&|b| b[35] = 1)), "reserved");
        // Kind 1 needs an owner; kind 2 has none.
        assert_eq!(field(&resealed(&|b| b[40..48].fill(0))), "owner");
        assert_eq!(field(&resealed(&|b| b[33] = 2)), "owner");
    }
}
