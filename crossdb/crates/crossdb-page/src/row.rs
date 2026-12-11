//! The slotted `ROW` page, `page-row/1` (wiki: CrossDB-Storage-Format, "ROW pages").
//!
//! | Bytes | Field |
//! | -- | -- |
//! | 0..72 | the common header ([`crate::header`]) |
//! | 72..76 | slot count `s` (`u32`) |
//! | 76..80 | tuple start `t` (`u32`): the lowest byte used by a tuple; `page_len` when there are none |
//! | 80..88 | reserved, zero |
//! | 88..88 + 8s | slots: offset (`u32`), length (`u32`; top bit set = dead) |
//! | 88 + 8s..t | free space, zero |
//! | t..page_len | tuples, each 8-byte aligned; gaps between them are zero |
//!
//! A tuple is an 8-byte header, flags (`u16`, bit 0 = has older versions), record version (`u8`, 1), reserved (`u8`)
//! and body length (`u32`, the slot's length minus 8), then the body.

use crossdb_prims::format::Problem;

use crate::error::PageError;
use crate::header::{
    PageHeader, PageId, PageType, fail, read_header, seal, set_lsn, u16_at, u32_at, write_header,
    zero,
};

/// Where the slot array starts.
pub const SLOTS_AT: usize = 88;
/// The length of one slot.
pub const SLOT_LEN: usize = 8;
/// The length of a tuple's header.
pub const TUPLE_HEADER_LEN: usize = 8;
/// The top bit of a slot's length: the slot is dead.
pub const DEAD: u32 = 0x8000_0000;
/// Tuple flag bit 0: the row has older versions (MVCC, DB 28; DB 13 decision 6).
pub const HAS_OLDER_VERSIONS: u16 = 1;
/// The record version of a tuple whose body is opaque bytes.
pub const RECORD_VERSION: u8 = 1;

/// One live tuple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tuple<'a> {
    pub flags: u16,
    pub body: &'a [u8],
}

/// Why an insert did not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Full {
    /// Bytes the insert needs: the tuple, rounded up to 8, plus a new slot unless a dead one is reused.
    pub needed: usize,
    /// Bytes the page could give it after compaction.
    pub available: usize,
}

/// Why [`RowPage::put`] or [`RowPage::replace`] could not place a tuple in its slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutError {
    /// The page has no room for the tuple, even after compaction.
    Full(Full),
    /// The slot cannot take the tuple: for `put`, it is live or past the next new slot; for `replace`, it is not live.
    Slot { slot: u32, slot_count: u32 },
    /// The bytes are not a valid tuple ([`check_tuple`]).
    Tuple(crossdb_prims::format::FormatError),
}

/// A `ROW` page in a buffer of exactly its size. Reading needs `B: AsRef<[u8]>`; changing it needs `AsMut` too.
/// A changed page must be [`RowPage::seal`]ed before it is written.
#[derive(Debug, Clone)]
pub struct RowPage<B> {
    buf: B,
}

fn round8(n: usize) -> usize {
    n.next_multiple_of(8)
}

impl<B: AsRef<[u8]>> RowPage<B> {
    /// Checks every rule of `page-row/1` for page `expected`, read from byte `base` of its file.
    pub fn open(buf: B, expected: PageId, base: u64) -> Result<RowPage<B>, PageError> {
        let header = read_header(buf.as_ref(), expected, base)?;
        if header.page_type != PageType::Row {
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
        check_body(&buf.as_ref()[..expected.size()], base)
            .map_err(|e| PageError::format(Some(expected), e))?;
        Ok(RowPage { buf })
    }

    /// Wraps bytes already known to be a valid `ROW` page (for example one this process just built).
    pub fn trusted(buf: B) -> RowPage<B> {
        RowPage { buf }
    }

    pub fn bytes(&self) -> &[u8] {
        self.buf.as_ref()
    }

    pub fn into_inner(self) -> B {
        self.buf
    }

    pub fn header(&self) -> PageHeader {
        let b = self.bytes();
        PageHeader {
            page_type: PageType::Row,
            lsn: crate::header::u64_at(b, 16),
            id: PageId::from_raw(crate::header::u64_at(b, 24)).expect("a checked page's ID"),
        }
    }

    /// The number of slots, live and dead.
    pub fn slot_count(&self) -> u32 {
        u32_at(self.bytes(), 72)
    }

    fn tuple_start(&self) -> usize {
        u32_at(self.bytes(), 76) as usize
    }

    fn slot(&self, n: u32) -> (u32, u32) {
        let at = SLOTS_AT + n as usize * SLOT_LEN;
        (u32_at(self.bytes(), at), u32_at(self.bytes(), at + 4))
    }

    /// The tuple in slot `n`, or `None` if the slot is dead or does not exist.
    pub fn get(&self, n: u32) -> Option<Tuple<'_>> {
        if n >= self.slot_count() {
            return None;
        }
        let (off, len) = self.slot(n);
        if len & DEAD != 0 {
            return None;
        }
        let (off, len) = (off as usize, len as usize);
        let b = self.bytes();
        Some(Tuple {
            flags: u16_at(b, off),
            body: &b[off + TUPLE_HEADER_LEN..off + len],
        })
    }

    /// The live slots and their tuples, in slot order.
    pub fn tuples(&self) -> impl Iterator<Item = (u32, Tuple<'_>)> {
        (0..self.slot_count()).filter_map(|n| self.get(n).map(|t| (n, t)))
    }

    /// Bytes between the slot array and the tuples.
    pub fn free_space(&self) -> usize {
        self.tuple_start() - (SLOTS_AT + self.slot_count() as usize * SLOT_LEN)
    }

    /// Bytes an insert can use after compaction: the free space plus the dead space between tuples.
    pub fn reclaimable(&self) -> usize {
        let used: usize = (0..self.slot_count())
            .map(|n| self.slot(n))
            .filter(|&(_, len)| len & DEAD == 0)
            .map(|(_, len)| round8(len as usize))
            .sum();
        self.bytes().len() - (SLOTS_AT + self.slot_count() as usize * SLOT_LEN) - used
    }

    /// The whole tuple in slot `n`, its 8-byte header included (what the write-ahead log records, DB 16), or `None`
    /// if the slot is dead or does not exist.
    pub fn tuple_bytes(&self, n: u32) -> Option<&[u8]> {
        self.get(n)?;
        let (off, len) = self.slot(n);
        Some(&self.bytes()[off as usize..(off + len) as usize])
    }

    fn dead_slot(&self) -> Option<u32> {
        (0..self.slot_count()).find(|&n| self.slot(n).1 & DEAD != 0)
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> RowPage<B> {
    /// Formats `buf` (exactly `id.size()` bytes) as an empty `ROW` page. Seal it before writing it.
    pub fn init(mut buf: B, id: PageId, lsn: u64) -> RowPage<B> {
        let b = buf.as_mut();
        b.fill(0);
        write_header(b, PageType::Row, id, lsn);
        let len = b.len() as u32;
        b[76..80].copy_from_slice(&len.to_le_bytes());
        RowPage { buf }
    }

    fn b(&mut self) -> &mut [u8] {
        self.buf.as_mut()
    }

    fn set_u32(&mut self, at: usize, v: u32) {
        self.b()[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn set_slot(&mut self, n: u32, off: u32, len: u32) {
        let at = SLOTS_AT + n as usize * SLOT_LEN;
        self.set_u32(at, off);
        self.set_u32(at + 4, len);
    }

    /// Inserts a tuple and returns its slot. A dead slot is reused before a new one is added; the page is compacted
    /// first when its free space is too small but the dead space between tuples would be enough.
    pub fn insert(&mut self, body: &[u8], flags: u16) -> Result<u32, Full> {
        assert_eq!(
            flags & !HAS_OLDER_VERSIONS,
            0,
            "version 1 defines only bit 0"
        );
        let tuple = round8(TUPLE_HEADER_LEN + body.len());
        let reuse = self.dead_slot();
        let needed = tuple + if reuse.is_some() { 0 } else { SLOT_LEN };
        if self.free_space() < needed {
            let available = self.reclaimable();
            if available < needed || TUPLE_HEADER_LEN + body.len() > (DEAD - 1) as usize {
                return Err(Full { needed, available });
            }
            self.compact();
        }
        let start = self.tuple_start() - tuple;
        let len = (TUPLE_HEADER_LEN + body.len()) as u32;
        {
            let b = self.b();
            b[start..start + 2].copy_from_slice(&flags.to_le_bytes());
            b[start + 2] = RECORD_VERSION;
            b[start + 3] = 0;
            b[start + 4..start + 8].copy_from_slice(&(body.len() as u32).to_le_bytes());
            b[start + 8..start + 8 + body.len()].copy_from_slice(body);
            b[start + 8 + body.len()..start + tuple].fill(0);
        }
        self.set_u32(76, start as u32);
        let n = match reuse {
            Some(n) => n,
            None => {
                let n = self.slot_count();
                self.set_u32(72, n + 1);
                n
            }
        };
        self.set_slot(n, start as u32, len);
        Ok(n)
    }

    /// Writes `tuple` (header included) at the low end of the tuples and points slot `n` at it. The caller has made
    /// room: `free_space` covers the tuple and, when `n` is a new slot, the slot itself.
    fn place(&mut self, n: u32, tuple: &[u8]) {
        let rounded = round8(tuple.len());
        let start = self.tuple_start() - rounded;
        {
            let b = self.b();
            b[start..start + tuple.len()].copy_from_slice(tuple);
            b[start + tuple.len()..start + rounded].fill(0);
        }
        self.set_u32(76, start as u32);
        if n == self.slot_count() {
            self.set_u32(72, n + 1);
        }
        self.set_slot(n, start as u32, tuple.len() as u32);
    }

    /// Makes `needed` bytes of free space, compacting the page if that is enough; `Full` if it is not.
    fn make_room(&mut self, needed: usize) -> Result<(), Full> {
        if self.free_space() < needed {
            let available = self.reclaimable();
            if available < needed {
                return Err(Full { needed, available });
            }
            self.compact();
        }
        Ok(())
    }

    /// Puts a whole tuple (header included, checked by [`check_tuple`]) in slot `n`, which must be a dead slot or the
    /// next new one (`n == slot_count`). It is how the write-ahead log redoes an insert and undoes a delete (DB 16,
    /// wiki: CrossDB-Storage-Format, "Records"): the tuple goes back in exactly its slot. On error the page is
    /// unchanged.
    pub fn put(&mut self, n: u32, tuple: &[u8]) -> Result<(), PutError> {
        check_tuple(tuple, 0).map_err(PutError::Tuple)?;
        let count = self.slot_count();
        let new_slot = n == count;
        if n > count || (!new_slot && self.get(n).is_some()) {
            return Err(PutError::Slot {
                slot: n,
                slot_count: count,
            });
        }
        let needed = round8(tuple.len()) + if new_slot { SLOT_LEN } else { 0 };
        self.make_room(needed).map_err(PutError::Full)?;
        self.place(n, tuple);
        Ok(())
    }

    /// Replaces the live tuple in slot `n` with `tuple` (header included, checked by [`check_tuple`]): how the log
    /// redoes and undoes a replace. On error the page is unchanged.
    pub fn replace(&mut self, n: u32, tuple: &[u8]) -> Result<(), PutError> {
        check_tuple(tuple, 0).map_err(PutError::Tuple)?;
        let Some(old) = self.tuple_bytes(n) else {
            return Err(PutError::Slot {
                slot: n,
                slot_count: self.slot_count(),
            });
        };
        let needed = round8(tuple.len());
        let available = self.reclaimable() + round8(old.len());
        if available < needed {
            return Err(PutError::Full(Full { needed, available }));
        }
        self.delete(n);
        self.make_room(needed).map_err(PutError::Full)?;
        self.place(n, tuple);
        Ok(())
    }

    /// Marks slot `n` dead and zeroes its tuple. Returns `false` if it was not live.
    pub fn delete(&mut self, n: u32) -> bool {
        if self.get(n).is_none() {
            return false;
        }
        let (off, len) = self.slot(n);
        let (off, len) = (off as usize, round8(len as usize));
        self.b()[off..off + len].fill(0);
        self.set_slot(n, 0, DEAD);
        if off == self.tuple_start() {
            // The lowest tuple went: move the tuple start up past any zeroed gap to the next live tuple.
            let next = (0..self.slot_count())
                .map(|m| self.slot(m))
                .filter(|&(_, l)| l & DEAD == 0)
                .map(|(o, _)| o as usize)
                .min()
                .unwrap_or(self.bytes().len());
            self.set_u32(76, next as u32);
        }
        true
    }

    /// Sets the flags of the tuple in slot `n`. Returns `false` if the slot is not live.
    pub fn set_flags(&mut self, n: u32, flags: u16) -> bool {
        assert_eq!(
            flags & !HAS_OLDER_VERSIONS,
            0,
            "version 1 defines only bit 0"
        );
        if self.get(n).is_none() {
            return false;
        }
        let off = self.slot(n).0 as usize;
        self.b()[off..off + 2].copy_from_slice(&flags.to_le_bytes());
        true
    }

    /// Moves every live tuple to the page's end, in slot order, so the free space is one run. Slot numbers do not
    /// change.
    pub fn compact(&mut self) {
        let len = self.bytes().len();
        let live: Vec<(u32, Vec<u8>)> = (0..self.slot_count())
            .filter_map(|n| {
                let (off, l) = self.slot(n);
                (l & DEAD == 0)
                    .then(|| (n, self.bytes()[off as usize..(off + l) as usize].to_vec()))
            })
            .collect();
        let slots_end = SLOTS_AT + self.slot_count() as usize * SLOT_LEN;
        self.b()[slots_end..len].fill(0);
        let mut start = len;
        for (n, tuple) in live {
            start -= round8(tuple.len());
            self.b()[start..start + tuple.len()].copy_from_slice(&tuple);
            self.set_slot(n, start as u32, tuple.len() as u32);
        }
        self.set_u32(76, start as u32);
    }

    pub fn set_lsn(&mut self, lsn: u64) {
        set_lsn(self.b(), lsn);
    }

    /// Writes the page's checksum. Call it after the last change and before the page is written.
    pub fn seal(&mut self) {
        seal(self.b());
    }
}

/// Checks one whole tuple, header included, read from byte `base` of its file or log: at least 8 bytes; flags with
/// only bit 0 defined; record version 1; the reserved byte zero; and a body length that is the rest of the bytes.
/// The write-ahead log's decoder checks every logged tuple with it (DB 16).
pub fn check_tuple(tuple: &[u8], base: u64) -> Result<(), crossdb_prims::format::FormatError> {
    if tuple.len() < TUPLE_HEADER_LEN {
        return Err(fail(
            base,
            0,
            "tuple length",
            Problem::TooSmall {
                value: tuple.len() as u64,
                minimum: TUPLE_HEADER_LEN as u64,
            },
        ));
    }
    let flags = u16_at(tuple, 0);
    if flags & !HAS_OLDER_VERSIONS != 0 {
        return Err(fail(
            base,
            0,
            "tuple flags",
            Problem::NonZeroReserved {
                value: (flags & !HAS_OLDER_VERSIONS).into(),
            },
        ));
    }
    if tuple[2] != RECORD_VERSION {
        return Err(fail(
            base,
            2,
            "record version",
            Problem::UnknownVersion {
                version: tuple[2].into(),
                newest: RECORD_VERSION.into(),
            },
        ));
    }
    zero(tuple, 3, 4, base, "tuple reserved")?;
    let body = u32_at(tuple, 4) as usize;
    if body + TUPLE_HEADER_LEN != tuple.len() {
        return Err(fail(
            base,
            4,
            "body length",
            Problem::LengthMismatch {
                stored: body as u64,
                computed: (tuple.len() - TUPLE_HEADER_LEN) as u64,
            },
        ));
    }
    Ok(())
}

/// Checks the `ROW` body of a page whose common header has passed. `page` is exactly the page.
fn check_body(page: &[u8], base: u64) -> Result<(), crossdb_prims::format::FormatError> {
    let len = page.len();
    zero(page, 80, SLOTS_AT, base, "reserved")?;
    let s = u32_at(page, 72) as usize;
    let t = u32_at(page, 76) as usize;
    let slots_end = SLOTS_AT as u64 + s as u64 * SLOT_LEN as u64;
    if slots_end > len as u64 {
        return Err(fail(
            base,
            72,
            "slot count",
            Problem::LengthMismatch {
                stored: s as u64,
                computed: ((len - SLOTS_AT) / SLOT_LEN) as u64,
            },
        ));
    }
    let slots_end = slots_end as usize;
    if t < slots_end || t > len {
        return Err(fail(
            base,
            76,
            "tuple start",
            Problem::NotAllowed { value: t as u64 },
        ));
    }
    // (start, end rounded to 8, slot) of every live tuple.
    let mut live = Vec::new();
    for n in 0..s {
        let at = SLOTS_AT + n * SLOT_LEN;
        let (off, l) = (u32_at(page, at), u32_at(page, at + 4));
        if l & DEAD != 0 {
            if (off, l) != (0, DEAD) {
                return Err(fail(
                    base,
                    at,
                    "dead slot",
                    Problem::NotAllowed {
                        value: (u64::from(off) << 32) | u64::from(l),
                    },
                ));
            }
            continue;
        }
        let (off, l) = (off as usize, l as usize);
        if !off.is_multiple_of(8) {
            return Err(fail(
                base,
                at,
                "slot offset",
                Problem::NotMultipleOf8 { value: off as u64 },
            ));
        }
        if off < t || off.saturating_add(l) > len {
            return Err(fail(
                base,
                at,
                "slot offset",
                Problem::NotAllowed { value: off as u64 },
            ));
        }
        if l < TUPLE_HEADER_LEN {
            return Err(fail(
                base,
                at + 4,
                "slot length",
                Problem::TooSmall {
                    value: l as u64,
                    minimum: TUPLE_HEADER_LEN as u64,
                },
            ));
        }
        live.push((off, (off + l).next_multiple_of(8), n, l));
    }
    live.sort_unstable();
    let mut covered = t;
    for &(off, end, n, l) in &live {
        if off < covered {
            return Err(fail(
                base,
                SLOTS_AT + n * SLOT_LEN,
                "slot offset",
                Problem::NotAllowed { value: off as u64 },
            ));
        }
        // The gap before this tuple is zero.
        zero(page, covered, off, base, "gap")?;
        check_tuple(&page[off..off + l], base + off as u64)?;
        // Padding after the body, up to the next multiple of 8, is zero.
        zero(page, off + l, end, base, "padding")?;
        covered = end;
    }
    zero(page, covered, len, base, "gap")?;
    zero(page, slots_end, t, base, "free space")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::PageHeader;

    fn id() -> PageId {
        PageId::new(12, 5).unwrap()
    }

    fn empty() -> RowPage<Vec<u8>> {
        RowPage::init(vec![0u8; 4096], id(), 9)
    }

    fn reopen(mut p: RowPage<Vec<u8>>) -> RowPage<Vec<u8>> {
        p.seal();
        RowPage::open(p.into_inner(), id(), 0).unwrap()
    }

    #[test]
    fn inserts_read_back_after_sealing_and_reopening() {
        let mut p = empty();
        assert_eq!(p.insert(b"alpha", 0), Ok(0));
        assert_eq!(p.insert(b"", HAS_OLDER_VERSIONS), Ok(1));
        assert_eq!(p.insert(&[7u8; 100], 0), Ok(2));
        let p = reopen(p);
        assert_eq!(
            p.header(),
            PageHeader {
                page_type: PageType::Row,
                lsn: 9,
                id: id()
            }
        );
        assert_eq!(
            p.get(0),
            Some(Tuple {
                flags: 0,
                body: b"alpha"
            })
        );
        assert_eq!(
            p.get(1),
            Some(Tuple {
                flags: HAS_OLDER_VERSIONS,
                body: b""
            })
        );
        assert_eq!(p.get(2).unwrap().body, &[7u8; 100][..]);
        assert_eq!(p.get(3), None);
        assert_eq!(p.tuples().count(), 3);
    }

    #[test]
    fn deletes_leave_dead_slots_that_inserts_reuse() {
        let mut p = empty();
        for i in 0..4u8 {
            p.insert(&[i; 20], 0).unwrap();
        }
        assert!(p.delete(1));
        assert!(!p.delete(1));
        assert!(p.delete(3)); // the lowest tuple: the tuple start moves up
        let mut p = reopen(p);
        assert_eq!(p.get(1), None);
        assert_eq!(p.insert(b"reused", 0), Ok(1));
        assert_eq!(p.slot_count(), 4);
        assert!(p.set_flags(1, HAS_OLDER_VERSIONS));
        let p = reopen(p);
        assert_eq!(p.get(1).unwrap().flags, HAS_OLDER_VERSIONS);
        assert_eq!(p.get(2).unwrap().body, &[2u8; 20][..]);
    }

    #[test]
    fn a_full_page_compacts_before_it_refuses() {
        let mut p = empty();
        let body = [1u8; 192]; // 200-byte tuples (no padding), 208 with their slots
        let mut n = 0;
        while p.insert(&body, 0).is_ok() {
            n += 1;
        }
        assert_eq!(n, (4096 - SLOTS_AT) / (200 + SLOT_LEN));
        // Free every other tuple: no single run is big enough, but together they are.
        for s in (0..n as u32).step_by(2) {
            p.delete(s);
        }
        let big = vec![2u8; 600];
        assert!(p.free_space() < 608);
        let slot = p.insert(&big, 0).unwrap();
        let p = reopen(p);
        assert_eq!(p.get(slot).unwrap().body, &big[..]);
        for s in (1..n as u32).step_by(2) {
            assert_eq!(p.get(s).unwrap().body, &body[..], "slot {s}");
        }
        let mut p = p;
        let err = p.insert(&vec![0u8; 4096], 0).unwrap_err();
        assert!(err.needed > err.available);
    }

    fn sealed(f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut p = empty();
        p.insert(b"first", 0).unwrap();
        p.insert(b"second", 0).unwrap();
        let mut b = p.into_inner();
        f(&mut b);
        seal(&mut b);
        b
    }

    fn field(b: Vec<u8>) -> (u64, &'static str) {
        match RowPage::open(b, id(), 0) {
            Err(PageError::Format { error, .. }) => (error.offset, error.field),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn every_row_rule_is_checked_with_its_offset_and_field() {
        // The two tuples: "first" at 4096 - 16 = 4080, "second" at 4080 - 16 = 4064.
        assert_eq!(field(sealed(|b| b[80] = 1)), (80, "reserved"));
        assert_eq!(field(sealed(|b| b[74] = 0xff)), (72, "slot count"));
        assert_eq!(
            field(sealed(|b| b[76..80].copy_from_slice(&50u32.to_le_bytes()))),
            (76, "tuple start")
        );
        assert_eq!(
            field(sealed(|b| b[88..92].copy_from_slice(&4081u32.to_le_bytes()))),
            (88, "slot offset")
        );
        assert_eq!(
            field(sealed(|b| b[88..92].copy_from_slice(&4000u32.to_le_bytes()))),
            (88, "slot offset")
        );
        assert_eq!(
            field(sealed(|b| b[92..96].copy_from_slice(&4u32.to_le_bytes()))),
            (92, "slot length")
        );
        assert_eq!(
            field(sealed(
                |b| b[92..96].copy_from_slice(&(DEAD | 5).to_le_bytes())
            )),
            (88, "dead slot")
        );
        assert_eq!(field(sealed(|b| b[4080] = 2)), (4080, "tuple flags"));
        assert_eq!(field(sealed(|b| b[4082] = 2)), (4082, "record version"));
        assert_eq!(field(sealed(|b| b[4083] = 1)), (4083, "tuple reserved"));
        assert_eq!(field(sealed(|b| b[4084] = 6)), (4084, "body length"));
        assert_eq!(field(sealed(|b| b[4093] = 1)), (4093, "padding"));
        assert_eq!(field(sealed(|b| b[2000] = 1)), (2000, "free space"));
        // Two slots naming the same tuple overlap.
        assert_eq!(
            field(sealed(|b| {
                b[88..92].copy_from_slice(&4064u32.to_le_bytes());
                b[92..96].copy_from_slice(&14u32.to_le_bytes());
            })),
            (96, "slot offset")
        );
    }

    #[test]
    fn a_large_page_holds_a_large_tuple() {
        let id = PageId::new(20, 0).unwrap();
        let mut p = RowPage::init(vec![0u8; 1 << 20], id, 0);
        let body: Vec<u8> = (0..(1 << 20) - 200).map(|i| i as u8).collect();
        let n = p.insert(&body, 0).unwrap();
        p.seal();
        let p = RowPage::open(p.into_inner(), id, 0).unwrap();
        assert_eq!(p.get(n).unwrap().body, &body[..]);
    }

    fn tuple(flags: u16, body: &[u8]) -> Vec<u8> {
        let mut t = vec![0u8; TUPLE_HEADER_LEN + body.len()];
        t[0..2].copy_from_slice(&flags.to_le_bytes());
        t[2] = RECORD_VERSION;
        t[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
        t[8..].copy_from_slice(body);
        t
    }

    fn reopened(mut p: RowPage<Vec<u8>>) -> RowPage<Vec<u8>> {
        p.seal();
        RowPage::open(p.into_inner(), id(), 0).unwrap()
    }

    #[test]
    fn put_restores_a_tuple_in_exactly_its_slot() {
        let mut p = RowPage::init(vec![0u8; 4096], id(), 0);
        let a = p.insert(b"alpha", 0).unwrap();
        let b = p.insert(b"bravo", HAS_OLDER_VERSIONS).unwrap();
        let saved = p.tuple_bytes(a).unwrap().to_vec();
        assert_eq!(saved, tuple(0, b"alpha"));
        assert_eq!(
            p.tuple_bytes(b).unwrap(),
            tuple(HAS_OLDER_VERSIONS, b"bravo")
        );
        // Undo of a delete: the tuple goes back in its dead slot.
        assert!(p.delete(a));
        assert_eq!(p.tuple_bytes(a), None);
        p.put(a, &saved).unwrap();
        // Redo of an insert into the next new slot.
        p.put(2, &tuple(0, b"charlie")).unwrap();
        let p = reopened(p);
        assert_eq!(p.get(a).unwrap().body, b"alpha");
        assert_eq!(p.get(b).unwrap().body, b"bravo");
        assert_eq!(p.get(2).unwrap().body, b"charlie");
        assert_eq!(p.slot_count(), 3);
    }

    #[test]
    fn put_refuses_a_live_slot_a_gap_and_a_bad_tuple_leaving_the_page_unchanged() {
        let mut p = RowPage::init(vec![0u8; 4096], id(), 0);
        p.insert(b"alpha", 0).unwrap();
        let before = p.bytes().to_vec();
        assert_eq!(
            p.put(0, &tuple(0, b"x")),
            Err(PutError::Slot {
                slot: 0,
                slot_count: 1
            })
        );
        assert_eq!(
            p.put(2, &tuple(0, b"x")),
            Err(PutError::Slot {
                slot: 2,
                slot_count: 1
            })
        );
        let mut bad = tuple(0, b"x");
        bad[4] = 9;
        assert!(matches!(p.put(1, &bad), Err(PutError::Tuple(e)) if e.field == "body length"));
        assert!(
            matches!(p.put(1, &[0u8; 4]), Err(PutError::Tuple(e)) if e.field == "tuple length")
        );
        assert!(matches!(
            p.put(1, &tuple(0, &[7u8; 5000])),
            Err(PutError::Full(_))
        ));
        assert_eq!(p.bytes(), &before[..]);
    }

    #[test]
    fn replace_swaps_a_live_tuple_in_place_and_undoes_back() {
        let mut p = RowPage::init(vec![0u8; 4096], id(), 0);
        let a = p.insert(b"short", 0).unwrap();
        p.insert(b"other", 0).unwrap();
        let old = p.tuple_bytes(a).unwrap().to_vec();
        let new = tuple(HAS_OLDER_VERSIONS, &[5u8; 300]);
        p.replace(a, &new).unwrap();
        assert_eq!(p.tuple_bytes(a).unwrap(), &new[..]);
        p.replace(a, &old).unwrap();
        let p = reopened(p);
        assert_eq!(p.get(a).unwrap().body, b"short");
        assert_eq!(p.get(1).unwrap().body, b"other");
    }

    #[test]
    fn replace_uses_the_old_tuples_space_and_refuses_what_cannot_fit() {
        let mut p = RowPage::init(vec![0u8; 4096], id(), 0);
        // One tuple filling the page: a replace of the same size fits only by reusing its space.
        let room = 4096 - SLOTS_AT - SLOT_LEN - TUPLE_HEADER_LEN;
        let a = p.insert(&vec![1u8; room], 0).unwrap();
        assert_eq!(p.free_space(), 0);
        p.replace(a, &tuple(0, &vec![2u8; room])).unwrap();
        assert_eq!(p.get(a).unwrap().body[0], 2);
        let before = p.bytes().to_vec();
        assert!(matches!(
            p.replace(a, &tuple(0, &vec![3u8; room + 8])),
            Err(PutError::Full(_))
        ));
        assert!(matches!(
            p.replace(1, &tuple(0, b"x")),
            Err(PutError::Slot { slot: 1, .. })
        ));
        assert_eq!(p.bytes(), &before[..]);
    }

    #[test]
    fn check_tuple_reports_offsets_from_its_base() {
        let mut t = tuple(0, b"body");
        t[2] = 3;
        let e = check_tuple(&t, 1000).unwrap_err();
        assert_eq!((e.offset, e.field), (1002, "record version"));
        assert!(check_tuple(&tuple(HAS_OLDER_VERSIONS, b""), 0).is_ok());
    }
}
