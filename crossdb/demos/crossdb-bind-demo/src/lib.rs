//! The DB 36 visual demo (user decision 13): the CrossQL binder (`crossdb-bind`) in five scenes and a REPL.
//!
//! 1. [`QUERY`], a pipe query over tables and a property graph, bound against [`SCHEMA`]: every name resolved to
//!    a catalog column or graph element, every expression typed, and the privileges it needs ([`bind_query`]).
//! 2. [`TYPES`]: expressions and their result types under the type rules (user decisions 14, 15, 22, 25 and 26),
//!    and a collation that follows its column ([`types_scene`]).
//! 3. [`MISTAKES`]: statements with one semantic mistake each, reported with code, SQLSTATE, span and caret
//!    ([`mistakes`]).
//! 4. The conformance corpus through the binder ([`corpus`]).
//! 5. The authorizer refusing one column of an `UPDATE` (`CQ-AUTH-0001`), and a workload through
//!    `bind_observed`, its bind metrics exported by DB 11's console exporter ([`metrics_scene`]).
//!
//! `--repl` binds statements against a catalog that starts with [`SCHEMA`] and keeps each schema change, and
//! shows each statement's bound form or its error ([`Repl`]). `\metrics` prints the bind metrics. The parser needs
//! 4 MiB of stack, so the binary runs on a thread with that much.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crossdb_bind::auth::{AllowAll, Authorizer, authorize};
use crossdb_bind::bound::{Action, Kind, ObjectRef, Privilege, Statement};
use crossdb_bind::metrics::{BindMetrics, bind_observed};
use crossdb_bind::script::{ScriptError, bind_script};
use crossdb_bind::{Session, print};
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::parse::parse;
use crossdb_crossql_corpus::check::{self, Run};
use crossdb_crossql_corpus::{catalogue, gates};
use crossdb_diag::Telemetry;
use crossdb_diag::console::{ConsoleExporter, Style};
use crossdb_diag::metrics::{MetricValue, MetricsSnapshot};
use crossdb_diag::telemetry::Config;
use crossdb_types::ty::Type;

/// The stack the parser needs (`crossdb_crossql::parse::MAX_DEPTH`).
pub const STACK: usize = 4 << 20;

/// The schema every scene binds against: three tables, an edge table and a property graph over them.
pub const SCHEMA: &str =
    "CREATE TABLE customers (id TEXT PRIMARY KEY, name TEXT COLLATE \"und-u-ks-level2\" NOT NULL);
CREATE TABLE warehouses (id TEXT PRIMARY KEY, city TEXT NOT NULL);
CREATE TABLE ships_to (
  id BIGINT PRIMARY KEY,
  customer_id TEXT NOT NULL REFERENCES customers (id),
  warehouse_id TEXT NOT NULL REFERENCES warehouses (id)
);
CREATE TABLE customer_orders (
  id BIGINT PRIMARY KEY,
  customer_id TEXT NOT NULL REFERENCES customers (id),
  status TEXT NOT NULL,
  total DECIMAL(10,2) NOT NULL
);
CREATE PROPERTY GRAPH supply
  NODE TABLES (
    customers KEY (id) LABEL Customer PROPERTIES (id, name),
    warehouses KEY (id) LABEL Warehouse PROPERTIES (id, city)
  )
  EDGE TABLES (
    ships_to KEY (id)
      SOURCE KEY (customer_id) REFERENCES customers (id)
      DESTINATION KEY (warehouse_id) REFERENCES warehouses (id)
      LABEL SHIPS_TO
  )";

/// Scene 1: late orders per warehouse city, through the graph.
pub const QUERY: &str = "FROM customer_orders AS o
|> WHERE o.status = 'late' AND o.total > $min
|> MATCH ON supply NODE c IS Customer WHERE c.id = o.customer_id
|> FOLLOW OUT SHIPS_TO TO w IS Warehouse
|> AGGREGATE SUM(o.total) AS late_total, COUNT(*) AS orders GROUP BY w.city
|> ORDER BY late_total DESC";

/// Scene 2: an expression over `customer_orders` or `customers`, and the type the binder gives it.
pub const TYPES: [(&str, &str, &str); 12] = [
    ("id + 1", "customer_orders", "INT64"),
    ("total + 1.5", "customer_orders", "DECIMAL(11, 2)"),
    ("total * total", "customer_orders", "DECIMAL(21, 4)"),
    ("total / 3", "customer_orders", "DECIMAL(21, 13)"),
    ("id / 2.0E0", "customer_orders", "FLOAT64"),
    ("SUM(id)", "customer_orders", "INT128"),
    ("SUM(total)", "customer_orders", "DECIMAL(38, 2)"),
    ("AVG(total)", "customer_orders", "DECIMAL(38, 6)"),
    ("AVG(id)", "customer_orders", "FLOAT64"),
    ("COUNT(*)", "customer_orders", "INT64"),
    ("$1 * id", "customer_orders", "INT64"),
    ("name || ' Ltd'", "customers", "TEXT"),
];

/// Scene 3: one semantic mistake per statement, and the code the binder gives it.
pub const MISTAKES: [(&str, &str); 9] = [
    ("FROM customer_order |> SELECT id", "CQ-NAME-0001"),
    (
        "FROM customer_orders AS o |> JOIN customers AS c ON o.customer_id = c.id |> SELECT id",
        "CQ-NAME-0003",
    ),
    (
        "FROM customer_orders |> WHERE total = status |> SELECT id",
        "CQ-TYPE-0001",
    ),
    ("FROM customer_orders |> SELECT totl(id)", "CQ-NAME-0004"),
    (
        "FROM customer_orders |> WHERE SUM(total) > 100 |> SELECT id",
        "CQ-QRY-0006",
    ),
    (
        "FROM customer_orders |> SELECT id |> WHERE status = 'late'",
        "CQ-PIPE-0002",
    ),
    (
        "FROM customers |> WHERE name COLLATE \"und-u-ks-level1\" = id COLLATE \"sv\" |> SELECT id",
        "CQ-COLL-0001",
    ),
    (
        "FROM GRAPH_TABLE (routes MATCH NODE c IS ANY LABEL COLUMNS (c.id AS id)) |> SELECT *",
        "CQ-GRAPH-0001",
    ),
    ("VALUES ('C-91') |> INSERT INTO customers", "CQ-DML-0001"),
];

/// Scene 5: the statement the authorizer allows, and the one it refuses.
pub const ALLOWED_UPDATE: &str =
    "FROM customer_orders |> WHERE id = 500 |> UPDATE SET status = 'held'";
pub const REFUSED_UPDATE: &str = "FROM customer_orders |> WHERE id = 500 |> UPDATE SET total = 0";

/// The catalog with [`SCHEMA`] applied.
pub fn catalog() -> Result<MemoryCatalog, String> {
    let mut cat = MemoryCatalog::new();
    let mut session = Session::default();
    bind_script(SCHEMA, &mut cat, &mut session, &[], &AllowAll).map_err(|e| render(&e, SCHEMA))?;
    Ok(cat)
}

/// An error as text, with the source line and a caret.
pub fn render(e: &ScriptError, src: &str) -> String {
    match e {
        ScriptError::Parse(d) => d.render(src),
        ScriptError::Bind(b) => b.render(src),
    }
}

/// Binds `src` (one statement, or several) against `cat` with parameter types `given`; the last statement.
pub fn bind_one(
    src: &str,
    cat: &mut MemoryCatalog,
    given: &[(String, Type)],
    auth: &dyn Authorizer,
) -> Result<Statement, ScriptError> {
    let mut session = Session::default();
    let mut all = bind_script(src, cat, &mut session, given, auth)?;
    Ok(all.pop().expect("a script with no error has a statement"))
}

/// Scene 1: [`QUERY`] bound, with `$min` given as `DECIMAL(10, 2)`.
pub fn bind_query() -> Result<Statement, String> {
    let mut cat = catalog()?;
    let given = [(
        "min".to_string(),
        Type::Decimal {
            precision: 10,
            scale: 2,
        },
    )];
    bind_one(QUERY, &mut cat, &given, &AllowAll).map_err(|e| render(&e, QUERY))
}

/// One row of scene 2: the query, the type expected and the type bound (or the error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeRow {
    pub expr: &'static str,
    pub expected: &'static str,
    pub got: String,
    /// The type inferred for `$1`, when the expression has it.
    pub param: Option<String>,
}

impl TypeRow {
    pub fn ok(&self) -> bool {
        self.got == self.expected
    }
}

/// Scene 2's query for one of [`TYPES`]: `FROM <table> |> SELECT <expr> AS x`, or `|> AGGREGATE <expr> AS x` for
/// an aggregate, since pipe CrossQL aggregates only in AGGREGATE (decision 25e).
pub fn type_query(expr: &str, table: &str) -> String {
    let aggregate = ["SUM(", "AVG(", "COUNT("]
        .iter()
        .any(|f| expr.starts_with(f));
    let step = if aggregate { "AGGREGATE" } else { "SELECT" };
    format!("FROM {table} |> {step} {expr} AS x")
}

/// Scene 2: each of [`TYPES`] bound by [`type_query`].
pub fn types_scene() -> Result<Vec<TypeRow>, String> {
    let mut cat = catalog()?;
    let mut rows = Vec::new();
    for (expr, table, expected) in TYPES {
        let q = type_query(expr, table);
        let row = match bind_one(&q, &mut cat, &[], &AllowAll) {
            Ok(st) => TypeRow {
                expr,
                expected,
                got: st.result_columns()[0][0].ty.name(),
                param: st.params.first().map(|p| p.ty.name()),
            },
            Err(e) => TypeRow {
                expr,
                expected,
                got: format!(
                    "{} {}",
                    e.code(),
                    render(&e, &q).lines().next().unwrap_or("")
                ),
                param: None,
            },
        };
        rows.push(row);
    }
    Ok(rows)
}

/// The collation scene 2 shows: `name`'s collation, from its column, carried to the result.
pub fn collation_of_name() -> Result<String, String> {
    let mut cat = catalog()?;
    let q = "FROM customers |> SELECT name";
    let st = bind_one(q, &mut cat, &[], &AllowAll).map_err(|e| render(&e, q))?;
    Ok(print::column(&st.result_columns()[0][0]))
}

/// One row of scene 3: the statement, the code expected, the code bound and the rendered error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mistake {
    pub text: &'static str,
    pub expected: &'static str,
    pub got: String,
    pub report: String,
}

/// Scene 3: each of [`MISTAKES`] bound against [`SCHEMA`].
pub fn mistakes() -> Result<Vec<Mistake>, String> {
    let mut out = Vec::new();
    for (text, expected) in MISTAKES {
        let mut cat = catalog()?;
        let (got, report) = match bind_one(text, &mut cat, &[], &AllowAll) {
            Ok(_) => ("bound".to_string(), String::new()),
            Err(e) => (e.code().to_string(), render(&e, text)),
        };
        out.push(Mistake {
            text,
            expected,
            got,
            report,
        });
    }
    Ok(out)
}

/// Scene 4: the corpus through the binder (`check-binder`).
pub fn corpus(root: &Path) -> Result<Run, Vec<String>> {
    let errors = root.join("crates/crossdb-crossql/grammar/errors-1.txt");
    let text =
        std::fs::read_to_string(&errors).map_err(|e| vec![format!("{}: {e}", errors.display())])?;
    let cat = catalogue::read(&text).map_err(|e| vec![e])?;
    let mut problems = Vec::new();
    let files = check::load(&root.join(check::GOLDEN), &mut problems);
    if !problems.is_empty() {
        return Err(problems);
    }
    gates::binder(&cat, &files)
}

/// Scene 5's authorizer: everything but `UPDATE` of `customer_orders.total`.
pub struct NoTotalUpdate;

impl Authorizer for NoTotalUpdate {
    fn allows(&self, p: &Privilege) -> bool {
        !(p.action == Action::Update
            && p.object == ObjectRef::Table("customer_orders".into())
            && p.columns.iter().any(|c| c == "total"))
    }
}

/// One statement of scene 5: its text, the privileges it needs, and the authorizer's answer (the error, rendered).
pub type AuthRow = (&'static str, Vec<String>, Result<(), String>);

/// Scene 5, first part: each UPDATE bound, with its privileges and the authorizer's answer.
pub fn authorizer_scene() -> Result<Vec<AuthRow>, String> {
    let mut out = Vec::new();
    for text in [ALLOWED_UPDATE, REFUSED_UPDATE] {
        let mut cat = catalog()?;
        let st = bind_one(text, &mut cat, &[], &AllowAll).map_err(|e| render(&e, text))?;
        let needs = st
            .privileges
            .iter()
            .map(|p| {
                let cols = if p.columns.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", p.columns.join(", "))
                };
                format!("{:?}{cols} on {:?}", p.action, p.object)
            })
            .collect();
        let answer = authorize(&st, &NoTotalUpdate).map_err(|e| e.render(text));
        out.push((text, needs, answer));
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
/// and the bind metrics registered in it.
pub struct Observer {
    pub telemetry: Telemetry,
    pub metrics: BindMetrics,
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
        let metrics = BindMetrics::new(telemetry.metrics());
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

/// How many times scene 5's workload repeats [`TYPES`] and [`MISTAKES`].
pub const ROUNDS: usize = 50;

/// Scene 5, second part: the workload's counts and the exported metrics.
#[derive(Debug, Clone)]
pub struct MetricsScene {
    pub console: String,
    pub statements: u64,
    /// The errors the binder returned, by code.
    pub errors: BTreeMap<String, u64>,
    /// The `crossql.bind.errors` series, by code.
    pub error_series: BTreeMap<String, u64>,
    /// The statements `crossql.bind.duration` counted.
    pub timed: u64,
}

impl MetricsScene {
    /// The checks the scene prints: each one's text and whether it passed.
    pub fn checks(&self) -> Vec<(String, bool)> {
        vec![
            (
                format!(
                    "crossql.bind.duration counted {} of {} statements",
                    self.timed, self.statements
                ),
                self.timed == self.statements,
            ),
            (
                format!(
                    "crossql.bind.errors matches the {} errors by code ({} codes)",
                    self.errors.values().sum::<u64>(),
                    self.errors.len()
                ),
                self.errors == self.error_series,
            ),
        ]
    }
}

/// Scene 5: [`TYPES`] and [`MISTAKES`], [`ROUNDS`] times, through `bind_observed` on 4 shards.
pub fn metrics_scene() -> Result<MetricsScene, String> {
    let obs = Observer::new(4);
    let cat = catalog()?;
    let mut work: Vec<String> = TYPES.iter().map(|(e, t, _)| type_query(e, t)).collect();
    work.extend(MISTAKES.iter().map(|(t, _)| t.to_string()));
    let mut errors: BTreeMap<String, u64> = BTreeMap::new();
    let mut statements = 0;
    for round in 0..ROUNDS {
        for (i, text) in work.iter().enumerate() {
            let script = parse(text);
            for st in &script.statements {
                let mut session = Session::default();
                // `$1` takes its type from `id`; the INSERT's arity is checked without changing the catalog.
                let r = bind_observed(text, st, &cat, &mut session, &[], &obs.metrics, round + i);
                statements += 1;
                if let Err(e) = r {
                    *errors.entry(e.code.as_str().to_string()).or_default() += 1;
                }
            }
            if let Some(d) = script.primary() {
                return Err(d.render(text));
            }
        }
    }
    let snap = obs.snapshot();
    let console = obs.export();
    let mut scene = MetricsScene {
        console,
        statements,
        errors,
        error_series: BTreeMap::new(),
        timed: 0,
    };
    for p in &snap.points {
        match (p.descriptor.name, &p.value) {
            ("crossql.bind.errors", MetricValue::Counter(n)) => {
                let code = p
                    .attributes
                    .iter()
                    .find(|f| f.key == "code")
                    .map(|f| f.value.to_string())
                    .unwrap_or_default();
                *scene.error_series.entry(code).or_default() += n;
            }
            ("crossql.bind.duration", MetricValue::Histogram(h)) => scene.timed += h.count,
            _ => {}
        }
    }
    Ok(scene)
}

/// The REPL's state: a catalog that keeps every schema change, the session, and the bind metrics.
pub struct Repl {
    pub catalog: MemoryCatalog,
    pub session: Session,
    pub observer: Observer,
    shard: usize,
}

impl Repl {
    pub fn new() -> Result<Repl, String> {
        Ok(Repl {
            catalog: catalog()?,
            session: Session::default(),
            observer: Observer::new(1),
            shard: 0,
        })
    }

    /// Binds `text`'s statements in order: each one's bound form, or the first error. Schema changes are applied.
    pub fn run(&mut self, text: &str) -> String {
        let script = parse(text);
        if let Some(d) = script.primary() {
            return d.render(text);
        }
        let mut out = String::new();
        for st in &script.statements {
            self.shard += 1;
            let r = bind_observed(
                text,
                st,
                &self.catalog,
                &mut self.session,
                &[],
                &self.observer.metrics,
                self.shard,
            );
            let bound = match r {
                Ok(b) => b,
                Err(e) => {
                    out.push_str(&e.render(text));
                    return out;
                }
            };
            if let Kind::Ddl(ddl) = &bound.kind
                && let Err(e) = crossdb_bind::apply::apply(&mut self.catalog, ddl)
            {
                out.push_str(&format!("the catalog refused the change: {e}\n"));
                return out;
            }
            out.push_str(&print::statement(&bound, text));
        }
        out
    }
}
