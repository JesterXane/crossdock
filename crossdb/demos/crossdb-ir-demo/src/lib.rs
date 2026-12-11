//! The DB 37 visual demo (user decision 20): CrossDB's logical IR (`crossdb-ir`) and lowering (`crossdb-lower`)
//! in five scenes and a REPL.
//!
//! 1. [`QUERY`], a pipe query over tables and a property graph, lowered to one IR: the `Match` sits in the same
//!    plan as the `Scan`, `Filter` and `Aggregate`, with each node's derived properties ([`lower_query`]).
//! 2. [`PAIRS`]: pipe queries and their nested SQL equivalents, whose IR prints the same bytes (decision 21;
//!    [`pairs`]).
//! 3. The hand-written golden IR files, covering every operator: each is read and printed back byte for byte
//!    ([`goldens`]).
//! 4. The conformance corpus through lowering (`check-lower`, [`corpus`]).
//! 5. A workload through `lower_observed`, its lowering metrics exported by DB 11's console exporter, by statement
//!    kind and model family (decision 58; [`metrics_scene`]).
//!
//! `--repl` binds and lowers statements against a catalog that starts with [`SCHEMA`] and keeps each schema change,
//! and prints each statement's IR or its error ([`Repl`]). `\metrics` prints the lowering metrics. The parser needs
//! 4 MiB of stack, so the binary runs on a thread with that much.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::{Kind, Statement};
use crossdb_bind::script::{ScriptError, bind_script};
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::parse;
use crossdb_crossql_corpus::check::{self, Run};
use crossdb_crossql_corpus::{catalogue, gates};
use crossdb_diag::Telemetry;
use crossdb_diag::console::{ConsoleExporter, Style};
use crossdb_diag::metrics::{MetricValue, MetricsSnapshot};
use crossdb_diag::telemetry::Config;
use crossdb_ir::Ir;
use crossdb_ir::text::{self, WriteOptions};
use crossdb_lower::metrics::{LowerMetrics, lower_observed};
use crossdb_types::ty::Type;

/// The stack the parser needs (`crossdb_crossql::parse::MAX_DEPTH`).
pub const STACK: usize = 4 << 20;

/// The schema every scene works on: customers, warehouses, an edge table, orders, notes kept as documents, and a
/// property graph over the first three.
pub const SCHEMA: &str = "CREATE TABLE customers (id TEXT PRIMARY KEY, name TEXT NOT NULL);
CREATE TABLE warehouses (id TEXT PRIMARY KEY, city TEXT NOT NULL);
CREATE TABLE ships_to (
  id BIGINT PRIMARY KEY,
  customer_id TEXT NOT NULL REFERENCES customers (id),
  warehouse_id TEXT NOT NULL REFERENCES warehouses (id)
);
CREATE INDEX ships_to_customer ON ships_to (customer_id);
CREATE INDEX ships_to_warehouse ON ships_to (warehouse_id);
CREATE TABLE customer_orders (
  id BIGINT PRIMARY KEY,
  customer_id TEXT NOT NULL REFERENCES customers (id),
  status TEXT NOT NULL,
  total DECIMAL(10,2) NOT NULL
);
CREATE INDEX customer_orders_customer ON customer_orders (customer_id);
CREATE TABLE notes (id BIGINT PRIMARY KEY, doc DOCUMENT NOT NULL);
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
|> MATCH ON supply (c:Customer {id: o.customer_id})-[:SHIPS_TO]->(w:Warehouse)
|> AGGREGATE SUM(o.total) AS late_total, COUNT(*) AS orders GROUP BY w.city
|> ORDER BY late_total DESC";

/// Scene 2: pipe queries and their nested SQL equivalents.
pub const PAIRS: [(&str, &str); 4] = [
    (
        "FROM customer_orders |> WHERE status = 'late' |> SELECT id, total",
        "SELECT id, total FROM customer_orders WHERE status = 'late'",
    ),
    (
        "FROM customer_orders |> AGGREGATE SUM(total) GROUP BY status",
        "SELECT status, SUM(total) FROM customer_orders GROUP BY status",
    ),
    (
        "FROM customer_orders |> EXTEND total * 2 AS twice |> SELECT id, twice",
        "SELECT id, twice FROM (SELECT *, total * 2 AS twice FROM customer_orders) AS t",
    ),
    (
        "FROM customers c |> JOIN customer_orders o ON o.customer_id = c.id |> ORDER BY o.total DESC |> LIMIT 3",
        "SELECT * FROM customers c JOIN customer_orders o ON o.customer_id = c.id ORDER BY o.total DESC LIMIT 3",
    ),
];

/// Scene 5's workload, besides [`QUERY`] and [`PAIRS`]: one statement of each other kind and model family.
pub const WORKLOAD: [&str; 6] = [
    "USE supply MATCH (c:Customer)-[:SHIPS_TO]->(w:Warehouse) RETURN c.name AS name, w.city AS city",
    "SELECT id FROM notes WHERE doc HAS tags[* WHERE @ = 'urgent']",
    "INSERT INTO customers VALUES ('C-91', 'Acme')",
    "CREATE INDEX customers_name ON customers (name)",
    "START TRANSACTION READ ONLY",
    "SESSION SET GRAPH supply",
];

/// Where the golden IR files are, under the workspace root.
pub const GOLDEN: &str = "crates/crossdb-ir/golden/crossdb-ir-text/v1";

/// The catalog with [`SCHEMA`] applied.
pub fn catalog() -> Result<MemoryCatalog, String> {
    let mut cat = MemoryCatalog::new();
    let mut session = Session::default();
    bind_script(
        SCHEMA,
        Dialect::CrossQl1,
        &mut cat,
        &mut session,
        &[],
        &AllowAll,
    )
    .map_err(|e| render(&e, SCHEMA))?;
    Ok(cat)
}

/// An error as text, with the source line and a caret.
pub fn render(e: &ScriptError, src: &str) -> String {
    match e {
        ScriptError::Parse(d) => d.render(src),
        ScriptError::Bind(b) => b.render(src),
    }
}

/// `$min` of [`QUERY`], given as `DECIMAL(10, 2)`.
pub fn given() -> Vec<(String, Type)> {
    vec![(
        "min".to_string(),
        Type::Decimal {
            precision: 10,
            scale: 2,
        },
    )]
}

/// Binds `src` against `cat` and lowers its last statement.
pub fn lower_one(src: &str, cat: &mut MemoryCatalog) -> Result<(Statement, Ir), String> {
    let mut session = Session::default();
    let mut all = bind_script(
        src,
        Dialect::CrossQl1,
        cat,
        &mut session,
        &given(),
        &AllowAll,
    )
    .map_err(|e| render(&e, src))?;
    let st = all.pop().ok_or("no statement")?;
    let ir = crossdb_lower::lower(&st, Dialect::CrossQl1).map_err(|e| e.to_string())?;
    Ok((st, ir))
}

/// The IR's canonical text, with property lines.
pub fn ir_text(ir: &Ir) -> String {
    text::write(ir, WriteOptions::default())
}

/// Scene 1: [`QUERY`] lowered; its IR text, and the operators it uses.
pub fn lower_query() -> Result<(String, Vec<&'static str>), String> {
    let mut cat = catalog()?;
    let (_, ir) = lower_one(QUERY, &mut cat)?;
    let ops = ir.nodes().map(|(_, n)| n.op.name()).collect();
    Ok((ir_text(&ir), ops))
}

/// One row of scene 2: the pair, whether their IR prints the same bytes without names, and the pipe's IR.
#[derive(Debug, Clone)]
pub struct Pair {
    pub pipe: &'static str,
    pub sql: &'static str,
    pub same: bool,
    pub ir: String,
}

/// Scene 2: each of [`PAIRS`] lowered, compared with `--no-names`.
pub fn pairs() -> Result<Vec<Pair>, String> {
    let mut cat = catalog()?;
    let unnamed = WriteOptions {
        names: false,
        props: false,
    };
    let mut out = Vec::new();
    for (pipe, sql) in PAIRS {
        let (_, a) = lower_one(pipe, &mut cat)?;
        let (_, b) = lower_one(sql, &mut cat)?;
        out.push(Pair {
            pipe,
            sql,
            same: text::write(&a, unnamed) == text::write(&b, unnamed),
            ir: text::write(&a, unnamed),
        });
    }
    Ok(out)
}

/// Scene 3: the golden IR files.
#[derive(Debug, Clone)]
pub struct Goldens {
    pub files: usize,
    /// The files that did not read back byte for byte, with why.
    pub unstable: Vec<String>,
    /// The operators the files use.
    pub ops: BTreeSet<&'static str>,
    /// One file to show, and its text.
    pub shown: (String, String),
}

/// Scene 3: every golden IR file read and printed back; `show` names the file to print.
pub fn goldens(root: &Path, show: &str) -> Result<Goldens, String> {
    let dir = root.join(GOLDEN);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".cxir"))
        .collect();
    names.sort();
    let mut g = Goldens {
        files: names.len(),
        unstable: Vec::new(),
        ops: BTreeSet::new(),
        shown: (show.to_string(), String::new()),
    };
    for n in &names {
        let t = std::fs::read_to_string(dir.join(n)).map_err(|e| format!("{n}: {e}"))?;
        match text::read(&t) {
            Ok(ir) => {
                g.ops.extend(ir.nodes().map(|(_, n)| n.op.name()));
                if ir_text(&ir) != t {
                    g.unstable.push(format!("{n}: prints differently"));
                }
            }
            Err(e) => g.unstable.push(format!("{n}:{e}")),
        }
        if n == show {
            g.shown.1 = t;
        }
    }
    Ok(g)
}

/// Scene 4: the corpus through lowering (`check-lower`).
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
    gates::lower(&cat, &files)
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
/// and the lowering metrics registered in it.
pub struct Observer {
    pub telemetry: Telemetry,
    pub metrics: LowerMetrics,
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
        let metrics = LowerMetrics::new(telemetry.metrics());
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
pub const ROUNDS: usize = 20;

/// Scene 5: the workload's counts and the exported metrics.
#[derive(Debug, Clone)]
pub struct MetricsScene {
    pub console: String,
    /// Statements lowered, by `kind` and `model` as the IR shows them.
    pub lowered: BTreeMap<(String, String), u64>,
    /// `crossql.lower.duration`'s counts, by `kind` and `model`.
    pub series: BTreeMap<(String, String), u64>,
    /// Whether `crossql.lower.nodes` and `crossql.lower.columns` counted every statement too.
    pub sizes_counted: bool,
}

impl MetricsScene {
    /// The checks the scene prints: each one's text and whether it passed.
    pub fn checks(&self) -> Vec<(String, bool)> {
        let total: u64 = self.lowered.values().sum();
        let models: BTreeSet<&str> = self.lowered.keys().map(|k| k.1.as_str()).collect();
        vec![
            (
                format!(
                    "crossql.lower.duration counted {} statements in {} kind and model series, as lowered",
                    total,
                    self.series.len()
                ),
                self.series == self.lowered,
            ),
            (
                "crossql.lower.nodes and crossql.lower.columns counted the same statements".into(),
                self.sizes_counted,
            ),
            (
                format!(
                    "a mixed query is one series of its own: {}",
                    models.iter().copied().collect::<Vec<_>>().join(", ")
                ),
                models.contains("graph+relational") && models.contains("document+relational"),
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

/// Scene 5: [`QUERY`], [`PAIRS`] and [`WORKLOAD`], [`ROUNDS`] times, through `lower_observed` on 4 shards.
pub fn metrics_scene() -> Result<MetricsScene, String> {
    let obs = Observer::new(4);
    let mut cat = catalog()?;
    let mut work: Vec<&str> = vec![QUERY];
    for (p, s) in PAIRS {
        work.extend([p, s]);
    }
    work.extend(WORKLOAD);
    // Bind once: each statement's bound form, as the REPL would keep it.
    let mut bound = Vec::new();
    for text in &work {
        let mut session = Session::default();
        let mut all = bind_script(
            text,
            Dialect::CrossQl1,
            &mut cat,
            &mut session,
            &given(),
            &AllowAll,
        )
        .map_err(|e| render(&e, text))?;
        bound.push(all.pop().ok_or("no statement")?);
    }
    let mut lowered: BTreeMap<(String, String), u64> = BTreeMap::new();
    for round in 0..ROUNDS {
        for (i, st) in bound.iter().enumerate() {
            let ir = lower_observed(st, Dialect::CrossQl1, &obs.metrics, round + i)
                .map_err(|e| e.to_string())?;
            let kind = match st.kind {
                Kind::Query => "query",
                Kind::Change => "change",
                Kind::Ddl(_) => "ddl",
                Kind::Transaction(_) => "transaction",
                Kind::Session(_) => "session",
            };
            let model = crossdb_lower::metrics::model(crossdb_lower::metrics::families(&ir));
            *lowered.entry((kind.to_string(), model)).or_default() += 1;
        }
    }
    let snap = obs.snapshot();
    let console = obs.export();
    let mut series = BTreeMap::new();
    let mut sizes: BTreeMap<&str, u64> = BTreeMap::new();
    for p in &snap.points {
        if let MetricValue::Histogram(h) = &p.value {
            match p.descriptor.name {
                "crossql.lower.duration" => {
                    *series
                        .entry((attr(p, "kind"), attr(p, "model")))
                        .or_default() += h.count;
                }
                n @ ("crossql.lower.nodes" | "crossql.lower.columns") => {
                    *sizes.entry(n).or_default() += h.count;
                }
                _ => {}
            }
        }
    }
    let total: u64 = lowered.values().sum();
    Ok(MetricsScene {
        console,
        sizes_counted: sizes.len() == 2 && sizes.values().all(|n| *n == total),
        lowered,
        series,
    })
}

/// The REPL's state: a catalog that keeps every schema change, the session, and the lowering metrics.
pub struct Repl {
    pub catalog: MemoryCatalog,
    pub session: Session,
    pub dialect: Dialect,
    pub observer: Observer,
    shard: usize,
}

impl Repl {
    pub fn new() -> Result<Repl, String> {
        Ok(Repl {
            catalog: catalog()?,
            session: Session::default(),
            dialect: Dialect::CrossQl1,
            observer: Observer::new(1),
            shard: 0,
        })
    }

    /// Binds and lowers `text`'s statements in order: each one's IR, or the first error. Schema changes are applied.
    pub fn run(&mut self, text: &str) -> String {
        let script = parse(text, self.dialect);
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
            match lower_observed(&bound, self.dialect, &self.observer.metrics, self.shard) {
                Ok(ir) => out.push_str(&ir_text(&ir)),
                Err(e) => {
                    out.push_str(&format!("{e}\n"));
                    return out;
                }
            }
            if let Kind::Ddl(ddl) = &bound.kind
                && let Err(e) = crossdb_bind::apply::apply(&mut self.catalog, ddl)
            {
                out.push_str(&format!("the catalog refused the change: {e}\n"));
                return out;
            }
        }
        out
    }
}
