//! The DB 42 visual demo (decision 11): DB 42's core operators run end to end, from CrossQL text through DB 36's
//! parser and binder, DB 37's lowering, DB 46's planner and the executor, on in-memory tables.
//!
//! 1. Merge join next to hash join: the same join planned both ways gives the same rows ([`MERGE_JOIN`],
//!    [`HASH_JOIN`]).
//! 2. Grouping sets: `ROLLUP`, `CUBE` and `GROUPING SETS` with `GROUPING()` ([`GROUPING`]).
//! 3. The mark Apply: `IN` and `NOT IN` over a subquery with a NULL give TRUE, FALSE or NULL ([`MARK`]).
//! 4. Segment-tree frames: framed window aggregates checked against the same sums recomputed by a self-join
//!    ([`WINDOW`], [`RECOMPUTED`]).
//! 5. Data changes: INSERT with a default and a generated column, UPDATE, MERGE and DELETE with `RETURNING *`, and
//!    constraint errors that leave the table as it was ([`Db::run`]).
//! 6. The logic oracles: fixed-budget TLP, NoREC and PQS runs on CrossDB, and the differential check against SQLite
//!    and PostgreSQL when they are configured ([`oracles`]).
//!
//! Every statement reports its plan and its per-operator counters (DB 42 decisions 10 and 24). `--repl` runs typed
//! statements against the same tables, which keep their rows between statements ([`Repl`]). CrossQL has no
//! `RETURNING` (decision 15), so [`Db::run`] takes a trailing `RETURNING *` on UPDATE, DELETE and MERGE by adding
//! it to the lowered IR, as a future dialect would.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::Kind;
use crossdb_bind::script::{ScriptError, bind_script};
use crossdb_catalog::{Catalog, MemoryCatalog};
use crossdb_crossql::lex::Dialect;
use crossdb_exec::cancel::CancelToken;
use crossdb_exec::eval::expr::Env;
use crossdb_exec::exec::{Options, execute};
use crossdb_exec::grant::QueryMemory;
use crossdb_exec::progress::{OpStats, Progress, QueryStats};
use crossdb_exec::sched::{ThreadWorkers, block_on};
use crossdb_exec::source::{MemTable, MemTables, TableSource};
use crossdb_exec::spill::SpillDir;
use crossdb_ir::op::QName;
use crossdb_types::value::Value;

/// The stack the parser and binder need.
pub const STACK: usize = 32 << 20;

/// The memory each statement may use.
pub const MEMORY: u64 = 256 << 20;

/// The tables: items with a key, a unique SKU, a default, a CHECK and a generated column; order lines with a
/// foreign key to items; daily stock counts; and a feed of price updates for MERGE.
pub const SCHEMA: &[&str] = &[
    "CREATE TABLE items (id INT64 PRIMARY KEY, sku TEXT NOT NULL UNIQUE, category TEXT NOT NULL, \
     price INT64 NOT NULL DEFAULT 100, with_tax INT64 GENERATED ALWAYS AS (price * 11 / 10), CHECK (price >= 0))",
    "CREATE TABLE order_lines (id INT64 PRIMARY KEY, item INT64 REFERENCES items (id), qty INT64 NOT NULL, \
     region TEXT NOT NULL)",
    "CREATE INDEX order_lines_item ON order_lines (item)",
    "CREATE TABLE stock_days (d INT64 PRIMARY KEY, qty INT64 NOT NULL)",
    "CREATE TABLE price_feed (sku TEXT NOT NULL, price INT64 NOT NULL)",
];

/// The item categories.
pub const CATEGORIES: [&str; 3] = ["gears", "seals", "springs"];
/// The order regions.
pub const REGIONS: [&str; 3] = ["east", "north", "west"];
/// The items, order lines and stock days the demo starts with.
pub const ITEMS: i64 = 12;
pub const LINES: i64 = 3_000;
pub const DAYS: i64 = 400;

/// Scene 1: the inputs arrive ordered on the key (index scans under `ORDER BY`), so the planner picks a merge join.
pub const MERGE_JOIN: &str = "SELECT i.sku, o.id, o.qty FROM (SELECT id, sku FROM items ORDER BY id) i \
     JOIN (SELECT id, item, qty FROM order_lines ORDER BY item) o ON i.id = o.item";
/// Scene 1: the same join with unordered inputs: a hash join.
pub const HASH_JOIN: &str =
    "SELECT i.sku, o.id, o.qty FROM items i JOIN order_lines o ON o.item + 0 = i.id";

/// Scene 2's queries.
pub const GROUPING: &[(&str, &str)] = &[
    (
        "ROLLUP: per region and category, per region, and the grand total",
        "SELECT o.region, i.category, GROUPING(o.region, i.category) AS g, SUM(o.qty) AS units \
         FROM order_lines o JOIN items i ON i.id = o.item GROUP BY ROLLUP (o.region, i.category) \
         ORDER BY g, o.region, i.category",
    ),
    (
        "CUBE: every combination, counted",
        "SELECT g, COUNT(*) AS sets FROM (SELECT GROUPING(o.region, i.category) AS g, \
         SUM(o.qty) AS units FROM order_lines o JOIN items i ON i.id = o.item \
         GROUP BY CUBE (o.region, i.category)) x GROUP BY g ORDER BY g",
    ),
    (
        "GROUPING SETS with the empty set ()",
        "SELECT region, COUNT(*) AS n FROM order_lines GROUP BY GROUPING SETS ((region), ()) ORDER BY region",
    ),
];

/// Scene 3: order lines with no item (a NULL `item`) make `NOT IN` unknown for every item that was never ordered.
pub const MARK: &str = "SELECT sku, id IN (SELECT item FROM order_lines WHERE region = 'north' AND item IS NOT NULL) AS north, \
     id NOT IN (SELECT item FROM order_lines WHERE qty > 9) AS never_big, \
     EXISTS (SELECT 1 FROM order_lines o WHERE o.item = items.id AND o.qty = 10) AS has_ten \
     FROM items ORDER BY id";

/// Scene 4: framed aggregates, each read from a segment tree.
pub const WINDOW: &str = "SELECT d, SUM(qty) OVER (ORDER BY d ROWS BETWEEN 3 PRECEDING AND 3 FOLLOWING) AS week, \
     MIN(qty) OVER (ORDER BY d ROWS BETWEEN 3 PRECEDING AND 3 FOLLOWING) AS low FROM stock_days ORDER BY d";
/// Scene 4: the same numbers recomputed row by row with a self-join (the days have no gaps).
pub const RECOMPUTED: &str = "SELECT a.d, SUM(b.qty) AS week, MIN(b.qty) AS low FROM stock_days a \
     JOIN stock_days b ON b.d BETWEEN a.d - 3 AND a.d + 3 GROUP BY a.d ORDER BY a.d";

/// Scene 5's statements, in order: what each shows, the statement, and the SQLSTATE it must fail with, if any.
pub const CHANGES: &[(&str, &str, Option<&str>)] = &[
    (
        "INSERT: price takes its DEFAULT, with_tax is generated",
        "INSERT INTO items (id, sku, category) VALUES (100, 'SKU-NEW', 'gears')",
        None,
    ),
    (
        "UPDATE ... RETURNING *: the rows as written, with_tax recomputed",
        "UPDATE items SET price = price + 50 WHERE category = 'seals' RETURNING *",
        None,
    ),
    (
        "MERGE ... RETURNING *: matched SKUs take the feed's price, a new SKU is inserted",
        "MERGE INTO items t USING price_feed f ON t.sku = f.sku \
         WHEN MATCHED THEN UPDATE SET price = f.price \
         WHEN NOT MATCHED THEN INSERT (id, sku, category, price) VALUES (200, f.sku, 'springs', f.price) \
         RETURNING *",
        None,
    ),
    (
        "DELETE ... RETURNING *: the deleted row",
        "DELETE FROM items WHERE id = 200 RETURNING *",
        None,
    ),
    (
        "a duplicate primary key",
        "INSERT INTO items (id, sku, category) VALUES (101, 'SKU-A', 'gears'), (100, 'SKU-B', 'gears')",
        Some("23505"),
    ),
    (
        "a foreign key with no parent",
        "INSERT INTO order_lines VALUES (900000, 999, 1, 'east')",
        Some("23503"),
    ),
    (
        "deleting a parent that order lines reference",
        "DELETE FROM items WHERE id = 1",
        Some("23503"),
    ),
    (
        "a CHECK that is false",
        "UPDATE items SET price = price - 1000 WHERE id = 2",
        Some("23514"),
    ),
    (
        "a NOT NULL column set to NULL",
        "UPDATE items SET category = NULL WHERE id = 3",
        Some("23502"),
    ),
    (
        "a value for a GENERATED ALWAYS column",
        "INSERT INTO items (id, sku, category, with_tax) VALUES (102, 'SKU-C', 'gears', 1)",
        Some("428C9"),
    ),
];

/// A statement that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: String,
    /// The SQLSTATE, for errors raised while running (binding errors have none here).
    pub sqlstate: Option<String>,
    pub message: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.sqlstate {
            Some(s) => write!(f, "{} ({s}): {}", self.code, self.message),
            None => write!(f, "{}: {}", self.code, self.message),
        }
    }
}

/// What a statement gave.
#[derive(Debug, Default)]
pub struct Outcome {
    pub names: Vec<String>,
    /// The rows, each value as the demo prints it.
    pub rows: Vec<Vec<String>>,
    /// The rows a data change touched.
    pub affected: Option<u64>,
    /// The plan's operators, top down (with the access of each scan).
    pub plan: Vec<String>,
    /// Per operator: rows in and out, hash table entries, build and probe time, runs and trees.
    pub ops: BTreeMap<String, OpStats>,
    /// Rows written, by change (`insert`, `update`, `delete`).
    pub written: BTreeMap<&'static str, u64>,
    pub elapsed: Duration,
}

/// CrossDB on in-memory tables, with a catalog that lives across statements.
pub struct Db {
    cat: MemoryCatalog,
    session: Session,
    tables: Arc<MemTables>,
    workers: usize,
    spill_root: PathBuf,
    next: AtomicU64,
}

/// A value as the demo prints it: NULL, or its canonical text.
pub fn cell(v: &Option<Value>) -> String {
    match v {
        None => "NULL".into(),
        Some(v) => v.to_text(),
    }
}

fn render(src: &str, e: &ScriptError) -> String {
    match e {
        ScriptError::Parse(d) => d.render(src),
        ScriptError::Bind(b) => b.render(src),
    }
}

/// Splits a trailing `RETURNING *` off a statement.
fn split_returning(sql: &str) -> (&str, bool) {
    let t = sql.trim_end().trim_end_matches(';').trim_end();
    let lower = t.to_ascii_lowercase();
    match lower.strip_suffix("returning *") {
        Some(rest) if rest.ends_with(char::is_whitespace) => (t[..rest.len()].trim_end(), true),
        _ => (t, false),
    }
}

/// Adds `returning(...)` over the target's scanned columns to the data change of an IR text: the row as written
/// (IR Text Format, DB 42 decision 20).
fn add_returning(text: &str) -> Option<String> {
    fn change(line: &str) -> Option<&str> {
        let (_, rest) = line.split_once(" = ")?;
        let mut words = rest.split_whitespace();
        if !matches!(words.next(), Some("Update" | "Delete" | "Merge")) {
            return None;
        }
        let t = rest.split(" table(").nth(1)?;
        t.split(')').next()
    }
    let target = text.lines().find_map(change)?.to_owned();
    let mut cols = None;
    for line in text.lines() {
        if line.contains(&format!("= Scan table({target}) cols(")) {
            let rest = line.split(" cols(").nth(1)?;
            cols = rest.split(')').next().map(str::to_owned);
            break;
        }
    }
    let cols = cols?;
    let mut out = String::new();
    for line in text.lines() {
        out.push_str(line);
        if change(line).is_some() {
            let _ = write!(out, " returning({cols})");
        }
        out.push('\n');
    }
    Some(out)
}

impl Db {
    /// An empty database, on `workers` workers; spill files go under `spill_root`.
    pub fn empty(spill_root: impl Into<PathBuf>, workers: usize) -> Db {
        Db {
            cat: MemoryCatalog::new(),
            session: Session::default(),
            tables: Arc::new(MemTables::new()),
            workers: workers.max(1),
            spill_root: spill_root.into(),
            next: AtomicU64::new(1),
        }
    }

    /// [`SCHEMA`] and its rows: [`ITEMS`] items, [`LINES`] order lines (a few with no item), [`DAYS`] stock days
    /// and two price updates. Runs on the caller's thread, which needs [`STACK`].
    pub fn new(spill_root: impl Into<PathBuf>, workers: usize) -> Result<Db, Failure> {
        let mut db = Db::empty(spill_root, workers);
        for s in SCHEMA {
            db.run(s)?;
        }
        let items: Vec<String> = (1..=ITEMS)
            .map(|k| {
                format!(
                    "({k}, 'SKU-{k:03}', '{}', {})",
                    CATEGORIES[(k % 3) as usize],
                    90 + k * 7
                )
            })
            .collect();
        db.run(
            &format!("INSERT INTO items VALUES {}", items.join(", ")).replace(
                "INSERT INTO items VALUES",
                "INSERT INTO items (id, sku, category, price) VALUES",
            ),
        )?;
        for chunk in (1..=LINES).collect::<Vec<_>>().chunks(500) {
            let rows: Vec<String> = chunk
                .iter()
                .map(|&k| {
                    // Every 97th line has no item; items 11 and 12 are never ordered.
                    let item = if k % 97 == 0 {
                        "NULL".to_owned()
                    } else {
                        ((k * 7919) % 10 + 1).to_string()
                    };
                    format!(
                        "({k}, {item}, {}, '{}')",
                        (k * 31) % 10 + 1,
                        REGIONS[(k % 3) as usize]
                    )
                })
                .collect();
            db.run(&format!(
                "INSERT INTO order_lines VALUES {}",
                rows.join(", ")
            ))?;
        }
        let days: Vec<String> = (1..=DAYS)
            .map(|d| format!("({d}, {})", 50 + (d * 37) % 41 - (d % 7) * 3))
            .collect();
        db.run(&format!(
            "INSERT INTO stock_days VALUES {}",
            days.join(", ")
        ))?;
        db.run("INSERT INTO price_feed VALUES ('SKU-001', 10), ('SKU-002', 20), ('SKU-NEXT', 30)")?;
        Ok(db)
    }

    /// The tables and their row counts.
    pub fn tables(&self) -> Vec<(String, u64)> {
        let mut v: Vec<(String, u64)> = self
            .tables
            .names()
            .into_iter()
            .map(|q| {
                let n = self
                    .tables
                    .get(&q)
                    .map(|t| t.row_count() as u64)
                    .unwrap_or(0);
                (q.0.join("."), n)
            })
            .collect();
        v.sort();
        v
    }

    fn options(&self, stats: &Arc<QueryStats>) -> Options {
        let dir = self
            .spill_root
            .join(format!("q{}", self.next.fetch_add(1, Ordering::Relaxed)));
        Options {
            memory: QueryMemory::fixed(MEMORY),
            spill: SpillDir::new(dir, 1),
            cancel: CancelToken::new(None),
            progress: Progress::new(),
            stats: Arc::clone(stats),
            forbid_scans: false,
        }
    }

    /// Runs one statement. DDL changes the catalog and the tables follow it; a query or data change runs through
    /// the planner and the executor. A trailing `RETURNING *` on UPDATE, DELETE or MERGE returns the rows as
    /// written. Needs [`STACK`].
    pub fn run(&mut self, sql: &str) -> Result<Outcome, Failure> {
        let start = Instant::now();
        let (text, returning) = split_returning(sql);
        let mut cat = self.cat.clone();
        let mut session = self.session.clone();
        let mut sts = bind_script(
            text,
            Dialect::CrossQl1,
            &mut cat,
            &mut session,
            &[],
            &AllowAll,
        )
        .map_err(|e| Failure {
            code: e.code().to_owned(),
            sqlstate: None,
            message: render(text, &e),
        })?;
        let st = sts.pop().ok_or_else(|| Failure {
            code: "demo".into(),
            sqlstate: None,
            message: "no statement".into(),
        })?;
        let internal = |m: String| Failure {
            code: "demo".into(),
            sqlstate: None,
            message: m,
        };
        match &st.kind {
            Kind::Ddl(_) => {
                self.cat = cat;
                self.session = session;
                self.sync().map_err(internal)?;
                Ok(Outcome {
                    elapsed: start.elapsed(),
                    ..Outcome::default()
                })
            }
            Kind::Transaction(_) | Kind::Session(_) => {
                self.session = session;
                Ok(Outcome::default())
            }
            Kind::Query | Kind::Change => {
                let mut ir = crossdb_lower::lower(&st, Dialect::CrossQl1)
                    .map_err(|e| internal(e.to_string()))?;
                if returning {
                    let t = crossdb_ir::text::write(
                        &ir,
                        crossdb_ir::text::WriteOptions {
                            names: true,
                            props: false,
                        },
                    );
                    let with = add_returning(&t).ok_or_else(|| {
                        internal("RETURNING * is for UPDATE, DELETE and MERGE".into())
                    })?;
                    ir = crossdb_ir::text::read(&with).map_err(|e| internal(e.to_string()))?;
                }
                let plan =
                    crossdb_opt::plan(&ir, &self.cat).map_err(|e| internal(e.to_string()))?;
                let ops = plan
                    .rows(&ir)
                    .into_iter()
                    .map(|r| match r.access {
                        Some(a) => format!("{} {a}", r.operator),
                        None => r.operator,
                    })
                    .collect();
                let stats = QueryStats::new();
                let res = block_on(execute(
                    &ir,
                    &plan,
                    self.tables.as_ref(),
                    Env::default(),
                    &ThreadWorkers(self.workers),
                    self.options(&stats),
                ));
                let mut res = res.map_err(|e| Failure {
                    code: e.code.to_owned(),
                    sqlstate: Some(e.sqlstate.to_owned()),
                    message: e.message.clone(),
                })?;
                let last = res.pop().ok_or_else(|| internal("no result".into()))?;
                let rows = last.rows.values().map_err(|e| internal(e.to_string()))?;
                Ok(Outcome {
                    names: last.columns.iter().map(|c| c.name.clone()).collect(),
                    rows: rows.iter().map(|r| r.iter().map(cell).collect()).collect(),
                    affected: last.affected,
                    plan: ops,
                    ops: stats.ops(),
                    written: stats.written(),
                    elapsed: start.elapsed(),
                })
            }
        }
    }

    /// Makes the in-memory tables follow the catalog: new tables, dropped tables and new indexes.
    fn sync(&mut self) -> Result<(), String> {
        let names: Vec<QName> = self.cat.tables().map(|t| qname(&t.name)).collect();
        for n in self.tables.names() {
            if !names.contains(&n) {
                self.tables.remove(&n);
            }
        }
        for t in self.cat.tables() {
            let q = qname(&t.name);
            let indexes: Vec<crossdb_catalog::Index> = self
                .cat
                .indexes_on(&t.name)
                .iter()
                .map(|x| (**x).clone())
                .collect();
            let same = self
                .tables
                .get(&q)
                .is_some_and(|m| m.definition().is_some_and(|d| **d == **t));
            if !same {
                let m = MemTable::for_table(t, &indexes).map_err(|e| e.to_string())?;
                self.tables.insert(q, Arc::new(m));
                continue;
            }
            for i in &indexes {
                // A path or inverted index (DB 18) is added by name, once.
                if !i.is_plain() {
                    if let Some(m) = self.tables.get(&q) {
                        m.add_catalog_index(i).map_err(|e| e.to_string())?;
                    }
                    continue;
                }
                let cols: Vec<usize> = i.columns.iter().map(|c| c.0).collect();
                if !self.tables.has_index(&q, &cols)
                    && let Some(m) = self.tables.get(&q)
                {
                    m.add_index(cols).map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(())
    }
}

fn qname(n: &crossdb_catalog::Name) -> QName {
    QName(n.parts.iter().map(|p| p.text.clone()).collect())
}

/// Whether the plan uses `op`.
pub fn uses(o: &Outcome, op: &str) -> bool {
    o.plan
        .iter()
        .any(|p| p == op || p.starts_with(&format!("{op} ")))
}

/// The rows sorted, to compare results whose order the query doesn't fix.
pub fn sorted(rows: &[Vec<String>]) -> Vec<Vec<String>> {
    let mut v = rows.to_vec();
    v.sort();
    v
}

/// One line per operator with counters worth showing: rows in and out and the DB 42 counters.
pub fn metric_lines(o: &Outcome) -> Vec<String> {
    let mut out = Vec::new();
    for (op, s) in &o.ops {
        let mut parts = Vec::new();
        if s.rows > 0 {
            parts.push(format!("{} rows in", s.rows));
        }
        if s.rows_out > 0 {
            parts.push(format!("{} rows out", s.rows_out));
        }
        if s.hash_entries > 0 {
            parts.push(format!("{} hash entries", s.hash_entries));
        }
        if s.build_ns > 0 || s.probe_ns > 0 {
            parts.push(format!(
                "build {} us, probe {} us",
                s.build_ns / 1000,
                s.probe_ns / 1000
            ));
        }
        if s.sort_runs > 0 {
            parts.push(format!("{} sort runs", s.sort_runs));
        }
        if s.merge_runs > 0 {
            parts.push(format!("{} merged key runs", s.merge_runs));
        }
        if s.segment_trees > 0 {
            parts.push(format!("{} segment trees", s.segment_trees));
        }
        if s.spill_files > 0 {
            parts.push(format!("{} spill files", s.spill_files));
        }
        if !parts.is_empty() {
            out.push(format!("{op}: {}", parts.join(", ")));
        }
    }
    for (change, n) in &o.written {
        let done = match *change {
            "insert" => "inserted",
            "update" => "updated",
            "delete" => "deleted",
            other => other,
        };
        out.push(format!("written: {n} rows {done}"));
    }
    out
}

/// Rows as an aligned table, at most `max` rows, with a count of the rest.
pub fn table(names: &[String], rows: &[Vec<String>], max: usize) -> String {
    let shown: Vec<&Vec<String>> = rows.iter().take(max).collect();
    let mut width: Vec<usize> = names.iter().map(|n| n.chars().count()).collect();
    for r in &shown {
        for (c, v) in r.iter().enumerate() {
            if c < width.len() {
                width[c] = width[c].max(v.chars().count());
            }
        }
    }
    let line = |cells: &[String]| {
        let mut s = String::new();
        for (c, v) in cells.iter().enumerate() {
            let w = width.get(c).copied().unwrap_or(0);
            let _ = write!(s, "{v:<w$}  ");
        }
        s.trim_end().to_string()
    };
    let mut out = String::new();
    out.push_str(&line(names));
    out.push('\n');
    out.push_str(
        &width
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join("  "),
    );
    out.push('\n');
    for r in &shown {
        out.push_str(&line(r));
        out.push('\n');
    }
    if rows.len() > max {
        let _ = writeln!(out, "... {} more rows", rows.len() - max);
    }
    out
}

/// One oracle run: its name, the cases run and the outcome (the shrunk report on a mismatch).
pub struct OracleRun {
    pub name: String,
    pub cases: u64,
    /// `None` when the oracle could not run (no SQLite or PostgreSQL configured), with the reason.
    pub result: Option<Result<(), String>>,
    pub skipped: Option<String>,
}

/// Fixed-budget TLP, NoREC and PQS runs on CrossDB, and the differential check against SQLite (`crossdb-oracles
/// sqlite` builds it) and PostgreSQL (`CROSSDB_PG_ADDR`) when they are there.
pub fn oracles(cases: u64) -> Vec<OracleRun> {
    use crossdb_fuzz::Choices;
    use crossdb_fuzz::prop::Config;
    use crossdb_logic::crossdb::CrossDb;
    use crossdb_logic::oracle::{self, Failure as OFailure};
    use crossdb_sys::events::NoopSink;
    use std::cell::RefCell;
    type Oracle = fn(&mut CrossDb, &mut Choices) -> Result<(), OFailure>;
    let config = || Config {
        cases,
        ..Config::default()
    };
    let mut out = Vec::new();
    let own: [(&str, Oracle); 3] = [
        ("TLP", |e, c| oracle::tlp(e, c)),
        ("NoREC", |e, c| oracle::norec(e, c)),
        ("PQS", |e, c| oracle::pqs(e, c)),
    ];
    for (name, f) in own {
        let db = RefCell::new(CrossDb::new());
        let r = oracle::check(&format!("demo.{name}"), config(), &NoopSink, |c| {
            f(&mut db.borrow_mut(), c)
        });
        out.push(OracleRun {
            name: name.into(),
            cases,
            result: Some(r),
            skipped: None,
        });
    }
    let mut diff =
        |name: &str, other: Option<Result<Box<dyn crossdb_logic::engine::Engine>, String>>| {
            match other {
                None => out.push(OracleRun {
                    name: name.into(),
                    cases: 0,
                    result: None,
                    skipped: Some("not configured".into()),
                }),
                Some(Err(e)) => out.push(OracleRun {
                    name: name.into(),
                    cases: 0,
                    result: None,
                    skipped: Some(e),
                }),
                Some(Ok(engine)) => {
                    let other = RefCell::new(engine);
                    let db = RefCell::new(CrossDb::new());
                    let r = oracle::check(&format!("demo.{name}"), config(), &NoopSink, |c| {
                        oracle::differential(&mut **other.borrow_mut(), &mut *db.borrow_mut(), c)
                    });
                    out.push(OracleRun {
                        name: name.into(),
                        cases,
                        result: Some(r),
                        skipped: None,
                    });
                }
            }
        };
    diff(
        "differential vs SQLite",
        crossdb_logic::sqlite::Sqlite::from_env().map(|r| {
            r.map(|e| Box::new(e) as Box<dyn crossdb_logic::engine::Engine>)
                .map_err(|e| e.to_string())
        }),
    );
    diff(
        "differential vs PostgreSQL",
        crossdb_logic::postgres::Postgres::from_env().map(|r| {
            r.map(|e| Box::new(e) as Box<dyn crossdb_logic::engine::Engine>)
                .map_err(|e| e.to_string())
        }),
    );
    out
}

/// The REPL's help.
pub const HELP: &str =
    "Type CrossQL statements ending in ';' (UPDATE, DELETE and MERGE take a trailing RETURNING *).
\\tables      the tables and their rows
\\plan        show or hide each statement's plan (shown at first)
\\metrics     show or hide each statement's per-operator counters (shown at first)
\\help        this help
\\q           quit";

/// The interactive mode: statements run against one [`Db`], which keeps its tables between them.
pub struct Repl {
    pub db: Db,
    pub plan: bool,
    pub metrics: bool,
}

impl Repl {
    pub fn new(db: Db) -> Repl {
        Repl {
            db,
            plan: true,
            metrics: true,
        }
    }

    /// A backslash command's output, or `None` for `\q`.
    pub fn command(&mut self, c: &str) -> Option<String> {
        Some(match c.trim() {
            "\\q" | "\\quit" => return None,
            "\\tables" => self
                .db
                .tables()
                .into_iter()
                .map(|(t, n)| format!("{t}: {n} rows"))
                .collect::<Vec<_>>()
                .join("\n"),
            "\\plan" => {
                self.plan = !self.plan;
                format!("plans {}", if self.plan { "on" } else { "off" })
            }
            "\\metrics" => {
                self.metrics = !self.metrics;
                format!("metrics {}", if self.metrics { "on" } else { "off" })
            }
            "\\help" => HELP.to_owned(),
            other => format!("unknown command {other}; \\help lists them"),
        })
    }

    /// A statement's output: its rows (at most 20), the rows it changed, its plan and its counters, or its error.
    pub fn statement(&mut self, sql: &str) -> String {
        match self.db.run(sql) {
            Err(e) => format!("{e}\n"),
            Ok(o) => {
                let mut out = String::new();
                if !o.names.is_empty() {
                    out.push_str(&table(&o.names, &o.rows, 20));
                }
                if let Some(n) = o.affected {
                    let _ = writeln!(out, "{n} rows changed");
                } else if o.names.is_empty() {
                    out.push_str("ok\n");
                } else {
                    let _ = writeln!(out, "({} rows)", o.rows.len());
                }
                if self.plan && !o.plan.is_empty() {
                    let _ = writeln!(out, "plan: {}", o.plan.join(" > "));
                }
                if self.metrics {
                    for l in metric_lines(&o) {
                        let _ = writeln!(out, "  {l}");
                    }
                }
                out
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returning_is_split_off_and_added_to_the_ir() {
        assert_eq!(
            split_returning("DELETE FROM t WHERE a = 1 returning *;"),
            ("DELETE FROM t WHERE a = 1", true)
        );
        assert_eq!(split_returning("SELECT 1"), ("SELECT 1", false));
        let text = "%1 = Scan table(t) cols(#1, #2) rowid(#3)\n%2 = Delete %1 table(t) rowid(#3)\n";
        assert_eq!(
            add_returning(text).unwrap(),
            "%1 = Scan table(t) cols(#1, #2) rowid(#3)\n%2 = Delete %1 table(t) rowid(#3) returning(#1, #2)\n"
        );
        assert_eq!(add_returning("%1 = Values cols(#1)\n"), None);
    }
}
