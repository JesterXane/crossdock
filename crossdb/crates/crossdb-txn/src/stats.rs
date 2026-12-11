//! Transaction telemetry (decision 16): counters and the open-reader gauge, in the telemetry hub's registry.

use std::sync::Arc;

use crossdb_diag::Telemetry;
use crossdb_diag::metrics::{Counter, Gauge};

pub(crate) struct Stats {
    pub(crate) commits: Arc<Counter>,
    pub(crate) rollbacks: Arc<Counter>,
    pub(crate) busy: Arc<Counter>,
    pub(crate) too_old: Arc<Counter>,
    pub(crate) readers: Arc<Gauge>,
}

impl Stats {
    pub(crate) fn new(t: &Telemetry) -> Stats {
        let m = t.metrics();
        Stats {
            commits: m.counter(
                "crossdb.txn.commits",
                "{transaction}",
                "Write transactions committed.",
            ),
            rollbacks: m.counter(
                "crossdb.txn.rollbacks",
                "{transaction}",
                "Write transactions rolled back, by request or when dropped uncommitted.",
            ),
            busy: m.counter(
                "crossdb.txn.busy",
                "{transaction}",
                "Write transactions that gave up waiting for the writer's turn (WriterBusy).",
            ),
            too_old: m.counter(
                "crossdb.txn.snapshot_too_old",
                "{transaction}",
                "Read transactions whose snapshot was released at the age limit (SnapshotTooOld).",
            ),
            readers: m.gauge(
                "crossdb.txn.readers",
                "{transaction}",
                "Read transactions open now.",
            ),
        }
    }
}
