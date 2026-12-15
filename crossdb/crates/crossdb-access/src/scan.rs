//! Range scans over a B+tree's leaf level, forward and backward (DB 18 decision 1). A scan finds its first leaf
//! from the root, then follows the leaves' sibling links, reading one leaf at a time through the page-access hook.
//!
//! Prefetch (decision 30): each time a scan enters a leaf, it finds the leaf's place in its parent and asks the hook
//! to read the parent's next `prefetch` children in the scan's direction, so up to that many leaf reads are in
//! flight ahead of it. It asks again once half of them are used, and starts over at each new parent.

use std::ops::Bound;

use crossdb_buffer::PageRef;
use crossdb_page::{BtreePage, PageId};

use crate::error::AccessError;
use crate::pages::Pages;
use crate::tree::{Btree, Contents, Entry, child_at, note_leaf};

/// Which way a scan goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Ascending keys.
    Forward,
    /// Descending keys.
    Backward,
}

/// How a scan runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanOptions {
    /// How many leaves ahead of the scan to keep being read (decision 30); 0 turns prefetch off. Default 8.
    pub prefetch: u32,
}

impl Default for ScanOptions {
    fn default() -> ScanOptions {
        ScanOptions { prefetch: 8 }
    }
}

/// The parent of the leaf a scan is in: its bytes, the leaf's position among its children (0 is the first child),
/// and the furthest position prefetched so far in the scan's direction.
struct Parent {
    bytes: PageRef,
    pos: u32,
    issued: u32,
}

/// An ordered scan of the entries between two bounds. Each item is a whole key and its value.
pub struct Scan<'p, P: Pages> {
    pages: &'p P,
    tree: Btree,
    dir: Direction,
    /// The far bound: the scan ends when it passes it.
    end: Bound<Vec<u8>>,
    /// The leaf being read (decoded when compressed) and the next slot in it; `None` once the scan is done.
    at: Option<(Contents, i64)>,
    failed: bool,
    ahead: u32,
    parent: Option<Parent>,
    /// How many entries the scan has returned (decision 127's `crossdb.btree.scan_entries`).
    returned: u64,
}

impl Btree {
    /// The entries with `low ≤ key ≤ high` (as the bounds say), in `dir` order, as `pages` sees them, with the
    /// default [`ScanOptions`].
    pub fn scan<'p, P: Pages>(
        &self,
        pages: &'p P,
        low: Bound<&[u8]>,
        high: Bound<&[u8]>,
        dir: Direction,
    ) -> Result<Scan<'p, P>, AccessError> {
        self.scan_with(pages, low, high, dir, ScanOptions::default())
    }

    /// [`Btree::scan`] with `options`.
    pub fn scan_with<'p, P: Pages>(
        &self,
        pages: &'p P,
        low: Bound<&[u8]>,
        high: Bound<&[u8]>,
        dir: Direction,
        options: ScanOptions,
    ) -> Result<Scan<'p, P>, AccessError> {
        self.count(pages, crate::stats::Op::Scan);
        let (start, end) = match dir {
            Direction::Forward => (low, high),
            Direction::Backward => (high, low),
        };
        let leaf = match start {
            Bound::Unbounded => self.edge_leaf(pages, dir == Direction::Backward)?,
            Bound::Included(k) | Bound::Excluded(k) => self.leaf_for(pages, k)?,
        };
        let bytes = Contents::of(self.page(pages, leaf)?);
        let slot = {
            let n = BtreePage::trusted(&bytes[..]);
            let count = i64::from(n.entry_count());
            match (dir, start) {
                (Direction::Forward, Bound::Unbounded) => 0,
                (Direction::Backward, Bound::Unbounded) => count - 1,
                (Direction::Forward, Bound::Included(k)) => match n.search(k) {
                    Ok(s) | Err(s) => i64::from(s),
                },
                (Direction::Forward, Bound::Excluded(k)) => match n.search(k) {
                    Ok(s) => i64::from(s) + 1,
                    Err(s) => i64::from(s),
                },
                (Direction::Backward, Bound::Included(k)) => match n.search(k) {
                    Ok(s) => i64::from(s),
                    Err(s) => i64::from(s) - 1,
                },
                (Direction::Backward, Bound::Excluded(k)) => match n.search(k) {
                    Ok(s) | Err(s) => i64::from(s) - 1,
                },
            }
        };
        let end = match end {
            Bound::Unbounded => Bound::Unbounded,
            Bound::Included(k) => Bound::Included(k.to_vec()),
            Bound::Excluded(k) => Bound::Excluded(k.to_vec()),
        };
        let mut scan = Scan {
            pages,
            tree: *self,
            dir,
            end,
            at: None,
            failed: false,
            ahead: options.prefetch,
            parent: None,
            returned: 0,
        };
        note_leaf(pages, leaf);
        scan.look_ahead(leaf, &bytes)?;
        scan.at = Some((bytes, slot));
        Ok(scan)
    }
}

impl<P: Pages> Scan<'_, P> {
    fn within(&self, key: &[u8]) -> bool {
        match (&self.end, self.dir) {
            (Bound::Unbounded, _) => true,
            (Bound::Included(e), Direction::Forward) => key <= &e[..],
            (Bound::Excluded(e), Direction::Forward) => key < &e[..],
            (Bound::Included(e), Direction::Backward) => key >= &e[..],
            (Bound::Excluded(e), Direction::Backward) => key > &e[..],
        }
    }

    /// The next leaf in the scan's direction, positioned at its first slot that way.
    fn step(&mut self, from: Option<PageId>) -> Result<Option<(Contents, i64)>, AccessError> {
        let Some(id) = from else {
            return Ok(None);
        };
        let bytes = Contents::of(self.tree.page(self.pages, id)?);
        note_leaf(self.pages, id);
        self.look_ahead(id, &bytes)?;
        let slot = match self.dir {
            Direction::Forward => 0,
            Direction::Backward => i64::from(BtreePage::trusted(&bytes[..]).entry_count()) - 1,
        };
        Ok(Some((bytes, slot)))
    }

    /// Notes that the scan entered leaf `leaf` (whose bytes are `bytes`) and keeps up to `ahead` of the next leaves
    /// under its parent being read.
    fn look_ahead(&mut self, leaf: PageId, bytes: &[u8]) -> Result<(), AccessError> {
        if self.ahead == 0 || leaf == self.tree.root() {
            return Ok(());
        }
        let forward = self.dir == Direction::Forward;
        let found = self.parent.as_mut().is_some_and(|p| {
            let n = BtreePage::trusted(&p.bytes[..]);
            let next = if forward {
                p.pos.checked_add(1)
            } else {
                p.pos.checked_sub(1)
            };
            match next {
                Some(q) if q <= n.entry_count() && child_at(&n, q) == leaf => {
                    p.pos = q;
                    true
                }
                _ => false,
            }
        });
        if !found {
            self.parent = None;
            let key = BtreePage::trusted(bytes)
                .low_fence()
                .map(<[u8]>::to_vec)
                .unwrap_or_default();
            let path = self.tree.descend(self.pages, &key)?;
            let [.., up, here] = &path[..] else {
                return Ok(());
            };
            if here.id != leaf {
                return Ok(());
            }
            self.parent = Some(Parent {
                bytes: self.tree.page(self.pages, up.id)?,
                pos: here.pos,
                issued: here.pos,
            });
        }
        let p = self.parent.as_mut().expect("set above");
        let n = BtreePage::trusted(&p.bytes[..]);
        let last = n.entry_count();
        let (ahead_now, want) = if forward {
            (p.issued - p.pos, p.pos.saturating_add(self.ahead).min(last))
        } else {
            (p.pos - p.issued, p.pos.saturating_sub(self.ahead))
        };
        if ahead_now > self.ahead / 2 {
            return Ok(());
        }
        let ids: Vec<PageId> = if forward {
            (p.issued + 1..=want).map(|q| child_at(&n, q)).collect()
        } else {
            (want..p.issued).rev().map(|q| child_at(&n, q)).collect()
        };
        if !ids.is_empty() {
            self.pages.prefetch(&ids);
            p.issued = want;
        }
        Ok(())
    }

    fn advance(&mut self) -> Result<Option<Entry>, AccessError> {
        loop {
            let Some((bytes, slot)) = self.at.take() else {
                return Ok(None);
            };
            let n = BtreePage::trusted(&bytes[..]);
            let count = i64::from(n.entry_count());
            if slot < 0 || slot >= count {
                let next = match self.dir {
                    Direction::Forward => n.right(),
                    Direction::Backward => n.left(),
                };
                self.at = self.step(next)?;
                continue;
            }
            let (key, value) = n.entry(slot as u32);
            let value = value.to_vec();
            if !self.within(&key) {
                return Ok(None);
            }
            let next = match self.dir {
                Direction::Forward => slot + 1,
                Direction::Backward => slot - 1,
            };
            self.at = Some((bytes, next));
            return Ok(Some((key, value)));
        }
    }
}

impl<P: Pages> Iterator for Scan<'_, P> {
    type Item = Result<Entry, AccessError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }
        match self.advance() {
            Ok(Some(e)) => {
                self.returned += 1;
                Some(Ok(e))
            }
            Ok(None) => None,
            Err(e) => {
                self.failed = true;
                self.at = None;
                Some(Err(e))
            }
        }
    }
}

impl<P: Pages> Drop for Scan<'_, P> {
    /// Records how many entries the scan returned.
    fn drop(&mut self) {
        if let Some(st) = self.pages.stats() {
            st.scan_entries(self.tree.root(), self.returned);
        }
    }
}
