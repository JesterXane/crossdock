//! Parse metrics (DB 35 telemetry, user decisions 17 to 29): how long parsing takes, how many statements each call
//! reads, which errors it reports, and how many statements and distinct statement shapes (fingerprints) it sees.
//!
//! [`parse`] stays pure. [`parse_observed`] wraps it: it times the call with [`Instant`], fingerprints each parsed
//! statement and records everything in a [`ParseMetrics`], whose instruments live in a DB 11
//! [`MetricsRegistry`]. The metrics:
//!
//! | Name | Kind | Unit | Attributes |
//! | -- | -- | -- | -- |
//! | `crossql.parse.duration` | exponential histogram, scale 3 | `ns` | `construct` |
//! | `crossql.parse.statements` | exponential histogram, scale 3 | `{statement}` | |
//! | `crossql.parse.errors` | counter | `{error}` | `code`, `sqlstate` |
//! | `crossql.parse.fingerprints` | counter | `{statement}` | |
//! | `crossql.parse.fingerprints.distinct` | gauge | `{fingerprint}` | |
//!
//! `construct` is [`Construct::of_script`]: the statement's kind, `script` for two or more statements and `unknown`
//! for text with an error (JAM-1057 decisions 25cp to 25cr). The duration histograms, one per construct, are
//! detached and reported by a registry source; the statements histogram is a registry instrument. The counters and the distinct gauge are kept here, sharded like DB
//! 11's counters, and a registry source adds them to each snapshot. A series appears once its count is non-zero
//! (decision 29). The distinct count is a HyperLogLog estimate ([`crate::hll`]) (decision 27; one sketch since CrossQL
//! has no dialects, JAM-1057 decision 25ay).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, Histogram, MetricPoint, MetricValue, MetricsRegistry};

use crate::construct::{Construct, ConstructHistograms};
use crate::error::Code;
use crate::fingerprint::{self, Fingerprint};
use crate::hll::Hll;
use crate::parse::{Script, parse};

/// The scale of both histograms (decisions 22 and 26): 8 buckets per power of two.
pub const HISTOGRAM_SCALE: u8 = 3;

const DURATION: Descriptor = Descriptor {
    name: "crossql.parse.duration",
    unit: "ns",
    description: "Time to lex and parse one script.",
};
const ERRORS: Descriptor = Descriptor {
    name: "crossql.parse.errors",
    unit: "{error}",
    description: "Lex and parse errors reported, by catalogue code.",
};
const FINGERPRINTS: Descriptor = Descriptor {
    name: "crossql.parse.fingerprints",
    unit: "{statement}",
    description: "Statements parsed and fingerprinted.",
};
const DISTINCT: Descriptor = Descriptor {
    name: "crossql.parse.fingerprints.distinct",
    unit: "{fingerprint}",
    description: "Estimated distinct statement fingerprints seen (HyperLogLog).",
};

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
    fingerprints: AtomicU64,
}

struct Shared {
    shards: Box<[Cells]>,
    durations: ConstructHistograms,
    sketch: Hll,
}

impl Shared {
    fn errors(&self, i: usize) -> u64 {
        self.shards.iter().fold(0u64, |a, s| {
            a.wrapping_add(s.errors[i].load(Ordering::Relaxed))
        })
    }

    fn fingerprints(&self) -> u64 {
        self.shards.iter().fold(0u64, |a, s| {
            a.wrapping_add(s.fingerprints.load(Ordering::Relaxed))
        })
    }

    fn shared_estimate(&self) -> i64 {
        self.sketch.estimate().round() as i64
    }

    fn points(&self, out: &mut Vec<MetricPoint>) {
        self.durations.points(&DURATION, &[], out);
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
        let n = self.fingerprints();
        if n > 0 {
            out.push(MetricPoint {
                descriptor: FINGERPRINTS,
                attributes: Vec::new(),
                value: MetricValue::Counter(n),
            });
            out.push(MetricPoint {
                descriptor: DISTINCT,
                attributes: Vec::new(),
                value: MetricValue::Gauge(self.shared_estimate()),
            });
        }
    }
}

/// The parser's metrics. Create it once per registry ([`ParseMetrics::new`] adds a snapshot source each time it is
/// called) and share it; recording takes no lock.
pub struct ParseMetrics {
    statements: Arc<Histogram>,
    shared: Arc<Shared>,
}

impl ParseMetrics {
    /// Registers the parse metrics in `registry`, with one shard per registry shard.
    pub fn new(registry: &MetricsRegistry) -> ParseMetrics {
        let statements = registry.histogram(
            "crossql.parse.statements",
            "{statement}",
            "Statements parsed without error per script.",
            HISTOGRAM_SCALE,
        );
        let shared = Arc::new(Shared {
            shards: (0..registry.shards()).map(|_| Cells::default()).collect(),
            durations: ConstructHistograms::new(HISTOGRAM_SCALE, registry.shards()),
            sketch: Hll::new(),
        });
        let source = Arc::clone(&shared);
        registry.add_source(move |out| source.points(out));
        ParseMetrics { statements, shared }
    }

    /// Records one call: its time, its statements and their fingerprints, and its errors.
    fn record(&self, shard: usize, nanos: u64, script: &Script, fingerprints: &[Fingerprint]) {
        self.shared
            .durations
            .record(Construct::of_script(script), shard, nanos);
        self.statements
            .record(shard, script.statements.len() as u64);
        let cells = &self.shared.shards[shard % self.shared.shards.len()];
        for d in &script.diagnostics {
            cells.errors[code_index(d.code)].fetch_add(1, Ordering::Relaxed);
        }
        for f in fingerprints {
            cells.fingerprints.fetch_add(1, Ordering::Relaxed);
            self.shared.sketch.add(f.hash);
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
pub fn parse_observed(text: &str, metrics: &ParseMetrics, shard: usize) -> Observed {
    let start = Instant::now();
    let script = parse(text);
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
