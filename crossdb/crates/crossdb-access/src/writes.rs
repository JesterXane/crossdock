//! Per-leaf write counts for the forecasts (DB 18 decisions 38 and 162 to 167): a write transaction's page view
//! carries a [`Writes`], on which the tree code notes each insert, update and delete with the leaf it lands in and
//! the bytes it adds or frees there. When the transaction commits, its engine hands the counts to a [`WriteSink`]
//! (`crossdb-table`'s forecaster); a rolled-back transaction's counts are dropped, since its writes never happened.
//!
//! The bytes are the entry's size before prefix truncation ([`crate::tree::entry_size`]), so they estimate the
//! space a write takes in its leaf, not the exact bytes after truncation.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use crossdb_page::PageId;

/// One leaf's writes in a transaction.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LeafWrites {
    /// The root page of the tree the leaf belongs to: the tree's identity (the root never moves).
    pub tree: Option<PageId>,
    pub inserts: u64,
    pub updates: u64,
    pub deletes: u64,
    /// Bytes inserted minus bytes freed.
    pub net_bytes: i64,
    /// Times the leaf split under a write: ordinary splits, the forecasts' misses (DB 18 decision 184).
    pub splits: u64,
}

/// What one write transaction wrote, per leaf.
#[derive(Debug, Default)]
pub struct Writes {
    inner: Mutex<BTreeMap<PageId, LeafWrites>>,
}

/// A write, as the tree code notes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Write {
    /// An entry of this many bytes was inserted.
    Insert(u64),
    /// A value changed size by this many bytes.
    Update(i64),
    /// An entry of this many bytes was deleted.
    Delete(u64),
    /// The leaf split.
    Split,
}

impl Writes {
    pub fn new() -> Writes {
        Writes::default()
    }

    /// Notes `write` in leaf `leaf` of the tree with root `tree`.
    pub fn note(&self, tree: PageId, leaf: PageId, write: Write) {
        let mut m = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let c = m.entry(leaf).or_default();
        c.tree = Some(tree);
        match write {
            Write::Insert(b) => {
                c.inserts += 1;
                c.net_bytes = c.net_bytes.saturating_add_unsigned(b);
            }
            Write::Update(d) => {
                c.updates += 1;
                c.net_bytes = c.net_bytes.saturating_add(d);
            }
            Write::Delete(b) => {
                c.deletes += 1;
                c.net_bytes = c.net_bytes.saturating_sub_unsigned(b);
            }
            Write::Split => c.splits += 1,
        }
    }

    /// The counts so far.
    pub fn counts(&self) -> BTreeMap<PageId, LeafWrites> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The counts, ending the record.
    pub fn into_counts(self) -> BTreeMap<PageId, LeafWrites> {
        self.inner
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where an engine's committed write counts go.
pub trait WriteSink: Send + Sync {
    /// Takes a committed write transaction's per-leaf counts (empty when it wrote no B+tree entry). Each call is one
    /// committed write transaction, the forecasts' unit of time (decision 162).
    fn committed(&self, counts: BTreeMap<PageId, LeafWrites>);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_add_up_per_leaf() {
        let w = Writes::new();
        let (a, b) = (PageId::new(12, 5).unwrap(), PageId::new(12, 9).unwrap());
        let t = PageId::new(12, 1).unwrap();
        w.note(t, a, Write::Insert(40));
        w.note(t, a, Write::Insert(24));
        w.note(t, a, Write::Update(-8));
        w.note(t, b, Write::Delete(32));
        let c = w.into_counts();
        assert_eq!(
            c[&a],
            LeafWrites {
                tree: Some(t),
                inserts: 2,
                updates: 1,
                deletes: 0,
                net_bytes: 56,
                splits: 0,
            }
        );
        assert_eq!(
            c[&b],
            LeafWrites {
                tree: Some(t),
                inserts: 0,
                updates: 0,
                deletes: 1,
                net_bytes: -32,
                splits: 0,
            }
        );
    }
}
