//! Read traces for the co-access tracker (DB 18 decisions 36 and 153 to 157): a sampled transaction's page view
//! carries a [`Trace`], which notes each B+tree leaf the transaction's reads reach (a lookup's leaf, each leaf a scan
//! steps into) and each record UID it reads from a co-access tree. When the transaction ends, its engine hands the
//! trace to a [`TraceSink`], which keeps the summaries (`crossdb-table`'s tracker).

use std::sync::{Mutex, PoisonError};

use crossdb_page::PageId;

/// What one sampled transaction read, in order.
#[derive(Debug, Default)]
pub struct Trace {
    inner: Mutex<Notes>,
}

/// The notes of a trace.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Notes {
    /// The leaves read, with consecutive repeats dropped.
    pub leaves: Vec<PageId>,
    /// Each co-access record read: its UID and the leaf it was read from.
    pub records: Vec<(u64, PageId)>,
}

impl Trace {
    pub fn new() -> Trace {
        Trace::default()
    }

    /// Notes that a read reached leaf `leaf`.
    pub fn leaf(&self, leaf: PageId) {
        let mut n = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if n.leaves.last() != Some(&leaf) {
            n.leaves.push(leaf);
        }
    }

    /// Notes that a co-access record with UID `uid` was read from the last leaf noted.
    pub fn record(&self, uid: u64) {
        let mut n = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&leaf) = n.leaves.last() {
            n.records.push((uid, leaf));
        }
    }

    /// The notes so far.
    pub fn notes(&self) -> Notes {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The notes, ending the trace.
    pub fn into_notes(self) -> Notes {
        self.inner
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where an engine's sampled traces go.
pub trait TraceSink: Send + Sync {
    /// Whether the transaction beginning now is sampled (decision 36: 1 in N).
    fn sample(&self) -> bool;

    /// Takes a sampled transaction's trace when it ends, committed, rolled back or dropped.
    fn finish(&self, notes: Notes);
}
