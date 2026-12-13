//! Planning metrics (DB 46 decision 12; wiki CrossDB-CrossQL-Reference, "Plan metrics"), recorded in a DB 11
//! [`MetricsRegistry`] as the parse, bind and lowering metrics are:
//!
//! | Name | Kind | Unit | Attributes |
//! | -- | -- | -- | -- |
//! | `crossql.plan.duration` | exponential histogram, scale 3 | `ns` | `kind` |
//! | `crossql.plan.refused` | counter | `{statement}` | `table` |
//! | `crossql.plan.exempt` | counter | `{read}` | `table`, `path` |
//! | `crossql.plan.explain` | counter | `{statement}` | `analyze` |
//!
//! `kind` is the statement's kind: `query`, `change`, `ddl`, `transaction` or `session`. A statement refused under
//! `SCAN POLICY FORBID` counts once, under the table its error names. Each exempt full scan of a statement that runs
//! counts once. `analyze` is `true` for `EXPLAIN ANALYZE` and `false` for `EXPLAIN` (DB 46b decision 8); an
//! `EXPLAIN ANALYZE` the scan policy refuses counts as refused, not as an EXPLAIN. A series appears once it has a
//! value.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use crossdb_bind::ScanPolicy;
use crossdb_bind::bound::{Kind, Statement};
use crossdb_catalog::Catalog;
use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, Histogram, MetricPoint, MetricValue, MetricsRegistry};
use crossdb_ir::Ir;

use crate::build::PlanError;
use crate::explain::{Planned, plan_statement};
use crate::plan::ScanCheck;

/// The histogram's scale: 8 buckets per power of two, as the other CrossQL metrics.
pub const HISTOGRAM_SCALE: u8 = 3;

const KINDS: [&str; 5] = ["query", "change", "ddl", "transaction", "session"];

const DURATION: Descriptor = Descriptor {
    name: "crossql.plan.duration",
    unit: "ns",
    description: "Time to plan one statement.",
};
const REFUSED: Descriptor = Descriptor {
    name: "crossql.plan.refused",
    unit: "{statement}",
    description: "Statements SCAN POLICY FORBID refused, by table.",
};
const EXEMPT: Descriptor = Descriptor {
    name: "crossql.plan.exempt",
    unit: "{read}",
    description: "Full scans an exempt query path allowed, by table and path.",
};
const EXPLAIN: Descriptor = Descriptor {
    name: "crossql.plan.explain",
    unit: "{statement}",
    description: "EXPLAIN statements planned.",
};

fn kind_index(k: &Kind) -> usize {
    match k {
        Kind::Query => 0,
        Kind::Change => 1,
        Kind::Ddl(_) => 2,
        Kind::Transaction(_) => 3,
        Kind::Session(_) => 4,
    }
}

#[derive(Default)]
struct Counts {
    refused: BTreeMap<String, u64>,
    exempt: BTreeMap<(String, String), u64>,
    /// EXPLAINs planned: `[EXPLAIN, EXPLAIN ANALYZE]`.
    explain: [u64; 2],
}

struct Shared {
    durations: [OnceLock<Histogram>; KINDS.len()],
    shards: usize,
    /// Refusals, exemptions and EXPLAINs are rare next to plans, so one lock is enough for them.
    counts: Mutex<Counts>,
}

impl Shared {
    fn points(&self, out: &mut Vec<MetricPoint>) {
        for (k, h) in self.durations.iter().enumerate() {
            if let Some(h) = h.get() {
                out.push(MetricPoint {
                    descriptor: DURATION,
                    attributes: vec![Field::new("kind", KINDS[k])],
                    value: MetricValue::Histogram(h.snapshot()),
                });
            }
        }
        let c = self.counts.lock().unwrap_or_else(|p| p.into_inner());
        for (t, n) in &c.refused {
            out.push(MetricPoint {
                descriptor: REFUSED,
                attributes: vec![Field::new("table", t.as_str())],
                value: MetricValue::Counter(*n),
            });
        }
        for ((t, p), n) in &c.exempt {
            out.push(MetricPoint {
                descriptor: EXEMPT,
                attributes: vec![
                    Field::new("table", t.as_str()),
                    Field::new("path", p.as_str()),
                ],
                value: MetricValue::Counter(*n),
            });
        }
        for (i, analyze) in ["false", "true"].into_iter().enumerate() {
            if c.explain[i] > 0 {
                out.push(MetricPoint {
                    descriptor: EXPLAIN,
                    attributes: vec![Field::new("analyze", analyze)],
                    value: MetricValue::Counter(c.explain[i]),
                });
            }
        }
    }
}

/// The planning metrics. Create it once per registry and share it.
pub struct PlanMetrics {
    shared: Arc<Shared>,
}

impl PlanMetrics {
    /// Registers the planning metrics in `registry`.
    pub fn new(registry: &MetricsRegistry) -> PlanMetrics {
        let shared = Arc::new(Shared {
            durations: std::array::from_fn(|_| OnceLock::new()),
            shards: registry.shards(),
            counts: Mutex::new(Counts::default()),
        });
        let source = Arc::clone(&shared);
        registry.add_source(move |out| source.points(out));
        PlanMetrics { shared }
    }
}

/// Plans as [`plan_statement`] does, and records the call in `metrics` on shard `shard`.
pub fn plan_observed(
    st: &Statement,
    ir: &Ir,
    catalog: &dyn Catalog,
    policy: ScanPolicy,
    metrics: &PlanMetrics,
    shard: usize,
) -> Result<Planned, PlanError> {
    let start = Instant::now();
    let r = plan_statement(st, ir, catalog, policy);
    let nanos = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let s = &metrics.shared;
    s.durations[kind_index(&st.kind)]
        .get_or_init(|| Histogram::new(HISTOGRAM_SCALE, s.shards))
        .record(shard, nanos);
    let mut c = s.counts.lock().unwrap_or_else(|p| p.into_inner());
    match &r {
        Ok(Planned::Explain(_)) => c.explain[0] += 1,
        Ok(Planned::Run(p)) => {
            if st.explain.as_ref().is_some_and(|e| e.analyze) {
                c.explain[1] += 1;
            }
            for a in p.accesses() {
                if a.check == ScanCheck::Exempt
                    && let Some((path, _)) = &a.exemption
                {
                    *c.exempt
                        .entry((a.table.join("."), path.clone()))
                        .or_insert(0) += 1;
                }
            }
        }
        Err(e) => {
            if let Some(t) = &e.table {
                *c.refused.entry(t.clone()).or_insert(0) += 1;
            }
        }
    }
    drop(c);
    r
}
