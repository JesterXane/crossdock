//! Page IDs, size classes and the common page header (wiki: CrossDB-Storage-Format, "Size classes and page IDs" and
//! "Common page header").
//!
//! | Bytes | Field |
//! | -- | -- |
//! | 0..8 | checksum: `xxh3-64/1`, seed 0, of bytes `8..page_len` |
//! | 8..10 | page type ID (`u16`) |
//! | 10..12 | page version (`u16`), 1 |
//! | 12..16 | page_len (`u32`), `2^n` |
//! | 16..24 | page LSN (`u64`) |
//! | 24..32 | page ID (`u64`) |
//! | 32 | size class `n` (`u8`), 12 to 31 |
//! | 33 | flags (`u8`), zero in version 1 |
//! | 34..40 | reserved, zero |
//! | 40..52 | nonce, zero (reserved for encryption) |
//! | 52..68 | tag, zero (reserved for encryption) |
//! | 68..72 | reserved, zero |

use std::fmt;

use crossdb_prims::format::{Checksum, FormatError, PAGE_CHECKSUM_AT, PagePrefix, Problem};

use crate::error::PageError;

/// The length of the common header; a page type's body starts here.
pub const HEADER_LEN: usize = 72;
/// The checksum of every page (DB 13 decision 3).
pub const PAGE_CHECKSUM: Checksum = Checksum::Xxh3_64;
/// The page version every page type has in this binary.
pub const PAGE_VERSION: u16 = 1;
/// The smallest size class the format accepts: 4 KiB.
pub const MIN_CLASS: u8 = 12;
/// The largest size class the format accepts: 2 GiB (`page_len` is a `u32`).
pub const MAX_CLASS: u8 = 31;
/// The smallest size class the MVP creates: 64 KiB (DB 13 decision 2).
pub const MVP_MIN_CLASS: u8 = 16;
/// Bits of a page ID that hold the index; the 5 bits above them hold the class minus 12.
pub const INDEX_BITS: u32 = 59;
/// Where page 0 of a data file starts: after the 4 KiB file header.
pub const FIRST_PAGE_AT: u64 = 4096;

/// A page's place: its size class and its index in that class's data file. Stored as a `u64` whose top 5 bits are
/// the class minus 12 and whose low 59 bits are the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PageId(u64);

impl PageId {
    /// Page `index` of class `class`, or `None` when the class is outside 12 to 31 or the index needs more than 59
    /// bits.
    pub fn new(class: u8, index: u64) -> Option<PageId> {
        if !(MIN_CLASS..=MAX_CLASS).contains(&class) || index >> INDEX_BITS != 0 {
            return None;
        }
        Some(PageId((u64::from(class - MIN_CLASS) << INDEX_BITS) | index))
    }

    /// Reads a stored page ID; `None` when its class bits name no class.
    pub fn from_raw(raw: u64) -> Option<PageId> {
        let class = (raw >> INDEX_BITS) as u8 + MIN_CLASS;
        (class <= MAX_CLASS).then_some(PageId(raw))
    }

    pub fn raw(self) -> u64 {
        self.0
    }

    /// The size class `n`: the page is `2^n` bytes.
    pub fn class(self) -> u8 {
        (self.0 >> INDEX_BITS) as u8 + MIN_CLASS
    }

    pub fn index(self) -> u64 {
        self.0 & ((1 << INDEX_BITS) - 1)
    }

    /// The page's length in bytes.
    pub fn size(self) -> usize {
        1usize << self.class()
    }

    /// The page's byte offset in its data file, or `None` if it does not fit a `u64`.
    pub fn offset(self) -> Option<u64> {
        self.index()
            .checked_mul(1u64 << self.class())?
            .checked_add(FIRST_PAGE_AT)
    }
}

impl fmt::Display for PageId {
    /// `class:index`, for example `16:42` for page 42 of the 64 KiB class.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.class(), self.index())
    }
}

/// The page type IDs. 0 is invalid. [`PageType::Row`] (DB 13), [`PageType::Btree`], [`PageType::Locator`], [`PageType::Alloc`],
/// [`PageType::Anchor`], [`PageType::Doc`] and [`PageType::Csr`] (DB 18) have formats; the
/// others are reserved so their numbers never change (DB 13 decision 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum PageType {
    Row = 1,
    Pax = 2,
    Column = 3,
    Tile = 4,
    Doc = 5,
    Log = 6,
    Btree = 7,
    Locator = 8,
    Csr = 9,
    Alloc = 10,
    Anchor = 11,
}

impl PageType {
    /// The page type with ID `id`, if it is one this binary can read: `ROW`, `DOC`, `BTREE`, `LOCATOR`, `CSR`, `ALLOC` and `ANCHOR`.
    pub fn readable(id: u16) -> Option<PageType> {
        match id {
            1 => Some(PageType::Row),
            5 => Some(PageType::Doc),
            7 => Some(PageType::Btree),
            8 => Some(PageType::Locator),
            9 => Some(PageType::Csr),
            10 => Some(PageType::Alloc),
            11 => Some(PageType::Anchor),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PageType::Row => "ROW",
            PageType::Pax => "PAX",
            PageType::Column => "COLUMN",
            PageType::Tile => "TILE",
            PageType::Doc => "DOC",
            PageType::Log => "LOG",
            PageType::Btree => "BTREE",
            PageType::Locator => "LOCATOR",
            PageType::Csr => "CSR",
            PageType::Alloc => "ALLOC",
            PageType::Anchor => "ANCHOR",
        }
    }
}

/// The fields of a checked common header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageHeader {
    pub page_type: PageType,
    pub lsn: u64,
    pub id: PageId,
}

/// Writes the common header's fields (bytes 8 to 72) into `page`, which is exactly `id.size()` bytes. The checksum
/// is left for [`seal`].
pub fn write_header(page: &mut [u8], page_type: PageType, id: PageId, lsn: u64) {
    assert_eq!(page.len(), id.size(), "page length");
    page[8..10].copy_from_slice(&(page_type as u16).to_le_bytes());
    page[10..12].copy_from_slice(&PAGE_VERSION.to_le_bytes());
    page[12..16].copy_from_slice(&(id.size() as u32).to_le_bytes());
    page[16..24].copy_from_slice(&lsn.to_le_bytes());
    page[24..32].copy_from_slice(&id.raw().to_le_bytes());
    page[32] = id.class();
    page[33..HEADER_LEN].fill(0);
}

/// Sets the page LSN. The checksum is left for [`seal`].
pub fn set_lsn(page: &mut [u8], lsn: u64) {
    page[16..24].copy_from_slice(&lsn.to_le_bytes());
}

/// Computes the page's checksum and writes it into bytes 0..8.
pub fn seal(page: &mut [u8]) {
    PAGE_CHECKSUM.seal(page, PAGE_CHECKSUM_AT);
}

pub(crate) fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

pub(crate) fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

pub(crate) fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(w)
}

pub(crate) fn fail(base: u64, at: usize, field: &'static str, problem: Problem) -> FormatError {
    FormatError {
        offset: base + at as u64,
        field,
        problem,
    }
}

/// Checks that `bytes[range]` is all zero; the error names the first non-zero byte.
pub(crate) fn zero(
    bytes: &[u8],
    from: usize,
    to: usize,
    base: u64,
    field: &'static str,
) -> Result<(), FormatError> {
    match bytes[from..to].iter().position(|&b| b != 0) {
        None => Ok(()),
        Some(i) => Err(fail(
            base,
            from + i,
            field,
            Problem::NonZeroReserved {
                value: bytes[from + i].into(),
            },
        )),
    }
}

/// Checks the common header of `page`, read for page `expected` from byte `base` of its file, in the wiki's order:
/// the page prefix (a known page type, version 1, `page_len` equal to the class's size), the checksum, the page ID,
/// the size class, then the flags, reserved bytes, nonce and tag. `page` holds at least `expected.size()` bytes.
pub fn read_header(page: &[u8], expected: PageId, base: u64) -> Result<PageHeader, PageError> {
    let size = expected.size();
    let at = |e| PageError::format(Some(expected), e);
    if page.len() < size {
        return Err(at(fail(
            base,
            page.len(),
            "page",
            Problem::Truncated {
                needed: size as u64,
                available: page.len() as u64,
            },
        )));
    }
    let page = &page[..size];
    let type_id = u16_at(page, 8);
    let version = u16_at(page, 10);
    let len = u32_at(page, 12);
    if type_id == 0 && version == 0 && len == 0 && page.iter().all(|&b| b == 0) {
        return Err(PageError::NeverWritten { page: expected });
    }
    let Some(page_type) = PageType::readable(type_id) else {
        return Err(at(fail(
            base,
            8,
            "page type",
            Problem::NotAllowed {
                value: type_id.into(),
            },
        )));
    };
    if version != PAGE_VERSION {
        return Err(at(fail(
            base,
            10,
            "page version",
            Problem::UnknownVersion {
                version: version.into(),
                newest: PAGE_VERSION.into(),
            },
        )));
    }
    if len as usize != size {
        return Err(at(fail(
            base,
            12,
            "page_len",
            Problem::LengthMismatch {
                stored: len.into(),
                computed: size as u64,
            },
        )));
    }
    PagePrefix::read(page, PAGE_CHECKSUM, base).map_err(at)?;
    let id = u64_at(page, 24);
    if id != expected.raw() {
        return Err(PageError::Misdirected {
            expected,
            found: id,
        });
    }
    if page[32] != expected.class() {
        return Err(at(fail(
            base,
            32,
            "size class",
            Problem::NotAllowed {
                value: page[32].into(),
            },
        )));
    }
    zero(page, 33, 34, base, "flags").map_err(at)?;
    zero(page, 34, 40, base, "reserved").map_err(at)?;
    zero(page, 40, 52, base, "nonce").map_err(at)?;
    zero(page, 52, 68, base, "tag").map_err(at)?;
    zero(page, 68, HEADER_LEN, base, "reserved").map_err(at)?;
    Ok(PageHeader {
        page_type,
        lsn: u64_at(page, 16),
        id: expected,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_ids_carry_their_class_and_index() {
        let id = PageId::new(16, 42).unwrap();
        assert_eq!((id.class(), id.index(), id.size()), (16, 42, 65536));
        assert_eq!(id.raw(), (4u64 << 59) | 42);
        assert_eq!(id.offset(), Some(4096 + 42 * 65536));
        assert_eq!(id.to_string(), "16:42");
        assert_eq!(PageId::from_raw(id.raw()), Some(id));
        let max = PageId::new(31, (1 << 59) - 1).unwrap();
        assert_eq!((max.class(), max.size()), (31, 1 << 31));
        assert_eq!(max.offset(), None);
        assert_eq!(PageId::new(11, 0), None);
        assert_eq!(PageId::new(32, 0), None);
        assert_eq!(PageId::new(12, 1 << 59), None);
        // Class bits 20 to 31 name no class (12 + 20 = 32).
        assert_eq!(PageId::from_raw(20 << 59), None);
        assert_eq!(PageId::from_raw(u64::MAX), None);
        assert_eq!(PageId::from_raw(19 << 59).map(PageId::class), Some(31));
    }

    fn page(id: PageId) -> Vec<u8> {
        let mut p = vec![0u8; id.size()];
        write_header(&mut p, PageType::Row, id, 7);
        seal(&mut p);
        p
    }

    #[test]
    fn a_sealed_header_reads_back() {
        let id = PageId::new(12, 3).unwrap();
        let p = page(id);
        assert_eq!(
            read_header(&p, id, 0).unwrap(),
            PageHeader {
                page_type: PageType::Row,
                lsn: 7,
                id
            }
        );
    }

    #[test]
    fn every_header_field_is_checked() {
        let id = PageId::new(12, 3).unwrap();
        let good = page(id);
        let code = |e: PageError| match e {
            PageError::Format { error, .. } => (error.offset, error.field),
            other => panic!("{other}"),
        };
        // A wrong page type, version or length is named before the checksum is computed.
        let mut p = good.clone();
        p[8] = 2;
        assert_eq!(
            code(read_header(&p, id, 100).unwrap_err()),
            (108, "page type")
        );
        let mut p = good.clone();
        p[10] = 2;
        assert_eq!(
            code(read_header(&p, id, 0).unwrap_err()),
            (10, "page version")
        );
        let mut p = good.clone();
        p[13] = 0x20;
        assert_eq!(code(read_header(&p, id, 0).unwrap_err()), (12, "page_len"));
        // Any other flipped byte is caught by the checksum.
        for at in [0, 16, 33, 40, 70, 100, 4095] {
            let mut p = good.clone();
            p[at] ^= 1;
            assert_eq!(
                code(read_header(&p, id, 0).unwrap_err()).1,
                "checksum",
                "byte {at}"
            );
        }
        // Resealed bytes that break a rule are named by field.
        for (at, field) in [
            (32, "size class"),
            (33, "flags"),
            (35, "reserved"),
            (41, "nonce"),
            (60, "tag"),
            (69, "reserved"),
        ] {
            let mut p = good.clone();
            p[at] = 1;
            seal(&mut p);
            assert_eq!(
                code(read_header(&p, id, 0).unwrap_err()),
                (at as u64, field)
            );
        }
        assert!(matches!(
            read_header(&good[..100], id, 0),
            Err(PageError::Format { .. })
        ));
    }

    #[test]
    fn a_page_written_elsewhere_is_misdirected_and_zeros_were_never_written() {
        let id = PageId::new(12, 3).unwrap();
        let other = PageId::new(12, 4).unwrap();
        match read_header(&page(other), id, 0) {
            Err(PageError::Misdirected { expected, found }) => {
                assert_eq!((expected, found), (id, other.raw()));
            }
            r => panic!("{r:?}"),
        }
        assert!(matches!(
            read_header(&vec![0u8; 4096], id, 0),
            Err(PageError::NeverWritten { page }) if page == id
        ));
    }
}
