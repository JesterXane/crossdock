//! The DB 35 visual demo (user decision 10): the CrossQL parser (`crossdb-crossql`) in four scenes and a REPL.
//!
//! 1. [`TREE_QUERY`], a query over tables, a property graph and documents, parsed into one typed tree; every node
//!    is shown with its kind and its exact span, nested by the spans ([`tree`]).
//! 2. [`SAME_SHAPE`], three spellings of one query, share a fingerprint; [`OTHER_SHAPE`] does not ([`fingerprints`]).
//! 3. [`MISTAKES`], a script with a mistake in most statements: each is reported with its code, SQLSTATE, span,
//!    caret, what was expected and a hint, and the parser recovers to parse the statement that is right.
//! 4. The conformance corpus through the parser, with every valid query printed and parsed back ([`corpus`]).
//! 5. The parse metrics (decision 24): a [`workload`] through `parse_observed` on a DB 11 telemetry hub, exported
//!    by DB 11's console exporter, and checked against what the parser returned ([`metrics_scene`]).
//!
//! `--repl` reads statements and shows each one's tree, canonical text and fingerprint, or its errors
//! ([`describe`]). It records every statement in the parse metrics, and `\metrics` prints them. The parser needs 4 MiB of stack (user decision 15), so the binary runs on a thread with that much.
#![forbid(unsafe_code)]

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crossdb_crossql::ast::Node;
use crossdb_crossql::error::either;
use crossdb_crossql::fingerprint::{self, Fingerprint};
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::metrics::{Observed, ParseMetrics, parse_observed};
use crossdb_crossql::parse::{ParsedStatement, Script, parse};
use crossdb_crossql::print;
use crossdb_crossql::span::LineIndex;
use crossdb_crossql_corpus::check::{self, Run};
use crossdb_crossql_corpus::{catalogue, gates};
use crossdb_diag::Telemetry;
use crossdb_diag::console::{ConsoleExporter, Style};
use crossdb_diag::metrics::{MetricValue, MetricsSnapshot};
use crossdb_diag::telemetry::Config;

/// The stack the parser needs (`crossdb_crossql::parse::MAX_DEPTH`).
pub const STACK: usize = 4 << 20;

/// Scene 1: relational, graph and document in one statement.
pub const TREE_QUERY: &str = "FROM orders AS o
|> JOIN GRAPH_TABLE (supply
     MATCH (w:Warehouse)-[:SHIPS_TO]->(c:Customer)
     COLUMNS (c.id AS customer, w.city AS city)) AS g
   ON g.customer = o.customer_id
|> WHERE JSON_VALUE(o.details, '$.priority') = 'high'
|> SELECT o.id, g.city";

/// Scene 2: one shape, three spellings: other literals and parameters, list lengths, case, spacing and comments.
pub const SAME_SHAPE: [&str; 3] = [
    "SELECT id, total FROM orders WHERE customer_id = 42 AND status IN ('open', 'held')",
    "select ID, Total from Orders where Customer_Id = $customer and STATUS in ('open')",
    "SELECT id,total FROM orders /* nightly */ WHERE customer_id=7 AND status IN ('open','held','late')",
];

/// Scene 2: a different shape (`OR` for `AND`).
pub const OTHER_SHAPE: &str =
    "SELECT id, total FROM orders WHERE customer_id = 42 OR status IN ('open', 'held')";

/// Scene 3: one statement is right; each of the others has one mistake.
pub const MISTAKES: &str = "SELECT id, total FORM orders;
SELECT id FROM orders WHERE total > 100 ORDER BY total DESC;
FROM orders |> WHERE total > |> SELECT id;
SELECT order FROM shipments;
MATCH (w:Warehouse)- >(c:Customer) RETURN c;
SELECT TOP 5 id FROM orders";

/// One node of the tree: how deep it is, its kind, its `line:column` span and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub depth: usize,
    pub kind: String,
    pub at: String,
    pub text: String,
}

/// A node's kind: its type, and its variant when the type is an enum (`Expr::Binary`).
pub fn kind(node: &Node) -> String {
    let debug = format!("{node:?}");
    let word = |s: &str| -> String {
        s.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect()
    };
    let outer = word(&debug);
    let inner = debug.get(outer.len() + 1..).map(word).unwrap_or_default();
    if inner.is_empty() || inner == outer {
        outer
    } else {
        format!("{outer}::{inner}")
    }
}

/// The statement's nodes nested by their spans: a node is inside the nearest earlier node whose span contains its
/// own. Nodes with the same span keep the parser's order, outer first.
pub fn tree(src: &str, st: &ParsedStatement) -> Vec<TreeRow> {
    let spans = st.ast.spans();
    let nodes = st.ast.nodes();
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    // Children are pushed before their parents, so the later of two equal spans is the outer one.
    order.sort_by_key(|&i| (spans[i].start, Reverse(spans[i].end), Reverse(i)));
    let lines = LineIndex::new(src);
    let mut open: Vec<usize> = Vec::new();
    let mut rows = Vec::with_capacity(order.len());
    for i in order {
        let s = spans[i];
        while let Some(&top) = open.last() {
            let t = spans[top];
            if t.start <= s.start && s.end <= t.end {
                break;
            }
            open.pop();
        }
        rows.push(TreeRow {
            depth: open.len(),
            kind: kind(&nodes[i]),
            at: lines.format(s),
            text: s.text(src).split_whitespace().collect::<Vec<_>>().join(" "),
        });
        open.push(i);
    }
    rows
}

/// The fingerprint of each query, which must each be one statement that parses.
pub fn fingerprints(queries: &[&str]) -> Result<Vec<Fingerprint>, String> {
    queries
        .iter()
        .map(|q| {
            let s = parse(q, Dialect::CrossQl1);
            match (s.is_ok(), s.statements.as_slice()) {
                (true, [st]) => Ok(fingerprint::of(q, st)),
                _ => Err(format!("{q}: {:?}", s.diagnostics)),
            }
        })
        .collect()
}

/// The script's errors, each rendered with its caret, suggestion and hint, then what was expected.
pub fn report(src: &str, s: &Script) -> Vec<String> {
    s.diagnostics
        .iter()
        .map(|d| {
            let mut r = d.render(src);
            if !d.expected.is_empty() {
                r.push_str(&format!("  expected: {}\n", either(&d.expected)));
            }
            r
        })
        .collect()
}

/// Scene 4: `check-parser` over the corpus in the workspace at `root`.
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
    gates::parser(&cat, &files)
}

/// What the REPL shows for `text`: for each statement its canonical text, fingerprint and tree; or the errors.
pub fn describe(text: &str, session: Dialect) -> String {
    let script = parse(text, session);
    let fingerprints = script
        .statements
        .iter()
        .map(|st| fingerprint::of(text, st))
        .collect();
    describe_observed(
        text,
        &Observed {
            script,
            fingerprints,
        },
    )
}

/// [`describe`] for a script `parse_observed` has already read.
pub fn describe_observed(text: &str, o: &Observed) -> String {
    let s = &o.script;
    let mut out = String::new();
    if !s.is_ok() {
        for r in report(text, s) {
            out.push_str(&r);
        }
        out.push_str(&format!(
            "{} of the script's statements parsed\n",
            s.statements.len()
        ));
        return out;
    }
    for (st, f) in s.statements.iter().zip(&o.fingerprints) {
        out.push_str(&format!("canonical    {}\n", print::statement(text, st)));
        out.push_str(&format!(
            "fingerprint  {:016x}  {}  {}\n",
            f.hash,
            st.dialect.name(),
            f.text
        ));
        for r in tree(text, st) {
            out.push_str(&format!(
                "  {}{} {} {}\n",
                "  ".repeat(r.depth),
                r.kind,
                r.at,
                r.text
            ));
        }
    }
    out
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
/// and the parse metrics registered in it.
pub struct Observer {
    pub telemetry: Telemetry,
    pub metrics: ParseMetrics,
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
        let metrics = ParseMetrics::new(telemetry.metrics());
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

/// How many shapes of each kind [`workload`] makes.
pub const WORKLOAD_SHAPES: usize = 400;

/// Scene 5's workload: 2,200 scripts, the same ones in the same order every run. 320 CrossQL and 80 GQL query
/// shapes, each run five times with other literals, and after every tenth script one of scene 3's mistakes.
pub fn workload() -> Vec<(String, Dialect)> {
    let mistakes: Vec<&str> = MISTAKES.split(';').map(str::trim).collect();
    let mut out = Vec::new();
    for round in 0..5u32 {
        for shape in 0..WORKLOAD_SHAPES {
            let n = shape as u32 * 7 + round * 1000;
            if shape % 5 == 4 {
                out.push((
                    format!(
                        "MATCH (w:Warehouse_{shape})-[:SHIPS_TO]->(c:Customer) WHERE c.id = {n} RETURN w.city"
                    ),
                    Dialect::Gql,
                ));
            } else {
                out.push((
                    format!(
                        "SELECT id, total FROM orders_{shape} WHERE customer_id = {n} AND status IN ('open')"
                    ),
                    Dialect::CrossQl1,
                ));
            }
            let call = round as usize * WORKLOAD_SHAPES + shape;
            if call % 10 == 9 {
                out.push((
                    mistakes[call / 10 % mistakes.len()].to_string(),
                    Dialect::CrossQl1,
                ));
            }
        }
    }
    out
}

/// What scene 5 ran, exported and checked.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricsScene {
    /// The console exporter's key=value lines.
    pub console: String,
    pub scripts: usize,
    /// Errors per code, counted from the diagnostics `parse_observed` returned.
    pub errors: BTreeMap<String, u64>,
    /// `crossql.parse.errors` per code, from the snapshot.
    pub error_series: BTreeMap<String, u64>,
    /// Fingerprinted statements per dialect, from the returned fingerprints.
    pub statements: BTreeMap<String, u64>,
    /// `crossql.parse.fingerprints` per dialect, from the snapshot.
    pub statement_series: BTreeMap<String, u64>,
    /// Exact distinct fingerprints per dialect (a set of every hash returned).
    pub distinct: BTreeMap<String, u64>,
    /// `crossql.parse.fingerprints.distinct` per dialect, from the snapshot.
    pub distinct_estimate: BTreeMap<String, i64>,
    /// `crossql.parse.duration`'s count.
    pub timed: u64,
}

/// Scene 5: [`workload`] through `parse_observed` on 4 shards, exported and checked.
pub fn metrics_scene() -> MetricsScene {
    let obs = Observer::new(4);
    let work = workload();
    let mut errors: BTreeMap<String, u64> = BTreeMap::new();
    let mut statements: BTreeMap<String, u64> = BTreeMap::new();
    let mut seen: HashSet<(&'static str, u64)> = HashSet::new();
    for (i, (text, dialect)) in work.iter().enumerate() {
        let o = parse_observed(text, *dialect, &obs.metrics, i);
        for d in &o.script.diagnostics {
            *errors.entry(d.code.as_str().to_string()).or_default() += 1;
        }
        for f in &o.fingerprints {
            *statements.entry(f.dialect.name().to_string()).or_default() += 1;
            seen.insert((f.dialect.name(), f.hash));
        }
    }
    let mut distinct: BTreeMap<String, u64> = BTreeMap::new();
    for (d, _) in &seen {
        *distinct.entry(d.to_string()).or_default() += 1;
    }
    let snap = obs.snapshot();
    let console = obs.export();
    let attr = |p: &crossdb_diag::metrics::MetricPoint, k: &str| {
        p.attributes
            .iter()
            .find(|f| f.key == k)
            .map(|f| f.value.to_string())
            .unwrap_or_default()
    };
    let mut scene = MetricsScene {
        console,
        scripts: work.len(),
        errors,
        error_series: BTreeMap::new(),
        statements,
        statement_series: BTreeMap::new(),
        distinct,
        distinct_estimate: BTreeMap::new(),
        timed: 0,
    };
    for p in &snap.points {
        match (p.descriptor.name, &p.value) {
            ("crossql.parse.errors", MetricValue::Counter(n)) => {
                scene.error_series.insert(attr(p, "code"), *n);
            }
            ("crossql.parse.fingerprints", MetricValue::Counter(n)) => {
                scene.statement_series.insert(attr(p, "dialect"), *n);
            }
            ("crossql.parse.fingerprints.distinct", MetricValue::Gauge(n)) => {
                scene.distinct_estimate.insert(attr(p, "dialect"), *n);
            }
            ("crossql.parse.duration", MetricValue::Histogram(h)) => scene.timed = h.count,
            _ => {}
        }
    }
    scene
}

impl MetricsScene {
    /// The estimate's error for `dialect`, as a fraction of the exact count.
    pub fn estimate_error(&self, dialect: &str) -> f64 {
        let exact = self.distinct.get(dialect).copied().unwrap_or(0) as f64;
        let est = self.distinct_estimate.get(dialect).copied().unwrap_or(0) as f64;
        if exact == 0.0 {
            est.abs()
        } else {
            (est - exact).abs() / exact
        }
    }

    /// Every check scene 5 makes: every script timed; errors and statements as the parser returned them; each
    /// distinct estimate within 5% of the exact count (about three standard errors of a 4096-register sketch).
    pub fn checks(&self) -> Vec<(String, bool)> {
        let mut c = vec![
            (
                format!("{} scripts parsed, {} timed", self.scripts, self.timed),
                self.timed == self.scripts as u64,
            ),
            (
                "crossql.parse.errors equals the diagnostics returned, code by code".to_string(),
                !self.errors.is_empty() && self.error_series == self.errors,
            ),
            (
                "crossql.parse.fingerprints equals the statements fingerprinted, dialect by dialect".to_string(),
                self.statement_series == self.statements,
            ),
        ];
        for (d, exact) in &self.distinct {
            c.push((
                format!(
                    "{d}: {} distinct fingerprints estimated, {exact} exact ({:.2}% off)",
                    self.distinct_estimate.get(d).copied().unwrap_or(0),
                    self.estimate_error(d) * 100.0
                ),
                self.estimate_error(d) < 0.05,
            ));
        }
        c
    }
}
