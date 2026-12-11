//! Bind metrics (user decision 16, mirroring DB 35's parse metrics): how long binding takes and which errors it
//! reports.
//!
//! [`bind_statement`](crate::bind_statement) stays pure. [`bind_observed`] wraps it: it times the call with
//! [`Instant`] and records it in a [`BindMetrics`], whose instruments live in a DB 11 [`MetricsRegistry`]:
//!
//! | Name | Kind | Unit | Attributes |
//! | -- | -- | -- | -- |
//! | `crossql.bind.duration` | exponential histogram, scale 3 | `ns` | |
//! | `crossql.bind.errors` | counter | `{error}` | `code`, `sqlstate`, `model` |
//!
//! The error counter is kept here, sharded like DB 11's counters, and a registry source adds it to each snapshot;
//! a series appears once its count is non-zero.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crossdb_catalog::Catalog;
use crossdb_crossql::parse::ParsedStatement;
use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, Histogram, MetricPoint, MetricValue, MetricsRegistry};
use crossdb_types::ty::Type;

use crate::binder::{Session, bind_statement};
use crate::bound::Statement;
use crate::error::{BindError, Code};

/// The duration histogram's scale: 8 buckets per power of two, as the parse metrics.
pub const HISTOGRAM_SCALE: u8 = 3;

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
}

impl Shared {
    fn points(&self, out: &mut Vec<MetricPoint>) {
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
    duration: Arc<Histogram>,
    shared: Arc<Shared>,
}

impl BindMetrics {
    /// Registers the bind metrics in `registry`, with one shard per registry shard.
    pub fn new(registry: &MetricsRegistry) -> BindMetrics {
        let duration = registry.histogram(
            "crossql.bind.duration",
            "ns",
            "Time to bind one statement.",
            HISTOGRAM_SCALE,
        );
        let shared = Arc::new(Shared {
            shards: (0..registry.shards()).map(|_| Cells::default()).collect(),
        });
        let source = Arc::clone(&shared);
        registry.add_source(move |out| source.points(out));
        BindMetrics { duration, shared }
    }

    fn record(&self, shard: usize, nanos: u64, error: Option<Code>) {
        self.duration.record(shard, nanos);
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
    metrics.record(shard, nanos, r.as_ref().err().map(|e| e.code));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_catalog::MemoryCatalog;
    use crossdb_crossql::lex::Dialect;
    use crossdb_crossql::parse::parse;

    #[test]
    fn errors_are_counted_by_code() {
        let registry = MetricsRegistry::new(2, 0);
        let m = BindMetrics::new(&registry);
        let cat = MemoryCatalog::new();
        let mut s = Session::default();
        for src in ["SELECT 1", "SELECT * FROM nowhere", "SELECT * FROM nowhere"] {
            let script = parse(src, Dialect::CrossQl1);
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
        assert!(
            snap.iter()
                .any(|p| p.descriptor.name == "crossql.bind.duration")
        );
    }
}
