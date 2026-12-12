//! The `ffi.*` metrics (wiki CrossDB-C-ABI, "Metrics"). Process-wide, because batches outlive their database: relaxed
//! atomic counters and gauges, reported through DB 11's metrics registry of each open database and by
//! `crossdb_metrics` as one `key=value` line.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};

use crossdb_diag::metrics::{Descriptor, MetricPoint, MetricValue};
use crossdb_diag::{Field, Telemetry};

/// A handle kind, for `ffi.handles.open`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Database,
    Connection,
    Statement,
    Reply,
    Batch,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Database,
        Kind::Connection,
        Kind::Statement,
        Kind::Reply,
        Kind::Batch,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Database => "database",
            Kind::Connection => "connection",
            Kind::Statement => "statement",
            Kind::Reply => "reply",
            Kind::Batch => "batch",
        }
    }
}

/// Every `ffi.*` value.
pub struct Metrics {
    handles: [AtomicI64; 5],
    pub panics: AtomicU64,
    pub lock_conflicts: AtomicU64,
    pub batches_outstanding: AtomicI64,
    pub batches_outstanding_bytes: AtomicI64,
    pub queue_depth: AtomicI64,
    pub queue_waits: AtomicU64,
    pub misuse: AtomicU64,
    pub poisoned_connection: AtomicU64,
    pub poisoned_database: AtomicU64,
    pub version_refusals: AtomicU64,
}

/// The process's metrics.
pub static METRICS: Metrics = Metrics {
    handles: [const { AtomicI64::new(0) }; 5],
    panics: AtomicU64::new(0),
    lock_conflicts: AtomicU64::new(0),
    batches_outstanding: AtomicI64::new(0),
    batches_outstanding_bytes: AtomicI64::new(0),
    queue_depth: AtomicI64::new(0),
    queue_waits: AtomicU64::new(0),
    misuse: AtomicU64::new(0),
    poisoned_connection: AtomicU64::new(0),
    poisoned_database: AtomicU64::new(0),
    version_refusals: AtomicU64::new(0),
};

fn index(kind: Kind) -> usize {
    Kind::ALL
        .iter()
        .position(|k| *k == kind)
        .expect("every kind is listed")
}

impl Metrics {
    /// A handle of `kind` was created.
    pub fn opened(&self, kind: Kind) {
        self.handles[index(kind)].fetch_add(1, Relaxed);
    }

    /// A handle of `kind` was freed.
    pub fn closed(&self, kind: Kind) {
        self.handles[index(kind)].fetch_sub(1, Relaxed);
    }

    /// Open handles of `kind`.
    pub fn open(&self, kind: Kind) -> i64 {
        self.handles[index(kind)].load(Relaxed)
    }

    /// The `crossdb_metrics` line.
    pub fn line(&self) -> String {
        let mut out = format!("metric=ffi abi.version={}", crate::ABI_VERSION);
        for k in Kind::ALL {
            out.push_str(&format!(" handles.open.{}={}", k.label(), self.open(k)));
        }
        out.push_str(&format!(
            " panics={} lock.conflicts={} batches.outstanding={} batches.outstanding_bytes={} queue.depth={} queue.waits={} misuse={} poisoned.connection={} poisoned.database={} version.refusals={}",
            self.panics.load(Relaxed),
            self.lock_conflicts.load(Relaxed),
            self.batches_outstanding.load(Relaxed),
            self.batches_outstanding_bytes.load(Relaxed),
            self.queue_depth.load(Relaxed),
            self.queue_waits.load(Relaxed),
            self.misuse.load(Relaxed),
            self.poisoned_connection.load(Relaxed),
            self.poisoned_database.load(Relaxed),
            self.version_refusals.load(Relaxed),
        ));
        out
    }

    /// The values as DB 11 metric points.
    pub fn points(&self, out: &mut Vec<MetricPoint>) {
        let point = |name: &'static str,
                     unit: &'static str,
                     description: &'static str,
                     attributes: Vec<Field>,
                     value: MetricValue| MetricPoint {
            descriptor: Descriptor {
                name,
                unit,
                description,
            },
            attributes,
            value,
        };
        for k in Kind::ALL {
            out.push(point(
                "ffi.handles.open",
                "{handle}",
                "Open C ABI handles.",
                vec![Field::new("kind", k.label())],
                MetricValue::Gauge(self.open(k)),
            ));
        }
        out.push(point(
            "ffi.abi.version",
            "1",
            "crossdb_abi_version().",
            vec![],
            MetricValue::Gauge(crate::ABI_VERSION.into()),
        ));
        out.push(point(
            "ffi.panics",
            "{panic}",
            "Panics caught at an export or on a worker.",
            vec![],
            MetricValue::Counter(self.panics.load(Relaxed)),
        ));
        out.push(point(
            "ffi.lock.conflicts",
            "{call}",
            "crossdb_open calls refused as CROSSDB_IN_USE.",
            vec![],
            MetricValue::Counter(self.lock_conflicts.load(Relaxed)),
        ));
        out.push(point(
            "ffi.batches.outstanding",
            "{batch}",
            "Batches not yet released.",
            vec![],
            MetricValue::Gauge(self.batches_outstanding.load(Relaxed)),
        ));
        out.push(point(
            "ffi.batches.outstanding_bytes",
            "By",
            "Bytes of batches not yet released.",
            vec![],
            MetricValue::Gauge(self.batches_outstanding_bytes.load(Relaxed)),
        ));
        out.push(point(
            "ffi.queue.depth",
            "{completion}",
            "Completions waiting to be polled.",
            vec![],
            MetricValue::Gauge(self.queue_depth.load(Relaxed)),
        ));
        out.push(point(
            "ffi.queue.waits",
            "{call}",
            "crossdb_wait calls that blocked.",
            vec![],
            MetricValue::Counter(self.queue_waits.load(Relaxed)),
        ));
        out.push(point(
            "ffi.misuse",
            "{call}",
            "Calls refused as CROSSDB_MISUSE.",
            vec![],
            MetricValue::Counter(self.misuse.load(Relaxed)),
        ));
        out.push(point(
            "ffi.poisoned",
            "{handle}",
            "Handles poisoned.",
            vec![Field::new("reason", "connection")],
            MetricValue::Counter(self.poisoned_connection.load(Relaxed)),
        ));
        out.push(point(
            "ffi.poisoned",
            "{handle}",
            "Handles poisoned.",
            vec![Field::new("reason", "database")],
            MetricValue::Counter(self.poisoned_database.load(Relaxed)),
        ));
        out.push(point(
            "ffi.version.refusals",
            "{call}",
            "crossdb_open calls refused as CROSSDB_VERSION_MISMATCH.",
            vec![],
            MetricValue::Counter(self.version_refusals.load(Relaxed)),
        ));
    }
}

/// Reports the `ffi.*` metrics through `telemetry`'s registry.
pub fn register(telemetry: &Telemetry) {
    telemetry.metrics().add_source(|out| METRICS.points(out));
}
