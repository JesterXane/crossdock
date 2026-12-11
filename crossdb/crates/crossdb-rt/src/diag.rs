//! crossdb-rt on DB 11's error model and telemetry (JAM-738).
//!
//! - `JoinError`, the trace `ReadError` and `SimError` implement `Diagnostic`.
//! - [`otlp_points`] turns a runtime [`MetricsSnapshot`] into DB 11 metric points, one series per core with a
//!   `core` attribute. A caller holding the runtime registers it as a snapshot source:
//!   `registry.add_source(move |out| crossdb_rt::diag::otlp_points(&rt.metrics(), out))`. It reads the per-core
//!   atomics only when a snapshot is taken; nothing changes in the scheduling loop.
//! - The log2 histograms become OTLP explicit-bucket histograms with bounds `2^(i+1) - 1` for `i` in 0..63: for
//!   integer nanoseconds, bucket `[2^i, 2^(i+1))` is exactly `(2^i - 1, 2^(i+1) - 1]`, so no value changes bucket
//!   (user decision, DB 11). Bounds above 2^53 are not exact as `f64` in OTLP; those buckets hold values over 104
//!   days.

use crossdb_diag::Code;
use crossdb_diag::error::{Diagnostic, Field};
use crossdb_diag::metrics::{Descriptor, ExplicitPoint, MetricPoint, MetricValue};

use crate::metrics::{BUCKETS, CoreSnapshot, HistogramSnapshot, MetricsSnapshot};
use crate::sim::SimError;
use crate::task::JoinError;
use crate::trace::ReadError;

impl Diagnostic for JoinError {
    fn code(&self) -> Code {
        match self {
            JoinError::Aborted => Code::OperationCanceled,
            JoinError::Shutdown => Code::Shutdown,
        }
    }
}

impl Diagnostic for ReadError {
    fn code(&self) -> Code {
        match self {
            ReadError::BadLength(_) | ReadError::BadEnd => Code::FileTruncated,
            ReadError::BadHeader(_) | ReadError::BadRecord { .. } => Code::FormatFieldInvalid,
        }
    }
}

impl Diagnostic for SimError {
    fn code(&self) -> Code {
        match self {
            SimError::Config(_) => Code::InvalidArgument,
            SimError::Deadlock { .. } | SimError::PollLimit { .. } => Code::InternalError,
        }
    }
}

/// The explicit bounds of the runtime's log2 buckets.
pub fn bounds() -> Vec<u64> {
    (0..BUCKETS - 1).map(|i| (2u64 << i) - 1).collect()
}

fn explicit(h: &HistogramSnapshot) -> ExplicitPoint {
    ExplicitPoint {
        count: h.count,
        sum: h.sum,
        bounds: bounds(),
        counts: h.buckets.to_vec(),
        min: (h.count > 0).then_some(h.min),
        max: (h.count > 0).then_some(h.max),
    }
}

fn d(name: &'static str, unit: &'static str, description: &'static str) -> Descriptor {
    Descriptor {
        name,
        unit,
        description,
    }
}

/// One series per core of every runtime metric.
pub fn otlp_points(s: &MetricsSnapshot, out: &mut Vec<MetricPoint>) {
    for c in &s.cores {
        core_points(c, out);
    }
}

fn core_points(c: &CoreSnapshot, out: &mut Vec<MetricPoint>) {
    let attrs = || {
        vec![
            Field::new("core", c.core as u64),
            Field::new("reactor", c.reactor.label()),
        ]
    };
    let mut push = |desc: Descriptor, value: MetricValue| {
        out.push(MetricPoint {
            descriptor: desc,
            attributes: attrs(),
            value,
        })
    };
    let counter = |v: u64| MetricValue::Counter(v);
    push(
        d(
            "runtime.core.queue_depth",
            "{task}",
            "Tasks in the run queue at the last scheduling round.",
        ),
        MetricValue::Gauge(c.queue_depth as i64),
    );
    push(
        d(
            "runtime.core.tasks_spawned",
            "{task}",
            "Tasks spawned on the core.",
        ),
        counter(c.tasks_spawned),
    );
    push(
        d(
            "runtime.core.tasks_completed",
            "{task}",
            "Tasks completed on the core.",
        ),
        counter(c.tasks_completed),
    );
    push(
        d("runtime.core.polls", "{poll}", "Task polls on the core."),
        counter(c.polls),
    );
    push(
        d(
            "runtime.core.poll_time",
            "ns",
            "Time inside one poll of a task.",
        ),
        MetricValue::Explicit(explicit(&c.poll_time)),
    );
    push(
        d(
            "runtime.core.io_submitted",
            "{operation}",
            "I/O operations handed to the reactor.",
        ),
        counter(c.io_submitted),
    );
    push(
        d(
            "runtime.core.io_completed",
            "{operation}",
            "I/O operations whose result came back.",
        ),
        counter(c.io_completed),
    );
    push(
        d(
            "runtime.core.io_latency",
            "ns",
            "Time from handing an operation to the reactor until its result is back.",
        ),
        MetricValue::Explicit(explicit(&c.io_latency)),
    );
    push(
        d(
            "runtime.core.messages_sent",
            "{message}",
            "Messages sent to other cores.",
        ),
        counter(c.messages_sent),
    );
    push(
        d(
            "runtime.core.messages_received",
            "{message}",
            "Messages received from other cores.",
        ),
        counter(c.messages_received),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{Histogram, bucket_of};

    #[test]
    fn log2_buckets_map_to_explicit_bounds_exactly() {
        let b = bounds();
        assert_eq!(&b[..4], &[1, 3, 7, 15]);
        // Every value lands in the explicit bucket with the same index as its log2 bucket.
        for v in [
            0u64,
            1,
            2,
            3,
            4,
            7,
            8,
            1023,
            1024,
            1025,
            u32::MAX as u64,
            1 << 40,
        ] {
            let explicit_index = b.iter().position(|&ub| v <= ub).unwrap_or(b.len());
            assert_eq!(explicit_index, bucket_of(v), "v {v}");
        }
        let h = Histogram::default();
        for v in [1, 2, 3, 900] {
            h.record(v);
        }
        let e = explicit(&h.snapshot());
        assert_eq!((e.count, e.sum, e.min, e.max), (4, 906, Some(1), Some(900)));
        assert_eq!(e.counts.len(), e.bounds.len() + 1);
    }
}
