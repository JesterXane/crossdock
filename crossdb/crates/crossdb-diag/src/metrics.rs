//! Metrics (DB 11 design decisions 9 and 10): counters, gauges and exponential histograms, sharded per core.
//!
//! Each instrument keeps one slot per shard. The caller passes its shard index (crossdb-rt passes the core it runs
//! on), so recording is one relaxed atomic add on memory no other core writes, with no lock and no thread-local
//! lookup. A [`MetricsRegistry::snapshot`] sums the shards.
//!
//! Histograms use the OpenTelemetry exponential bucket layout (OTLP `ExponentialHistogramDataPoint`): at scale `s`
//! the base is `2^(2^-s)`, and bucket `i` holds the values `v` with `base^i < v <= base^(i+1)`. They record
//! non-negative integers (nanoseconds, bytes, counts); zero goes in the zero bucket.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::error::Field;

/// Pads a value to its own 128-byte block, so two shards never share a cache line (128 covers the adjacent-line
/// prefetcher pairs on x86_64 and the 128-byte lines of some aarch64 cores).
#[repr(align(128))]
#[derive(Default)]
struct Padded<T>(T);

/// A monotonic counter.
pub struct Counter {
    shards: Box<[Padded<AtomicU64>]>,
}

impl Counter {
    fn new(shards: usize) -> Counter {
        Counter {
            shards: (0..shards.max(1)).map(|_| Padded::default()).collect(),
        }
    }

    /// Adds `n` on shard `shard` (taken modulo the shard count).
    #[inline]
    pub fn add(&self, shard: usize, n: u64) {
        self.shards[shard % self.shards.len()]
            .0
            .fetch_add(n, Ordering::Relaxed);
    }

    /// The total over every shard.
    pub fn value(&self) -> u64 {
        self.shards
            .iter()
            .fold(0u64, |a, s| a.wrapping_add(s.0.load(Ordering::Relaxed)))
    }
}

/// A value that goes up and down (for example, buffered records). Not sharded: gauges are set, not summed.
#[derive(Default)]
pub struct Gauge(AtomicI64);

impl Gauge {
    pub fn set(&self, v: i64) {
        self.0.store(v, Ordering::Relaxed);
    }

    pub fn add(&self, v: i64) {
        self.0.fetch_add(v, Ordering::Relaxed);
    }

    pub fn value(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// The highest scale a histogram may use: 2^5 = 32 buckets per power of two, 2048 buckets per shard.
pub const MAX_SCALE: u8 = 5;

struct HistShard {
    zero: AtomicU64,
    count: AtomicU64,
    sum: AtomicU64,
    min: AtomicU64,
    max: AtomicU64,
    buckets: Box<[AtomicU64]>,
}

/// An exponential histogram of non-negative integers at a fixed scale.
pub struct Histogram {
    scale: u8,
    shards: Box<[Padded<HistShard>]>,
}

/// The bucket index of `v >= 1` at `scale`: the `i` with `base^i < v <= base^(i+1)`, `base = 2^(2^-scale)`.
///
/// For a power of two `2^k` this is exactly `k * 2^scale - 1`. Otherwise it is `floor(log2(v) * 2^scale)`, computed
/// in `f64`; for `v` within one `f64` rounding step of a bucket boundary that can land one bucket off.
pub fn bucket_index(v: u64, scale: u8) -> i32 {
    debug_assert!(v >= 1);
    let per_octave = 1i32 << scale;
    if v.is_power_of_two() {
        return v.trailing_zeros() as i32 * per_octave - 1;
    }
    ((v as f64).log2() * f64::from(per_octave)).floor() as i32
}

/// The lower boundary (exclusive) of bucket `i` at `scale`: `base^i`.
pub fn bucket_lower(i: i32, scale: u8) -> f64 {
    (f64::from(i) / f64::from(1u32 << scale)).exp2()
}

impl Histogram {
    /// A histogram at `scale` (at most [`MAX_SCALE`]) with `shards` shards, kept outside the registry: for a metric
    /// with attributes, whose owner reports each attribute set's [`Histogram::snapshot`] from a source.
    pub fn new(scale: u8, shards: usize) -> Histogram {
        let scale = scale.min(MAX_SCALE);
        let buckets = 64usize << scale;
        Histogram {
            scale,
            shards: (0..shards.max(1))
                .map(|_| {
                    Padded(HistShard {
                        zero: AtomicU64::new(0),
                        count: AtomicU64::new(0),
                        sum: AtomicU64::new(0),
                        min: AtomicU64::new(u64::MAX),
                        max: AtomicU64::new(0),
                        buckets: (0..buckets).map(|_| AtomicU64::new(0)).collect(),
                    })
                })
                .collect(),
        }
    }

    pub fn scale(&self) -> u8 {
        self.scale
    }

    /// Records `v` on shard `shard` (taken modulo the shard count).
    #[inline]
    pub fn record(&self, shard: usize, v: u64) {
        let s = &self.shards[shard % self.shards.len()].0;
        s.count.fetch_add(1, Ordering::Relaxed);
        s.sum.fetch_add(v, Ordering::Relaxed);
        s.min.fetch_min(v, Ordering::Relaxed);
        s.max.fetch_max(v, Ordering::Relaxed);
        if v == 0 {
            s.zero.fetch_add(1, Ordering::Relaxed);
        } else {
            // Slot 0 holds index -1 (v = 1, since base^-1 < 1 <= base^0); slot i + 1 holds index i.
            let slot = (bucket_index(v, self.scale) + 1) as usize;
            s.buckets[slot.min(s.buckets.len() - 1)].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The histogram summed over every shard.
    pub fn snapshot(&self) -> HistogramPoint {
        let n = self.shards[0].0.buckets.len();
        let mut counts = vec![0u64; n];
        let (mut zero, mut count, mut sum, mut min, mut max) = (0u64, 0u64, 0u64, u64::MAX, 0u64);
        for s in self.shards.iter() {
            let s = &s.0;
            zero += s.zero.load(Ordering::Relaxed);
            count += s.count.load(Ordering::Relaxed);
            sum = sum.wrapping_add(s.sum.load(Ordering::Relaxed));
            min = min.min(s.min.load(Ordering::Relaxed));
            max = max.max(s.max.load(Ordering::Relaxed));
            for (c, b) in counts.iter_mut().zip(s.buckets.iter()) {
                *c += b.load(Ordering::Relaxed);
            }
        }
        // Trim empty buckets at both ends; slot 0 is index -1.
        let first = counts.iter().position(|&c| c != 0);
        let (offset, positive) = match first {
            None => (0, Vec::new()),
            Some(f) => {
                let last = counts.iter().rposition(|&c| c != 0).unwrap_or(f);
                (f as i32 - 1, counts[f..=last].to_vec())
            }
        };
        HistogramPoint {
            scale: self.scale,
            count,
            sum,
            zero_count: zero,
            offset,
            positive,
            min: (count > 0).then_some(min),
            max: (count > 0).then_some(max),
        }
    }
}

/// A histogram's state at one moment, in the OTLP layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistogramPoint {
    pub scale: u8,
    pub count: u64,
    pub sum: u64,
    pub zero_count: u64,
    /// The index of `positive[0]`.
    pub offset: i32,
    pub positive: Vec<u64>,
    pub min: Option<u64>,
    pub max: Option<u64>,
}

/// What a metric is.
#[derive(Clone)]
pub enum Instrument {
    Counter(Arc<Counter>),
    Gauge(Arc<Gauge>),
    Histogram(Arc<Histogram>),
}

/// A metric's name, unit and description (OTLP `Metric` fields 1-3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descriptor {
    pub name: &'static str,
    pub unit: &'static str,
    pub description: &'static str,
}

/// One metric's value in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetricValue {
    /// A cumulative, monotonic sum.
    Counter(u64),
    Gauge(i64),
    /// An exponential histogram (this crate's [`Histogram`]).
    Histogram(HistogramPoint),
    /// An explicit-bucket histogram (OTLP `Histogram`), for histograms kept elsewhere with fixed bounds, such as
    /// crossdb-rt's log2 buckets.
    Explicit(ExplicitPoint),
}

/// An explicit-bucket histogram's state: bucket `i` counts the values `v` with `bounds[i-1] < v <= bounds[i]`
/// (the first bucket has no lower bound, the last no upper bound), so `counts` has one more entry than `bounds`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplicitPoint {
    pub count: u64,
    pub sum: u64,
    pub bounds: Vec<u64>,
    pub counts: Vec<u64>,
    pub min: Option<u64>,
    pub max: Option<u64>,
}

/// One metric in a snapshot: one series, named by its descriptor and attributes (for example `core=3`).
#[derive(Debug, Clone, PartialEq)]
pub struct MetricPoint {
    pub descriptor: Descriptor,
    pub attributes: Vec<Field>,
    pub value: MetricValue,
}

/// Every metric at one moment. Counters and histograms are cumulative since `start_unix_nano`.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricsSnapshot {
    pub start_unix_nano: u64,
    pub time_unix_nano: u64,
    pub points: Vec<MetricPoint>,
}

/// Creates and holds every metric. Registering a name twice returns the first instrument, so crates can look their
/// metrics up by name without sharing handles.
pub struct MetricsRegistry {
    shards: usize,
    start_unix_nano: u64,
    metrics: Mutex<Vec<(Descriptor, Instrument)>>,
    sources: Mutex<Vec<Source>>,
}

/// A function that adds metrics kept outside the registry to each snapshot.
pub type Source = Box<dyn Fn(&mut Vec<MetricPoint>) + Send + Sync>;

impl MetricsRegistry {
    /// A registry whose instruments have `shards` shards (normally the number of cores the runtime uses).
    pub fn new(shards: usize, start_unix_nano: u64) -> MetricsRegistry {
        MetricsRegistry {
            shards: shards.max(1),
            start_unix_nano,
            metrics: Mutex::new(Vec::new()),
            sources: Mutex::new(Vec::new()),
        }
    }

    pub fn shards(&self) -> usize {
        self.shards
    }

    fn get_or_add(&self, d: Descriptor, make: impl FnOnce() -> Instrument) -> Instrument {
        let mut m = self.metrics.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, i)) = m.iter().find(|(x, _)| x.name == d.name) {
            return i.clone();
        }
        let i = make();
        m.push((d, i.clone()));
        i
    }

    /// The counter named `name`; created on first use. Panics if `name` is already another kind of instrument.
    pub fn counter(
        &self,
        name: &'static str,
        unit: &'static str,
        description: &'static str,
    ) -> Arc<Counter> {
        let shards = self.shards;
        match self.get_or_add(
            Descriptor {
                name,
                unit,
                description,
            },
            || Instrument::Counter(Arc::new(Counter::new(shards))),
        ) {
            Instrument::Counter(c) => c,
            _ => panic!("metric {name} is registered as another instrument kind"),
        }
    }

    /// The gauge named `name`; created on first use.
    pub fn gauge(
        &self,
        name: &'static str,
        unit: &'static str,
        description: &'static str,
    ) -> Arc<Gauge> {
        match self.get_or_add(
            Descriptor {
                name,
                unit,
                description,
            },
            || Instrument::Gauge(Arc::new(Gauge::default())),
        ) {
            Instrument::Gauge(g) => g,
            _ => panic!("metric {name} is registered as another instrument kind"),
        }
    }

    /// The histogram named `name` at `scale` (at most [`MAX_SCALE`]); created on first use.
    pub fn histogram(
        &self,
        name: &'static str,
        unit: &'static str,
        description: &'static str,
        scale: u8,
    ) -> Arc<Histogram> {
        let shards = self.shards;
        match self.get_or_add(
            Descriptor {
                name,
                unit,
                description,
            },
            || Instrument::Histogram(Arc::new(Histogram::new(scale, shards))),
        ) {
            Instrument::Histogram(h) => h,
            _ => panic!("metric {name} is registered as another instrument kind"),
        }
    }

    /// Adds a source: metrics kept elsewhere (crossdb-rt's per-core metrics) that each snapshot reads, after the
    /// registry's own. The source reads its state when the snapshot is taken, so the code that keeps the metrics
    /// does nothing extra while it records them.
    pub fn add_source(&self, source: impl Fn(&mut Vec<MetricPoint>) + Send + Sync + 'static) {
        self.sources
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Box::new(source));
    }

    /// Every metric now: the registry's in registration order, then each source's.
    pub fn snapshot(&self, time_unix_nano: u64) -> MetricsSnapshot {
        let m = self.metrics.lock().unwrap_or_else(|p| p.into_inner());
        let mut points: Vec<MetricPoint> = m
            .iter()
            .map(|(d, i)| MetricPoint {
                descriptor: d.clone(),
                attributes: Vec::new(),
                value: match i {
                    Instrument::Counter(c) => MetricValue::Counter(c.value()),
                    Instrument::Gauge(g) => MetricValue::Gauge(g.value()),
                    Instrument::Histogram(h) => MetricValue::Histogram(h.snapshot()),
                },
            })
            .collect();
        drop(m);
        for source in self
            .sources
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
        {
            source(&mut points);
        }
        MetricsSnapshot {
            start_unix_nano: self.start_unix_nano,
            time_unix_nano,
            points,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_sum_their_shards() {
        let r = MetricsRegistry::new(4, 0);
        let c = r.counter("pages.read", "{page}", "Pages read.");
        for shard in 0..10 {
            c.add(shard, 2);
        }
        assert_eq!(c.value(), 20);
        assert!(Arc::ptr_eq(
            &c,
            &r.counter("pages.read", "{page}", "Pages read.")
        ));
    }

    #[test]
    fn one_is_bucket_minus_one_at_every_scale() {
        for scale in 0..=MAX_SCALE {
            assert_eq!(bucket_index(1, scale), -1);
        }
    }

    #[test]
    fn powers_of_two_land_exactly_on_their_bucket() {
        for scale in 0..=MAX_SCALE {
            for k in 1..63u32 {
                let i = bucket_index(1u64 << k, scale);
                assert_eq!(i, k as i32 * (1 << scale) - 1, "scale {scale} k {k}");
                // The next integer is above the boundary, so in a higher bucket.
                assert!(
                    bucket_index((1u64 << k) + 1, scale) > i,
                    "scale {scale} k {k}"
                );
            }
        }
    }

    #[test]
    fn every_value_is_inside_its_buckets_bounds() {
        for scale in 0..=MAX_SCALE {
            let mut v = 2u64;
            while v < 1 << 40 {
                let i = bucket_index(v, scale);
                let (lo, hi) = (bucket_lower(i, scale), bucket_lower(i + 1, scale));
                assert!(
                    lo < v as f64 * (1.0 + 1e-12) && v as f64 <= hi * (1.0 + 1e-12),
                    "v {v} scale {scale}"
                );
                v = v * 3 / 2 + 1;
            }
        }
    }

    #[test]
    fn a_histogram_snapshot_merges_shards_and_trims_buckets() {
        let r = MetricsRegistry::new(2, 0);
        let h = r.histogram("latency", "ns", "Latency.", 0);
        h.record(0, 0);
        h.record(1, 1);
        h.record(0, 3);
        h.record(1, 4);
        h.record(0, 1000);
        let p = h.snapshot();
        assert_eq!((p.count, p.sum, p.zero_count), (5, 1008, 1));
        assert_eq!((p.min, p.max), (Some(0), Some(1000)));
        // Scale 0: 1 -> -1, 3 and 4 -> 1 (2 < v <= 4), 1000 -> 9 (512 < v <= 1024).
        assert_eq!(p.offset, -1);
        assert_eq!(p.positive, vec![1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 1]);
    }

    #[test]
    fn an_empty_histogram_has_no_buckets_and_no_min() {
        let r = MetricsRegistry::new(1, 0);
        let p = r.histogram("h", "ns", "H.", 3).snapshot();
        assert_eq!(
            (p.count, p.offset, p.positive.len(), p.min),
            (0, 0, 0, None)
        );
    }

    #[test]
    fn sources_add_their_points_after_the_registrys() {
        let r = MetricsRegistry::new(1, 0);
        r.counter("own", "1", "Own.").add(0, 1);
        r.add_source(|out| {
            for core in 0..2i64 {
                out.push(MetricPoint {
                    descriptor: Descriptor {
                        name: "runtime.core.polls",
                        unit: "{poll}",
                        description: "Polls.",
                    },
                    attributes: vec![Field::new("core", core)],
                    value: MetricValue::Counter(10 + core as u64),
                });
            }
        });
        let s = r.snapshot(1);
        assert_eq!(s.points.len(), 3);
        assert_eq!(s.points[2].attributes, vec![Field::new("core", 1i64)]);
        assert_eq!(s.points[2].value, MetricValue::Counter(11));
    }

    #[test]
    fn a_snapshot_lists_metrics_in_registration_order() {
        let r = MetricsRegistry::new(1, 5);
        r.counter("a", "1", "A.").add(0, 1);
        r.gauge("b", "1", "B.").set(-3);
        let s = r.snapshot(9);
        assert_eq!((s.start_unix_nano, s.time_unix_nano), (5, 9));
        assert_eq!(s.points[0].value, MetricValue::Counter(1));
        assert_eq!(s.points[1].value, MetricValue::Gauge(-3));
    }
}
