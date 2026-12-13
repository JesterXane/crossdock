//! B+tree telemetry (DB 18 decisions 59 and 127 to 129): the engine-wide `crossdb.btree.*` metrics, and operation
//! counts per tree since the engine opened, read by `crossdb.index_stats`.
//!
//! The engine makes one [`BtreeStats`] and the page views it hands out carry it ([`crate::Pages::stats`]), so the
//! tree code counts where each operation happens. Per-tree counts are keyed by the tree's root page, its identity
//! (the root never moves), and kept in memory only: they start at zero when the engine opens, as SQL Server's
//! `sys.dm_db_index_operational_stats` does after a restart.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crossdb_diag::Telemetry;
use crossdb_diag::metrics::{Counter, Histogram};
use crossdb_page::{BtreePage, PageId};

use crate::directory::{ObjectDirectory, ObjectKind};
use crate::error::AccessError;
use crate::pages::Pages;
use crate::tree::{Btree, Shape};

/// An operation counted per tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Lookup = 0,
    Scan = 1,
    Insert = 2,
    Update = 3,
    Delete = 4,
    Split = 5,
    Merge = 6,
}

const OPS: usize = 7;

/// One tree's operation counts since the engine opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TreeOps {
    /// Point reads: by key, or by UID through the Locator.
    pub lookups: u64,
    /// Range scans started.
    pub scans: u64,
    pub inserts: u64,
    pub updates: u64,
    pub deletes: u64,
    /// Node splits, root splits included.
    pub splits: u64,
    /// Nodes merged into a sibling.
    pub merges: u64,
}

struct Metrics {
    ops: [Arc<Counter>; OPS],
    root_splits: Arc<Counter>,
    bulk_loaded: Arc<Counter>,
    builds_done: Arc<Counter>,
    builds_abandoned: Arc<Counter>,
    scan_entries: Arc<Histogram>,
}

/// The engine's B+tree counters.
pub struct BtreeStats {
    metrics: Option<Metrics>,
    trees: Mutex<HashMap<PageId, [u64; OPS]>>,
}

impl std::fmt::Debug for BtreeStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BtreeStats").finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl BtreeStats {
    /// New counters; with `telemetry`, the `crossdb.btree.*` metrics go to its registry.
    pub fn new(telemetry: Option<&Telemetry>) -> BtreeStats {
        let metrics = telemetry.map(|t| {
            let m = t.metrics();
            let c = |name, unit, what| m.counter(name, unit, what);
            Metrics {
                ops: [
                    c("crossdb.btree.lookups", "{lookup}", "B+tree point reads, by key or by UID."),
                    c("crossdb.btree.scans", "{scan}", "B+tree range scans started."),
                    c("crossdb.btree.inserts", "{entry}", "B+tree entries inserted."),
                    c("crossdb.btree.updates", "{entry}", "B+tree entries whose value was replaced."),
                    c("crossdb.btree.deletes", "{entry}", "B+tree entries deleted."),
                    c("crossdb.btree.splits", "{split}", "B+tree node splits, root splits included."),
                    c("crossdb.btree.merges", "{merge}", "B+tree nodes merged into a sibling."),
                ],
                root_splits: c(
                    "crossdb.btree.root_splits",
                    "{split}",
                    "B+tree root splits: each adds a level.",
                ),
                bulk_loaded: c(
                    "crossdb.btree.bulk_loaded_entries",
                    "{entry}",
                    "Entries written by sorted bulk loads, online builds included.",
                ),
                builds_done: c(
                    "crossdb.btree.online_builds.done",
                    "{build}",
                    "Online index builds that finished.",
                ),
                builds_abandoned: c(
                    "crossdb.btree.online_builds.abandoned",
                    "{build}",
                    "Online index builds abandoned: failed, or found unfinished when the database opened.",
                ),
                scan_entries: m.histogram(
                    "crossdb.btree.scan_entries",
                    "{entry}",
                    "Entries each B+tree range scan returned.",
                    3,
                ),
            }
        });
        BtreeStats {
            metrics,
            trees: Mutex::new(HashMap::new()),
        }
    }

    /// Counts one `op` on the tree rooted at `root`.
    pub fn count(&self, root: PageId, op: Op) {
        lock(&self.trees).entry(root).or_default()[op as usize] += 1;
        if let Some(m) = &self.metrics {
            m.ops[op as usize].add(root.raw() as usize, 1);
        }
    }

    /// Counts a root split (also counted as a split).
    pub fn root_split(&self, root: PageId) {
        if let Some(m) = &self.metrics {
            m.root_splits.add(root.raw() as usize, 1);
        }
    }

    /// Counts `n` entries written by a bulk load.
    pub fn bulk_loaded(&self, n: u64) {
        if let Some(m) = &self.metrics {
            m.bulk_loaded.add(0, n);
        }
    }

    /// Counts an online build that finished (`true`) or was abandoned.
    pub fn online_build(&self, done: bool) {
        if let Some(m) = &self.metrics {
            if done {
                m.builds_done.add(0, 1);
            } else {
                m.builds_abandoned.add(0, 1);
            }
        }
    }

    /// Records how many entries a scan returned.
    pub fn scan_entries(&self, root: PageId, n: u64) {
        if let Some(m) = &self.metrics {
            m.scan_entries.record(root.raw() as usize, n);
        }
    }

    /// The tree rooted at `root`'s counts since the engine opened.
    pub fn tree(&self, root: PageId) -> TreeOps {
        let c = lock(&self.trees).get(&root).copied().unwrap_or_default();
        TreeOps {
            lookups: c[Op::Lookup as usize],
            scans: c[Op::Scan as usize],
            inserts: c[Op::Insert as usize],
            updates: c[Op::Update as usize],
            deletes: c[Op::Delete as usize],
            splits: c[Op::Split as usize],
            merges: c[Op::Merge as usize],
        }
    }

    /// Drops the counts of the tree rooted at `root`: its pages were freed, and a new tree may reuse the root page.
    pub fn forget(&self, root: PageId) {
        lock(&self.trees).remove(&root);
    }
}

/// One index's detail (decision 129): its shape at a snapshot and its operation counts since the engine opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexStats {
    pub kind: ObjectKind,
    /// Height, leaf and inner node counts and entries, from a walk of the tree.
    pub shape: Shape,
    /// The bytes of all its nodes.
    pub bytes: u64,
    /// The bytes its leaves' entries and slots take, and the bytes they could hold: their ratio is the average
    /// leaf fill ([`IndexStats::leaf_fill_percent`]). A compressed leaf counts the bytes its compressed image and
    /// deltas take of its page after byte 136.
    pub leaf_used: u64,
    pub leaf_capacity: u64,
    /// How many of its leaves are compressed (decision 134).
    pub compressed_leaves: u64,
    /// Zero when the view carries no counters.
    pub ops: TreeOps,
}

impl IndexStats {
    /// The average leaf fill, in percent of the leaves' capacity.
    pub fn leaf_fill_percent(&self) -> f64 {
        if self.leaf_capacity == 0 {
            0.0
        } else {
            self.leaf_used as f64 * 100.0 / self.leaf_capacity as f64
        }
    }
}

/// The `crossdb.index_stats` snapshot call (decision 129): object `id`'s detail as `p` sees it; `None` when the
/// object directory has no such object. The walk reads every node of the tree.
pub fn index_stats<P: Pages>(p: &P, id: u64) -> Result<Option<IndexStats>, AccessError> {
    let Some(o) = ObjectDirectory::get(p, id)? else {
        return Ok(None);
    };
    let tree: Btree = o.tree();
    let shape = if o.kind == ObjectKind::Building {
        // Its inner levels may not exist yet: count what the leaf chain and children reach.
        Shape::default()
    } else {
        tree.check(p)?
    };
    let pages = tree.pages(p)?;
    let mut st = IndexStats {
        kind: o.kind,
        shape,
        bytes: 0,
        leaf_used: 0,
        leaf_capacity: 0,
        compressed_leaves: 0,
        ops: p.stats().map(|s| s.tree(tree.root())).unwrap_or_default(),
    };
    for id in pages {
        st.bytes += id.size() as u64;
        let bytes = tree.page(p, id)?;
        let n = BtreePage::trusted(&bytes[..]);
        if n.is_leaf() && n.codec() == crossdb_page::btree::CODEC_LZ4 {
            // A compressed leaf (decision 134): the page bytes after the slot area's start that its compressed image
            // and deltas take, of all those bytes.
            let body = id.size() - crossdb_page::btree::SLOTS_AT;
            st.leaf_used += (body - n.delta_free()) as u64;
            st.leaf_capacity += body as u64;
            st.compressed_leaves += 1;
        } else if n.is_leaf() {
            st.leaf_used +=
                (n.used() + n.entry_count() as usize * crossdb_page::btree::SLOT_LEN) as u64;
            st.leaf_capacity += n.capacity() as u64;
        }
    }
    Ok(Some(st))
}
