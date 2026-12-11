//! The DB 46 visual demo (decisions 16 and 19): CrossDB's access-path planner (`crossdb-opt`) in five scenes and a
//! REPL.
//!
//! 1. `EXPLAIN` of a join and of a graph `MATCH` over [`SCHEMA`]: the `crossdb-plan/1` rows, and the same rows drawn
//!    as a tree ([`explain`], [`tree`]).
//! 2. `SCAN POLICY FORBID` refuses a query whose plan reads a whole table (`CQ-PLAN-0001`), and runs it once an
//!    index exists ([`forbid_scene`]).
//! 3. An exempt query path: `PATH … ALLOW SCAN 'reason'` lets its lookup read the table whole, and nothing else
//!    ([`exempt_scene`]).
//! 4. A DDL script's declared query paths, each planned under `FORBID` ([`plan_paths`]). The recording feeds it the
//!    Messaging schema's DDL from `orm-compile-demo check messaging.cxs --ddl`.
//! 5. A workload through `plan_observed`, its planning metrics exported by DB 11's console exporter
//!    ([`metrics_scene`]).
//!
//! `--repl` binds and plans statements against a catalog that starts with [`SCHEMA`], keeps each schema change and
//! the session's scan policy, and prints each `EXPLAIN` as a tree (or its rows, after `\rows`), each other
//! statement's accesses, or its error ([`Repl`]). The parser needs 4 MiB of stack, so the binary runs on a thread
//! with that much.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::{Kind, Statement};
use crossdb_bind::script::{ScriptError, bind_script};
use crossdb_bind::{ScanPolicy, Session};
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::parse;
use crossdb_diag::Telemetry;
use crossdb_diag::console::{ConsoleExporter, Style};
use crossdb_diag::metrics::{MetricValue, MetricsSnapshot};
use crossdb_diag::telemetry::Config;
use crossdb_ir::Ir;
use crossdb_opt::metrics::{PlanMetrics, plan_observed};
use crossdb_opt::{
    Access, Method, PlanError, PlanRow, Planned, ScanCheck, plan_statement, write_rows,
};

/// What planning one statement gave.
pub type Outcome = Result<Planned, PlanError>;

/// The stack the parser needs (`crossdb_crossql::parse::MAX_DEPTH`).
pub const STACK: usize = 4 << 20;

/// The schema the scenes and the REPL start with: items and stock, reference codes with an exempt path, and a
/// property graph of customers shipping to warehouses.
pub const SCHEMA: &str = "CREATE TABLE item (id BIGINT PRIMARY KEY, sku TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
  price BIGINT NOT NULL);
CREATE TABLE stock (item_id BIGINT NOT NULL REFERENCES item (id), site TEXT NOT NULL, qty BIGINT NOT NULL,
  PRIMARY KEY (item_id, site));
CREATE TABLE codes (code TEXT PRIMARY KEY, kind TEXT NOT NULL,
  PATH by_kind (kind) ALLOW SCAN 'four rows of reference data, read whole');
CREATE TABLE customers (id TEXT PRIMARY KEY, name TEXT NOT NULL);
CREATE TABLE warehouses (id TEXT PRIMARY KEY, city TEXT NOT NULL);
CREATE TABLE ships_to (id BIGINT PRIMARY KEY, customer_id TEXT NOT NULL REFERENCES customers (id),
  warehouse_id TEXT NOT NULL REFERENCES warehouses (id));
CREATE INDEX ships_to_customer ON ships_to (customer_id);
CREATE INDEX ships_to_warehouse ON ships_to (warehouse_id);
CREATE PROPERTY GRAPH supply
  NODE TABLES (customers KEY (id) LABEL Customer PROPERTIES (id, name),
    warehouses KEY (id) LABEL Warehouse PROPERTIES (id, city))
  EDGE TABLES (ships_to KEY (id) SOURCE KEY (customer_id) REFERENCES customers (id)
    DESTINATION KEY (warehouse_id) REFERENCES warehouses (id) LABEL SHIPS_TO)";

/// Scene 1: a join and a graph pattern.
pub const EXPLAINS: [&str; 2] = [
    "EXPLAIN SELECT i.name, s.qty FROM stock s JOIN item i ON i.id = s.item_id WHERE s.item_id = $1",
    "EXPLAIN USE supply MATCH (c:Customer WHERE c.id = 'c1')-[:SHIPS_TO]->(w:Warehouse) RETURN w.city",
];

/// Scene 2: a lookup by name, which no index serves until [`FORBID_INDEX`] creates one.
pub const FORBID_QUERY: &str = "SELECT id, price FROM item WHERE name = 'bolt'";
pub const FORBID_INDEX: &str = "CREATE INDEX item_name ON item (name)";

/// Scene 3: the exempt path's lookup, and a query the exemption doesn't cover.
pub const EXEMPT_QUERY: &str = "SELECT code FROM codes WHERE kind = 'unit'";
pub const EXEMPT_OTHER: &str = "SELECT kind FROM codes WHERE kind <> 'unit'";

/// The catalog with [`SCHEMA`] applied.
pub fn catalog() -> Result<MemoryCatalog, String> {
    let mut cat = MemoryCatalog::new();
    bind(SCHEMA, &mut cat)?;
    Ok(cat)
}

/// An error as text, with the source line and a caret.
pub fn render(e: &ScriptError, src: &str) -> String {
    match e {
        ScriptError::Parse(d) => d.render(src),
        ScriptError::Bind(b) => b.render(src),
    }
}

/// A planning error as one line: `CQ-PLAN-0001 (42Z01): …`.
pub fn plan_error(e: &PlanError) -> String {
    format!("{} ({}): {}", e.code, e.sqlstate, e.message)
}

/// Binds `src` into `cat`, applying its schema changes; returns its statements.
pub fn bind(src: &str, cat: &mut MemoryCatalog) -> Result<Vec<Statement>, String> {
    let mut session = Session::default();
    bind_script(src, Dialect::CrossQl1, cat, &mut session, &[], &AllowAll)
        .map_err(|e| render(&e, src))
}

/// Binds and lowers `src`'s last statement against `cat`.
pub fn lower_one(src: &str, cat: &mut MemoryCatalog) -> Result<(Statement, Ir), String> {
    let st = bind(src, cat)?.pop().ok_or("no statement")?;
    let ir = crossdb_lower::lower(&st, Dialect::CrossQl1).map_err(|e| e.to_string())?;
    Ok((st, ir))
}

/// Plans `src`'s last statement under `policy`.
pub fn plan_one(
    src: &str,
    cat: &mut MemoryCatalog,
    policy: ScanPolicy,
) -> Result<Result<Planned, PlanError>, String> {
    let (st, ir) = lower_one(src, cat)?;
    Ok(plan_statement(&st, &ir, cat, policy))
}

/// The rows of an `EXPLAIN` statement.
pub fn explain(src: &str, cat: &mut MemoryCatalog) -> Result<Vec<PlanRow>, String> {
    match plan_one(src, cat, ScanPolicy::Forbid)? {
        Ok(Planned::Explain(rows)) => Ok(rows),
        Ok(Planned::Run(_)) => Err(format!("{src}: not an EXPLAIN")),
        Err(e) => Err(plan_error(&e)),
    }
}

/// The rows drawn as a tree: one line per row, indented under its parent, with its object, access and check.
pub fn tree(rows: &[PlanRow]) -> String {
    let mut depth: BTreeMap<i32, usize> = BTreeMap::new();
    let mut out = String::new();
    for r in rows {
        let d = r.parent.and_then(|p| depth.get(&p)).map_or(0, |d| d + 1);
        depth.insert(r.node, d);
        let mut line = format!("{}{}", "  ".repeat(d), r.operator);
        if let Some(o) = &r.object {
            line.push_str(&format!(" {o}"));
        }
        if let Some(a) = &r.access {
            line.push_str(&format!(" [{a}"));
            if let Some(ix) = &r.index {
                line.push_str(&format!(" {ix}"));
            }
            if let Some(c) = &r.seek_columns {
                line.push_str(&format!(" ({c})"));
            }
            line.push(']');
        }
        if let Some(c) = &r.scan_check {
            line.push_str(&format!(" {c}"));
        }
        if let Some(e) = &r.exemption {
            line.push_str(&format!(" by {e}"));
        }
        if let Some(p) = &r.predicate {
            line.push_str(&format!("  {p}"));
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// One access as text: `item index-seek item_name (name) indexed`.
pub fn access(a: &Access) -> String {
    let mut s = format!("{} {}", a.table.join("."), a.method.name());
    if let Some(ix) = &a.index {
        s.push_str(&format!(" {ix} ({})", a.seek_names.join(", ")));
    }
    s.push_str(match a.check {
        ScanCheck::Indexed => " indexed",
        ScanCheck::NotChecked => " not-checked",
        ScanCheck::Exempt => " exempt",
        ScanCheck::Refused => " (FORBID would refuse it)",
    });
    if let Some((path, reason)) = &a.exemption {
        s.push_str(&format!(" by {path}: {reason}"));
    }
    s
}

/// What a planned statement does: its accesses, or its refusal.
pub fn outcome(r: &Result<Planned, PlanError>) -> String {
    match r {
        Ok(Planned::Run(p)) => {
            let acc = p.accesses();
            if acc.is_empty() {
                "runs: reads no table".to_string()
            } else {
                let list: Vec<String> = acc.iter().map(|a| access(a)).collect();
                format!("runs: {}", list.join("; "))
            }
        }
        Ok(Planned::Explain(rows)) => tree(rows),
        Err(e) => format!("refused: {}", plan_error(e)),
    }
}

/// Scene 2: the query refused, the index created, the query run.
#[derive(Debug, Clone)]
pub struct ForbidScene {
    pub before: Result<Planned, PlanError>,
    pub allowed: Result<Planned, PlanError>,
    pub after: Result<Planned, PlanError>,
}

impl ForbidScene {
    pub fn checks(&self) -> Vec<(String, bool)> {
        let refused = matches!(&self.before, Err(e) if e.code == "CQ-PLAN-0001" && e.table.as_deref() == Some("item"));
        let allowed = matches!(&self.allowed, Ok(Planned::Run(p)) if p.accesses()[0].method == Method::FullScan);
        let seek = matches!(&self.after, Ok(Planned::Run(p))
            if p.accesses()[0].method == Method::IndexSeek && p.accesses()[0].index.as_deref() == Some("item_name"));
        vec![
            (
                "under FORBID, the full scan of item is refused with CQ-PLAN-0001".to_string(),
                refused,
            ),
            (
                "under SCAN POLICY ALLOW, the same plan runs".to_string(),
                allowed,
            ),
            (
                "after CREATE INDEX, FORBID plans an index seek on item_name".to_string(),
                seek,
            ),
        ]
    }
}

pub fn forbid_scene() -> Result<ForbidScene, String> {
    let mut cat = catalog()?;
    let before = plan_one(FORBID_QUERY, &mut cat, ScanPolicy::Forbid)?;
    let allowed = plan_one(FORBID_QUERY, &mut cat, ScanPolicy::Allow)?;
    bind(FORBID_INDEX, &mut cat)?;
    let after = plan_one(FORBID_QUERY, &mut cat, ScanPolicy::Forbid)?;
    Ok(ForbidScene {
        before,
        allowed,
        after,
    })
}

/// Scene 3: the exempt lookup and a query the exemption doesn't cover, both under FORBID.
pub fn exempt_scene() -> Result<(Outcome, Outcome), String> {
    let mut cat = catalog()?;
    Ok((
        plan_one(EXEMPT_QUERY, &mut cat, ScanPolicy::Forbid)?,
        plan_one(EXEMPT_OTHER, &mut cat, ScanPolicy::Forbid)?,
    ))
}

/// One declared path of scene 4: `table.path`, its lookup, and how FORBID planned it.
#[derive(Debug, Clone)]
pub struct PathPlan {
    pub path: String,
    pub statement: String,
    pub outcome: Result<Planned, PlanError>,
}

impl PathPlan {
    /// The lookup reads one index, or the full scan its exempt path allows.
    pub fn ok(&self) -> bool {
        matches!(&self.outcome, Ok(Planned::Run(p))
            if p.accesses().iter().all(|a| matches!(a.check, ScanCheck::Indexed | ScanCheck::Exempt)))
    }
}

/// `"name"`, quoted so a reserved word or any spelling is read back exactly.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Scene 4: binds a DDL script and plans each declared path's lookup, `SELECT * FROM t WHERE c1 = $1 AND …`,
/// under FORBID. Lines before the script's first `CREATE` (the summary `orm-compile-demo` prints) are skipped.
pub fn plan_paths(script: &str) -> Result<Vec<PathPlan>, String> {
    let start = script
        .lines()
        .position(|l| l.starts_with("CREATE "))
        .ok_or("the script has no CREATE statement")?;
    let ddl: String = script
        .lines()
        .skip(start)
        .map(|l| format!("{l}\n"))
        .collect();
    let mut cat = MemoryCatalog::new();
    bind(&ddl, &mut cat)?;
    let mut lookups = Vec::new();
    for t in cat.tables() {
        let table: Vec<String> = t.name.parts.iter().map(|p| quoted(&p.text)).collect();
        for p in &t.rule5.paths {
            let conds: Vec<String> = p
                .columns
                .iter()
                .enumerate()
                .map(|(i, &c)| format!("{} = ${}", quoted(&t.columns[c].name.text), i + 1))
                .collect();
            let statement = format!(
                "SELECT * FROM {} WHERE {}",
                table.join("."),
                conds.join(" AND ")
            );
            lookups.push((format!("{}.{}", t.name, p.name.text), statement));
        }
    }
    let mut out = Vec::new();
    for (path, statement) in lookups {
        let outcome = plan_one(&statement, &mut cat, ScanPolicy::Forbid)?;
        out.push(PathPlan {
            path,
            statement,
            outcome,
        });
    }
    Ok(out)
}

/// A writer an exporter can own while the demo still reads what it wrote.
#[derive(Clone, Default)]
pub struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    /// Everything written since the last call.
    pub fn take(&self) -> String {
        let mut v = self.0.lock().unwrap_or_else(|p| p.into_inner());
        String::from_utf8_lossy(&std::mem::take(&mut *v)).into_owned()
    }
}

/// A telemetry hub with DB 11's console exporter (key=value lines, metrics included) writing to a [`Captured`],
/// and the planning metrics registered in it.
pub struct Observer {
    pub telemetry: Telemetry,
    pub metrics: PlanMetrics,
    console: Captured,
}

impl Observer {
    pub fn new(shards: usize) -> Observer {
        let telemetry = Telemetry::new(Config {
            shards,
            ..Config::default()
        });
        let console = Captured::default();
        telemetry.add_exporter(Arc::new(
            ConsoleExporter::new(console.clone(), Style::KeyValue).with_metrics(),
        ));
        let metrics = PlanMetrics::new(telemetry.metrics());
        Observer {
            telemetry,
            metrics,
            console,
        }
    }

    /// Flushes the hub and returns the console exporter's lines.
    pub fn export(&self) -> String {
        self.telemetry.flush();
        self.console.take()
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        self.telemetry.metrics().snapshot(self.telemetry.now())
    }
}

/// How many times scene 5 repeats its workload.
pub const ROUNDS: usize = 10;

/// Scene 5's workload: lookups, a refused scan, the exempt path, an EXPLAIN and a schema statement.
pub const WORKLOAD: [&str; 6] = [
    "SELECT name FROM item WHERE id = $1",
    "SELECT i.name, s.qty FROM stock s JOIN item i ON i.id = s.item_id WHERE s.item_id = $1",
    FORBID_QUERY,
    EXEMPT_QUERY,
    "EXPLAIN SELECT id FROM item WHERE sku = 'A-1'",
    "CREATE INDEX stock_site ON stock (site)",
];

/// Scene 5: the exported metric lines and the counts they hold.
#[derive(Debug, Clone)]
pub struct MetricsScene {
    pub console: String,
    /// `crossql.plan.duration`'s count by statement kind.
    pub durations: BTreeMap<String, u64>,
    pub refused: BTreeMap<String, u64>,
    pub exempt: BTreeMap<String, u64>,
    pub explain: u64,
}

impl MetricsScene {
    pub fn checks(&self) -> Vec<(String, bool)> {
        let r = ROUNDS as u64;
        vec![
            (
                format!(
                    "crossql.plan.duration counted {} queries and {r} schema statements",
                    5 * r
                ),
                self.durations.get("query") == Some(&(5 * r))
                    && self.durations.get("ddl") == Some(&r),
            ),
            (
                format!("crossql.plan.refused counted {r} refusals of item"),
                self.refused.get("item") == Some(&r),
            ),
            (
                format!("crossql.plan.exempt counted {r} reads of codes by by_kind"),
                self.exempt.get("codes by_kind") == Some(&r),
            ),
            (
                format!("crossql.plan.explain counted {r} EXPLAIN statements"),
                self.explain == r,
            ),
        ]
    }
}

fn attr(p: &crossdb_diag::metrics::MetricPoint, key: &str) -> String {
    p.attributes
        .iter()
        .find(|f| f.key == key)
        .map(|f| f.value.to_string())
        .unwrap_or_default()
}

/// Scene 5: [`WORKLOAD`], [`ROUNDS`] times, through `plan_observed` on 4 shards.
pub fn metrics_scene() -> Result<MetricsScene, String> {
    let obs = Observer::new(4);
    let cat = catalog()?;
    let mut work = Vec::new();
    for text in WORKLOAD {
        let mut c = cat.clone();
        work.push(lower_one(text, &mut c)?);
    }
    for round in 0..ROUNDS {
        for (i, (st, ir)) in work.iter().enumerate() {
            let _ = plan_observed(st, ir, &cat, ScanPolicy::Forbid, &obs.metrics, round + i);
        }
    }
    let snap = obs.snapshot();
    let console = obs.export();
    let mut s = MetricsScene {
        console,
        durations: BTreeMap::new(),
        refused: BTreeMap::new(),
        exempt: BTreeMap::new(),
        explain: 0,
    };
    for p in &snap.points {
        match (p.descriptor.name, &p.value) {
            ("crossql.plan.duration", MetricValue::Histogram(h)) => {
                *s.durations.entry(attr(p, "kind")).or_default() += h.count;
            }
            ("crossql.plan.refused", MetricValue::Counter(n)) => {
                *s.refused.entry(attr(p, "table")).or_default() += n;
            }
            ("crossql.plan.exempt", MetricValue::Counter(n)) => {
                *s.exempt
                    .entry(format!("{} {}", attr(p, "table"), attr(p, "path")))
                    .or_default() += n;
            }
            ("crossql.plan.explain", MetricValue::Counter(n)) => s.explain += n,
            _ => {}
        }
    }
    Ok(s)
}

/// The REPL's state: a catalog that keeps every schema change, the session (with its scan policy), and the
/// planning metrics.
pub struct Repl {
    pub catalog: MemoryCatalog,
    pub session: Session,
    pub observer: Observer,
    /// `\rows`: print EXPLAIN's rows in their text form instead of the tree.
    pub rows: bool,
    shard: usize,
}

impl Repl {
    pub fn new() -> Result<Repl, String> {
        Ok(Repl {
            catalog: catalog()?,
            session: Session::default(),
            observer: Observer::new(1),
            rows: false,
            shard: 0,
        })
    }

    /// Binds and plans `text`'s statements in order: each one's plan, or the first error. Schema changes are
    /// applied once planned; `SET SESSION SCAN POLICY` changes the session's policy.
    pub fn run(&mut self, text: &str) -> String {
        let script = parse(text, Dialect::CrossQl1);
        if let Some(d) = script.primary() {
            return d.render(text);
        }
        let mut out = String::new();
        for st in &script.statements {
            self.shard += 1;
            let bound =
                match crossdb_bind::bind_statement(text, st, &self.catalog, &mut self.session, &[])
                {
                    Ok(b) => b,
                    Err(e) => {
                        out.push_str(&e.render(text));
                        return out;
                    }
                };
            let ir = match crossdb_lower::lower(&bound, Dialect::CrossQl1) {
                Ok(ir) => ir,
                Err(e) => {
                    out.push_str(&format!("{e}\n"));
                    return out;
                }
            };
            let r = plan_observed(
                &bound,
                &ir,
                &self.catalog,
                self.session.scan_policy,
                &self.observer.metrics,
                self.shard,
            );
            match &r {
                Ok(Planned::Explain(rows)) if self.rows => out.push_str(&write_rows(rows)),
                Ok(Planned::Explain(rows)) => out.push_str(&tree(rows)),
                Ok(Planned::Run(_)) if matches!(bound.kind, Kind::Query | Kind::Change) => {
                    out.push_str(&outcome(&r));
                    out.push('\n');
                }
                Ok(Planned::Run(_)) => out.push_str("ok\n"),
                Err(e) => {
                    out.push_str(&format!("refused: {}\n", plan_error(e)));
                    return out;
                }
            }
            if bound.explain.is_none()
                && let Kind::Ddl(ddl) = &bound.kind
                && let Err(e) = crossdb_bind::apply::apply(&mut self.catalog, ddl)
            {
                out.push_str(&format!("the catalog refused the change: {e}\n"));
                return out;
            }
        }
        out
    }
}
