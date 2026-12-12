//! The difference between two snapshots of one tree (DB 18 decision 122): the online index build's catch-up.
//!
//! A tree's root never moves, so the same [`Btree`] names it in both snapshots. A leaf whose page has the same page
//! LSN in both is the same bytes in both, fences included; since each snapshot's leaves split the key space by their
//! fences, the keys outside those unchanged leaves are the same key ranges in both snapshots. Only the leaves that
//! differ are read, and their entries compared.

use std::collections::{BTreeMap, HashMap};

use crossdb_page::{BtreePage, PageId};

use crate::error::AccessError;
use crate::pages::Pages;
use crate::tree::{Btree, Entry};

/// Entries by key.
type Entries = BTreeMap<Vec<u8>, Vec<u8>>;

/// What changed in a tree between an old and a new snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeDiff {
    /// How many leaves of the new snapshot differ from the old one's.
    pub changed_leaves: u64,
    /// The entries only in the old snapshot, or whose value changed: their old key and value, in key order.
    pub removed: Vec<Entry>,
    /// The entries only in the new snapshot, or whose value changed: their new key and value, in key order.
    pub added: Vec<Entry>,
}

impl Btree {
    /// Each leaf in key order, with its page LSN.
    pub fn leaf_lsns<P: Pages>(&self, p: &P) -> Result<Vec<(PageId, u64)>, AccessError> {
        let mut out = Vec::new();
        let mut next = Some(self.edge_leaf(p, false)?);
        while let Some(id) = next {
            if out.len() as u64 > 1 << 40 {
                return Err(AccessError::corrupt(id, "the leaf chain does not end"));
            }
            let bytes = self.page(p, id)?;
            let n = BtreePage::trusted(&bytes[..]);
            out.push((id, n.header().lsn));
            next = n.right();
        }
        Ok(out)
    }

    /// The entries of the leaves that are not in `same`, by key.
    fn entries_outside<P: Pages>(
        &self,
        p: &P,
        leaves: &[(PageId, u64)],
        same: &HashMap<PageId, u64>,
    ) -> Result<(u64, Entries), AccessError> {
        let mut changed = 0;
        let mut out = BTreeMap::new();
        for (id, lsn) in leaves {
            if same.get(id) == Some(lsn) {
                continue;
            }
            changed += 1;
            let bytes = self.page(p, *id)?;
            for (k, v) in BtreePage::trusted(&bytes[..]).entries() {
                out.insert(k, v.to_vec());
            }
        }
        Ok((changed, out))
    }

    /// What changed between snapshot `old` and snapshot `new` of this tree: each leaf of `new` with the same page and
    /// page LSN in `old` is skipped, and the entries of the other leaves are compared by key.
    pub fn diff<P: Pages, Q: Pages>(&self, old: &P, new: &Q) -> Result<TreeDiff, AccessError> {
        let old_leaves = self.leaf_lsns(old)?;
        let new_leaves = self.leaf_lsns(new)?;
        let in_new: HashMap<PageId, u64> = new_leaves.iter().copied().collect();
        let same: HashMap<PageId, u64> = old_leaves
            .iter()
            .filter(|(id, lsn)| in_new.get(id) == Some(lsn))
            .copied()
            .collect();
        let (_, before) = self.entries_outside(old, &old_leaves, &same)?;
        let (changed_leaves, mut after) = self.entries_outside(new, &new_leaves, &same)?;
        let mut diff = TreeDiff {
            changed_leaves,
            ..TreeDiff::default()
        };
        for (k, v) in before {
            match after.remove(&k) {
                Some(n) if n == v => {}
                Some(n) => {
                    diff.removed.push((k.clone(), v));
                    diff.added.push((k, n));
                }
                None => diff.removed.push((k, v)),
            }
        }
        diff.added.extend(after);
        diff.added.sort();
        Ok(diff)
    }
}
