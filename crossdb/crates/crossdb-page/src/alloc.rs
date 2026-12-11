//! `ALLOC` pages, `page-alloc/1` (wiki: CrossDB-Storage-Format, "ALLOC pages"; DB 18 decisions 69 and 70).
//!
//! An `ALLOC` page records which pages of its size class are in use, one bit per page. `ALLOC` page `k` of class
//! `n` is page index `k × B` and covers indexes `k × B .. (k + 1) × B`, where `B = 8 × (2^n − 88)`. Its body is the
//! first index it covers (`u64`, its own index), the allocated count (`u32`), 4 reserved bytes, then the bitmap from
//! byte 88: bit `i` (byte `88 + i / 8`, bit `i mod 8`, least significant first) is set when page `first + i` is in
//! use. Bit 0 is the `ALLOC` page itself and is always set.

use crossdb_prims::format::{FormatError, Problem};

use crate::error::PageError;
use crate::header::{
    HEADER_LEN, PageHeader, PageId, PageType, fail, read_header, seal, set_lsn, u32_at, u64_at,
    write_header, zero,
};

/// Where the first index covered is.
pub const FIRST_AT: usize = HEADER_LEN;
/// Where the allocated count is.
pub const COUNT_AT: usize = 80;
/// Where the reserved bytes are.
pub const RESERVED_AT: usize = 84;
/// Where the bitmap starts.
pub const BITMAP_AT: usize = 88;

/// How many pages one `ALLOC` page of size class `class` covers: `8 × (2^class − 88)`.
pub fn bits_per_page(class: u8) -> u64 {
    8 * ((1u64 << class) - BITMAP_AT as u64)
}

/// The `ALLOC` page that covers page `id`: the page of the same class at the start of `id`'s range.
pub fn alloc_page_for(id: PageId) -> PageId {
    let b = bits_per_page(id.class());
    PageId::new(id.class(), id.index() / b * b).expect("an index at or below a valid one")
}

/// Whether page `id` is an `ALLOC` page's place (its index is a multiple of `B`).
pub fn is_alloc_place(id: PageId) -> bool {
    id.index().is_multiple_of(bits_per_page(id.class()))
}

/// The bit that stands for page `id` in [`alloc_page_for`]'s bitmap.
pub fn bit_of(id: PageId) -> u64 {
    id.index() % bits_per_page(id.class())
}

/// An `ALLOC` page over its bytes.
#[derive(Debug, Clone)]
pub struct AllocPage<B> {
    buf: B,
}

impl<B: AsRef<[u8]>> AllocPage<B> {
    /// Checks every rule of `page-alloc/1` for page `expected`, read from byte `base` of its file.
    pub fn open(buf: B, expected: PageId, base: u64) -> Result<AllocPage<B>, PageError> {
        let header = read_header(buf.as_ref(), expected, base)?;
        if header.page_type != PageType::Alloc {
            return Err(PageError::format(
                Some(expected),
                fail(
                    base,
                    8,
                    "page type",
                    Problem::NotAllowed {
                        value: header.page_type as u64,
                    },
                ),
            ));
        }
        check_body(&buf.as_ref()[..expected.size()], expected, base)
            .map_err(|e| PageError::format(Some(expected), e))?;
        Ok(AllocPage { buf })
    }

    /// Wraps bytes already known to be a valid `ALLOC` page.
    pub fn trusted(buf: B) -> AllocPage<B> {
        AllocPage { buf }
    }

    pub fn bytes(&self) -> &[u8] {
        self.buf.as_ref()
    }

    pub fn into_inner(self) -> B {
        self.buf
    }

    pub fn id(&self) -> PageId {
        PageId::from_raw(u64_at(self.bytes(), 24)).expect("a checked page ID")
    }

    pub fn header(&self) -> PageHeader {
        PageHeader {
            page_type: PageType::Alloc,
            lsn: u64_at(self.bytes(), 16),
            id: self.id(),
        }
    }

    /// The first page index this page covers (its own).
    pub fn first(&self) -> u64 {
        u64_at(self.bytes(), FIRST_AT)
    }

    /// How many pages of its range are in use, itself included.
    pub fn allocated(&self) -> u32 {
        u32_at(self.bytes(), COUNT_AT)
    }

    /// How many pages this page covers.
    pub fn capacity(&self) -> u64 {
        bits_per_page(self.id().class())
    }

    /// Whether bit `bit` is set. Panics when `bit` is not below [`AllocPage::capacity`].
    pub fn is_set(&self, bit: u64) -> bool {
        assert!(bit < self.capacity(), "bit {bit} out of range");
        let b = self.bytes()[BITMAP_AT + (bit / 8) as usize];
        b & (1 << (bit % 8)) != 0
    }

    /// The lowest clear bit, if any.
    pub fn first_clear(&self) -> Option<u64> {
        let map = &self.bytes()[BITMAP_AT..self.id().size()];
        for (w, chunk) in map.as_chunks::<8>().0.iter().enumerate() {
            let word = u64::from_le_bytes(*chunk);
            if word != u64::MAX {
                return Some(w as u64 * 64 + u64::from((!word).trailing_zeros()));
            }
        }
        None
    }

    /// The set bits, in order.
    pub fn set_bits(&self) -> impl Iterator<Item = u64> + '_ {
        (0..self.capacity()).filter(move |&b| self.is_set(b))
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> AllocPage<B> {
    /// Makes `buf` an empty `ALLOC` page for `id` (which must be an `ALLOC` place) with page LSN `lsn`: bit 0 set,
    /// count 1. The checksum is left for [`AllocPage::seal`].
    pub fn init(mut buf: B, id: PageId, lsn: u64) -> AllocPage<B> {
        assert!(is_alloc_place(id), "page {id} is not an ALLOC page's place");
        let b = buf.as_mut();
        assert_eq!(b.len(), id.size(), "page length");
        b.fill(0);
        write_header(b, PageType::Alloc, id, lsn);
        b[FIRST_AT..FIRST_AT + 8].copy_from_slice(&id.index().to_le_bytes());
        b[COUNT_AT..COUNT_AT + 4].copy_from_slice(&1u32.to_le_bytes());
        b[BITMAP_AT] = 1;
        AllocPage { buf }
    }

    /// Sets bit `bit` (1 to capacity − 1), which must be clear.
    pub fn set(&mut self, bit: u64) -> Result<(), AllocError> {
        self.flip(bit, true)
    }

    /// Clears bit `bit` (1 to capacity − 1), which must be set.
    pub fn clear(&mut self, bit: u64) -> Result<(), AllocError> {
        self.flip(bit, false)
    }

    fn flip(&mut self, bit: u64, on: bool) -> Result<(), AllocError> {
        if bit == 0 || bit >= self.capacity() {
            return Err(AllocError::Bit {
                bit,
                capacity: self.capacity(),
            });
        }
        if self.is_set(bit) == on {
            return Err(AllocError::Already { bit, set: on });
        }
        let count = self.allocated();
        let b = self.buf.as_mut();
        let at = BITMAP_AT + (bit / 8) as usize;
        b[at] ^= 1 << (bit % 8);
        let count = if on { count + 1 } else { count - 1 };
        b[COUNT_AT..COUNT_AT + 4].copy_from_slice(&count.to_le_bytes());
        Ok(())
    }

    pub fn set_lsn(&mut self, lsn: u64) {
        set_lsn(self.buf.as_mut(), lsn);
    }

    /// Writes the page's checksum.
    pub fn seal(&mut self) {
        seal(self.buf.as_mut());
    }
}

/// Why an `ALLOC` change does not apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocError {
    /// The bit is 0 (the page itself) or past the page's range.
    Bit { bit: u64, capacity: u64 },
    /// The bit is already set (`set: true`) or already clear.
    Already { bit: u64, set: bool },
}

impl std::fmt::Display for AllocError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            AllocError::Bit { bit, capacity } => {
                write!(f, "bit {bit} is not from 1 to {}", capacity - 1)
            }
            AllocError::Already { bit, set: true } => write!(f, "bit {bit} is already set"),
            AllocError::Already { bit, set: false } => write!(f, "bit {bit} is already clear"),
        }
    }
}

/// Checks the `ALLOC` body of a page whose common header has passed. `page` is exactly the page.
fn check_body(page: &[u8], id: PageId, base: u64) -> Result<(), FormatError> {
    let first = u64_at(page, FIRST_AT);
    if first != id.index() || !is_alloc_place(id) {
        return Err(fail(
            base,
            FIRST_AT,
            "first index",
            Problem::NotAllowed { value: first },
        ));
    }
    if page[BITMAP_AT] & 1 == 0 {
        return Err(fail(
            base,
            BITMAP_AT,
            "bit 0",
            Problem::NotAllowed {
                value: page[BITMAP_AT].into(),
            },
        ));
    }
    zero(page, RESERVED_AT, BITMAP_AT, base, "reserved")?;
    let set: u64 = page[BITMAP_AT..]
        .iter()
        .map(|b| u64::from(b.count_ones()))
        .sum();
    let count = u32_at(page, COUNT_AT);
    if u64::from(count) != set {
        return Err(fail(
            base,
            COUNT_AT,
            "allocated count",
            Problem::LengthMismatch {
                stored: count.into(),
                computed: set,
            },
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(class: u8, k: u64) -> (PageId, Vec<u8>) {
        let id = PageId::new(class, k * bits_per_page(class)).unwrap();
        (id, vec![0u8; id.size()])
    }

    fn sealed(id: PageId, mut f: impl FnMut(&mut AllocPage<&mut Vec<u8>>)) -> Vec<u8> {
        let mut buf = vec![0u8; id.size()];
        let mut p = AllocPage::init(&mut buf, id, 7);
        f(&mut p);
        p.seal();
        buf
    }

    fn reject(buf: &[u8], id: PageId) -> (u64, &'static str) {
        match AllocPage::open(buf, id, 0) {
            Err(PageError::Format { error, .. }) => (error.offset, error.field),
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn coverage_follows_the_size_class() {
        assert_eq!(bits_per_page(14), 130_368);
        assert_eq!(bits_per_page(16), 523_584);
        let id = PageId::new(14, 130_368 + 5).unwrap();
        assert_eq!(alloc_page_for(id), PageId::new(14, 130_368).unwrap());
        assert_eq!(bit_of(id), 5);
        assert!(is_alloc_place(PageId::new(14, 0).unwrap()));
        assert!(!is_alloc_place(id));
    }

    #[test]
    fn a_fresh_page_holds_only_itself() {
        let (id, mut buf) = page(14, 0);
        let mut p = AllocPage::init(&mut buf, id, 3);
        p.seal();
        let p = AllocPage::open(&buf[..], id, 0).unwrap();
        assert_eq!((p.first(), p.allocated(), p.first_clear()), (0, 1, Some(1)));
        assert_eq!(p.set_bits().collect::<Vec<_>>(), vec![0]);
        assert_eq!(p.header().lsn, 3);
    }

    #[test]
    fn set_and_clear_keep_the_count_and_refuse_repeats() {
        let (id, mut buf) = page(16, 1);
        let mut p = AllocPage::init(&mut buf, id, 0);
        p.set(1).unwrap();
        p.set(64).unwrap();
        p.set(65).unwrap();
        assert_eq!(p.set(64), Err(AllocError::Already { bit: 64, set: true }));
        p.clear(1).unwrap();
        assert_eq!(p.clear(1), Err(AllocError::Already { bit: 1, set: false }));
        assert_eq!(
            p.set(0),
            Err(AllocError::Bit {
                bit: 0,
                capacity: 523_584
            })
        );
        assert_eq!(
            p.clear(523_584),
            Err(AllocError::Bit {
                bit: 523_584,
                capacity: 523_584
            })
        );
        assert_eq!(p.allocated(), 3);
        assert_eq!(p.first_clear(), Some(1));
        assert_eq!(p.set_bits().collect::<Vec<_>>(), vec![0, 64, 65]);
        p.seal();
        AllocPage::open(&buf[..], id, 0).unwrap();
    }

    #[test]
    fn a_full_page_has_no_clear_bit() {
        let (id, mut buf) = page(12, 0);
        let mut p = AllocPage::init(&mut buf, id, 0);
        for bit in 1..p.capacity() {
            p.set(bit).unwrap();
        }
        assert_eq!(p.first_clear(), None);
        assert_eq!(u64::from(p.allocated()), p.capacity());
    }

    #[test]
    fn every_rule_is_checked_with_its_offset_and_field() {
        let id = PageId::new(14, 0).unwrap();
        let good = sealed(id, |p| p.set(9).unwrap());
        AllocPage::open(&good[..], id, 0).unwrap();

        let edit = |at: usize, v: u8| {
            let mut b = good.clone();
            b[at] = v;
            seal(&mut b);
            b
        };
        assert_eq!(reject(&edit(FIRST_AT, 1), id), (72, "first index"));
        assert_eq!(reject(&edit(BITMAP_AT, 0b10), id), (88, "bit 0"));
        assert_eq!(reject(&edit(RESERVED_AT + 2, 1), id), (86, "reserved"));
        assert_eq!(reject(&edit(COUNT_AT, 3), id), (80, "allocated count"));
        assert_eq!(reject(&edit(200, 1), id), (80, "allocated count"));

        // A page placed at an index that is not an ALLOC place.
        let wrong = PageId::new(14, 3).unwrap();
        let mut b = vec![0u8; wrong.size()];
        write_header(&mut b, PageType::Alloc, wrong, 0);
        b[FIRST_AT..FIRST_AT + 8].copy_from_slice(&3u64.to_le_bytes());
        b[COUNT_AT] = 1;
        b[BITMAP_AT] = 1;
        seal(&mut b);
        assert_eq!(reject(&b, wrong), (72, "first index"));

        // A ROW page is not an ALLOC page.
        let mut row = good.clone();
        row[8] = 1;
        seal(&mut row);
        assert!(AllocPage::open(&row[..], id, 0).is_err());
    }
}
