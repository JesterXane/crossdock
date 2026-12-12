//! `LOCATOR` pages, `page-locator/1` (wiki: CrossDB-Storage-Format, "LOCATOR pages"; DB 18 decisions 33, 34 and 75).
//!
//! The Locator maps a record's UID to its coordinate. It is a paged array of coordinates (level 0) under a two-level
//! radix directory (levels 1 and 2), all 64 KiB pages. Each page holds [`K`] `u64` entries from byte 96, after the
//! level (`u8` at 72), 7 reserved bytes, the first UID it covers (`u64` at 80), the live count (`u32` at 88) and 4
//! reserved bytes. "Empty" is `u64::MAX` (a hole) at level 0 and 0 (an absent child) above it.

use crossdb_prims::format::{FormatError, Problem};

use crate::error::PageError;
use crate::header::{
    HEADER_LEN, PageHeader, PageId, PageType, fail, read_header, seal, set_lsn, u32_at, u64_at,
    write_header, zero,
};

/// The size class of every `LOCATOR` page (64 KiB).
pub const LOCATOR_CLASS: u8 = 16;
/// How many entries a page holds.
pub const K: u64 = 8_180;
/// The highest directory level (the root).
pub const ROOT_LEVEL: u8 = 2;
/// The empty entry of an array page: a UID with no live record.
pub const HOLE: u64 = u64::MAX;
/// Where the level is.
pub const LEVEL_AT: usize = HEADER_LEN;
/// Where the reserved bytes after the level are.
pub const RESERVED_AT: usize = 73;
/// Where the first UID is.
pub const FIRST_AT: usize = 80;
/// Where the live count is.
pub const LIVE_AT: usize = 88;
/// Where the second reserved field is.
pub const RESERVED2_AT: usize = 92;
/// Where the entries start.
pub const ENTRIES_AT: usize = 96;
/// The length of a format operation's payload: level, 7 zero bytes, first UID.
pub const FORMAT_PAYLOAD_LEN: usize = 16;
/// The first UID that cannot be stored: `K³`.
pub const UID_LIMIT: u64 = K * K * K;

/// How many UIDs a page of level `level` covers: `K^(level + 1)`.
pub fn span(level: u8) -> u64 {
    K.pow(u32::from(level) + 1)
}

/// The empty entry of a page of level `level`.
pub fn empty_entry(level: u8) -> u64 {
    if level == 0 { HOLE } else { 0 }
}

/// The entry that leads to UID `uid` in a page of level `level`: `⌊uid / K^level⌋ mod K`.
pub fn slot_for(uid: u64, level: u8) -> usize {
    ((uid / K.pow(u32::from(level))) % K) as usize
}

/// The first UID covered by the page of level `level` that holds `uid`.
pub fn first_for(uid: u64, level: u8) -> u64 {
    uid / span(level) * span(level)
}

/// Encodes a format operation's payload.
pub fn encode_format(level: u8, first: u64) -> [u8; FORMAT_PAYLOAD_LEN] {
    let mut b = [0u8; FORMAT_PAYLOAD_LEN];
    b[0] = level;
    b[8..].copy_from_slice(&first.to_le_bytes());
    b
}

/// Decodes a format operation's payload: `(level, first)`, or the offset within it and the field that is wrong.
pub fn decode_format(b: &[u8]) -> Result<(u8, u64), (usize, &'static str)> {
    if b.len() != FORMAT_PAYLOAD_LEN {
        return Err((0, "format payload length"));
    }
    if b[0] > ROOT_LEVEL {
        return Err((0, "level"));
    }
    if let Some(i) = b[1..8].iter().position(|&x| x != 0) {
        return Err((1 + i, "reserved"));
    }
    Ok((
        b[0],
        u64::from_le_bytes(b[8..].try_into().expect("8 bytes")),
    ))
}

/// A `LOCATOR` page over its bytes.
#[derive(Debug, Clone)]
pub struct LocatorPage<B> {
    buf: B,
}

impl<B: AsRef<[u8]>> LocatorPage<B> {
    /// Checks every rule of `page-locator/1` for page `expected`, read from byte `base` of its file.
    pub fn open(buf: B, expected: PageId, base: u64) -> Result<LocatorPage<B>, PageError> {
        let header = read_header(buf.as_ref(), expected, base)?;
        if header.page_type != PageType::Locator {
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
        Ok(LocatorPage { buf })
    }

    /// Wraps bytes already known to be a valid `LOCATOR` page.
    pub fn trusted(buf: B) -> LocatorPage<B> {
        LocatorPage { buf }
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
            page_type: PageType::Locator,
            lsn: u64_at(self.bytes(), 16),
            id: self.id(),
        }
    }

    /// 0 for an array page, 1 or 2 for a directory page.
    pub fn level(&self) -> u8 {
        self.bytes()[LEVEL_AT]
    }

    /// The lowest UID this page covers.
    pub fn first(&self) -> u64 {
        u64_at(self.bytes(), FIRST_AT)
    }

    /// How many entries are not empty.
    pub fn live(&self) -> u32 {
        u32_at(self.bytes(), LIVE_AT)
    }

    /// Entry `slot`. Panics when `slot` is not below [`K`].
    pub fn entry(&self, slot: usize) -> u64 {
        assert!((slot as u64) < K, "slot {slot} out of range");
        u64_at(self.bytes(), ENTRIES_AT + 8 * slot)
    }

    /// Whether entry `slot` is empty.
    pub fn is_empty(&self, slot: usize) -> bool {
        self.entry(slot) == empty_entry(self.level())
    }

    /// The entries that are not empty, as `(slot, value)`, in order.
    pub fn live_entries(&self) -> impl Iterator<Item = (usize, u64)> + '_ {
        let empty = empty_entry(self.level());
        (0..K as usize)
            .map(move |s| (s, self.entry(s)))
            .filter(move |&(_, v)| v != empty)
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> LocatorPage<B> {
    /// Makes `buf` an empty `LOCATOR` page for `id` with page LSN `lsn`, level `level` and first UID `first`, every
    /// entry empty. The checksum is left for [`LocatorPage::seal`].
    pub fn init(mut buf: B, id: PageId, lsn: u64, level: u8, first: u64) -> LocatorPage<B> {
        assert_eq!(id.class(), LOCATOR_CLASS, "a LOCATOR page is 64 KiB");
        assert!(level <= ROOT_LEVEL, "level {level}");
        let b = buf.as_mut();
        assert_eq!(b.len(), id.size(), "page length");
        b.fill(0);
        write_header(b, PageType::Locator, id, lsn);
        b[LEVEL_AT] = level;
        b[FIRST_AT..FIRST_AT + 8].copy_from_slice(&first.to_le_bytes());
        if level == 0 {
            b[ENTRIES_AT..].fill(0xFF);
        }
        LocatorPage { buf }
    }

    /// Sets entry `slot`, which must hold `old`, to `new`, which must not be empty. The live count rises by 1 when
    /// `old` was empty.
    pub fn set(&mut self, slot: usize, old: u64, new: u64) -> Result<(), LocatorError> {
        let empty = empty_entry(self.level());
        if new == empty {
            return Err(LocatorError::EmptyValue { slot });
        }
        self.check(slot, old)?;
        let live = self.live() + u32::from(old == empty);
        self.write(slot, new, live);
        Ok(())
    }

    /// Makes entry `slot`, which must hold `old` (not empty), empty. The live count falls by 1.
    pub fn clear(&mut self, slot: usize, old: u64) -> Result<(), LocatorError> {
        let empty = empty_entry(self.level());
        if old == empty {
            return Err(LocatorError::EmptyValue { slot });
        }
        self.check(slot, old)?;
        let live = self.live() - 1;
        self.write(slot, empty, live);
        Ok(())
    }

    fn check(&self, slot: usize, old: u64) -> Result<(), LocatorError> {
        if slot as u64 >= K {
            return Err(LocatorError::Slot { slot });
        }
        let stored = self.entry(slot);
        if stored != old {
            return Err(LocatorError::Mismatch {
                slot,
                stored,
                expected: old,
            });
        }
        Ok(())
    }

    fn write(&mut self, slot: usize, value: u64, live: u32) {
        let b = self.buf.as_mut();
        let at = ENTRIES_AT + 8 * slot;
        b[at..at + 8].copy_from_slice(&value.to_le_bytes());
        b[LIVE_AT..LIVE_AT + 4].copy_from_slice(&live.to_le_bytes());
    }

    pub fn set_lsn(&mut self, lsn: u64) {
        set_lsn(self.buf.as_mut(), lsn);
    }

    /// Writes the page's checksum.
    pub fn seal(&mut self) {
        seal(self.buf.as_mut());
    }
}

/// Why a `LOCATOR` change does not apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocatorError {
    /// The slot is not below [`K`].
    Slot { slot: usize },
    /// A set to the empty value, or a clear of an entry said to be empty.
    EmptyValue { slot: usize },
    /// The entry does not hold the old value the change names.
    Mismatch {
        slot: usize,
        stored: u64,
        expected: u64,
    },
}

impl std::fmt::Display for LocatorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            LocatorError::Slot { slot } => write!(f, "slot {slot} is not below {K}"),
            LocatorError::EmptyValue { slot } => {
                write!(
                    f,
                    "entry {slot}: a set to empty or a clear of an empty entry"
                )
            }
            LocatorError::Mismatch {
                slot,
                stored,
                expected,
            } => write!(f, "entry {slot} holds {stored:#x}, not {expected:#x}"),
        }
    }
}

/// Checks the `LOCATOR` body of a page whose common header has passed. `page` is exactly the page.
fn check_body(page: &[u8], id: PageId, base: u64) -> Result<(), FormatError> {
    if id.class() != LOCATOR_CLASS {
        return Err(fail(
            base,
            24,
            "page ID",
            Problem::NotAllowed { value: id.raw() },
        ));
    }
    let level = page[LEVEL_AT];
    if level > ROOT_LEVEL {
        return Err(fail(
            base,
            LEVEL_AT,
            "level",
            Problem::NotAllowed {
                value: level.into(),
            },
        ));
    }
    zero(page, RESERVED_AT, FIRST_AT, base, "reserved")?;
    zero(page, RESERVED2_AT, ENTRIES_AT, base, "reserved")?;
    let first = u64_at(page, FIRST_AT);
    let aligned = if level == ROOT_LEVEL {
        first == 0
    } else {
        first.is_multiple_of(span(level)) && first < UID_LIMIT
    };
    if !aligned {
        return Err(fail(
            base,
            FIRST_AT,
            "first UID",
            Problem::NotAllowed { value: first },
        ));
    }
    let empty = empty_entry(level);
    let mut live = 0u64;
    for (i, chunk) in page[ENTRIES_AT..].as_chunks::<8>().0.iter().enumerate() {
        let v = u64::from_le_bytes(*chunk);
        if v == empty {
            continue;
        }
        live += 1;
        if level > 0 && PageId::from_raw(v).is_none_or(|c| c.class() != LOCATOR_CLASS) {
            return Err(fail(
                base,
                ENTRIES_AT + 8 * i,
                "child page ID",
                Problem::NotAllowed { value: v },
            ));
        }
    }
    let stored = u32_at(page, LIVE_AT);
    if u64::from(stored) != live {
        return Err(fail(
            base,
            LIVE_AT,
            "live count",
            Problem::LengthMismatch {
                stored: stored.into(),
                computed: live,
            },
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(index: u64) -> PageId {
        PageId::new(LOCATOR_CLASS, index).unwrap()
    }

    fn reject(buf: &[u8], id: PageId) -> (u64, &'static str) {
        match LocatorPage::open(buf, id, 0) {
            Err(PageError::Format { error, .. }) => (error.offset, error.field),
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn the_radix_path_and_spans_follow_k() {
        assert_eq!(span(0), 8_180);
        assert_eq!(span(1), 66_912_400);
        assert_eq!(span(2), UID_LIMIT);
        let u = 3 * K * K + 5 * K + 7;
        assert_eq!((slot_for(u, 2), slot_for(u, 1), slot_for(u, 0)), (3, 5, 7));
        assert_eq!(first_for(u, 0), 3 * K * K + 5 * K);
        assert_eq!(first_for(u, 1), 3 * K * K);
        assert_eq!(first_for(u, 2), 0);
        // The page fills its 64 KiB exactly.
        assert_eq!(ENTRIES_AT + 8 * K as usize, 65_536);
    }

    #[test]
    fn the_format_payload_round_trips_and_is_checked() {
        let b = encode_format(1, 2 * K * K);
        assert_eq!(decode_format(&b), Ok((1, 2 * K * K)));
        let mut bad = b;
        bad[0] = 3;
        assert_eq!(decode_format(&bad), Err((0, "level")));
        let mut bad = b;
        bad[4] = 1;
        assert_eq!(decode_format(&bad), Err((4, "reserved")));
        assert_eq!(decode_format(&b[..8]), Err((0, "format payload length")));
    }

    #[test]
    fn set_and_clear_keep_the_live_count_and_check_the_old_value() {
        let mut buf = vec![0u8; 65_536];
        let mut p = LocatorPage::init(&mut buf, id(4), 9, 0, K);
        assert!(p.is_empty(0));
        p.set(0, HOLE, 42).unwrap();
        p.set(0, 42, 43).unwrap();
        p.set(8_179, HOLE, 0).unwrap();
        assert_eq!(p.live(), 2);
        assert_eq!(
            p.set(0, 42, 44),
            Err(LocatorError::Mismatch {
                slot: 0,
                stored: 43,
                expected: 42
            })
        );
        assert_eq!(
            p.set(1, HOLE, HOLE),
            Err(LocatorError::EmptyValue { slot: 1 })
        );
        assert_eq!(p.clear(1, HOLE), Err(LocatorError::EmptyValue { slot: 1 }));
        assert_eq!(
            p.set(8_180, HOLE, 1),
            Err(LocatorError::Slot { slot: 8_180 })
        );
        p.clear(0, 43).unwrap();
        assert_eq!(p.live(), 1);
        assert_eq!(p.live_entries().collect::<Vec<_>>(), vec![(8_179, 0)]);
        p.seal();
        let p = LocatorPage::open(&buf[..], id(4), 0).unwrap();
        assert_eq!((p.level(), p.first(), p.live()), (0, K, 1));
    }

    #[test]
    fn a_directory_page_holds_child_page_ids() {
        let mut buf = vec![0u8; 65_536];
        let mut p = LocatorPage::init(&mut buf, id(2), 0, 2, 0);
        p.set(3, 0, id(7).raw()).unwrap();
        p.seal();
        let p = LocatorPage::open(&buf[..], id(2), 0).unwrap();
        assert_eq!(p.live_entries().collect::<Vec<_>>(), vec![(3, id(7).raw())]);
    }

    #[test]
    fn every_rule_is_checked_with_its_offset_and_field() {
        let me = id(1);
        let mut good = vec![0u8; 65_536];
        let mut p = LocatorPage::init(&mut good, me, 0, 1, K * K);
        p.set(2, 0, id(9).raw()).unwrap();
        p.seal();
        LocatorPage::open(&good[..], me, 0).unwrap();

        let edit = |at: usize, v: &[u8]| {
            let mut b = good.clone();
            b[at..at + v.len()].copy_from_slice(v);
            seal(&mut b);
            b
        };
        assert_eq!(reject(&edit(LEVEL_AT, &[3]), me), (72, "level"));
        assert_eq!(reject(&edit(75, &[1]), me), (75, "reserved"));
        assert_eq!(reject(&edit(93, &[1]), me), (93, "reserved"));
        assert_eq!(
            reject(&edit(FIRST_AT, &(K * K + 1).to_le_bytes()), me),
            (80, "first UID")
        );
        // The root covers every UID, so it starts at 0.
        assert_eq!(reject(&edit(LEVEL_AT, &[2]), me), (80, "first UID"));
        assert_eq!(reject(&edit(LIVE_AT, &[2]), me), (88, "live count"));
        // A child of the wrong size class.
        let child = PageId::new(12, 3).unwrap().raw();
        assert_eq!(
            reject(&edit(ENTRIES_AT + 16, &child.to_le_bytes()), me),
            (112, "child page ID")
        );
        // A LOCATOR page outside class 16.
        let small = PageId::new(14, 1).unwrap();
        let mut b = vec![0u8; small.size()];
        write_header(&mut b, PageType::Locator, small, 0);
        seal(&mut b);
        assert_eq!(reject(&b, small), (24, "page ID"));
    }
}
