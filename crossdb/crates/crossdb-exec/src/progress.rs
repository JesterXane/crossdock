//! Progress and per-query statistics (DB 41 decisions 10 and 11).
//!
//! A [`Progress`] handle lists a query's pipelines as they start. Each [`PipelineProgress`] counts the morsels done
//! out of the total and the rows produced, and carries DB 37's `[min, max]` cardinality of the node it computes, for
//! a total that isn't known in rows. Another thread may read the handle while the query runs.
//!
//! [`QueryStats`] counts what the `crossql.exec.*` metrics report: rows, batches and morsels per operator, spill
//! bytes and files, and memory granted.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// One pipeline's progress.
#[derive(Debug)]
pub struct PipelineProgress {
    /// What the pipeline computes: the operator that consumes it (`hash join build`, `sort`, `result`).
    pub name: String,
    /// The morsels the pipeline reads.
    pub morsels: u64,
    done: AtomicU64,
    rows: AtomicU64,
    /// DB 37's cardinality of the pipeline's output: the least and, if known, the most rows.
    pub card: (u64, Option<u64>),
    /// Morsels done per worker.
    per_worker: Mutex<Vec<u64>>,
}

impl PipelineProgress {
    pub fn morsels_done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }

    pub fn rows(&self) -> u64 {
        self.rows.load(Ordering::Relaxed)
    }

    /// Morsels each worker took.
    pub fn per_worker(&self) -> Vec<u64> {
        self.per_worker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub(crate) fn morsel_done(&self, worker: usize) {
        self.done.fetch_add(1, Ordering::Relaxed);
        let mut w = self.per_worker.lock().unwrap_or_else(|p| p.into_inner());
        if w.len() <= worker {
            w.resize(worker + 1, 0);
        }
        w[worker] += 1;
    }

    pub(crate) fn add_rows(&self, n: u64) {
        self.rows.fetch_add(n, Ordering::Relaxed);
    }
}

/// A query's progress: its pipelines, in the order they started.
#[derive(Debug, Default)]
pub struct Progress {
    pipelines: Mutex<Vec<Arc<PipelineProgress>>>,
}

impl Progress {
    pub fn new() -> Arc<Progress> {
        Arc::new(Progress::default())
    }

    /// The pipelines so far.
    pub fn pipelines(&self) -> Vec<Arc<PipelineProgress>> {
        self.pipelines
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// A pipeline's counters that no handle lists.
    pub(crate) fn detached(
        name: &str,
        morsels: u64,
        card: (u64, Option<u64>),
    ) -> Arc<PipelineProgress> {
        Arc::new(PipelineProgress {
            name: name.to_owned(),
            morsels,
            done: AtomicU64::new(0),
            rows: AtomicU64::new(0),
            card,
            per_worker: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn start(
        &self,
        name: &str,
        morsels: u64,
        card: (u64, Option<u64>),
    ) -> Arc<PipelineProgress> {
        let p = Arc::new(PipelineProgress {
            name: name.to_owned(),
            morsels,
            done: AtomicU64::new(0),
            rows: AtomicU64::new(0),
            card,
            per_worker: Mutex::new(Vec::new()),
        });
        self.pipelines
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Arc::clone(&p));
        p
    }
}

/// One operator's counters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpStats {
    /// Rows the operator produced.
    pub rows: u64,
    /// Batches the operator produced.
    pub batches: u64,
    /// Morsels read by the pipelines feeding it.
    pub morsels: u64,
    /// Bytes it wrote to spill files.
    pub spill_bytes: u64,
    /// Spill files it created.
    pub spill_files: u64,
    /// Partitions it spilled (hash join and hash aggregation) or runs (sort).
    pub spilled: u64,
    /// Rows it produced (DB 42 decision 24; [`OpStats::rows`] counts the rows reaching it).
    pub rows_out: u64,
    /// Rows in its hash tables: build rows (hash join) or groups (hash aggregation).
    pub hash_entries: u64,
    /// Nanoseconds building its hash tables (hash join).
    pub build_ns: u64,
    /// Nanoseconds probing them (hash join).
    pub probe_ns: u64,
    /// Sorted runs it formed, in memory or spilled (sort).
    pub sort_runs: u64,
    /// Runs of equal keys found on both sides (merge join).
    pub merge_runs: u64,
    /// Segment trees it built (window).
    pub segment_trees: u64,
}

impl OpStats {
    /// Adds `o`'s counters to these.
    pub fn add(&mut self, o: &OpStats) {
        self.rows += o.rows;
        self.batches += o.batches;
        self.morsels += o.morsels;
        self.spill_bytes += o.spill_bytes;
        self.spill_files += o.spill_files;
        self.spilled += o.spilled;
        self.rows_out += o.rows_out;
        self.hash_entries += o.hash_entries;
        self.build_ns += o.build_ns;
        self.probe_ns += o.probe_ns;
        self.sort_runs += o.sort_runs;
        self.merge_runs += o.merge_runs;
        self.segment_trees += o.segment_trees;
    }
}

/// Nanoseconds since `t`, saturating.
pub(crate) fn nanos_since(t: std::time::Instant) -> u64 {
    u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// A query's statistics, per operator name.
#[derive(Debug, Default)]
pub struct QueryStats {
    ops: Mutex<BTreeMap<String, OpStats>>,
    written: Mutex<BTreeMap<&'static str, u64>>,
}

impl QueryStats {
    pub fn new() -> Arc<QueryStats> {
        Arc::new(QueryStats::default())
    }

    /// Counts `rows` as produced by `op`.
    pub(crate) fn produced(&self, op: &str, rows: &crate::pipeline::Rows) {
        let n = rows.row_count();
        self.add(op, |s| s.rows_out += n);
    }

    /// Counts rows a DML statement wrote: `change` is `insert`, `update` or `delete`.
    pub(crate) fn wrote(&self, change: &'static str, n: u64) {
        let mut m = self.written.lock().unwrap_or_else(|p| p.into_inner());
        *m.entry(change).or_insert(0) += n;
    }

    /// Rows written, by change.
    pub fn written(&self) -> BTreeMap<&'static str, u64> {
        self.written
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Adds to an operator's counters.
    pub(crate) fn add(&self, op: &str, f: impl FnOnce(&mut OpStats)) {
        let mut m = self.ops.lock().unwrap_or_else(|p| p.into_inner());
        f(m.entry(op.to_owned()).or_default());
    }

    /// Every operator's counters, by name.
    pub fn ops(&self) -> BTreeMap<String, OpStats> {
        self.ops.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The counters summed over every operator.
    pub fn total(&self) -> OpStats {
        let mut t = OpStats::default();
        for s in self.ops().values() {
            t.add(s);
        }
        t
    }
}

/// `EXPLAIN ANALYZE`'s per-node counters (DB 46b decisions 4 and 7): for each plan node, whether any pipeline that
/// carries its output started, and the rows that node produced, summed over every run (an inner side runs once per
/// outer row). Indexed by the plan node's id.
#[derive(Debug)]
pub struct NodeCounts {
    nodes: Vec<(std::sync::atomic::AtomicBool, AtomicU64)>,
}

impl NodeCounts {
    /// Counters for a plan of `nodes` nodes.
    pub fn new(nodes: usize) -> Arc<NodeCounts> {
        Arc::new(NodeCounts {
            nodes: (0..nodes)
                .map(|_| (std::sync::atomic::AtomicBool::new(false), AtomicU64::new(0)))
                .collect(),
        })
    }

    /// The rows node `i` produced, or `None` when it never ran.
    pub fn rows(&self, i: usize) -> Option<u64> {
        let (ran, rows) = self.nodes.get(i)?;
        ran.load(Ordering::Relaxed)
            .then(|| rows.load(Ordering::Relaxed))
    }

    pub(crate) fn started(&self, i: usize) {
        if let Some((ran, _)) = self.nodes.get(i) {
            ran.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn add(&self, i: usize, n: u64) {
        if let Some((_, rows)) = self.nodes.get(i) {
            rows.fetch_add(n, Ordering::Relaxed);
        }
    }
}
