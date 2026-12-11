//! The version store's metrics (DB 28 decision 18), in the telemetry hub's registry. DB 11's registry has no labels,
//! so inline GC and the pruner count under separate names.

use std::sync::Arc;

use crossdb_diag::Telemetry;
use crossdb_diag::metrics::{Counter, Gauge, Histogram};

pub(crate) struct Stats {
    pub(crate) store_bytes: Arc<Gauge>,
    pub(crate) oldest_age: Arc<Gauge>,
    pub(crate) chain_length: Arc<Histogram>,
    pub(crate) gc_versions: Arc<Counter>,
    pub(crate) gc_bytes: Arc<Counter>,
    pub(crate) prune_versions: Arc<Counter>,
    pub(crate) prune_bytes: Arc<Counter>,
    pub(crate) page_copies: Arc<Counter>,
    pub(crate) row_undo: Arc<Counter>,
    pub(crate) store_large: Arc<Counter>,
}

impl Stats {
    pub(crate) fn new(t: &Telemetry) -> Stats {
        let m = t.metrics();
        Stats {
            store_bytes: m.gauge(
                "crossdb.mvcc.store_bytes",
                "By",
                "Bytes the version store holds: row undo as version-record/1, plus page copies.",
            ),
            oldest_age: m.gauge(
                "crossdb.mvcc.oldest_snapshot_age",
                "ms",
                "Age of the oldest pinned snapshot.",
            ),
            chain_length: m.histogram(
                "crossdb.mvcc.chain_length",
                "{version}",
                "Length of a slot's version chain after a commit adds to it.",
                3,
            ),
            gc_versions: m.counter(
                "crossdb.mvcc.gc.freed_versions",
                "{version}",
                "Row versions freed inline, at commit and when a reader ends.",
            ),
            gc_bytes: m.counter(
                "crossdb.mvcc.gc.freed_bytes",
                "By",
                "Bytes of row versions freed inline.",
            ),
            prune_versions: m.counter(
                "crossdb.mvcc.prune.freed_versions",
                "{version}",
                "Row versions the pruner removed: no pinned snapshot could read them.",
            ),
            prune_bytes: m.counter(
                "crossdb.mvcc.prune.freed_bytes",
                "By",
                "Bytes of row versions the pruner removed.",
            ),
            page_copies: m.counter(
                "crossdb.mvcc.page_copies",
                "{page}",
                "Pages a commit kept as a page copy for readers.",
            ),
            row_undo: m.counter(
                "crossdb.mvcc.row_undo",
                "{page}",
                "Pages a commit kept as row undo for readers.",
            ),
            store_large: m.counter(
                "crossdb.mvcc.store_large",
                "{alert}",
                "Times the version store passed its byte limit.",
            ),
        }
    }
}
