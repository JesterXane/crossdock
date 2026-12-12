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
}

/// A query's statistics, per operator name.
#[derive(Debug, Default)]
pub struct QueryStats {
    ops: Mutex<BTreeMap<String, OpStats>>,
}

impl QueryStats {
    pub fn new() -> Arc<QueryStats> {
        Arc::new(QueryStats::default())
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
            t.rows += s.rows;
            t.batches += s.batches;
            t.morsels += s.morsels;
            t.spill_bytes += s.spill_bytes;
            t.spill_files += s.spill_files;
            t.spilled += s.spilled;
        }
        t
    }
}
