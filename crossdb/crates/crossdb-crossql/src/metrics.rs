//! Parse metrics (DB 35 telemetry, user decisions 17 to 29): how long parsing takes, how many statements each call
//! reads, which errors it reports, and how many statements and distinct statement shapes (fingerprints) it sees.
//!
//! [`parse`] stays pure. [`parse_observed`] wraps it: it times the call with [`Instant`], fingerprints each parsed
//! statement and records everything in a [`ParseMetrics`], whose instruments live in a DB 11
//! [`MetricsRegistry`]. The metrics:
//!
//! | Name | Kind | Unit | Attributes |
//! | -- | -- | -- | -- |
//! | `crossql.parse.duration` | exponential histogram, scale 3 | `ns` | |
//! | `crossql.parse.statements` | exponential histogram, scale 3 | `{statement}` | |
//! | `crossql.parse.errors` | counter | `{error}` | `code`, `sqlstate` |
//! | `crossql.parse.fingerprints` | counter | `{statement}` | `dialect` |
//! | `crossql.parse.fingerprints.distinct` | gauge | `{fingerprint}` | `dialect` |
//!
//! The two histograms are registry instruments. The counters with attributes and the distinct gauge are kept here,
//! sharded like DB 11's counters, and a registry source adds them to each snapshot. A series appears once its count
//! is non-zero (decision 29). The distinct count is a HyperLogLog estimate ([`crate::hll`]), one sketch per dialect
//! (decision 27).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, Histogram, MetricPoint, MetricValue, MetricsRegistry};

use crate::error::Code;
use crate::fingerprint::{self, Fingerprint};
use crate::hll::Hll;
use crate::lex::Dialect;
use crate::parse::{Script, parse};

/// The scale of both histograms (decisions 22 and 26): 8 buckets per power of two.
pub const HISTOGRAM_SCALE: u8 = 3;

const DIALECTS: [Dialect; 3] = [Dialect::CrossQl1, Dialect::Gql, Dialect::Tsql];

const ERRORS: Descriptor = Descriptor {
    name: "crossql.parse.errors",
    unit: "{error}",
    description: "Lex and parse errors reported, by catalogue code.",
};
const FINGERPRINTS: Descriptor = Descriptor {
    name: "crossql.parse.fingerprints",
    unit: "{statement}",
    description: "Statements parsed and fingerprinted, by dialect.",
};
const DISTINCT: Descriptor = Descriptor {
    name: "crossql.parse.fingerprints.distinct",
    unit: "{fingerprint}",
    description: "Estimated distinct statement fingerprints seen (HyperLogLog), by dialect.",
};

fn dialect_index(d: Dialect) -> usize {
    match d {
        Dialect::CrossQl1 => 0,
        Dialect::Gql => 1,
        Dialect::Tsql => 2,
    }
}

fn code_index(c: Code) -> usize {
    Code::ALL
        .iter()
        .position(|x| *x == c)
        .expect("every code is in Code::ALL")
}

/// One shard's counts, in their own 128-byte block so two shards never share a cache line (as DB 11's counters).
#[repr(align(128))]
#[derive(Default)]
struct Cells {
    errors: [AtomicU64; Code::ALL.len()],
    fingerprints: [AtomicU64; DIALECTS.len()],
}

struct Shared {
    shards: Box<[Cells]>,
    sketches: [Hll; DIALECTS.len()],
}

impl Shared {
    fn errors(&self, i: usize) -> u64 {
        self.shards.iter().fold(0u64, |a, s| {
            a.wrapping_add(s.errors[i].load(Ordering::Relaxed))
        })
    }

    fn fingerprints(&self, i: usize) -> u64 {
        self.shards.iter().fold(0u64, |a, s| {
            a.wrapping_add(s.fingerprints[i].load(Ordering::Relaxed))
        })
    }

    fn points(&self, out: &mut Vec<MetricPoint>) {
        for (i, code) in Code::ALL.iter().enumerate() {
            let n = self.errors(i);
            if n > 0 {
                out.push(MetricPoint {
                    descriptor: ERRORS,
                    attributes: vec![
                        Field::new("code", code.as_str()),
                        Field::new("sqlstate", code.sqlstate()),
                    ],
                    value: MetricValue::Counter(n),
                });
            }
        }
        let counts: Vec<u64> = (0..DIALECTS.len()).map(|i| self.fingerprints(i)).collect();
        for (d, n) in DIALECTS.iter().zip(&counts) {
            if *n > 0 {
                out.push(MetricPoint {
                    descriptor: FINGERPRINTS,
                    attributes: vec![Field::new("dialect", d.name())],
                    value: MetricValue::Counter(*n),
                });
            }
        }
        for ((d, n), sketch) in DIALECTS.iter().zip(&counts).zip(&self.sketches) {
            if *n > 0 {
                out.push(MetricPoint {
                    descriptor: DISTINCT,
                    attributes: vec![Field::new("dialect", d.name())],
                    value: MetricValue::Gauge(sketch.estimate().round() as i64),
                });
            }
        }
    }
}

/// The parser's metrics. Create it once per registry ([`ParseMetrics::new`] adds a snapshot source each time it is
/// called) and share it; recording takes no lock.
pub struct ParseMetrics {
    duration: Arc<Histogram>,
    statements: Arc<Histogram>,
    shared: Arc<Shared>,
}

impl ParseMetrics {
    /// Registers the parse metrics in `registry`, with one shard per registry shard.
    pub fn new(registry: &MetricsRegistry) -> ParseMetrics {
        let duration = registry.histogram(
            "crossql.parse.duration",
            "ns",
            "Time to lex and parse one script.",
            HISTOGRAM_SCALE,
        );
        let statements = registry.histogram(
            "crossql.parse.statements",
            "{statement}",
            "Statements parsed without error per script.",
            HISTOGRAM_SCALE,
        );
        let shared = Arc::new(Shared {
            shards: (0..registry.shards()).map(|_| Cells::default()).collect(),
            sketches: [Hll::new(), Hll::new(), Hll::new()],
        });
        let source = Arc::clone(&shared);
        registry.add_source(move |out| source.points(out));
        ParseMetrics {
            duration,
            statements,
            shared,
        }
    }

    /// Records one call: its time, its statements and their fingerprints, and its errors.
    fn record(&self, shard: usize, nanos: u64, script: &Script, fingerprints: &[Fingerprint]) {
        self.duration.record(shard, nanos);
        self.statements
            .record(shard, script.statements.len() as u64);
        let cells = &self.shared.shards[shard % self.shared.shards.len()];
        for d in &script.diagnostics {
            cells.errors[code_index(d.code)].fetch_add(1, Ordering::Relaxed);
        }
        for f in fingerprints {
            let i = dialect_index(f.dialect);
            cells.fingerprints[i].fetch_add(1, Ordering::Relaxed);
            self.shared.sketches[i].add(f.hash);
        }
    }
}

/// A script parsed by [`parse_observed`], with the fingerprint of each statement (decision 28).
#[derive(Debug, Clone, PartialEq)]
pub struct Observed {
    pub script: Script,
    /// One per statement of `script.statements`, in the same order.
    pub fingerprints: Vec<Fingerprint>,
}

/// Parses `text` as [`parse`] does, and records the call in `metrics` on shard `shard` (taken modulo the shard
/// count; crossdb-rt callers pass their core). Only [`parse`] is timed, not the fingerprinting (decision 22).
pub fn parse_observed(
    text: &str,
    session: Dialect,
    metrics: &ParseMetrics,
    shard: usize,
) -> Observed {
    let start = Instant::now();
    let script = parse(text, session);
    let nanos = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let fingerprints: Vec<Fingerprint> = script
        .statements
        .iter()
        .map(|s| fingerprint::of(text, s))
        .collect();
    metrics.record(shard, nanos, &script, &fingerprints);
    Observed {
        script,
        fingerprints,
    }
}
