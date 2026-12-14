//! Lowering metrics (DB 37 decisions 17 and 58, mirroring the parse and bind metrics): how long lowering takes,
//! how large the IR it builds is, and which errors it reports.
//!
//! [`lower`](crate::lower) stays pure. [`lower_observed`] wraps it: it times the call with [`Instant`] and records
//! it in a [`LowerMetrics`], whose series a DB 11 [`MetricsRegistry`] source adds to each snapshot:
//!
//! | Name | Kind | Unit | Attributes |
//! | -- | -- | -- | -- |
//! | `crossql.lower.duration` | exponential histogram, scale 3 | `ns` | `kind`, `model`, `construct` |
//! | `crossql.lower.nodes` | exponential histogram, scale 3 | `{node}` | `kind`, `model` |
//! | `crossql.lower.columns` | exponential histogram, scale 3 | `{column}` | `kind`, `model` |
//! | `crossql.lower.errors` | counter | `{error}` | `code`, `sqlstate`, `kind` |
//!
//! `kind` is the statement's kind: `query`, `change`, `ddl`, `transaction` or `session`. `model` is every model
//! family the IR uses, in alphabetical order and joined by `+` (decision 58): `document`, `graph`, `hierarchy`,
//! `relational`, `search` and `time-series`, or `-` for none (transaction and session statements). A family is
//! used when one of its operators or functions is in the IR ([`families`]); every operator that belongs to no
//! other family is relational. An error has no IR, so its series has no `model`. `construct` is the statement's
//! [`Construct`] (JAM-1057 decision 25cp). A series appears once it has a value.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use crossdb_bind::bound::{Kind, Statement};
use crossdb_crossql::construct::Construct;
use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, Histogram, MetricPoint, MetricValue, MetricsRegistry};
use crossdb_ir::{Expr, Func, Ir, Op};

use crate::{LowerError, Result};

/// The histograms' scale: 8 buckets per power of two, as the parse and bind metrics.
pub const HISTOGRAM_SCALE: u8 = 3;

/// The model families, in the order the `model` attribute lists them.
pub const FAMILIES: [&str; 6] = [
    "document",
    "graph",
    "hierarchy",
    "relational",
    "search",
    "time-series",
];

const KINDS: [&str; 5] = ["query", "change", "ddl", "transaction", "session"];

/// The error codes lowering reports.
const CODES: [(&str, &str); 3] = [
    ("CQ-LOWER-0001", "54001"),
    ("CQ-LOWER-0002", "54001"),
    ("XX000", "XX000"),
];

const DESCRIPTORS: [Descriptor; 3] = [
    Descriptor {
        name: "crossql.lower.duration",
        unit: "ns",
        description: "Time to lower one statement to the IR.",
    },
    Descriptor {
        name: "crossql.lower.nodes",
        unit: "{node}",
        description: "Nodes in one statement's IR.",
    },
    Descriptor {
        name: "crossql.lower.columns",
        unit: "{column}",
        description: "Columns in one statement's IR.",
    },
];

const ERRORS: Descriptor = Descriptor {
    name: "crossql.lower.errors",
    unit: "{error}",
    description: "Lowering errors reported, by code.",
};

const SERIES: usize = KINDS.len() << FAMILIES.len();

fn kind_index(k: &Kind) -> usize {
    match k {
        Kind::Query => 0,
        Kind::Change => 1,
        Kind::Ddl(_) => 2,
        Kind::Transaction(_) => 3,
        Kind::Session(_) => 4,
    }
}

/// The model families `ir` uses, as a bit set over [`FAMILIES`].
pub fn families(ir: &Ir) -> u8 {
    const DOCUMENT: u8 = 1;
    const GRAPH: u8 = 2;
    const HIERARCHY: u8 = 4;
    const RELATIONAL: u8 = 8;
    const SEARCH: u8 = 16;
    const TIME_SERIES: u8 = 32;
    let mut set = 0;
    for (_, n) in ir.nodes() {
        set |= match &n.op {
            Op::Match { .. }
            | Op::Expand { .. }
            | Op::PathSearch { .. }
            | Op::WcojJoin { .. }
            | Op::GraphChange { .. }
            | Op::CreatePropertyGraph { .. }
            | Op::AlterPropertyGraph { .. }
            | Op::DropPropertyGraph { .. } => GRAPH,
            Op::DocNavigate { .. } | Op::JsonTable { .. } => DOCUMENT,
            Op::TreeAncestors { .. } | Op::TreeDescendants { .. } => HIERARCHY,
            Op::TopKByScore { .. } => SEARCH,
            Op::AsOf { .. } | Op::TimeBucket { .. } | Op::GapFill { .. } => TIME_SERIES,
            Op::Transaction { .. } | Op::Session { .. } => 0,
            _ => RELATIONAL,
        };
    }
    for e in ir.exprs() {
        set |= match e {
            Expr::Navigate { .. } | Expr::Has { .. } | Expr::Current => DOCUMENT,
            Expr::Call { func, .. } => match func {
                Func::IsJson
                | Func::JsonExists
                | Func::FormatJson
                | Func::JsonValue
                | Func::JsonQuery
                | Func::JsonObject
                | Func::JsonArray
                | Func::JsonSerialize
                | Func::JsonScalar
                | Func::JsonParse
                | Func::DocSet => DOCUMENT,
                Func::IsLabeled
                | Func::IsDirected
                | Func::IsSourceOf
                | Func::IsDestinationOf
                | Func::Path => GRAPH,
                Func::IsDescendant | Func::IsAncestor | Func::Level => HIERARCHY,
                _ => 0,
            },
            _ => 0,
        };
    }
    set
}

/// The `model` attribute of a family set.
pub fn model(set: u8) -> String {
    let names: Vec<&str> = FAMILIES
        .iter()
        .enumerate()
        .filter(|(i, _)| set & (1 << i) != 0)
        .map(|(_, n)| *n)
        .collect();
    if names.is_empty() {
        "-".into()
    } else {
        names.join("+")
    }
}

/// One shard's error counts, in their own 128-byte block so two shards never share a cache line.
#[repr(align(128))]
struct Cells {
    errors: [AtomicU64; CODES.len() * KINDS.len()],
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
    /// One histogram per metric, statement kind and family set, created when first recorded. The duration's
    /// slots stay empty: its series are in `durations`.
    histograms: Box<[OnceLock<Histogram>]>,
    /// The duration's histograms: per construct, one per statement kind and family set, each created when first
    /// recorded.
    durations: [OnceLock<Box<[OnceLock<Histogram>]>>; Construct::ALL.len()],
}

fn series_attributes(s: usize) -> Vec<Field> {
    vec![
        Field::new("kind", KINDS[s >> FAMILIES.len()]),
        Field::new("model", model((s & ((1 << FAMILIES.len()) - 1)) as u8)),
    ]
}

impl Shared {
    fn points(&self, out: &mut Vec<MetricPoint>) {
        for (c, d) in Construct::ALL.iter().zip(&self.durations) {
            let Some(d) = d.get() else { continue };
            for (s, h) in d.iter().enumerate() {
                if let Some(h) = h.get() {
                    let mut attributes = series_attributes(s);
                    attributes.push(Field::new("construct", c.as_str()));
                    out.push(MetricPoint {
                        descriptor: DESCRIPTORS[0].clone(),
                        attributes,
                        value: MetricValue::Histogram(h.snapshot()),
                    });
                }
            }
        }
        for (m, d) in DESCRIPTORS.iter().enumerate().skip(1) {
            for s in 0..SERIES {
                if let Some(h) = self.histograms[m * SERIES + s].get() {
                    out.push(MetricPoint {
                        descriptor: d.clone(),
                        attributes: series_attributes(s),
                        value: MetricValue::Histogram(h.snapshot()),
                    });
                }
            }
        }
        for (c, (code, sqlstate)) in CODES.iter().enumerate() {
            for (k, kind) in KINDS.iter().enumerate() {
                let i = c * KINDS.len() + k;
                let n = self.shards.iter().fold(0u64, |a, s| {
                    a.wrapping_add(s.errors[i].load(Ordering::Relaxed))
                });
                if n > 0 {
                    out.push(MetricPoint {
                        descriptor: ERRORS,
                        attributes: vec![
                            Field::new("code", *code),
                            Field::new("sqlstate", *sqlstate),
                            Field::new("kind", *kind),
                        ],
                        value: MetricValue::Counter(n),
                    });
                }
            }
        }
    }
}

/// Lowering's metrics. Create it once per registry and share it; recording takes no lock.
pub struct LowerMetrics {
    shared: Arc<Shared>,
}

impl LowerMetrics {
    /// Registers the lowering metrics in `registry`, with one shard per registry shard.
    pub fn new(registry: &MetricsRegistry) -> LowerMetrics {
        let shared = Arc::new(Shared {
            shards: (0..registry.shards()).map(|_| Cells::default()).collect(),
            histograms: (0..DESCRIPTORS.len() * SERIES)
                .map(|_| OnceLock::new())
                .collect(),
            durations: std::array::from_fn(|_| OnceLock::new()),
        });
        let source = Arc::clone(&shared);
        registry.add_source(move |out| source.points(out));
        LowerMetrics { shared }
    }

    fn record(
        &self,
        shard: usize,
        kind: usize,
        construct: Construct,
        r: std::result::Result<(u8, u64, u64), &LowerError>,
        nanos: u64,
    ) {
        match r {
            Ok((set, nodes, cols)) => {
                let s = (kind << FAMILIES.len()) | usize::from(set);
                let shards = self.shared.shards.len();
                self.shared.durations[construct.index()]
                    .get_or_init(|| (0..SERIES).map(|_| OnceLock::new()).collect())[s]
                    .get_or_init(|| Histogram::new(HISTOGRAM_SCALE, shards))
                    .record(shard, nanos);
                for (m, v) in [(1, nodes), (2, cols)] {
                    self.shared.histograms[m * SERIES + s]
                        .get_or_init(|| Histogram::new(HISTOGRAM_SCALE, shards))
                        .record(shard, v);
                }
            }
            Err(e) => {
                let c = CODES
                    .iter()
                    .position(|x| x.0 == e.code)
                    .unwrap_or(CODES.len() - 1);
                let cells = &self.shared.shards[shard % self.shared.shards.len()];
                cells.errors[c * KINDS.len() + kind].fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Lowers as [`lower`] does, and records the call in `metrics` on shard `shard` (modulo the shard count).
pub fn lower_observed(st: &Statement, metrics: &LowerMetrics, shard: usize) -> Result<Ir> {
    lower_located_observed(st, metrics, shard).map(|(ir, _)| ir)
}

/// [`lower_observed`], with the span map run-time errors are located through (JAM-1057 decision 25dc).
pub fn lower_located_observed(
    st: &Statement,
    metrics: &LowerMetrics,
    shard: usize,
) -> Result<(Ir, crate::Spans)> {
    let start = Instant::now();
    let r = crate::lower_located(st);
    let nanos = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let sizes = r
        .as_ref()
        .map(|(ir, _)| (families(ir), ir.node_count() as u64, ir.col_count() as u64));
    metrics.record(shard, kind_index(&st.kind), st.construct, sizes, nanos);
    r
}
