//! CrossQL statements through the ABI (wiki CrossDB-C-ABI, "Statements" and "Explain"): parsed and bound against the
//! database's in-memory catalog (decision 30). DDL changes the catalog, and the rows follow it, when it executes;
//! `EXPLAIN` returns its plan as `crossdb-plan` rows (version 4); queries and data changes are planned under the
//! session's scan policy and run by DB 41's executor on the database's [`RowStore`] (JAM-1057), and `EXPLAIN ANALYZE`
//! runs its statement and returns the plan rows with `actual_rows` filled. Every parse, bind, lowering and planning is
//! recorded in the database's telemetry (JAM-1057 decision 25cs).

use crossdb_bind::Session;
use crossdb_bind::bound::Kind;
use crossdb_bind::metrics::{BindMetrics, bind_observed};
use crossdb_catalog::{CatalogError, MemoryCatalog};
use crossdb_crossql::metrics::{ParseMetrics, parse_observed};
use crossdb_crossql::parse::ParsedStatement;
use crossdb_diag::metrics::MetricsRegistry;
use crossdb_ir::Ir;
use crossdb_lower::Spans;
use crossdb_lower::metrics::{LowerMetrics, lower_located_observed};
use crossdb_opt::metrics::{PlanMetrics, plan_observed};
use crossdb_opt::{PlanRow, Planned};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crossdb_exec::ExecError;
use crossdb_exec::eval::expr::Env;
use crossdb_exec::exec::{self, explain_analyze};
use crossdb_exec::sched::{ThreadWorkers, block_on};
use crossdb_exec::vector::ColumnMeta;

use crate::batch::ColumnSpec;
use crate::error::Failure;
use crate::handles::RunConfig;
use crate::store::RowStore;
use crate::value::Param;

/// A prepared CrossQL statement: its text, already checked to be one statement that binds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub text: String,
}

/// What executing a CrossQL statement produces.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// DDL or a session statement: no batch.
    Done,
    /// An `EXPLAIN` or `EXPLAIN ANALYZE`: the plan's rows.
    Plan(Vec<PlanRow>),
    /// A query or data change: its result columns and rows (none for a change no read step follows, decision 25s), and for a
    /// change the rows it inserted, updated or deleted.
    Rows {
        columns: Vec<ColumnSpec>,
        rows: Vec<Vec<Option<Value>>>,
        affected: Option<u64>,
    },
}

/// The CrossQL metrics of one database: parse, bind, lowering and planning, in its telemetry's registry (wiki
/// CrossDB-CrossQL-Reference, "The `construct` attribute"; JAM-1057 decision 25cs).
pub struct Metrics {
    parse: ParseMetrics,
    bind: BindMetrics,
    lower: LowerMetrics,
    plan: PlanMetrics,
}

impl Metrics {
    /// Registers the four stages' metrics in `registry`.
    pub fn new(registry: &MetricsRegistry) -> Metrics {
        Metrics {
            parse: ParseMetrics::new(registry),
            bind: BindMetrics::new(registry),
            lower: LowerMetrics::new(registry),
            plan: PlanMetrics::new(registry),
        }
    }
}

/// The calling thread's metrics shard: each thread takes the next number when it first records, so threads that
/// record at once spread over the shards (each recorder takes it modulo its shard count).
fn shard() -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local! {
        static SHARD: usize = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    SHARD.with(|s| *s)
}

/// Binds as `bind_statement` does, recording the call.
fn bind(
    text: &str,
    st: &ParsedStatement,
    catalog: &MemoryCatalog,
    session: &mut Session,
    given: &[(String, Type)],
    metrics: &Metrics,
) -> Result<crossdb_bind::bound::Statement, Failure> {
    bind_observed(text, st, catalog, session, given, &metrics.bind, shard())
        .map_err(|e| bind_failure(text, e))
}

fn one_statement(text: &str, metrics: &Metrics) -> Result<ParsedStatement, Failure> {
    let script = parse_observed(text, &metrics.parse, shard()).script;
    if let Some(d) = script.primary() {
        return Err(Failure::crossql(
            d.code.as_str(),
            d.sqlstate(),
            d.message.clone(),
            text,
            d.span,
        ));
    }
    let mut statements = script.statements;
    match statements.len() {
        1 => Ok(statements.remove(0)),
        0 => Err(Failure::invalid("the CrossQL text holds no statement")),
        n => Err(Failure::invalid(format!(
            "one statement per prepare: the CrossQL text holds {n}"
        ))),
    }
}

fn bind_failure(text: &str, e: crossdb_bind::error::BindError) -> Failure {
    Failure::crossql(e.code.as_str(), e.code.sqlstate(), e.message, text, e.span)
}

/// Prepares `text`: one statement that parses and binds against `catalog` and `session` as they are now. Neither is
/// changed (the binder runs on copies).
pub fn prepare(
    text: &str,
    catalog: &MemoryCatalog,
    session: &Session,
    metrics: &Metrics,
) -> Result<Prepared, Failure> {
    let st = one_statement(text, metrics)?;
    let mut s = session.clone();
    bind(text, &st, catalog, &mut s, &[], metrics)?;
    Ok(Prepared {
        text: text.to_string(),
    })
}

/// Lowers and plans a bound statement: `EXPLAIN` gives its rows; another statement is refused when its plan needs a
/// forbidden full scan. The IR comes back with the plan, for the executor.
fn planned(
    text: &str,
    st: &crossdb_bind::bound::Statement,
    catalog: &MemoryCatalog,
    session: &Session,
    metrics: &Metrics,
) -> Result<(Ir, Spans, Planned), Failure> {
    let (ir, spans) = lower_located_observed(st, &metrics.lower, shard())
        .map_err(|e| Failure::crossql(e.code, e.sqlstate, e.message.clone(), text, e.span))?;
    let planned = plan_observed(
        st,
        &ir,
        catalog,
        session.scan_policy,
        &metrics.plan,
        shard(),
    )
    .map_err(|e| Failure::crossql(e.code, e.sqlstate, e.message.clone(), text, st.span))?;
    Ok((ir, spans, planned))
}

/// What a statement runs against besides the catalog and session: the rows, the bound parameters and how it runs.
pub struct Run<'a> {
    pub rows: &'a dyn RowStore,
    /// The ABI's parameters: index 0 is `$1` (and the first `?`).
    pub params: &'a [Option<Param>],
    pub config: &'a RunConfig,
    pub metrics: &'a Metrics,
}

/// The ABI index of a bound parameter: `$N` and `?N` are index N-1. A named parameter (`$name`) can't be bound
/// through the ABI (decision 22).
fn abi_index(text: &str, p: &crossdb_bind::bound::Param) -> Result<usize, Failure> {
    let digits = p
        .name
        .strip_prefix('$')
        .or_else(|| p.name.strip_prefix('?'));
    match digits.and_then(|d| d.parse::<usize>().ok()) {
        Some(n) if n >= 1 => Ok(n - 1),
        _ => Err(Failure::invalid(format!(
            "named parameter {} can't be bound through the C ABI; use $1, $2, ... or ? (at byte {} of `{text}`)",
            p.name, p.span.start
        ))),
    }
}

/// A statement's parameter values in the bound statement's order: `Err` names a parameter the caller didn't bind,
/// which fails only when the statement runs (a plain `EXPLAIN` doesn't need its values).
type Values = Result<Vec<Option<Value>>, String>;

/// Binds `st` with the types of the ABI parameters that are bound, and gives the values in the bound statement's
/// order.
fn bind_with_params(
    text: &str,
    st: &ParsedStatement,
    catalog: &MemoryCatalog,
    session: &mut Session,
    params: &[Option<Param>],
    metrics: &Metrics,
) -> Result<(crossdb_bind::bound::Statement, Values), Failure> {
    // A first bind, on a copy of the session, names the parameters the statement uses.
    let mut probe = session.clone();
    let first = bind(text, st, catalog, &mut probe, &[], metrics)?;
    if first.params.is_empty() {
        let bound = bind(text, st, catalog, session, &[], metrics)?;
        return Ok((bound, Ok(Vec::new())));
    }
    let mut given = Vec::with_capacity(first.params.len());
    let mut values: Values = Ok(Vec::with_capacity(first.params.len()));
    for p in &first.params {
        let i = abi_index(text, p)?;
        match params.get(i) {
            Some(Some(param)) => {
                given.push((p.name.clone(), param.ty.clone()));
                if let Ok(v) = &mut values {
                    v.push(param.value.clone());
                }
            }
            _ => {
                if values.is_ok() {
                    values = Err(format!(
                        "parameter {} (index {}) is not bound",
                        p.name,
                        i + 1
                    ));
                }
            }
        }
    }
    let bound = bind(text, st, catalog, session, &given, metrics)?;
    Ok((bound, values))
}

/// The span of a run-time error (JAM-1057 decision 25dc): the IR item it names, through lowering's span map, or
/// `statement` when it names none the map has.
fn located_span(
    ir: &Ir,
    spans: &Spans,
    e: &ExecError,
    statement: crossdb_crossql::span::Span,
) -> crossdb_crossql::span::Span {
    use crossdb_exec::At;
    use crossdb_lower::Item;
    let item = match e.at {
        Some(At::Expr(x)) => Item::Expr(x),
        Some(At::Node(n)) => Item::Node(n),
        Some(At::Agg(c)) => Item::Call(c),
        Some(At::Row { node, row }) => Item::Row(node, row),
        Some(At::Cell { node, row, col }) => Item::Cell(node, row, col),
        Some(At::Changed(_)) | None => return statement,
    };
    spans.of(ir, item).unwrap_or(statement)
}

fn exec_failure(text: &str, span: crossdb_crossql::span::Span, e: ExecError) -> Failure {
    Failure::crossql(e.code, e.sqlstate, e.message, text, span)
}

/// The columns of a result, for its batches. A NODE, EDGE or PATH column also carries its graph and labels (result
/// model R1), from the bound result relation `rel` when its columns line up with the result's.
fn columns(meta: &[ColumnMeta], rel: Option<&crossdb_bind::bound::Rel>) -> Vec<ColumnSpec> {
    let models = rel
        .map(|r| r.columns.as_slice())
        .filter(|c| c.len() == meta.len());
    meta.iter()
        .enumerate()
        .map(|(i, c)| {
            let spec = ColumnSpec::new(c.name.clone(), c.ty.clone());
            match models.and_then(|m| m[i].model.graph.as_deref()) {
                Some(graph) => {
                    let labels: Vec<&str> = models.map_or(Vec::new(), |m| {
                        m[i].model.labels.iter().map(String::as_str).collect()
                    });
                    spec.graph(graph, &labels)
                }
                None => spec,
            }
        })
        .collect()
}

/// Executes a prepared statement against the catalog and the connection's session, both of which it may change.
pub fn execute(
    p: &Prepared,
    catalog: &mut MemoryCatalog,
    session: &mut Session,
    run: &Run<'_>,
) -> Result<Outcome, Failure> {
    let text = p.text.as_str();
    let st = one_statement(text, run.metrics)?;
    let (bound, values) = bind_with_params(text, &st, catalog, session, run.params, run.metrics)?;
    let analyze = bound.explain.as_ref().is_some_and(|e| e.analyze);
    if bound.explain.is_some() && !analyze {
        return match planned(text, &bound, catalog, session, run.metrics)?.2 {
            Planned::Explain(rows) => Ok(Outcome::Plan(rows)),
            Planned::Run(_) => unreachable!("a plain EXPLAIN plans to its rows"),
        };
    }
    match &bound.kind {
        Kind::Ddl(ddl) if !analyze => {
            // The rows follow a copy of the changed catalog first, so a change the rows refuse (a NOT NULL column
            // added to a table with rows) leaves both as they were.
            let mut next = catalog.clone();
            crossdb_bind::apply::apply(&mut next, ddl).map_err(|e| match e {
                CatalogError::Depended { .. } => Failure::crossql(
                    "CQ-DDL-0003",
                    "2BP01",
                    format!("the table can't be replaced or dropped: {e}"),
                    text,
                    bound.span,
                ),
                _ => Failure::crossql(
                    crossdb_bind::apply::code_of(&e).as_str(),
                    crossdb_bind::apply::code_of(&e).sqlstate(),
                    format!("the catalog refused the change: {e}"),
                    text,
                    bound.span,
                ),
            })?;
            run.rows
                .follow(&next, ddl)
                .map_err(|e| exec_failure(text, bound.span, e))?;
            *catalog = next;
            Ok(Outcome::Done)
        }
        // Binding applied the setting to the session.
        Kind::Session(_) if !analyze => Ok(Outcome::Done),
        // Decision 25cx: refused as an unbuilt construct, pointing at the statement.
        Kind::Transaction(_) => Err(Failure::crossql(
            "CQ-EXEC-0006",
            "0A000",
            "not yet supported: transaction control (planned in DB 25)".to_string(),
            text,
            bound.span,
        )),
        _ => {
            // Decision 9: a construct whose ticket isn't built yet is refused before anything runs.
            if let Some(u) = crossdb_bind::unbuilt::first_unbuilt(&bound) {
                return Err(Failure::crossql(
                    "CQ-EXEC-0006",
                    "0A000",
                    u.message(),
                    text,
                    u.span,
                ));
            }
            let (ir, spans, plan) = match planned(text, &bound, catalog, session, run.metrics)? {
                (ir, spans, Planned::Run(plan)) => (ir, spans, plan),
                (_, _, Planned::Explain(_)) => {
                    unreachable!("only a plain EXPLAIN plans to its rows")
                }
            };
            let located =
                |e: ExecError| exec_failure(text, located_span(&ir, &spans, &e, bound.span), e);
            let values = values.map_err(Failure::invalid)?;
            let tables = run.rows.tables()?;
            let env = Env {
                params: values,
                ..Env::default()
            };
            let workers = ThreadWorkers(run.config.workers);
            let opts = run.config.options();
            if analyze {
                let rows = block_on(explain_analyze(&ir, &plan, tables, env, &workers, opts))
                    .map_err(located)?;
                return Ok(Outcome::Plan(rows));
            }
            let mut results = block_on(exec::execute(&ir, &plan, tables, env, &workers, opts))
                .map_err(located)?;
            let Some(last) = results.pop() else {
                return Ok(Outcome::Done);
            };
            let affected = last.affected;
            // Decision 25s: a change step with no read step after it returns no rows.
            if matches!(bound.kind, Kind::Change)
                && (bound.results.is_empty() || last.columns.is_empty())
            {
                return Ok(Outcome::Rows {
                    columns: Vec::new(),
                    rows: Vec::new(),
                    affected,
                });
            }
            let rows = last.rows.values().map_err(located)?;
            Ok(Outcome::Rows {
                columns: columns(
                    &last.columns,
                    bound.results.last().map(|r| bound.tree.rel(*r)),
                ),
                rows,
                affected,
            })
        }
    }
}

/// `crossdb_explain`: binds `text` on copies of the catalog and session and returns its plan rows, without running
/// it and without the scan policy refusing it.
pub fn explain(
    text: &str,
    catalog: &MemoryCatalog,
    session: &Session,
    metrics: &Metrics,
) -> Result<Vec<PlanRow>, Failure> {
    let st = one_statement(text, metrics)?;
    let mut s = session.clone();
    let mut bound = bind(text, &st, catalog, &mut s, &[], metrics)?;
    // `crossdb_explain` never runs the statement, so `EXPLAIN ANALYZE` text gives its plain plan here.
    let span = bound.explain.as_ref().map_or(bound.span, |e| e.span);
    bound.explain = Some(crossdb_bind::bound::Explain {
        analyze: false,
        span,
    });
    match planned(text, &bound, catalog, &s, metrics)?.2 {
        Planned::Explain(rows) => Ok(rows),
        Planned::Run(_) => unreachable!("an EXPLAIN plans to its rows"),
    }
}

/// The plan columns, in the order and types of `crossdb-plan`'s current version, 3 (wiki CrossDB-Plan-Format;
/// DB 18 decision 289).
pub fn plan_columns() -> Vec<ColumnSpec> {
    let text = |n: &str| ColumnSpec::new(n, Type::Text);
    vec![
        ColumnSpec::new("node", Type::Int32),
        ColumnSpec::new("parent", Type::Int32),
        text("operator"),
        text("object"),
        text("access"),
        text("index"),
        text("seek_columns"),
        text("predicate"),
        text("scan_check"),
        text("exemption"),
        ColumnSpec::new("estimate_rows", Type::Int64),
        ColumnSpec::new("actual_rows", Type::Int64),
        text("seeks"),
    ]
}

/// The plan's rows as batch rows.
pub fn plan_rows(rows: &[PlanRow]) -> Vec<Vec<Option<Value>>> {
    let t = |s: &Option<String>| s.clone().map(Value::Text);
    rows.iter()
        .map(|r| {
            vec![
                Some(Value::Int32(r.node)),
                r.parent.map(Value::Int32),
                Some(Value::Text(r.operator.clone())),
                t(&r.object),
                t(&r.access),
                t(&r.index),
                t(&r.seek_columns),
                t(&r.predicate),
                t(&r.scan_check),
                t(&r.exemption),
                r.estimate_rows.map(Value::Int64),
                r.actual_rows.map(Value::Int64),
                t(&r.seeks),
            ]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NoRows;
    use crossdb_diag::Code;

    fn config() -> RunConfig {
        let dir = std::env::temp_dir().join(format!("crossdb-ffi-crossql-{}", std::process::id()));
        RunConfig::new(
            std::sync::Arc::new(crossdb_exec::grant::FixedBudget::new(64 << 20)),
            256 << 20,
            0,
            2,
            dir,
        )
    }

    /// Runs `p` with no rows store (DDL, session settings and EXPLAIN only) and no parameters.
    fn execute(
        p: &Prepared,
        cat: &mut MemoryCatalog,
        session: &mut Session,
    ) -> Result<Outcome, Failure> {
        let config = config();
        super::execute(
            p,
            cat,
            session,
            &Run {
                rows: &NoRows,
                params: &[],
                config: &config,
                metrics: &Metrics::new(&MetricsRegistry::new(1, 0)),
            },
        )
    }

    /// Prepares with metrics no test reads.
    fn prepare(text: &str, cat: &MemoryCatalog, session: &Session) -> Result<Prepared, Failure> {
        super::prepare(
            text,
            cat,
            session,
            &Metrics::new(&MetricsRegistry::new(1, 0)),
        )
    }

    /// Decision 25cs: every parse, bind, lowering and planning is recorded, by construct.
    #[test]
    fn every_stage_run_is_recorded_by_construct() {
        use crossdb_diag::error::Field;
        use crossdb_diag::metrics::MetricValue;
        let registry = MetricsRegistry::new(2, 0);
        let metrics = Metrics::new(&registry);
        let mut cat = MemoryCatalog::new();
        let mut session = Session::default();
        let config = config();
        let p = super::prepare(DDL, &cat, &session, &metrics).expect("prepares");
        let run = Run {
            rows: &NoRows,
            params: &[],
            config: &config,
            metrics: &metrics,
        };
        super::execute(&p, &mut cat, &mut session, &run).expect("runs");
        super::explain("FROM t |> WHERE id = 1", &cat, &session, &metrics).expect("explains");
        let snap = registry.snapshot(1).points;
        let count = |name: &str, construct: &str| -> u64 {
            snap.iter()
                .filter(|p| {
                    p.descriptor.name == name
                        && p.attributes.contains(&Field::new("construct", construct))
                })
                .map(|p| match &p.value {
                    MetricValue::Histogram(h) => h.count,
                    v => panic!("{name}: {v:?}"),
                })
                .sum()
        };
        // The DDL is parsed at prepare and at execute; it is bound at prepare, then twice at execute (the first
        // bind finds its parameters). DDL isn't lowered or planned.
        assert_eq!(count("crossql.parse.duration", "ddl"), 2);
        assert_eq!(count("crossql.bind.duration", "ddl"), 3);
        assert_eq!(count("crossql.lower.duration", "ddl"), 0);
        // crossdb_explain parses, binds, lowers and plans its query once each.
        for name in [
            "crossql.parse.duration",
            "crossql.bind.duration",
            "crossql.lower.duration",
            "crossql.plan.duration",
        ] {
            assert_eq!(count(name, "query"), 1, "{name}");
        }
    }

    const DDL: &str = "CREATE TABLE t (id BIGINT PRIMARY KEY, name TEXT NOT NULL)";

    #[test]
    fn ddl_changes_the_catalog_when_it_executes_not_when_it_is_prepared() {
        let mut cat = MemoryCatalog::new();
        let mut session = Session::default();
        let p = prepare(DDL, &cat, &session).expect("prepares");
        let q = "FROM t |> WHERE id = $1 |> SELECT name";
        assert_eq!(
            prepare(q, &cat, &session).unwrap_err().code,
            Code::CrossQlError,
            "no table yet"
        );
        assert_eq!(
            execute(&p, &mut cat, &mut session).expect("runs"),
            Outcome::Done
        );
        prepare(q, &cat, &session).expect("the table exists now");
    }

    #[test]
    fn explain_returns_plan_rows_and_a_full_scan_is_refused() {
        let mut cat = MemoryCatalog::new();
        let mut session = Session::default();
        execute(
            &prepare(DDL, &cat, &session).expect("prepares"),
            &mut cat,
            &mut session,
        )
        .expect("runs");
        let explain = prepare(
            "EXPLAIN FROM t |> WHERE id = $1 |> SELECT name",
            &cat,
            &session,
        )
        .expect("prepares");
        match execute(&explain, &mut cat, &mut session).expect("runs") {
            Outcome::Plan(rows) => assert!(!rows.is_empty()),
            other => panic!("{other:?}"),
        }
        let scan =
            prepare("FROM t |> WHERE name = $1 |> SELECT name", &cat, &session).expect("prepares");
        let f = execute(&scan, &mut cat, &mut session).unwrap_err();
        assert_eq!(f.crossql.expect("crossql").code, "CQ-PLAN-0001");
        assert_eq!(f.sqlstate, "42Z01");
        let point =
            prepare("FROM t |> WHERE id = $1 |> SELECT name", &cat, &session).expect("prepares");
        assert_eq!(
            execute(&point, &mut cat, &mut session).unwrap_err().code,
            Code::InvalidArgument,
            "$1 is not bound"
        );
    }

    /// Decision 289: the batch has `crossdb-plan`'s thirteen columns (versions 3 and 4), `seeks` last.
    #[test]
    fn the_plan_batch_ends_with_the_seeks_column() {
        let mut cat = MemoryCatalog::new();
        let mut session = Session::default();
        for ddl in [
            "CREATE TABLE d (id BIGINT PRIMARY KEY, doc DOCUMENT)",
            "CREATE INVERTED INDEX d_doc ON d (doc)",
        ] {
            execute(
                &prepare(ddl, &cat, &session).expect("prepares"),
                &mut cat,
                &mut session,
            )
            .expect("runs");
        }
        let cols = plan_columns();
        assert_eq!(cols.len(), 13);
        assert_eq!(cols[12], ColumnSpec::new("seeks", Type::Text));
        let rows = explain(
            "FROM d |> WHERE doc HAS a[* WHERE @ = 'x'] |> SELECT id",
            &cat,
            &session,
            &Metrics::new(&MetricsRegistry::new(1, 0)),
        )
        .expect("plans");
        let batch = plan_rows(&rows);
        assert!(batch.iter().all(|r| r.len() == 13));
        assert!(
            batch
                .iter()
                .any(|r| matches!(&r[12], Some(Value::Text(t)) if t.starts_with("'$.a'"))),
            "{rows:?}"
        );
    }

    #[test]
    fn syntax_errors_and_scripts_are_refused_at_prepare() {
        let cat = MemoryCatalog::new();
        let session = Session::default();
        let f = prepare("SELEC 1", &cat, &session).unwrap_err();
        assert_eq!(f.code, Code::CrossQlError);
        assert!(f.crossql.is_some());
        let f = prepare(
            "CREATE TABLE a (id BIGINT PRIMARY KEY); CREATE TABLE b (id BIGINT PRIMARY KEY)",
            &cat,
            &session,
        )
        .unwrap_err();
        assert_eq!(f.code, Code::InvalidArgument);
    }
}
