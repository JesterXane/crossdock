//! Recovery and checkpoint telemetry (DB 17 decision 12). One block of counters per telemetry hub, shared by every
//! recovery and checkpointer that reports to it, so a metric is registered once however many of them run.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crossdb_diag::Telemetry;
use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, Histogram, MetricPoint, MetricValue};

use crate::checkpoint::Trigger;

/// Recovery's phases, in order.
pub(crate) const PHASES: [&str; 3] = ["analysis", "redo", "undo"];

pub(crate) struct Stats {
    phase: [Histogram; 3],
    checkpoint_duration: Arc<Histogram>,
    log_bytes: AtomicU64,
    pages_redone: AtomicU64,
    txns_undone: AtomicU64,
    checkpoints: [AtomicU64; 5],
    checkpoint_lsn: AtomicU64,
}

impl Stats {
    pub(crate) fn phase(&self, i: usize, nanos: u64) {
        self.phase[i].record(0, nanos);
    }

    pub(crate) fn recovered(&self, log_bytes: u64, pages_redone: u64, txns_undone: u64) {
        self.log_bytes.fetch_add(log_bytes, Ordering::Relaxed);
        self.pages_redone.fetch_add(pages_redone, Ordering::Relaxed);
        self.txns_undone.fetch_add(txns_undone, Ordering::Relaxed);
    }

    pub(crate) fn checkpoint(&self, trigger: Trigger, lsn: u64, nanos: u64) {
        self.checkpoints[trigger as usize].fetch_add(1, Ordering::Relaxed);
        self.checkpoint_lsn.store(lsn, Ordering::Relaxed);
        self.checkpoint_duration.record(0, nanos);
    }

    fn points(&self, out: &mut Vec<MetricPoint>) {
        let d = |name, unit, description| Descriptor {
            name,
            unit,
            description,
        };
        let phase = d(
            "crossdb.recovery.phase.duration",
            "ns",
            "Time of each recovery phase: analysis, redo and undo.",
        );
        for (name, h) in PHASES.iter().zip(&self.phase) {
            out.push(MetricPoint {
                descriptor: phase.clone(),
                attributes: vec![Field::new("phase", *name)],
                value: MetricValue::Histogram(h.snapshot()),
            });
        }
        let counter = |out: &mut Vec<MetricPoint>, descriptor: Descriptor, v: &AtomicU64| {
            out.push(MetricPoint {
                descriptor,
                attributes: Vec::new(),
                value: MetricValue::Counter(v.load(Ordering::Relaxed)),
            });
        };
        counter(
            out,
            d(
                "crossdb.recovery.log_bytes",
                "By",
                "Log bytes read by recovery.",
            ),
            &self.log_bytes,
        );
        counter(
            out,
            d(
                "crossdb.recovery.pages_redone",
                "{page}",
                "Pages that redo changed.",
            ),
            &self.pages_redone,
        );
        counter(
            out,
            d(
                "crossdb.recovery.txns_undone",
                "{transaction}",
                "Transactions that recovery rolled back.",
            ),
            &self.txns_undone,
        );
        let count = d(
            "crossdb.checkpoint.count",
            "{checkpoint}",
            "Checkpoints taken, by what triggered them.",
        );
        for t in Trigger::ALL {
            out.push(MetricPoint {
                descriptor: count.clone(),
                attributes: vec![Field::new("trigger", t.label())],
                value: MetricValue::Counter(self.checkpoints[t as usize].load(Ordering::Relaxed)),
            });
        }
        out.push(MetricPoint {
            descriptor: d(
                "crossdb.checkpoint.lsn",
                "By",
                "The latest checkpoint record's LSN.",
            ),
            attributes: Vec::new(),
            value: MetricValue::Gauge(self.checkpoint_lsn.load(Ordering::Relaxed) as i64),
        });
    }
}

type Registered = Vec<(Weak<Telemetry>, Arc<Stats>)>;

/// The stats block of hub `t`, created and registered with it on first use.
pub(crate) fn stats(t: &Arc<Telemetry>) -> Arc<Stats> {
    static REGISTERED: OnceLock<Mutex<Registered>> = OnceLock::new();
    let mut all = REGISTERED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    all.retain(|(w, _)| w.strong_count() > 0);
    if let Some((_, s)) = all
        .iter()
        .find(|(w, _)| std::ptr::eq(w.as_ptr(), Arc::as_ptr(t)))
    {
        return Arc::clone(s);
    }
    let metrics = t.metrics();
    let shards = metrics.shards();
    let s = Arc::new(Stats {
        phase: std::array::from_fn(|_| Histogram::new(3, shards)),
        checkpoint_duration: metrics.histogram(
            "crossdb.checkpoint.duration",
            "ns",
            "Checkpoint time, from its begin LSN until the control file names it.",
            3,
        ),
        log_bytes: AtomicU64::new(0),
        pages_redone: AtomicU64::new(0),
        txns_undone: AtomicU64::new(0),
        checkpoints: std::array::from_fn(|_| AtomicU64::new(0)),
        checkpoint_lsn: AtomicU64::new(0),
    });
    let source = Arc::clone(&s);
    metrics.add_source(move |out| source.points(out));
    all.push((Arc::downgrade(t), Arc::clone(&s)));
    s
}
