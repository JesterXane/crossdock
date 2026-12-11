//! Range scans over a B+tree's leaf level, forward and backward (DB 18 decision 1). A scan finds its first leaf
//! from the root, then follows the leaves' sibling links, reading one leaf at a time through the page-access hook.

use std::ops::Bound;

use crossdb_buffer::PageRef;
use crossdb_page::{BtreePage, PageId};

use crate::error::AccessError;
use crate::pages::Pages;
use crate::tree::{Btree, Entry};

/// Which way a scan goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Ascending keys.
    Forward,
    /// Descending keys.
    Backward,
}

/// An ordered scan of the entries between two bounds. Each item is a whole key and its value.
pub struct Scan<'p, P: Pages> {
    pages: &'p P,
    tree: Btree,
    dir: Direction,
    /// The far bound: the scan ends when it passes it.
    end: Bound<Vec<u8>>,
    /// The leaf being read and the next slot in it; `None` once the scan is done.
    at: Option<(PageRef, i64)>,
    failed: bool,
}

impl Btree {
    /// The entries with `low ≤ key ≤ high` (as the bounds say), in `dir` order, as `pages` sees them.
    pub fn scan<'p, P: Pages>(
        &self,
        pages: &'p P,
        low: Bound<&[u8]>,
        high: Bound<&[u8]>,
        dir: Direction,
    ) -> Result<Scan<'p, P>, AccessError> {
        let (start, end) = match dir {
            Direction::Forward => (low, high),
            Direction::Backward => (high, low),
        };
        let leaf = match start {
            Bound::Unbounded => self.edge_leaf(pages, dir == Direction::Backward)?,
            Bound::Included(k) | Bound::Excluded(k) => self.leaf_for(pages, k)?,
        };
        let bytes = self.page(pages, leaf)?;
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
        Ok(Scan {
            pages,
            tree: *self,
            dir,
            end,
            at: Some((bytes, slot)),
            failed: false,
        })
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
    fn step(&mut self, from: Option<PageId>) -> Result<Option<(PageRef, i64)>, AccessError> {
        let Some(id) = from else {
            return Ok(None);
        };
        let bytes = self.tree.page(self.pages, id)?;
        let slot = match self.dir {
            Direction::Forward => 0,
            Direction::Backward => i64::from(BtreePage::trusted(&bytes[..]).entry_count()) - 1,
        };
        Ok(Some((bytes, slot)))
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
            Ok(Some(e)) => Some(Ok(e)),
            Ok(None) => None,
            Err(e) => {
                self.failed = true;
                self.at = None;
                Some(Err(e))
            }
        }
    }
}
