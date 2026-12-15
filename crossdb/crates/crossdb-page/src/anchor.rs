//! The `ANCHOR` page, `page-anchor/1` (wiki: CrossDB-Storage-Format, "ANCHOR pages"; DB 18 decisions 76 and 77).
//!
//! The anchor is the one page at a fixed place, page `12:1`, from which the engine finds everything else after a
//! restart. Its body is four `u64` fields from byte 72 ([`AnchorField`]), then zero bytes to the end of the page.

use crossdb_prims::format::{FormatError, Problem};

use crate::error::PageError;
use crate::header::{
    HEADER_LEN, PageHeader, PageId, PageType, fail, read_header, seal, set_lsn, u64_at,
    write_header, zero,
};

/// Where the fields start.
pub const FIELDS_AT: usize = HEADER_LEN;
/// How many fields there are.
pub const FIELD_COUNT: usize = 4;
/// Where the reserved bytes start.
pub const RESERVED_AT: usize = FIELDS_AT + 8 * FIELD_COUNT;

/// The anchor's fixed place: page 1 of size class 12.
pub fn anchor_id() -> PageId {
    PageId::new(12, 1).expect("a valid page ID")
}

/// The anchor's fields, by slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AnchorField {
    /// No UID at or above it has been handed out. 1 when formatted.
    UidHighWater = 0,
    /// The raw page ID of the Locator's root, or 0.
    LocatorRoot = 1,
    /// The raw page ID of the object directory's root, or 0.
    ObjectDirectory = 2,
    /// The next object ID to hand out. 1 when formatted.
    NextObjectId = 3,
}

impl AnchorField {
    /// The field in slot `slot`, if there is one.
    pub fn from_slot(slot: u32) -> Option<AnchorField> {
        match slot {
            0 => Some(AnchorField::UidHighWater),
            1 => Some(AnchorField::LocatorRoot),
            2 => Some(AnchorField::ObjectDirectory),
            3 => Some(AnchorField::NextObjectId),
            _ => None,
        }
    }

    pub fn slot(self) -> u32 {
        self as u32
    }

    pub fn name(self) -> &'static str {
        match self {
            AnchorField::UidHighWater => "UID high-water mark",
            AnchorField::LocatorRoot => "Locator root",
            AnchorField::ObjectDirectory => "object directory root",
            AnchorField::NextObjectId => "next object ID",
        }
    }

    fn at(self) -> usize {
        FIELDS_AT + 8 * self as usize
    }

    /// Whether `value` is allowed in this field.
    pub fn allows(self, value: u64) -> bool {
        match self {
            AnchorField::UidHighWater | AnchorField::NextObjectId => value >= 1,
            AnchorField::LocatorRoot | AnchorField::ObjectDirectory => {
                value == 0 || PageId::from_raw(value).is_some()
            }
        }
    }

    pub const ALL: [AnchorField; FIELD_COUNT] = [
        AnchorField::UidHighWater,
        AnchorField::LocatorRoot,
        AnchorField::ObjectDirectory,
        AnchorField::NextObjectId,
    ];
}

/// The `ANCHOR` page over its bytes.
#[derive(Debug, Clone)]
pub struct AnchorPage<B> {
    buf: B,
}

impl<B: AsRef<[u8]>> AnchorPage<B> {
    /// Checks every rule of `page-anchor/1` for page `expected`, read from byte `base` of its file.
    pub fn open(buf: B, expected: PageId, base: u64) -> Result<AnchorPage<B>, PageError> {
        let header = read_header(buf.as_ref(), expected, base)?;
        if header.page_type != PageType::Anchor {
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
        Ok(AnchorPage { buf })
    }

    /// Wraps bytes already known to be a valid `ANCHOR` page.
    pub fn trusted(buf: B) -> AnchorPage<B> {
        AnchorPage { buf }
    }

    pub fn bytes(&self) -> &[u8] {
        self.buf.as_ref()
    }

    pub fn into_inner(self) -> B {
        self.buf
    }

    pub fn header(&self) -> PageHeader {
        PageHeader {
            page_type: PageType::Anchor,
            lsn: u64_at(self.bytes(), 16),
            id: anchor_id(),
        }
    }

    /// Field `field`'s value.
    pub fn get(&self, field: AnchorField) -> u64 {
        u64_at(self.bytes(), field.at())
    }

    /// The fields' values, in slot order.
    pub fn fields(&self) -> [u64; FIELD_COUNT] {
        AnchorField::ALL.map(|f| self.get(f))
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> AnchorPage<B> {
    /// Makes `buf` (4 KiB) the formatted anchor with page LSN `lsn`: fields 0 and 3 set to 1, the rest zero. The
    /// checksum is left for [`AnchorPage::seal`].
    pub fn init(mut buf: B, lsn: u64) -> AnchorPage<B> {
        let id = anchor_id();
        let b = buf.as_mut();
        assert_eq!(b.len(), id.size(), "page length");
        b.fill(0);
        write_header(b, PageType::Anchor, id, lsn);
        let mut page = AnchorPage { buf };
        page.write(AnchorField::UidHighWater, 1);
        page.write(AnchorField::NextObjectId, 1);
        page
    }

    /// Sets field `field`, which must hold `old`, to `new`, which the field must allow.
    pub fn set(&mut self, field: AnchorField, old: u64, new: u64) -> Result<(), AnchorError> {
        if !field.allows(new) {
            return Err(AnchorError::NotAllowed { field, value: new });
        }
        let stored = self.get(field);
        if stored != old {
            return Err(AnchorError::Mismatch {
                field,
                stored,
                expected: old,
            });
        }
        self.write(field, new);
        Ok(())
    }

    fn write(&mut self, field: AnchorField, value: u64) {
        let at = field.at();
        self.buf.as_mut()[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    pub fn set_lsn(&mut self, lsn: u64) {
        set_lsn(self.buf.as_mut(), lsn);
    }

    /// Writes the page's checksum.
    pub fn seal(&mut self) {
        seal(self.buf.as_mut());
    }
}

/// Why an `ANCHOR` change does not apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorError {
    /// The field does not allow the value.
    NotAllowed { field: AnchorField, value: u64 },
    /// The field does not hold the old value the change names.
    Mismatch {
        field: AnchorField,
        stored: u64,
        expected: u64,
    },
}

impl std::fmt::Display for AnchorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            AnchorError::NotAllowed { field, value } => {
                write!(f, "the {} cannot be {value:#x}", field.name())
            }
            AnchorError::Mismatch {
                field,
                stored,
                expected,
            } => write!(f, "the {} is {stored:#x}, not {expected:#x}", field.name()),
        }
    }
}

/// Checks the `ANCHOR` body of a page whose common header has passed. `page` is exactly the page.
fn check_body(page: &[u8], id: PageId, base: u64) -> Result<(), FormatError> {
    if id != anchor_id() {
        return Err(fail(
            base,
            24,
            "page ID",
            Problem::NotAllowed { value: id.raw() },
        ));
    }
    for field in AnchorField::ALL {
        let v = u64_at(page, field.at());
        if !field.allows(v) {
            return Err(fail(
                base,
                field.at(),
                field.name(),
                Problem::NotAllowed { value: v },
            ));
        }
    }
    zero(page, RESERVED_AT, page.len(), base, "reserved")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reject(buf: &[u8], id: PageId) -> (u64, &'static str) {
        match AnchorPage::open(buf, id, 0) {
            Err(PageError::Format { error, .. }) => (error.offset, error.field),
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn a_formatted_anchor_starts_both_counters_at_one() {
        let mut buf = vec![0u8; 4096];
        let mut p = AnchorPage::init(&mut buf, 5);
        p.seal();
        let p = AnchorPage::open(&buf[..], anchor_id(), 0).unwrap();
        assert_eq!(p.fields(), [1, 0, 0, 1]);
        assert_eq!(p.header().lsn, 5);
    }

    #[test]
    fn set_checks_the_old_value_and_what_the_field_allows() {
        let mut buf = vec![0u8; 4096];
        let mut p = AnchorPage::init(&mut buf, 0);
        let root = PageId::new(16, 3).unwrap().raw();
        p.set(AnchorField::UidHighWater, 1, 4097).unwrap();
        p.set(AnchorField::LocatorRoot, 0, root).unwrap();
        assert_eq!(
            p.set(AnchorField::UidHighWater, 1, 8193),
            Err(AnchorError::Mismatch {
                field: AnchorField::UidHighWater,
                stored: 4097,
                expected: 1
            })
        );
        assert_eq!(
            p.set(AnchorField::NextObjectId, 1, 0),
            Err(AnchorError::NotAllowed {
                field: AnchorField::NextObjectId,
                value: 0
            })
        );
        assert_eq!(p.fields(), [4097, root, 0, 1]);
        assert_eq!(AnchorField::from_slot(4), None);
    }

    #[test]
    fn every_rule_is_checked_with_its_offset_and_field() {
        let mut good = vec![0u8; 4096];
        AnchorPage::init(&mut good, 0).seal();
        let edit = |at: usize, v: &[u8]| {
            let mut b = good.clone();
            b[at..at + v.len()].copy_from_slice(v);
            seal(&mut b);
            b
        };
        let me = anchor_id();
        assert_eq!(reject(&edit(72, &[0]), me), (72, "UID high-water mark"));
        assert_eq!(reject(&edit(96, &[0]), me), (96, "next object ID"));
        // A raw page ID with an invalid size class.
        assert_eq!(
            reject(&edit(80, &u64::MAX.to_le_bytes()), me),
            (80, "Locator root")
        );
        assert_eq!(reject(&edit(4000, &[1]), me), (4000, "reserved"));
        // An anchor anywhere but 12:1.
        let other = PageId::new(12, 2).unwrap();
        let mut b = vec![0u8; 4096];
        write_header(&mut b, PageType::Anchor, other, 0);
        b[72] = 1;
        b[96] = 1;
        seal(&mut b);
        assert_eq!(reject(&b, other), (24, "page ID"));
    }
}
