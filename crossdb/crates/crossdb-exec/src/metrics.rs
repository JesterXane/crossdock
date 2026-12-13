//! Execution metrics (DB 41 decision 10), recorded in a DB 11 [`MetricsRegistry`] as the parse, bind, lowering
//! and planning metrics are:
//!
//! | Name | Kind | Unit | Attributes |
//! | -- | -- | -- | -- |
//! | `crossql.exec.duration` | exponential histogram, scale 3 | `ns` | |
//! | `crossql.exec.rows` | counter | `{row}` | `operator` |
//! | `crossql.exec.rows.out` | counter | `{row}` | `operator` |
//! | `crossql.exec.hash.entries` | counter | `{entry}` | `operator` |
//! | `crossql.exec.build.time` | counter | `ns` | `operator` |
//! | `crossql.exec.probe.time` | counter | `ns` | `operator` |
//! | `crossql.exec.sort.runs` | counter | `{run}` | `operator` |
//! | `crossql.exec.merge.runs` | counter | `{run}` | `operator` |
//! | `crossql.exec.segment_trees` | counter | `{tree}` | `operator` |
//! | `crossql.exec.batches` | counter | `{batch}` | `operator` |
//! | `crossql.exec.morsels` | counter | `{morsel}` | `operator` |
//! | `crossql.exec.spill.bytes` | counter | `By` | `operator` |
//! | `crossql.exec.spill.files` | counter | `{file}` | `operator` |
//! | `crossql.exec.grant.bytes` | exponential histogram, scale 3 | `By` | |
//! | `crossql.exec.cancelled` | counter | `{statement}` | |
//! | `crossql.exec.errors` | counter | `{error}` | `code`, `sqlstate` |
//! | `crossql.exec.written` | counter | `{row}` | `change` |
//! | `crossql.exec.violations` | counter | `{error}` | `sqlstate` |
//!
//! `operator` is the name [`QueryStats`] counts under (`hash join`, `hash aggregate`, `sort`, `result`, ...).
//! `crossql.exec.rows` counts the rows reaching each operator (the pipelines feeding it), and
//! `crossql.exec.rows.out` the rows it produced (DB 42 decision 24). `crossql.exec.hash.entries` counts hash-join
//! build rows and hash-aggregation groups; `build.time` and `probe.time` are a hash join's (a spilled partition's
//! build and probe count as probe time). `crossql.exec.written` counts the rows a DML statement wrote, by `change`
//! (`insert`, `update`, `delete`). `crossql.exec.violations` counts statements that failed on a constraint
//! (SQLSTATE class 23), which also count in `crossql.exec.errors`).
//! `crossql.exec.grant.bytes` records each statement's peak query memory. A cancelled statement (or one past its
//! deadline) counts in `crossql.exec.cancelled` and not in `crossql.exec.errors`. A series appears once it has a
//! value.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, Histogram, MetricPoint, MetricValue, MetricsRegistry};
use crossdb_ir::Ir;
use crossdb_opt::Plan;

use crate::error::Result;
use crate::eval::expr::Env;
use crate::exec::{Options, QueryResult, execute};
use crate::progress::OpStats;
use crate::sched::Workers;
use crate::source::Tables;

/// The histograms' scale: 8 buckets per power of two, as the other CrossQL metrics.
pub const HISTOGRAM_SCALE: u8 = 3;

const DURATION: Descriptor = Descriptor {
    name: "crossql.exec.duration",
    unit: "ns",
    description: "Time to run one statement.",
};
const ROWS: Descriptor = Descriptor {
    name: "crossql.exec.rows",
    unit: "{row}",
    description: "Rows reaching each operator.",
};
const ROWS_OUT: Descriptor = Descriptor {
    name: "crossql.exec.rows.out",
    unit: "{row}",
    description: "Rows each operator produced.",
};
const HASH_ENTRIES: Descriptor = Descriptor {
    name: "crossql.exec.hash.entries",
    unit: "{entry}",
    description: "Rows in each operator's hash tables: hash-join build rows and hash-aggregation groups.",
};
const BUILD_TIME: Descriptor = Descriptor {
    name: "crossql.exec.build.time",
    unit: "ns",
    description: "Time each hash join spent building its hash tables.",
};
const PROBE_TIME: Descriptor = Descriptor {
    name: "crossql.exec.probe.time",
    unit: "ns",
    description: "Time each hash join spent probing them.",
};
const SORT_RUNS: Descriptor = Descriptor {
    name: "crossql.exec.sort.runs",
    unit: "{run}",
    description: "Sorted runs each operator formed, in memory or spilled.",
};
const MERGE_RUNS: Descriptor = Descriptor {
    name: "crossql.exec.merge.runs",
    unit: "{run}",
    description: "Runs of equal keys a merge join found on both sides.",
};
const SEGMENT_TREES: Descriptor = Descriptor {
    name: "crossql.exec.segment_trees",
    unit: "{tree}",
    description: "Segment trees a window operator built.",
};
const WRITTEN: Descriptor = Descriptor {
    name: "crossql.exec.written",
    unit: "{row}",
    description: "Rows DML statements wrote, by change.",
};
const VIOLATIONS: Descriptor = Descriptor {
    name: "crossql.exec.violations",
    unit: "{error}",
    description: "Statements that failed on a constraint, by SQLSTATE.",
};
const BATCHES: Descriptor = Descriptor {
    name: "crossql.exec.batches",
    unit: "{batch}",
    description: "Batches each operator produced.",
};
const MORSELS: Descriptor = Descriptor {
    name: "crossql.exec.morsels",
    unit: "{morsel}",
    description: "Morsels read by the pipelines feeding each operator.",
};
const SPILL_BYTES: Descriptor = Descriptor {
    name: "crossql.exec.spill.bytes",
    unit: "By",
    description: "Bytes each operator wrote to spill files.",
};
const SPILL_FILES: Descriptor = Descriptor {
    name: "crossql.exec.spill.files",
    unit: "{file}",
    description: "Spill files each operator created.",
};
const GRANT: Descriptor = Descriptor {
    name: "crossql.exec.grant.bytes",
    unit: "By",
    description: "Peak query memory of one statement.",
};
const CANCELLED: Descriptor = Descriptor {
    name: "crossql.exec.cancelled",
    unit: "{statement}",
    description: "Statements cancelled or past their deadline.",
};
const ERRORS: Descriptor = Descriptor {
    name: "crossql.exec.errors",
    unit: "{error}",
    description: "Statements that failed while running, by error code.",
};

/// A per-operator metric and how to read it from an operator's counters.
type PerOp = (Descriptor, fn(&OpStats) -> u64);

#[derive(Default)]
struct Counts {
    ops: BTreeMap<String, OpStats>,
    cancelled: u64,
    errors: BTreeMap<(&'static str, &'static str), u64>,
    written: BTreeMap<&'static str, u64>,
    violations: BTreeMap<&'static str, u64>,
}

struct Shared {
    duration: OnceLock<Histogram>,
    grant: OnceLock<Histogram>,
    shards: usize,
    /// Updated once per statement, so one lock is enough.
    counts: Mutex<Counts>,
}

impl Shared {
    fn points(&self, out: &mut Vec<MetricPoint>) {
        for (d, h) in [(DURATION, &self.duration), (GRANT, &self.grant)] {
            if let Some(h) = h.get() {
                out.push(MetricPoint {
                    descriptor: d,
                    attributes: Vec::new(),
                    value: MetricValue::Histogram(h.snapshot()),
                });
            }
        }
        let c = self.counts.lock().unwrap_or_else(|p| p.into_inner());
        let per_op: [PerOp; 12] = [
            (ROWS, |s| s.rows),
            (ROWS_OUT, |s| s.rows_out),
            (HASH_ENTRIES, |s| s.hash_entries),
            (BUILD_TIME, |s| s.build_ns),
            (PROBE_TIME, |s| s.probe_ns),
            (SORT_RUNS, |s| s.sort_runs),
            (MERGE_RUNS, |s| s.merge_runs),
            (SEGMENT_TREES, |s| s.segment_trees),
            (BATCHES, |s| s.batches),
            (MORSELS, |s| s.morsels),
            (SPILL_BYTES, |s| s.spill_bytes),
            (SPILL_FILES, |s| s.spill_files),
        ];
        for (d, get) in per_op {
            for (op, s) in &c.ops {
                let v = get(s);
                if v > 0 {
                    out.push(MetricPoint {
                        descriptor: d.clone(),
                        attributes: vec![Field::new("operator", op.as_str())],
                        value: MetricValue::Counter(v),
                    });
                }
            }
        }
        if c.cancelled > 0 {
            out.push(MetricPoint {
                descriptor: CANCELLED,
                attributes: Vec::new(),
                value: MetricValue::Counter(c.cancelled),
            });
        }
        for ((code, state), n) in &c.errors {
            out.push(MetricPoint {
                descriptor: ERRORS,
                attributes: vec![Field::new("code", *code), Field::new("sqlstate", *state)],
                value: MetricValue::Counter(*n),
            });
        }
        for (change, n) in &c.written {
            out.push(MetricPoint {
                descriptor: WRITTEN,
                attributes: vec![Field::new("change", *change)],
                value: MetricValue::Counter(*n),
            });
        }
        for (state, n) in &c.violations {
            out.push(MetricPoint {
                descriptor: VIOLATIONS,
                attributes: vec![Field::new("sqlstate", *state)],
                value: MetricValue::Counter(*n),
            });
        }
    }
}

/// The execution metrics. Create it once per registry and share it.
pub struct ExecMetrics {
    shared: Arc<Shared>,
}

impl ExecMetrics {
    /// Registers the execution metrics in `registry`.
    pub fn new(registry: &MetricsRegistry) -> ExecMetrics {
        let shared = Arc::new(Shared {
            duration: OnceLock::new(),
            grant: OnceLock::new(),
            shards: registry.shards(),
            counts: Mutex::new(Counts::default()),
        });
        let source = Arc::clone(&shared);
        registry.add_source(move |out| source.points(out));
        ExecMetrics { shared }
    }
}

/// Runs as [`execute`] does, and records the statement in `metrics` on shard `shard`.
#[allow(clippy::too_many_arguments)]
pub async fn execute_observed(
    ir: &Ir,
    plan: &Plan,
    tables: &dyn Tables,
    env: Env,
    workers: &dyn Workers,
    opts: Options,
    metrics: &ExecMetrics,
    shard: usize,
) -> Result<Vec<QueryResult>> {
    let stats = Arc::clone(&opts.stats);
    let memory = Arc::clone(&opts.memory);
    let start = Instant::now();
    let r = execute(ir, plan, tables, env, workers, opts).await;
    let nanos = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let s = &metrics.shared;
    s.duration
        .get_or_init(|| Histogram::new(HISTOGRAM_SCALE, s.shards))
        .record(shard, nanos);
    s.grant
        .get_or_init(|| Histogram::new(HISTOGRAM_SCALE, s.shards))
        .record(shard, memory.peak());
    let mut c = s.counts.lock().unwrap_or_else(|p| p.into_inner());
    for (op, st) in stats.ops() {
        c.ops.entry(op).or_default().add(&st);
    }
    for (change, n) in stats.written() {
        *c.written.entry(change).or_insert(0) += n;
    }
    if let Err(e) = &r {
        if e.code == "CQ-EXEC-0001" {
            c.cancelled += 1;
        } else {
            *c.errors.entry((e.code, e.sqlstate)).or_insert(0) += 1;
            if e.sqlstate.starts_with("23") {
                *c.violations.entry(e.sqlstate).or_insert(0) += 1;
            }
        }
    }
    drop(c);
    r
}
