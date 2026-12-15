//! Adjacency indexes (wiki: CrossDB-Storage-Format, "CSR pages"; DB 18 decisions 49, 56, 57 and 232 to 234): a
//! property graph's edges of one edge table in one direction, as `CSR` pages found through a directory B+tree, plus
//! a delta B+tree of the edges inserted and deleted since the pages were last rebuilt.
//!
//! An expand reads a source's CSR list and merges it with its delta entries, so every change is visible at once,
//! within its own transaction too. A rebuild writes a region's lists, delta merged in, as new pages and drops the
//! merged delta entries.

use std::collections::BTreeMap;
use std::ops::Bound;

use crossdb_page::btree::{ADJACENCY_DELTA_KEY_LEN, ADJACENCY_DIRECTORY_KEY_LEN};
use crossdb_page::csr::{
    self, CsrHead, CsrPage, Direction as CsrDirection, NEIGHBOUR_LEN, Neighbour, OFFSETS_AT,
    class_allowed, encode_body,
};
use crossdb_page::{PageId, PageType};
use crossdb_wal::CsrOp;

use crate::alloc::{allocate, free as free_page};
use crate::directory::{Object, ObjectDirectory, ObjectKind};
use crate::error::AccessError;
use crate::pages::{Pages, PagesMut};
use crate::scan::Direction;
use crate::tree::Btree;

/// A delta entry's change: the edge was inserted.
pub const INSERTED: u8 = 1;
/// A delta entry's change: the edge was deleted.
pub const DELETED: u8 = 2;

/// The most empty source ranges a page carries between two sources before a new page starts: each costs 4 bytes,
/// and a run of more than this many absent UIDs is cheaper as a page boundary.
pub const MAX_GAP: u64 = 64;

fn delta_key(source: u64, n: Neighbour) -> [u8; ADJACENCY_DELTA_KEY_LEN] {
    let mut k = [0u8; ADJACENCY_DELTA_KEY_LEN];
    k[..8].copy_from_slice(&source.to_be_bytes());
    k[8..16].copy_from_slice(&n.target.to_be_bytes());
    k[16..].copy_from_slice(&n.edge.to_be_bytes());
    k
}

fn directory_key(source: u64, index: u64) -> [u8; ADJACENCY_DIRECTORY_KEY_LEN] {
    let mut k = [0u8; ADJACENCY_DIRECTORY_KEY_LEN];
    k[..8].copy_from_slice(&source.to_be_bytes());
    k[8..].copy_from_slice(&index.to_be_bytes());
    k
}

fn be(b: &[u8]) -> u64 {
    u64::from_be_bytes(b.try_into().expect("8 bytes"))
}

/// The most neighbours a page of class `class` holds beside `n` sources.
fn room(class: u8, n: usize) -> usize {
    let used = OFFSETS_AT + ((4 * (n + 1) + 7) & !7);
    ((1usize << class).saturating_sub(used)) / NEIGHBOUR_LEN
}

/// What a rebuild did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rebuilt {
    /// The first and last source UIDs of the rebuilt region; `None` when there was nothing to rebuild.
    pub sources: Option<(u64, u64)>,
    pub pages_written: u64,
    pub pages_freed: u64,
    /// The delta entries merged into the pages.
    pub delta_merged: u64,
    /// The neighbours the region's new pages hold.
    pub neighbours: u64,
}

/// One CSR page as the directory names it.
#[derive(Debug, Clone, Copy)]
struct Placed {
    key: [u8; ADJACENCY_DIRECTORY_KEY_LEN],
    page: PageId,
    first: u64,
    last: u64,
    continues: bool,
    neighbours: u64,
}

/// An adjacency index: one edge table in one direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Adjacency {
    directory: Btree,
    delta: Btree,
    edge_table: u32,
    direction: CsrDirection,
}

impl Adjacency {
    /// Creates an empty adjacency index whose pages and nodes have size class `class` (12 to 16), and records its
    /// directory (object kind 6) and delta (object kind 5) in the object directory. Returns the index and the two
    /// object IDs, directory first.
    pub fn create<W: PagesMut>(
        w: &mut W,
        class: u8,
        edge_table: u32,
        direction: CsrDirection,
    ) -> Result<(Adjacency, u64, u64), AccessError> {
        if !class_allowed(class) {
            return Err(AccessError::Invalid {
                what: format!("an adjacency index cannot use size class {class}"),
            });
        }
        let (dir_id, dir) = ObjectDirectory::create(w, ObjectKind::AdjacencyDirectory, class)?;
        let (delta_id, delta) = ObjectDirectory::create(w, ObjectKind::AdjacencyDelta, class)?;
        Ok((
            Adjacency::open(dir, delta, edge_table, direction)?,
            dir_id,
            delta_id,
        ))
    }

    /// The adjacency index over its two recorded objects.
    pub fn open(
        directory: Object,
        delta: Object,
        edge_table: u32,
        direction: CsrDirection,
    ) -> Result<Adjacency, AccessError> {
        if directory.kind != ObjectKind::AdjacencyDirectory
            || delta.kind != ObjectKind::AdjacencyDelta
            || directory.root.class() != delta.root.class()
        {
            return Err(AccessError::Invalid {
                what: "an adjacency index needs a directory and a delta of one size class".into(),
            });
        }
        Ok(Adjacency {
            directory: directory.tree(),
            delta: delta.tree(),
            edge_table,
            direction,
        })
    }

    pub fn class(&self) -> u8 {
        self.directory.class()
    }

    pub fn edge_table(&self) -> u32 {
        self.edge_table
    }

    pub fn direction(&self) -> CsrDirection {
        self.direction
    }

    pub fn directory(&self) -> Btree {
        self.directory
    }

    pub fn delta(&self) -> Btree {
        self.delta
    }

    /// Reads CSR page `id`, checking it is one of this index's pages.
    fn page<P: Pages>(&self, p: &P, id: PageId) -> Result<Vec<u8>, AccessError> {
        let bytes = p.page(id)?.ok_or_else(|| {
            AccessError::corrupt(id, "an adjacency directory names a missing page")
        })?;
        if id.class() != self.class() || bytes[8..10] != (PageType::Csr as u16).to_le_bytes() {
            return Err(AccessError::corrupt(
                id,
                "an adjacency directory names a page that is not one of its CSR pages",
            ));
        }
        let head = CsrPage::trusted(&bytes[..]).head();
        if head.edge_table != self.edge_table || head.direction != self.direction {
            return Err(AccessError::corrupt(
                id,
                "a CSR page belongs to another adjacency index",
            ));
        }
        Ok(bytes.to_vec())
    }

    fn placed<P: Pages>(&self, p: &P, key: &[u8], value: &[u8]) -> Result<Placed, AccessError> {
        let root = self.directory.root();
        let page = value
            .try_into()
            .ok()
            .map(u64::from_le_bytes)
            .and_then(PageId::from_raw)
            .ok_or_else(|| {
                AccessError::corrupt(root, "an adjacency directory value is not a page ID")
            })?;
        let key: [u8; ADJACENCY_DIRECTORY_KEY_LEN] = key.try_into().map_err(|_| {
            AccessError::corrupt(root, "an adjacency directory key is not 16 bytes")
        })?;
        let bytes = self.page(p, page)?;
        let c = CsrPage::trusted(&bytes[..]);
        let h = c.head();
        if directory_key(h.first_source, h.first_index) != key {
            return Err(AccessError::corrupt(
                page,
                "a CSR page does not start where its directory key says",
            ));
        }
        Ok(Placed {
            key,
            page,
            first: h.first_source,
            last: c.last_source(),
            continues: h.continues,
            neighbours: c.neighbour_count() as u64,
        })
    }

    /// The directory entry at or before `key`.
    fn at_or_before<P: Pages>(&self, p: &P, key: &[u8]) -> Result<Option<Placed>, AccessError> {
        let mut s = self.directory.scan(
            p,
            Bound::Unbounded,
            Bound::Included(key),
            Direction::Backward,
        )?;
        match s.next() {
            Some(item) => {
                let (k, v) = item?;
                Ok(Some(self.placed(p, &k, &v)?))
            }
            None => Ok(None),
        }
    }

    /// The directory entry after `key`.
    fn after<P: Pages>(&self, p: &P, key: &[u8]) -> Result<Option<Placed>, AccessError> {
        let mut s = self.directory.scan(
            p,
            Bound::Excluded(key),
            Bound::Unbounded,
            Direction::Forward,
        )?;
        match s.next() {
            Some(item) => {
                let (k, v) = item?;
                Ok(Some(self.placed(p, &k, &v)?))
            }
            None => Ok(None),
        }
    }

    /// Source `source`'s neighbours in the CSR pages, in (target, edge) order, delta not applied.
    pub fn csr_neighbours<P: Pages>(
        &self,
        p: &P,
        source: u64,
    ) -> Result<Vec<Neighbour>, AccessError> {
        let mut out = Vec::new();
        let Some(mut at) = self.at_or_before(p, &directory_key(source, 0))? else {
            return Ok(out);
        };
        if at.last < source {
            return Ok(out);
        }
        loop {
            let bytes = self.page(p, at.page)?;
            let c = CsrPage::trusted(&bytes[..]);
            if c.head().first_source == source && c.head().first_index != out.len() as u64 {
                return Err(AccessError::corrupt(
                    at.page,
                    "a CSR page does not continue its source's list",
                ));
            }
            out.extend(c.neighbours(source));
            if !(at.continues && at.last == source) {
                return Ok(out);
            }
            at = self
                .after(p, &at.key)?
                .ok_or_else(|| AccessError::corrupt(at.page, "a CSR page continues on no page"))?;
            if at.first != source {
                return Err(AccessError::corrupt(
                    at.page,
                    "a CSR page continues on a page of another source",
                ));
            }
        }
    }

    /// Source `source`'s delta entries, in (target, edge) order, each with its change.
    pub fn delta_entries<P: Pages>(
        &self,
        p: &P,
        source: u64,
    ) -> Result<Vec<(Neighbour, u8)>, AccessError> {
        let lo = delta_key(source, Neighbour { target: 0, edge: 0 });
        let hi = delta_key(
            source,
            Neighbour {
                target: u64::MAX,
                edge: u64::MAX,
            },
        );
        self.delta_range(p, &lo, &hi)
            .map(|v| v.into_iter().map(|(_, n, c)| (n, c)).collect())
    }

    /// The delta entries from key `lo` to key `hi`, both included: (source, neighbour, change).
    fn delta_range<P: Pages>(
        &self,
        p: &P,
        lo: &[u8],
        hi: &[u8],
    ) -> Result<Vec<(u64, Neighbour, u8)>, AccessError> {
        let mut out = Vec::new();
        for item in self.delta.scan(
            p,
            Bound::Included(lo),
            Bound::Included(hi),
            Direction::Forward,
        )? {
            let (k, v) = item?;
            out.push((
                be(&k[..8]),
                Neighbour {
                    target: be(&k[8..16]),
                    edge: be(&k[16..24]),
                },
                v[0],
            ));
        }
        Ok(out)
    }

    /// Source `source`'s neighbours, in (target, edge) order: its CSR list merged with its delta (decision 49).
    pub fn neighbours<P: Pages>(&self, p: &P, source: u64) -> Result<Vec<Neighbour>, AccessError> {
        let csr = self.csr_neighbours(p, source)?;
        let delta = self.delta_entries(p, source)?;
        Ok(merge(&csr, &delta))
    }

    /// Records that edge `n` now joins `source`, in `w`'s transaction. An edge the CSR pages hold and the delta
    /// deletes has its deletion removed; any other edge gets an insertion. Refused when the edge is already there.
    pub fn insert<W: PagesMut>(
        &self,
        w: &mut W,
        source: u64,
        n: Neighbour,
    ) -> Result<(), AccessError> {
        let key = delta_key(source, n);
        let in_csr = self.csr_neighbours(w, source)?.binary_search(&n).is_ok();
        match self.delta.get(w, &key)?.map(|v| v[0]) {
            Some(DELETED) if in_csr => {
                self.delta.delete(w, &key)?;
                Ok(())
            }
            None if !in_csr => self.delta.insert(w, &key, &change(INSERTED)),
            _ => Err(AccessError::Duplicate { key: key.to_vec() }),
        }
    }

    /// Records that edge `n` no longer joins `source`, in `w`'s transaction. An edge only the delta inserted has its
    /// insertion removed; an edge the CSR pages hold gets a deletion. Returns whether the edge was there.
    pub fn delete<W: PagesMut>(
        &self,
        w: &mut W,
        source: u64,
        n: Neighbour,
    ) -> Result<bool, AccessError> {
        let key = delta_key(source, n);
        let in_csr = self.csr_neighbours(w, source)?.binary_search(&n).is_ok();
        match self.delta.get(w, &key)?.map(|v| v[0]) {
            Some(INSERTED) => {
                self.delta.delete(w, &key)?;
                Ok(true)
            }
            None if in_csr => {
                self.delta.insert(w, &key, &change(DELETED))?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// The number of delta entries.
    pub fn delta_len<P: Pages>(&self, p: &P) -> Result<u64, AccessError> {
        let mut n = 0;
        for item in self
            .delta
            .scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)?
        {
            item?;
            n += 1;
        }
        Ok(n)
    }

    /// The regions whose delta holds at least `threshold` entries, as (first source, last source): each region is
    /// one CSR page's sources, or the sources between two pages.
    pub fn regions_over<P: Pages>(
        &self,
        p: &P,
        threshold: u64,
    ) -> Result<Vec<(u64, u64)>, AccessError> {
        let mut counts: BTreeMap<(u64, u64), u64> = BTreeMap::new();
        let mut last_region: Option<(u64, u64)> = None;
        for item in self
            .delta
            .scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)?
        {
            let (k, _) = item?;
            let source = be(&k[..8]);
            let region = match last_region {
                Some(r) if r.0 <= source && source <= r.1 => r,
                _ => self.region_of(p, source)?,
            };
            last_region = Some(region);
            *counts.entry(region).or_default() += 1;
        }
        Ok(counts
            .into_iter()
            .filter(|&(_, c)| c >= threshold.max(1))
            .map(|(r, _)| r)
            .collect())
    }

    /// The regions due for a rebuild (decision 239): those whose delta entries reach `ratio` of the neighbours their
    /// CSR pages hold, and at least `min`, as (first source, last source). A region between two pages holds no
    /// neighbours, so it is due at `min`.
    pub fn regions_due<P: Pages>(
        &self,
        p: &P,
        ratio: f64,
        min: u64,
    ) -> Result<Vec<(u64, u64)>, AccessError> {
        let mut out = Vec::new();
        for (lo, hi) in self.regions_over(p, min.max(1))? {
            let count = self.delta_in(p, lo, hi)?;
            let held = self.region_neighbours(p, lo, hi)?;
            if count as f64 >= ratio * held as f64 {
                out.push((lo, hi));
            }
        }
        Ok(out)
    }

    /// The delta entries of sources `lo` to `hi`.
    fn delta_in<P: Pages>(&self, p: &P, lo: u64, hi: u64) -> Result<u64, AccessError> {
        let low = delta_key(lo, Neighbour { target: 0, edge: 0 });
        let high = delta_key(
            hi,
            Neighbour {
                target: u64::MAX,
                edge: u64::MAX,
            },
        );
        let mut n = 0;
        for item in self.delta.scan(
            p,
            Bound::Included(&low[..]),
            Bound::Included(&high[..]),
            Direction::Forward,
        )? {
            item?;
            n += 1;
        }
        Ok(n)
    }

    /// The neighbours the CSR pages of sources `lo` to `hi` hold.
    fn region_neighbours<P: Pages>(&self, p: &P, lo: u64, hi: u64) -> Result<u64, AccessError> {
        let mut total = 0;
        let mut cursor = match self.at_or_before(p, &directory_key(lo, 0))? {
            Some(b) if b.last >= lo => {
                total += b.neighbours;
                b.key.to_vec()
            }
            _ => directory_key(lo, 0).to_vec(),
        };
        while let Some(a) = self.after(p, &cursor)? {
            if a.first > hi {
                break;
            }
            total += a.neighbours;
            cursor = a.key.to_vec();
        }
        Ok(total)
    }

    /// The region `source` falls in: the sources of the CSR page that covers it, or the gap between two pages.
    fn region_of<P: Pages>(&self, p: &P, source: u64) -> Result<(u64, u64), AccessError> {
        let before = self.at_or_before(p, &directory_key(source, 0))?;
        if let Some(b) = before
            && b.last >= source
        {
            return Ok((b.first, b.last));
        }
        let lo = before.map_or(0, |b| b.last + 1);
        let hi = match self.after(p, &directory_key(source, u64::MAX))? {
            Some(a) => a.first - 1,
            None => u64::MAX,
        };
        Ok((lo, hi))
    }

    /// Rebuilds the CSR pages of sources `lo` to `hi` (widened to whole pages) with their delta merged in, in `w`'s
    /// transaction: new pages are formatted, the old ones freed and their directory entries replaced, and the merged
    /// delta entries removed (decision 49; the scheduler runs it as a system transaction).
    pub fn rebuild_range<W: PagesMut>(
        &self,
        w: &mut W,
        lo: u64,
        hi: u64,
    ) -> Result<Rebuilt, AccessError> {
        if lo > hi {
            return Ok(Rebuilt::default());
        }
        // The old pages that overlap [lo, hi], widened to whole lists.
        let mut old: Vec<Placed> = Vec::new();
        if let Some(b) = self.at_or_before(w, &directory_key(lo, 0))?
            && b.last >= lo
        {
            old.push(b);
        }
        let mut cursor = old
            .first()
            .map_or(directory_key(lo, 0).to_vec(), |b| b.key.to_vec());
        let high_key = directory_key(hi, u64::MAX);
        while let Some(a) = self.after(w, &cursor)? {
            if a.key[..] > high_key[..] && !old.last().is_some_and(|l| l.continues) {
                break;
            }
            cursor = a.key.to_vec();
            old.push(a);
        }
        // A first page that continues a list from an earlier page brings that list's earlier pages.
        while let Some(f) = old.first().copied() {
            if be(&f.key[8..]) == 0 {
                break;
            }
            let prev = self
                .at_or_before(w, &directory_key(f.first, be(&f.key[8..]) - 1))?
                .ok_or_else(|| {
                    AccessError::corrupt(f.page, "a continued list has no first page")
                })?;
            old.insert(0, prev);
        }
        let lo = old.first().map_or(lo, |f| f.first.min(lo));
        let hi = old.last().map_or(hi, |l| l.last.max(hi));
        // The region's lists: CSR pages in order, then the delta merged in.
        let mut lists: BTreeMap<u64, Vec<Neighbour>> = BTreeMap::new();
        for o in &old {
            let bytes = self.page(w, o.page)?;
            let c = CsrPage::trusted(&bytes[..]);
            for (i, l) in c.lists().into_iter().enumerate() {
                if !l.is_empty() {
                    lists.entry(o.first + i as u64).or_default().extend(l);
                }
            }
        }
        let zero = Neighbour { target: 0, edge: 0 };
        let max = Neighbour {
            target: u64::MAX,
            edge: u64::MAX,
        };
        let delta = self.delta_range(w, &delta_key(lo, zero), &delta_key(hi, max))?;
        let mut by_source: BTreeMap<u64, Vec<(Neighbour, u8)>> = BTreeMap::new();
        for &(s, n, c) in &delta {
            by_source.entry(s).or_default().push((n, c));
        }
        for (s, d) in by_source {
            let merged = merge(lists.get(&s).map_or(&[][..], Vec::as_slice), &d);
            lists.insert(s, merged);
        }
        lists.retain(|_, l| !l.is_empty());
        // Drop the old pages and the merged delta entries, then write the new pages.
        for o in &old {
            self.directory.delete(w, &o.key)?;
            free_page(w, o.page)?;
        }
        for &(s, n, _) in &delta {
            self.delta.delete(w, &delta_key(s, n))?;
        }
        let pages = pack(self.class(), &lists);
        let neighbours = lists.values().map(|l| l.len() as u64).sum();
        for (head, page_lists) in &pages {
            let id = allocate(w, self.class())?;
            let head = CsrHead {
                edge_table: self.edge_table,
                direction: self.direction,
                ..*head
            };
            w.apply(
                id,
                0,
                CsrOp::Format {
                    body: encode_body(&head, page_lists),
                },
            )?;
            self.directory.insert(
                w,
                &directory_key(head.first_source, head.first_index),
                &id.raw().to_le_bytes(),
            )?;
        }
        Ok(Rebuilt {
            sources: Some((lo, hi)),
            pages_written: pages.len() as u64,
            pages_freed: old.len() as u64,
            delta_merged: delta.len() as u64,
            neighbours,
        })
    }

    /// Rebuilds every page: [`Adjacency::rebuild_range`] over every source.
    pub fn rebuild<W: PagesMut>(&self, w: &mut W) -> Result<Rebuilt, AccessError> {
        self.rebuild_range(w, 0, u64::MAX)
    }

    /// Every CSR page, in directory order.
    pub fn pages<P: Pages>(&self, p: &P) -> Result<Vec<PageId>, AccessError> {
        let mut out = Vec::new();
        for item in
            self.directory
                .scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)?
        {
            let (k, v) = item?;
            out.push(self.placed(p, &k, &v)?.page);
        }
        Ok(out)
    }

    /// Frees every page of the index (CSR pages, directory and delta), in `w`'s transaction. The objects are the
    /// caller's to remove. Returns the number of pages freed.
    pub fn free_pages<W: PagesMut>(&self, w: &mut W) -> Result<u64, AccessError> {
        let pages = self.pages(w)?;
        for &id in &pages {
            free_page(w, id)?;
        }
        Ok(pages.len() as u64 + self.directory.free_pages(w)? + self.delta.free_pages(w)?)
    }
}

fn change(c: u8) -> [u8; 8] {
    [c, 0, 0, 0, 0, 0, 0, 0]
}

/// A CSR list merged with delta entries, both in (target, edge) order: deleted entries removed, inserted ones added.
pub fn merge(csr: &[Neighbour], delta: &[(Neighbour, u8)]) -> Vec<Neighbour> {
    let mut out = Vec::with_capacity(csr.len() + delta.len());
    let (mut i, mut j) = (0, 0);
    while i < csr.len() || j < delta.len() {
        match (csr.get(i), delta.get(j)) {
            (Some(c), Some(&(d, k))) if *c == d => {
                if k == INSERTED {
                    out.push(d);
                }
                i += 1;
                j += 1;
            }
            (Some(c), Some(&(d, _))) if *c < d => {
                out.push(*c);
                i += 1;
            }
            (Some(c), None) => {
                out.push(*c);
                i += 1;
            }
            (_, Some(&(d, k))) => {
                if k == INSERTED {
                    out.push(d);
                }
                j += 1;
            }
            (None, None) => unreachable!(),
        }
    }
    out
}

/// Packs sources' lists, in source order, into page bodies of size class `class`: each page covers a run of sources
/// with at most [`MAX_GAP`] absent UIDs between two listed ones, and a list too long for one page continues on the
/// next. Returns each page's head (edge table and direction left for the caller) and lists.
pub fn pack(
    class: u8,
    lists: &BTreeMap<u64, Vec<Neighbour>>,
) -> Vec<(CsrHead, Vec<Vec<Neighbour>>)> {
    let mut pages = Vec::new();
    let mut cur: Option<(CsrHead, Vec<Vec<Neighbour>>)> = None;
    let flush = |cur: &mut Option<(CsrHead, Vec<Vec<Neighbour>>)>,
                 pages: &mut Vec<(CsrHead, Vec<Vec<Neighbour>>)>,
                 continues: bool| {
        if let Some((mut h, l)) = cur.take() {
            h.continues = continues;
            pages.push((h, l));
        }
    };
    for (&source, list) in lists {
        let mut done = 0usize;
        while done < list.len() {
            let (gap, n, m) = match &cur {
                Some((h, l)) => {
                    let next = h.first_source + l.len() as u64;
                    let gap = source - next;
                    let m: usize = l.iter().map(Vec::len).sum();
                    (gap, l.len(), m)
                }
                None => (0, 0, 0),
            };
            if cur.is_some() {
                let sources = n + gap as usize + 1;
                let fits_some = gap <= MAX_GAP && room(class, sources) > m;
                if !fits_some {
                    flush(&mut cur, &mut pages, false);
                    continue;
                }
                let take = (room(class, sources) - m).min(list.len() - done);
                let (_, l) = cur.as_mut().expect("a page");
                l.extend(std::iter::repeat_n(Vec::new(), gap as usize));
                l.push(list[done..done + take].to_vec());
                done += take;
            } else {
                let take = room(class, 1).min(list.len() - done);
                cur = Some((
                    CsrHead {
                        first_source: source,
                        first_index: done as u64,
                        edge_table: 0,
                        direction: CsrDirection::Out,
                        continues: false,
                    },
                    vec![list[done..done + take].to_vec()],
                ));
                done += take;
            }
            if done < list.len() {
                flush(&mut cur, &mut pages, true);
            }
        }
    }
    flush(&mut cur, &mut pages, false);
    debug_assert!(pages.iter().all(|(_, l)| {
        let m: usize = l.iter().map(Vec::len).sum();
        csr::fits(class, l.len(), m)
    }));
    pages
}
