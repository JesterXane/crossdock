//! The `CSR` page, `page-csr/1` (wiki: CrossDB-Storage-Format, "CSR pages"; DB 18 decisions 49, 56, 57, 232 to 234).
//!
//! One page of a property graph's adjacency index, for one edge table in one direction. It covers a run of
//! consecutive source UIDs in compressed sparse row form:
//!
//! | Bytes | Field |
//! | -- | -- |
//! | 72..80 | first source UID (`u64`) |
//! | 80..88 | first neighbour index (`u64`): where in the first source's whole list this page starts |
//! | 88..92 | source count `n` (`u32`, at least 1) |
//! | 92..96 | neighbour count `m` (`u32`) |
//! | 96..100 | edge table ID (`u32`) |
//! | 100 | direction (`u8`: 1 out, 2 in) |
//! | 101 | flags (`u8`; bit 0: the last source's list continues on another page) |
//! | 102..104 | reserved, zero |
//! | 104.. | `n + 1` `u32` offsets, zero padding to 8, then `m` neighbours of 16 bytes (target UID, edge UID) |

use std::ops::Range;

use crossdb_prims::format::{FormatError, Problem};

use crate::error::PageError;
use crate::header::{
    HEADER_LEN, PageHeader, PageId, PageType, fail, read_header, seal, set_lsn, u32_at, u64_at,
    write_header, zero,
};

/// Where the first source UID is.
pub const FIRST_SOURCE_AT: usize = HEADER_LEN;
/// Where the first neighbour index is.
pub const FIRST_INDEX_AT: usize = 80;
/// Where the source count is.
pub const SOURCE_COUNT_AT: usize = 88;
/// Where the neighbour count is.
pub const NEIGHBOUR_COUNT_AT: usize = 92;
/// Where the edge table ID is.
pub const EDGE_TABLE_AT: usize = 96;
/// Where the direction is.
pub const DIRECTION_AT: usize = 100;
/// Where the flags are.
pub const FLAGS_AT: usize = 101;
/// Where the offsets start.
pub const OFFSETS_AT: usize = 104;
/// The body's fixed part, before the offsets.
pub const FIXED_LEN: usize = OFFSETS_AT - HEADER_LEN;
/// One neighbour's length.
pub const NEIGHBOUR_LEN: usize = 16;
/// Flag bit 0: the last source's list continues on another page.
pub const CONTINUES: u8 = 1;

/// The size classes a `CSR` page may have: its edge table's node classes.
pub fn class_allowed(class: u8) -> bool {
    (12..=16).contains(&class)
}

fn align8(n: usize) -> usize {
    (n + 7) & !7
}

/// The body's length for `n` sources and `m` neighbours: `32 + align8(4(n + 1)) + 16m`.
pub fn body_len(n: usize, m: usize) -> usize {
    FIXED_LEN + align8(4 * (n + 1)) + NEIGHBOUR_LEN * m
}

/// Whether a body of `n` sources and `m` neighbours fits a page of size class `class`.
pub fn fits(class: u8, n: usize, m: usize) -> bool {
    HEADER_LEN + body_len(n, m) <= 1usize << class
}

/// The direction an adjacency index lists its edges in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Direction {
    /// Each edge is listed under its source node.
    Out = 1,
    /// Each edge is listed under its target node.
    In = 2,
}

impl Direction {
    pub fn from_u8(v: u8) -> Option<Direction> {
        match v {
            1 => Some(Direction::Out),
            2 => Some(Direction::In),
            _ => None,
        }
    }
}

/// A neighbour: the node at the edge's other end and the edge's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Neighbour {
    pub target: u64,
    pub edge: u64,
}

/// A `CSR` page's fixed fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CsrHead {
    pub first_source: u64,
    pub first_index: u64,
    pub edge_table: u32,
    pub direction: Direction,
    /// Whether the last source's list continues on another page.
    pub continues: bool,
}

/// A `CSR` page body as a WAL record carries it: bytes `72..72 + body_len(n, m)`. `lists[i]` is source
/// `first_source + i`'s neighbours on this page, sorted by (target, edge).
pub fn encode_body(head: &CsrHead, lists: &[Vec<Neighbour>]) -> Vec<u8> {
    let m: usize = lists.iter().map(Vec::len).sum();
    let n = lists.len();
    let mut b = Vec::with_capacity(body_len(n, m));
    b.extend_from_slice(&head.first_source.to_le_bytes());
    b.extend_from_slice(&head.first_index.to_le_bytes());
    b.extend_from_slice(&(n as u32).to_le_bytes());
    b.extend_from_slice(&(m as u32).to_le_bytes());
    b.extend_from_slice(&head.edge_table.to_le_bytes());
    b.push(head.direction as u8);
    b.push(if head.continues { CONTINUES } else { 0 });
    b.extend_from_slice(&[0, 0]);
    let mut at = 0u32;
    b.extend_from_slice(&at.to_le_bytes());
    for l in lists {
        at += l.len() as u32;
        b.extend_from_slice(&at.to_le_bytes());
    }
    b.resize(FIXED_LEN + align8(4 * (n + 1)), 0);
    for nb in lists.iter().flatten() {
        b.extend_from_slice(&nb.target.to_le_bytes());
        b.extend_from_slice(&nb.edge.to_le_bytes());
    }
    b
}

/// The `CSR` page over its bytes.
#[derive(Debug, Clone)]
pub struct CsrPage<B> {
    buf: B,
}

impl<B: AsRef<[u8]>> CsrPage<B> {
    /// Checks every rule of `page-csr/1` for page `expected`, read from byte `base` of its file.
    pub fn open(buf: B, expected: PageId, base: u64) -> Result<CsrPage<B>, PageError> {
        let header = read_header(buf.as_ref(), expected, base)?;
        if header.page_type != PageType::Csr {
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
        Ok(CsrPage { buf })
    }

    /// Wraps bytes already known to be a valid `CSR` page.
    pub fn trusted(buf: B) -> CsrPage<B> {
        CsrPage { buf }
    }

    pub fn bytes(&self) -> &[u8] {
        self.buf.as_ref()
    }

    pub fn into_inner(self) -> B {
        self.buf
    }

    pub fn id(&self) -> PageId {
        PageId::from_raw(u64_at(self.bytes(), 24)).expect("a checked page")
    }

    pub fn header(&self) -> PageHeader {
        PageHeader {
            page_type: PageType::Csr,
            lsn: u64_at(self.bytes(), 16),
            id: self.id(),
        }
    }

    pub fn head(&self) -> CsrHead {
        let b = self.bytes();
        CsrHead {
            first_source: u64_at(b, FIRST_SOURCE_AT),
            first_index: u64_at(b, FIRST_INDEX_AT),
            edge_table: u32_at(b, EDGE_TABLE_AT),
            direction: Direction::from_u8(b[DIRECTION_AT]).expect("a checked page"),
            continues: b[FLAGS_AT] & CONTINUES != 0,
        }
    }

    /// The number of sources the page covers.
    pub fn source_count(&self) -> u32 {
        u32_at(self.bytes(), SOURCE_COUNT_AT)
    }

    /// The number of neighbours on the page.
    pub fn neighbour_count(&self) -> u32 {
        u32_at(self.bytes(), NEIGHBOUR_COUNT_AT)
    }

    /// The last source UID the page covers.
    pub fn last_source(&self) -> u64 {
        u64_at(self.bytes(), FIRST_SOURCE_AT) + u64::from(self.source_count()) - 1
    }

    fn neighbours_at(&self) -> usize {
        OFFSETS_AT + align8(4 * (self.source_count() as usize + 1))
    }

    /// The neighbour positions of source `source` on this page, or `None` when the page does not cover it.
    pub fn range(&self, source: u64) -> Option<Range<usize>> {
        let first = u64_at(self.bytes(), FIRST_SOURCE_AT);
        let i = source.checked_sub(first)?;
        if i >= u64::from(self.source_count()) {
            return None;
        }
        let i = i as usize;
        let b = self.bytes();
        Some(u32_at(b, OFFSETS_AT + 4 * i) as usize..u32_at(b, OFFSETS_AT + 4 * (i + 1)) as usize)
    }

    /// Neighbour `k` of the page.
    pub fn neighbour(&self, k: usize) -> Neighbour {
        let at = self.neighbours_at() + NEIGHBOUR_LEN * k;
        Neighbour {
            target: u64_at(self.bytes(), at),
            edge: u64_at(self.bytes(), at + 8),
        }
    }

    /// Source `source`'s neighbours on this page, in (target, edge) order; empty when the page does not cover it.
    pub fn neighbours(&self, source: u64) -> impl Iterator<Item = Neighbour> + '_ {
        self.range(source)
            .unwrap_or(0..0)
            .map(move |k| self.neighbour(k))
    }

    /// Every source's list, in source order: what [`encode_body`] takes.
    pub fn lists(&self) -> Vec<Vec<Neighbour>> {
        let first = u64_at(self.bytes(), FIRST_SOURCE_AT);
        (0..u64::from(self.source_count()))
            .map(|i| self.neighbours(first + i).collect())
            .collect()
    }

    /// Bytes `72..72 + body_len(n, m)`: what a format or replace record carries.
    pub fn body(&self) -> &[u8] {
        let len = body_len(
            self.source_count() as usize,
            self.neighbour_count() as usize,
        );
        &self.bytes()[HEADER_LEN..HEADER_LEN + len]
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> CsrPage<B> {
    /// Makes `buf` page `id` with page LSN `lsn` and body `body` ([`encode_body`]), which [`check_record_body`] has
    /// accepted for `id`. The checksum is left for [`CsrPage::seal`].
    pub fn init(mut buf: B, id: PageId, lsn: u64, body: &[u8]) -> CsrPage<B> {
        let b = buf.as_mut();
        assert_eq!(b.len(), id.size(), "page length");
        b.fill(0);
        write_header(b, PageType::Csr, id, lsn);
        b[HEADER_LEN..HEADER_LEN + body.len()].copy_from_slice(body);
        CsrPage { buf }
    }

    /// Replaces the body, which must be `old` ([`CsrPage::body`]), with `new`.
    pub fn replace_body(&mut self, old: &[u8], new: &[u8]) -> Result<(), String> {
        if self.body() != old {
            return Err("the CSR page does not hold the record's old body".into());
        }
        let b = self.buf.as_mut();
        b[HEADER_LEN..].fill(0);
        b[HEADER_LEN..HEADER_LEN + new.len()].copy_from_slice(new);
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

/// Checks a body a WAL record carries for page `id`. Returns the problem's offset within the body and its field.
pub fn check_record_body(body: &[u8], id: PageId) -> Result<(), (usize, &'static str)> {
    if body.len() < FIXED_LEN + 4 {
        return Err((0, "CSR body"));
    }
    let n = u32_at(body, SOURCE_COUNT_AT - HEADER_LEN) as usize;
    let m = u32_at(body, NEIGHBOUR_COUNT_AT - HEADER_LEN) as usize;
    if n == 0 {
        return Err((SOURCE_COUNT_AT - HEADER_LEN, "source count"));
    }
    if !class_allowed(id.class()) {
        return Err((0, "page ID"));
    }
    if !fits(id.class(), n, m) || body.len() != body_len(n, m) {
        return Err((NEIGHBOUR_COUNT_AT - HEADER_LEN, "CSR body length"));
    }
    let mut page = vec![0u8; HEADER_LEN];
    page.extend_from_slice(body);
    check_fields(&page, id).map_err(|(at, f)| (at.saturating_sub(HEADER_LEN), f))
}

/// Checks the body of `page` (at least its body's bytes) for page `id`; returns the problem's offset and field.
fn check_fields(page: &[u8], id: PageId) -> Result<(), (usize, &'static str)> {
    if !class_allowed(id.class()) {
        return Err((24, "page ID"));
    }
    let n = u32_at(page, SOURCE_COUNT_AT) as usize;
    let m = u32_at(page, NEIGHBOUR_COUNT_AT) as usize;
    if n == 0 {
        return Err((SOURCE_COUNT_AT, "source count"));
    }
    let first = u64_at(page, FIRST_SOURCE_AT);
    if first.checked_add(n as u64 - 1).is_none() {
        return Err((SOURCE_COUNT_AT, "source count"));
    }
    if !fits(id.class(), n, m) {
        return Err((NEIGHBOUR_COUNT_AT, "neighbour count"));
    }
    if Direction::from_u8(page[DIRECTION_AT]).is_none() {
        return Err((DIRECTION_AT, "direction"));
    }
    if page[FLAGS_AT] & !CONTINUES != 0 {
        return Err((FLAGS_AT, "flags"));
    }
    if page[102] != 0 || page[103] != 0 {
        return Err((102, "reserved"));
    }
    let offset = |i: usize| u32_at(page, OFFSETS_AT + 4 * i) as usize;
    if offset(0) != 0 {
        return Err((OFFSETS_AT, "offsets"));
    }
    for i in 0..n {
        if offset(i + 1) < offset(i) {
            return Err((OFFSETS_AT + 4 * (i + 1), "offsets"));
        }
    }
    if offset(n) != m {
        return Err((OFFSETS_AT + 4 * n, "offsets"));
    }
    if page[FLAGS_AT] & CONTINUES != 0 && offset(n) == offset(n - 1) {
        return Err((FLAGS_AT, "flags"));
    }
    let pad_from = OFFSETS_AT + 4 * (n + 1);
    let base = OFFSETS_AT + align8(4 * (n + 1));
    if let Some(k) = page[pad_from..base].iter().position(|&x| x != 0) {
        return Err((pad_from + k, "offsets padding"));
    }
    let nb = |k: usize| {
        let at = base + NEIGHBOUR_LEN * k;
        (u64_at(page, at), u64_at(page, at + 8))
    };
    for i in 0..n {
        for k in offset(i) + 1..offset(i + 1) {
            if nb(k) <= nb(k - 1) {
                return Err((base + NEIGHBOUR_LEN * k, "neighbour order"));
            }
        }
    }
    Ok(())
}

/// Checks the `CSR` body of a page whose common header has passed. `page` is exactly the page.
fn check_body(page: &[u8], id: PageId, base: u64) -> Result<(), FormatError> {
    check_fields(page, id).map_err(|(at, field)| {
        fail(
            base,
            at,
            field,
            Problem::NotAllowed {
                value: u64::from(page[at]),
            },
        )
    })?;
    let n = u32_at(page, SOURCE_COUNT_AT) as usize;
    let m = u32_at(page, NEIGHBOUR_COUNT_AT) as usize;
    zero(
        page,
        HEADER_LEN + body_len(n, m),
        page.len(),
        base,
        "after the neighbours",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(i: u64) -> PageId {
        PageId::new(12, i).unwrap()
    }

    fn nb(target: u64, edge: u64) -> Neighbour {
        Neighbour { target, edge }
    }

    fn head(continues: bool) -> CsrHead {
        CsrHead {
            first_source: 100,
            first_index: 0,
            edge_table: 7,
            direction: Direction::Out,
            continues,
        }
    }

    fn page(at: PageId, h: CsrHead, lists: &[Vec<Neighbour>]) -> Vec<u8> {
        let mut buf = vec![0u8; at.size()];
        let body = encode_body(&h, lists);
        check_record_body(&body, at).unwrap();
        let mut p = CsrPage::init(&mut buf, at, 9, &body);
        p.seal();
        buf
    }

    fn reject(buf: &[u8], at: PageId) -> (u64, &'static str) {
        match CsrPage::open(buf, at, 0) {
            Err(PageError::Format { error, .. }) => (error.offset, error.field),
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn a_page_round_trips_its_lists() {
        let lists = vec![
            vec![nb(5, 50), nb(5, 51), nb(9, 52)],
            vec![],
            vec![nb(1, 60)],
        ];
        let buf = page(id(3), head(false), &lists);
        let p = CsrPage::open(&buf[..], id(3), 0).unwrap();
        assert_eq!(p.head(), head(false));
        assert_eq!(p.source_count(), 3);
        assert_eq!(p.neighbour_count(), 4);
        assert_eq!(p.last_source(), 102);
        assert_eq!(p.lists(), lists);
        assert_eq!(p.neighbours(100).count(), 3);
        assert_eq!(p.neighbours(101).count(), 0);
        assert_eq!(p.neighbours(102).collect::<Vec<_>>(), vec![nb(1, 60)]);
        assert_eq!(p.range(99), None);
        assert_eq!(p.range(103), None);
        assert_eq!(p.body(), &encode_body(&head(false), &lists)[..]);
        assert_eq!(body_len(3, 4), 32 + 16 + 64);
    }

    #[test]
    fn replace_body_checks_the_old_body() {
        let a = vec![vec![nb(1, 1)]];
        let b = vec![vec![nb(1, 1), nb(2, 2)], vec![nb(3, 3)]];
        let mut buf = page(id(4), head(false), &a);
        let mut p = CsrPage::trusted(&mut buf[..]);
        assert!(
            p.replace_body(
                &encode_body(&head(false), &b),
                &encode_body(&head(false), &a)
            )
            .is_err()
        );
        p.replace_body(
            &encode_body(&head(false), &a),
            &encode_body(&head(false), &b),
        )
        .unwrap();
        p.seal();
        assert_eq!(CsrPage::open(&buf[..], id(4), 0).unwrap().lists(), b);
        // Shrinking leaves zeros after the body.
        let mut p = CsrPage::trusted(&mut buf[..]);
        p.replace_body(
            &encode_body(&head(false), &b),
            &encode_body(&head(false), &a),
        )
        .unwrap();
        p.seal();
        assert_eq!(CsrPage::open(&buf[..], id(4), 0).unwrap().lists(), a);
    }

    #[test]
    fn a_full_page_fits_and_one_more_neighbour_does_not() {
        // 4096 − 72 − 32 − 8 = 3984 bytes: 249 neighbours for one source.
        assert!(fits(12, 1, 249));
        assert!(!fits(12, 1, 250));
        let lists = vec![(0..249).map(|k| nb(k, k)).collect::<Vec<_>>()];
        let buf = page(id(5), head(true), &lists);
        assert!(CsrPage::open(&buf[..], id(5), 0).unwrap().head().continues);
    }

    #[test]
    fn every_rule_is_checked_with_its_offset_and_field() {
        let lists = vec![vec![nb(5, 50), nb(9, 52)], vec![nb(1, 60)]];
        let me = id(6);
        let good = page(me, head(false), &lists);
        let edit = |at: usize, v: &[u8]| {
            let mut b = good.clone();
            b[at..at + v.len()].copy_from_slice(v);
            seal(&mut b);
            b
        };
        assert_eq!(
            reject(&edit(88, &0u32.to_le_bytes()), me),
            (88, "source count")
        );
        assert_eq!(
            reject(&edit(72, &u64::MAX.to_le_bytes()), me),
            (88, "source count")
        );
        assert_eq!(
            reject(&edit(92, &1000u32.to_le_bytes()), me),
            (92, "neighbour count")
        );
        assert_eq!(reject(&edit(100, &[3]), me), (100, "direction"));
        assert_eq!(reject(&edit(101, &[2]), me), (101, "flags"));
        assert_eq!(reject(&edit(102, &[1]), me), (102, "reserved"));
        assert_eq!(
            reject(&edit(104, &1u32.to_le_bytes()), me),
            (104, "offsets")
        );
        // Offsets that fall.
        assert_eq!(
            reject(&edit(108, &4u32.to_le_bytes()), me),
            (112, "offsets")
        );
        // The last offset is not the neighbour count.
        assert_eq!(reject(&edit(92, &4u32.to_le_bytes()), me), (112, "offsets"));
        // Neighbours out of order within a source: 10 before 9.
        assert_eq!(
            reject(&edit(120, &10u64.to_le_bytes()), me),
            (136, "neighbour order")
        );
        // Order is per source: the second source may start below the first's last target.
        assert!(CsrPage::open(&good[..], me, 0).is_ok());
        // A continuing page whose last source has no neighbour on it.
        let empty_last = page(me, head(false), &[vec![nb(1, 1)], vec![]]);
        let mut cont = empty_last.clone();
        cont[101] = 1;
        seal(&mut cont);
        assert_eq!(reject(&cont, me), (101, "flags"));
        // Bytes after the body.
        let end = HEADER_LEN + body_len(2, 3);
        assert_eq!(
            reject(&edit(end, &[1]), me),
            (end as u64, "after the neighbours")
        );
        // Record bodies: exact length and class.
        let body = encode_body(&head(false), &lists);
        let mut long = body.clone();
        long.push(0);
        assert!(check_record_body(&long, me).is_err());
        assert!(check_record_body(&body, PageId::new(17, 1).unwrap()).is_err());
    }
}
