//! Bind metrics (user decision 16, mirroring DB 35's parse metrics): how long binding takes and which errors it
//! reports.
//!
//! [`bind_statement`](crate::bind_statement) stays pure. [`bind_observed`] wraps it: it times the call with
//! [`Instant`] and records it in a [`BindMetrics`], whose instruments live in a DB 11 [`MetricsRegistry`]:
//!
//! | Name | Kind | Unit | Attributes |
//! | -- | -- | -- | -- |
//! | `crossql.bind.duration` | exponential histogram, scale 3 | `ns` | `construct` |
//! | `crossql.bind.errors` | counter | `{error}` | `code`, `sqlstate`, `model` |
//!
//! `construct` is the parsed statement's [`Construct`] (JAM-1057 decision 25cp), so a statement the binder refuses
//! still has one. The durations, one detached histogram per construct, and the error counter are kept here, sharded like DB 11's counters, and a registry source adds it to each snapshot;
//! a series appears once its count is non-zero.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crossdb_catalog::Catalog;
use crossdb_crossql::construct::{Construct, ConstructHistograms};
use crossdb_crossql::parse::ParsedStatement;
use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, MetricPoint, MetricValue, MetricsRegistry};
use crossdb_types::ty::Type;

use crate::binder::{Session, bind_statement};
use crate::bound::Statement;
use crate::error::{BindError, Code};

/// The duration histogram's scale: 8 buckets per power of two, as the parse metrics.
pub const HISTOGRAM_SCALE: u8 = 3;

const DURATION: Descriptor = Descriptor {
    name: "crossql.bind.duration",
    unit: "ns",
    description: "Time to bind one statement.",
};
const ERRORS: Descriptor = Descriptor {
    name: "crossql.bind.errors",
    unit: "{error}",
    description: "Bind errors reported, by catalogue code.",
};

fn code_index(c: Code) -> usize {
    Code::ALL
        .iter()
        .position(|x| *x == c)
        .expect("every code is in Code::ALL")
}

/// One shard's counts, in their own 128-byte block so two shards never share a cache line.
#[repr(align(128))]
struct Cells {
    errors: [AtomicU64; Code::ALL.len()],
}

impl Default for Cells {
    fn default() -> Cells {
        Cells {
            errors: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }
}

struct Shared {
    shards: Box<[Cells]>,
    durations: ConstructHistograms,
}

impl Shared {
    fn points(&self, out: &mut Vec<MetricPoint>) {
        self.durations.points(&DURATION, &[], out);
        for (i, code) in Code::ALL.iter().enumerate() {
            let n = self.shards.iter().fold(0u64, |a, s| {
                a.wrapping_add(s.errors[i].load(Ordering::Relaxed))
            });
            if n > 0 {
                out.push(MetricPoint {
                    descriptor: ERRORS,
                    attributes: vec![
                        Field::new("code", code.as_str()),
                        Field::new("sqlstate", code.sqlstate()),
                        Field::new("model", code.model()),
                    ],
                    value: MetricValue::Counter(n),
                });
            }
        }
    }
}

/// The binder's metrics. Create it once per registry and share it; recording takes no lock.
pub struct BindMetrics {
    shared: Arc<Shared>,
}

impl BindMetrics {
    /// Registers the bind metrics in `registry`, with one shard per registry shard.
    pub fn new(registry: &MetricsRegistry) -> BindMetrics {
        let shared = Arc::new(Shared {
            shards: (0..registry.shards()).map(|_| Cells::default()).collect(),
            durations: ConstructHistograms::new(HISTOGRAM_SCALE, registry.shards()),
        });
        let source = Arc::clone(&shared);
        registry.add_source(move |out| source.points(out));
        BindMetrics { shared }
    }

    fn record(&self, shard: usize, construct: Construct, nanos: u64, error: Option<Code>) {
        self.shared.durations.record(construct, shard, nanos);
        if let Some(c) = error {
            let cells = &self.shared.shards[shard % self.shared.shards.len()];
            cells.errors[code_index(c)].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Binds as [`bind_statement`] does, and records the call in `metrics` on shard `shard` (modulo the shard count).
pub fn bind_observed(
    src: &str,
    st: &ParsedStatement,
    catalog: &dyn Catalog,
    session: &mut Session,
    given: &[(String, Type)],
    metrics: &BindMetrics,
    shard: usize,
) -> Result<Statement, BindError> {
    let start = Instant::now();
    let r = bind_statement(src, st, catalog, session, given);
    let nanos = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    metrics.record(
        shard,
        Construct::of(st),
        nanos,
        r.as_ref().err().map(|e| e.code),
    );
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_catalog::MemoryCatalog;
    use crossdb_crossql::parse::parse;

    #[test]
    fn errors_are_counted_by_code() {
        let registry = MetricsRegistry::new(2, 0);
        let m = BindMetrics::new(&registry);
        let cat = MemoryCatalog::new();
        let mut s = Session::default();
        for src in ["VALUES (1)", "FROM nowhere", "FROM nowhere"] {
            let script = parse(src);
            let _ = bind_observed(src, &script.statements[0], &cat, &mut s, &[], &m, 1);
        }
        let snap = registry.snapshot(1).points;
        let errs: Vec<_> = snap
            .iter()
            .filter(|p| p.descriptor.name == "crossql.bind.errors")
            .collect();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].value, MetricValue::Counter(2));
        assert_eq!(errs[0].attributes[0], Field::new("code", "CQ-NAME-0001"));
        // One duration series per construct: the three statements are queries, bound or refused.
        let durations: Vec<_> = snap
            .iter()
            .filter(|p| p.descriptor.name == "crossql.bind.duration")
            .collect();
        assert_eq!(durations.len(), 1);
        assert_eq!(durations[0].attributes, [Field::new("construct", "query")]);
        match &durations[0].value {
            MetricValue::Histogram(h) => assert_eq!(h.count, 3),
            v => panic!("{v:?}"),
        }
    }
}
