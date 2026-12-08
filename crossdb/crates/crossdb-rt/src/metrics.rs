//! Runtime metrics (rule 8; DB 3, JAM-730): per-core counters, gauges and latency histograms, written by the
//! owning core without locks and read by anyone through [`MetricsSnapshot`].
//!
//! A [`Histogram`] has 64 buckets of nanoseconds: bucket 0 counts 0 and 1 ns, bucket `i` (1..=63) counts values in
//! `[2^i, 2^(i+1))`. Recording is one `leading_zeros` and one atomic add. A snapshot reports the count, sum,
//! minimum and maximum exactly, and percentiles as the upper bound of the bucket that holds them (at most 2x the
//! true value). DB 11 (JAM-738) exports these.

use std::sync::atomic::{AtomicU64, Ordering};

pub const BUCKETS: usize = 64;

/// A log2-bucketed histogram of nanosecond values.
pub struct Histogram {
    buckets: [AtomicU64; BUCKETS],
    count: AtomicU64,
    sum: AtomicU64,
    min: AtomicU64,
    max: AtomicU64,
}

impl Default for Histogram {
    fn default() -> Histogram {
        Histogram {
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            count: AtomicU64::new(0),
            sum: AtomicU64::new(0),
            min: AtomicU64::new(u64::MAX),
            max: AtomicU64::new(0),
        }
    }
}

/// The bucket of `value`: `floor(log2(value))`, with 0 in bucket 0.
pub fn bucket_of(value: u64) -> usize {
    if value <= 1 {
        0
    } else {
        63 - value.leading_zeros() as usize
    }
}

/// The largest value bucket `i` holds.
pub fn bucket_upper(i: usize) -> u64 {
    if i >= 63 { u64::MAX } else { (2u64 << i) - 1 }
}

impl Histogram {
    /// Records one value. Relaxed ordering: each field is an independent statistic, and snapshots are approximate
    /// while recording goes on.
    pub fn record(&self, nanos: u64) {
        self.buckets[bucket_of(nanos)].fetch_add(1, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum.fetch_add(nanos, Ordering::Relaxed);
        self.min.fetch_min(nanos, Ordering::Relaxed);
        self.max.fetch_max(nanos, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> HistogramSnapshot {
        let count = self.count.load(Ordering::Relaxed);
        HistogramSnapshot {
            buckets: std::array::from_fn(|i| self.buckets[i].load(Ordering::Relaxed)),
            count,
            sum: self.sum.load(Ordering::Relaxed),
            min: if count == 0 {
                0
            } else {
                self.min.load(Ordering::Relaxed)
            },
            max: self.max.load(Ordering::Relaxed),
        }
    }
}

/// A copy of a [`Histogram`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistogramSnapshot {
    pub buckets: [u64; BUCKETS],
    pub count: u64,
    pub sum: u64,
    pub min: u64,
    pub max: u64,
}

impl Default for HistogramSnapshot {
    fn default() -> HistogramSnapshot {
        HistogramSnapshot {
            buckets: [0; BUCKETS],
            count: 0,
            sum: 0,
            min: 0,
            max: 0,
        }
    }
}

impl HistogramSnapshot {
    /// The upper bound of the bucket holding quantile `q` (0.0..=1.0), capped at the exact maximum; 0 when empty.
    pub fn quantile(&self, q: f64) -> u64 {
        if self.count == 0 {
            return 0;
        }
        let rank = ((q.clamp(0.0, 1.0) * self.count as f64).ceil() as u64).max(1);
        let mut seen = 0;
        for (i, &n) in self.buckets.iter().enumerate() {
            seen += n;
            if seen >= rank {
                return bucket_upper(i).min(self.max);
            }
        }
        self.max
    }

    pub fn mean(&self) -> u64 {
        self.sum.checked_div(self.count).unwrap_or(0)
    }

    /// Adds `other` into `self` (merging cores).
    pub fn merge(&mut self, other: &HistogramSnapshot) {
        if other.count == 0 {
            return;
        }
        for (a, b) in self.buckets.iter_mut().zip(other.buckets.iter()) {
            *a += b;
        }
        self.min = if self.count == 0 {
            other.min
        } else {
            self.min.min(other.min)
        };
        self.max = self.max.max(other.max);
        self.count += other.count;
        self.sum = self.sum.saturating_add(other.sum);
    }
}

/// Which reactor a core uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReactorKind {
    IoUring,
    Iocp,
    Fallback,
    /// The deterministic runtime's simulated I/O.
    Simulated,
}

impl ReactorKind {
    pub fn label(self) -> &'static str {
        match self {
            ReactorKind::IoUring => "io_uring",
            ReactorKind::Iocp => "iocp",
            ReactorKind::Fallback => "fallback",
            ReactorKind::Simulated => "simulated",
        }
    }

    fn code(self) -> u64 {
        self as u64
    }

    fn from_code(code: u64) -> ReactorKind {
        match code {
            0 => ReactorKind::IoUring,
            1 => ReactorKind::Iocp,
            2 => ReactorKind::Fallback,
            _ => ReactorKind::Simulated,
        }
    }
}

/// One core's live metrics.
pub struct CoreMetrics {
    pub core: usize,
    reactor: AtomicU64,
    /// Tasks waiting in the run queue at the last scheduling round (a gauge).
    pub queue_depth: AtomicU64,
    pub tasks_spawned: AtomicU64,
    pub tasks_completed: AtomicU64,
    pub polls: AtomicU64,
    /// Time inside one `Future::poll` of a task.
    pub poll_time: Histogram,
    pub io_submitted: AtomicU64,
    pub io_completed: AtomicU64,
    /// Time from handing an operation to the reactor until its result is back on the core.
    pub io_latency: Histogram,
    pub messages_sent: AtomicU64,
    pub messages_received: AtomicU64,
}

impl CoreMetrics {
    pub fn new(core: usize, reactor: ReactorKind) -> CoreMetrics {
        CoreMetrics {
            core,
            reactor: AtomicU64::new(reactor.code()),
            queue_depth: AtomicU64::new(0),
            tasks_spawned: AtomicU64::new(0),
            tasks_completed: AtomicU64::new(0),
            polls: AtomicU64::new(0),
            poll_time: Histogram::default(),
            io_submitted: AtomicU64::new(0),
            io_completed: AtomicU64::new(0),
            io_latency: Histogram::default(),
            messages_sent: AtomicU64::new(0),
            messages_received: AtomicU64::new(0),
        }
    }

    pub fn set_reactor(&self, kind: ReactorKind) {
        self.reactor.store(kind.code(), Ordering::Relaxed);
    }

    pub fn reactor(&self) -> ReactorKind {
        ReactorKind::from_code(self.reactor.load(Ordering::Relaxed))
    }

    /// Adds `n` to one of this core's counters.
    pub fn add(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> CoreSnapshot {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        CoreSnapshot {
            core: self.core,
            reactor: self.reactor(),
            queue_depth: get(&self.queue_depth),
            tasks_spawned: get(&self.tasks_spawned),
            tasks_completed: get(&self.tasks_completed),
            polls: get(&self.polls),
            poll_time: self.poll_time.snapshot(),
            io_submitted: get(&self.io_submitted),
            io_completed: get(&self.io_completed),
            io_latency: self.io_latency.snapshot(),
            messages_sent: get(&self.messages_sent),
            messages_received: get(&self.messages_received),
        }
    }
}

/// A copy of one core's metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreSnapshot {
    pub core: usize,
    pub reactor: ReactorKind,
    pub queue_depth: u64,
    pub tasks_spawned: u64,
    pub tasks_completed: u64,
    pub polls: u64,
    pub poll_time: HistogramSnapshot,
    pub io_submitted: u64,
    pub io_completed: u64,
    pub io_latency: HistogramSnapshot,
    pub messages_sent: u64,
    pub messages_received: u64,
}

/// Every core's metrics, plus their sum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricsSnapshot {
    pub cores: Vec<CoreSnapshot>,
}

impl MetricsSnapshot {
    /// Counters summed and histograms merged over all cores; `queue_depth` is the sum of the gauges.
    pub fn total(&self) -> CoreSnapshot {
        let mut total = CoreSnapshot {
            core: usize::MAX,
            reactor: self
                .cores
                .first()
                .map_or(ReactorKind::Fallback, |c| c.reactor),
            queue_depth: 0,
            tasks_spawned: 0,
            tasks_completed: 0,
            polls: 0,
            poll_time: HistogramSnapshot::default(),
            io_submitted: 0,
            io_completed: 0,
            io_latency: HistogramSnapshot::default(),
            messages_sent: 0,
            messages_received: 0,
        };
        for c in &self.cores {
            total.queue_depth += c.queue_depth;
            total.tasks_spawned += c.tasks_spawned;
            total.tasks_completed += c.tasks_completed;
            total.polls += c.polls;
            total.poll_time.merge(&c.poll_time);
            total.io_submitted += c.io_submitted;
            total.io_completed += c.io_completed;
            total.io_latency.merge(&c.io_latency);
            total.messages_sent += c.messages_sent;
            total.messages_received += c.messages_received;
        }
        total
    }

    /// One `key=value` line per core, in the style of the platform events, for logs and the demo.
    pub fn kv_lines(&self) -> Vec<String> {
        self.cores
            .iter()
            .map(|c| {
                format!(
                    "metric=runtime.core core={} reactor={} queue_depth={} tasks_spawned={} tasks_completed={} polls={} poll_p50_ns={} poll_p99_ns={} io_submitted={} io_completed={} io_p50_ns={} io_p99_ns={} io_max_ns={} messages_sent={} messages_received={}",
                    c.core,
                    c.reactor.label(),
                    c.queue_depth,
                    c.tasks_spawned,
                    c.tasks_completed,
                    c.polls,
                    c.poll_time.quantile(0.5),
                    c.poll_time.quantile(0.99),
                    c.io_submitted,
                    c.io_completed,
                    c.io_latency.quantile(0.5),
                    c.io_latency.quantile(0.99),
                    c.io_latency.max,
                    c.messages_sent,
                    c.messages_received,
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_are_powers_of_two() {
        assert_eq!(bucket_of(0), 0);
        assert_eq!(bucket_of(1), 0);
        assert_eq!(bucket_of(2), 1);
        assert_eq!(bucket_of(3), 1);
        assert_eq!(bucket_of(1024), 10);
        assert_eq!(bucket_of(u64::MAX), 63);
        assert_eq!(bucket_upper(0), 1);
        assert_eq!(bucket_upper(10), 2047);
        assert_eq!(bucket_upper(63), u64::MAX);
    }

    #[test]
    fn snapshots_report_exact_extremes_and_bucket_quantiles() {
        let h = Histogram::default();
        assert_eq!(h.snapshot().quantile(0.5), 0);
        assert_eq!(h.snapshot().min, 0);
        for v in 1..=100u64 {
            h.record(v * 1000);
        }
        let s = h.snapshot();
        assert_eq!((s.count, s.min, s.max), (100, 1000, 100_000));
        assert_eq!(s.mean(), 50_500);
        // The 50th value is 50 000, in bucket 15 ([32768, 65536)), reported as 65535.
        assert_eq!(s.quantile(0.5), 65_535);
        assert_eq!(s.quantile(1.0), 100_000, "capped at the maximum");
        let mut merged = HistogramSnapshot::default();
        merged.merge(&s);
        merged.merge(&HistogramSnapshot::default());
        merged.merge(&s);
        assert_eq!((merged.count, merged.min, merged.max), (200, 1000, 100_000));
    }

    #[test]
    fn core_metrics_snapshot_and_total() {
        let a = CoreMetrics::new(0, ReactorKind::IoUring);
        let b = CoreMetrics::new(1, ReactorKind::IoUring);
        CoreMetrics::add(&a.polls, 3);
        CoreMetrics::add(&b.polls, 4);
        a.io_latency.record(500);
        b.set_reactor(ReactorKind::Fallback);
        assert_eq!(b.reactor(), ReactorKind::Fallback);
        let snap = MetricsSnapshot {
            cores: vec![a.snapshot(), b.snapshot()],
        };
        let total = snap.total();
        assert_eq!(total.polls, 7);
        assert_eq!(total.io_latency.count, 1);
        let lines = snap.kv_lines();
        assert!(lines[0].starts_with("metric=runtime.core core=0 reactor=io_uring"));
        assert!(lines[1].contains("reactor=fallback"));
        assert_eq!(ReactorKind::from_code(9), ReactorKind::Simulated);
        assert_eq!(ReactorKind::Iocp.label(), "iocp");
    }
}
