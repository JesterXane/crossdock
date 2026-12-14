//! The DB 41 visual demo (decision 13): CrossDB's vectorized, morsel-driven executor (`crossdb-exec`) running
//! CrossQL end to end on in-memory tables, in four scenes and a REPL.
//!
//! 1. Every operator on all cores: scan, filter, project, limit, hash join, hash aggregation, sort, window and
//!    `MATCH_RECOGNIZE` ([`OPERATORS`]), each with its first rows and the morsels each worker took ([`Demo::run`]).
//! 2. Spilling: a hash join, a hash aggregation and a sort run first with plenty of memory, then with a 256 KiB
//!    grant; the results are the same, each operator's spill bytes and files are printed, and no file is left
//!    ([`SPILLS`]).
//! 3. Live progress: a spilling sort runs on another thread while this one reads its [`Progress`] handle
//!    ([`Demo::start`]).
//! 4. Cancellation: a spilling sort cancelled after a few morsels returns `CQ-EXEC-0001`, with every grant released
//!    and every spill file deleted ([`Demo::run_cancelled`]).
//!
//! `--repl` runs typed queries against the same tables ([`Repl`]); `\memory`, `\workers` and `\timeout` set the
//! grant, the worker count and a deadline, so spills and cancellation can be tried by hand. The parser needs
//! 16 MiB of stack, so the binary runs on a thread with that much.
#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::script::{ScriptError, bind_script};
use crossdb_catalog::{Catalog, MemoryCatalog};
use crossdb_crossql::lex::Dialect;
use crossdb_exec::cancel::CancelToken;
use crossdb_exec::eval::expr::Env;
use crossdb_exec::exec::{Options, execute};
use crossdb_exec::grant::QueryMemory;
use crossdb_exec::progress::{OpStats, Progress, QueryStats};
use crossdb_exec::sched::{ThreadWorkers, block_on};
use crossdb_exec::source::{IndexRead, MemTable, MemTables, RowId, TableSource, Tables};
use crossdb_exec::spill::SpillDir;
use crossdb_exec::{Batch, ExecError};
use crossdb_ir::op::QName;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

/// One row of values.
pub type Row = Vec<Option<Value>>;

/// The stack the parser and binder need.
pub const STACK: usize = 16 << 20;

/// The grant the spill scenes use: small enough that the join, aggregation and sort spill.
pub const SMALL: u64 = 256 * 1024;

/// Memory for queries that should not spill.
pub const PLENTY: u64 = 1 << 30;

/// The rows of `order_lines`.
pub const LINES: i32 = 300_000;

/// The tables: items, order lines (the big one), shipments and daily stock counts.
pub const SCHEMA: &str = "CREATE TABLE items (id INT32 PRIMARY KEY, sku TEXT, category TEXT);
CREATE TABLE order_lines (id INT32 PRIMARY KEY, order_no INT32, item INT32, qty INT32, price INT64, note TEXT);
CREATE INDEX order_lines_item ON order_lines (item);
CREATE TABLE shipments (id INT32 PRIMARY KEY, order_no INT32, carrier TEXT);
CREATE TABLE stock_days (d INT32 PRIMARY KEY, qty INT32)";

/// Scene 1's queries: one per operator.
pub const OPERATORS: &[(&str, &str)] = &[
    (
        "scan, filter, project and limit",
        "SELECT id, qty * price AS amount FROM order_lines WHERE qty > 8 LIMIT 5",
    ),
    (
        "hash join",
        "SELECT s.carrier, COUNT(*) AS lines FROM order_lines o JOIN shipments s ON s.order_no = o.order_no \
         GROUP BY s.carrier ORDER BY s.carrier",
    ),
    (
        "hash aggregation",
        "SELECT item, SUM(qty) AS units, MAX(price) AS top FROM order_lines GROUP BY item ORDER BY units DESC, item \
         LIMIT 5",
    ),
    (
        "sort",
        "SELECT id, note FROM order_lines ORDER BY note DESC, id LIMIT 5",
    ),
    (
        "window",
        "SELECT d, qty, SUM(qty) OVER (ORDER BY d ROWS BETWEEN 2 PRECEDING AND CURRENT ROW) AS three_days, \
         RANK() OVER (ORDER BY qty DESC) AS rnk FROM stock_days ORDER BY d LIMIT 6",
    ),
    (
        "MATCH_RECOGNIZE",
        "FROM stock_days |> MATCH_RECOGNIZE (ORDER BY d MEASURES FIRST(a.d) AS top, LAST(b.d) AS bottom, \
         LAST(c.d) AS recovered ONE ROW PER MATCH AFTER MATCH SKIP PAST LAST ROW PATTERN (a b+ c+) \
         DEFINE b AS b.qty < PREV(b.qty), c AS c.qty > PREV(c.qty))",
    ),
];

/// Scene 2's queries: the operators that spill.
pub const SPILLS: &[(&str, &str)] = &[
    (
        "hash join",
        "SELECT o.id, s.carrier FROM order_lines o JOIN shipments s ON s.order_no = o.order_no",
    ),
    (
        "hash aggregation",
        "SELECT id % 50000 AS bucket, SUM(qty) AS units, COUNT(*) AS n FROM order_lines GROUP BY id % 50000",
    ),
    ("sort", "SELECT id, note FROM order_lines ORDER BY note, id"),
];

/// Scene 3's and scene 4's query: a sort of the big table, which spills under [`SMALL`].
pub const BIG_SORT: &str = "SELECT id, note FROM order_lines ORDER BY note, id";

fn i(v: i32) -> Option<Value> {
    Some(Value::Int32(v))
}

fn t(s: &str) -> Option<Value> {
    Some(Value::Text(s.into()))
}

/// The tables, their data and a catalog.
pub struct Demo {
    pub catalog: MemoryCatalog,
    pub tables: Arc<MemTables>,
    /// The rows of `order_lines`.
    pub lines: i32,
    spill_root: PathBuf,
    next_query: AtomicU64,
}

/// What one query run gave.
#[derive(Debug)]
pub struct Outcome {
    /// The column names and the rows, or the error.
    pub result: Result<(Vec<String>, Vec<Row>), ExecError>,
    /// Morsels each worker took, summed over the query's pipelines.
    pub per_worker: Vec<u64>,
    /// Per operator: rows, batches, morsels, spill bytes and files.
    pub ops: Vec<(String, OpStats)>,
    /// The most memory granted at once.
    pub peak: u64,
    /// Memory still granted when the query ended (0 unless something leaked).
    pub held_after: u64,
    /// Spill files that exist after the query ended (none unless something leaked).
    pub files_after: usize,
    pub elapsed: Duration,
}

impl Outcome {
    pub fn total(&self) -> OpStats {
        let mut s = OpStats::default();
        for (_, o) in &self.ops {
            s.spill_bytes += o.spill_bytes;
            s.spill_files += o.spill_files;
            s.morsels += o.morsels;
        }
        s
    }
}

/// How to run a query.
#[derive(Clone, Copy, Debug)]
pub struct Run {
    pub memory: u64,
    pub workers: usize,
    pub timeout: Option<Duration>,
}

impl Run {
    /// Plenty of memory, one worker per core, no deadline.
    pub fn all_cores() -> Run {
        Run {
            memory: PLENTY,
            workers: ThreadWorkers::available().0,
            timeout: None,
        }
    }
}

/// A query started on another thread ([`Demo::start`]).
pub struct Running {
    pub progress: Arc<Progress>,
    pub handle: JoinHandle<Outcome>,
}

impl Demo {
    /// Binds [`SCHEMA`] and fills the tables: 40 items in 4 categories, [`LINES`] order lines (three per order),
    /// one shipment per order, and 24 days of stock counts. Spill files go under `spill_root`.
    pub fn new(spill_root: impl Into<PathBuf>) -> Result<Demo, String> {
        Demo::sized(spill_root, LINES)
    }

    /// The same tables with `lines` order lines (the tests use fewer).
    pub fn sized(spill_root: impl Into<PathBuf>, lines: i32) -> Result<Demo, String> {
        let mut catalog = MemoryCatalog::new();
        let mut session = Session::default();
        bind_script(
            SCHEMA,
            Dialect::CrossQl1,
            &mut catalog,
            &mut session,
            &[],
            &AllowAll,
        )
        .map_err(|e| render(SCHEMA, &e))?;
        let tables = Arc::new(MemTables::new());
        for tb in catalog.tables() {
            let idx: Vec<crossdb_catalog::Index> = catalog
                .indexes_on(&tb.name)
                .iter()
                .map(|x| (**x).clone())
                .collect();
            let m = MemTable::for_table(tb, &idx).map_err(|e| e.to_string())?;
            let q = QName(tb.name.parts.iter().map(|p| p.text.clone()).collect());
            tables.insert(q, Arc::new(m));
        }
        let demo = Demo {
            catalog,
            tables,
            lines,
            spill_root: spill_root.into(),
            next_query: AtomicU64::new(1),
        };
        const CATEGORIES: [&str; 4] = ["fasteners", "gears", "seals", "springs"];
        demo.insert(
            "items",
            (0..40)
                .map(|k| {
                    vec![
                        i(k),
                        t(&format!("SKU-{k:04}")),
                        t(CATEGORIES[(k % 4) as usize]),
                    ]
                })
                .collect(),
        )?;
        demo.insert(
            "order_lines",
            (0..lines)
                .map(|k| {
                    vec![
                        i(k),
                        i(k / 3),
                        i(k % 40),
                        i(1 + (k * 7) % 10),
                        Some(Value::Int64(100 + i64::from((k * 13) % 900))),
                        t(&format!("pick-{:06}", (k * 7919) % lines)),
                    ]
                })
                .collect(),
        )?;
        demo.insert(
            "shipments",
            (0..lines / 3)
                .map(|k| vec![i(k), i(k), t(["road", "rail", "sea"][(k % 3) as usize])])
                .collect(),
        )?;
        const STOCK: [i32; 24] = [
            50, 42, 35, 30, 38, 47, 52, 49, 40, 33, 36, 44, 51, 55, 48, 41, 37, 39, 46, 53, 50, 45,
            43, 49,
        ];
        demo.insert(
            "stock_days",
            STOCK
                .iter()
                .enumerate()
                .map(|(d, q)| vec![i(d as i32 + 1), i(*q)])
                .collect(),
        )?;
        Ok(demo)
    }

    fn insert(&self, table: &str, rows: Vec<Row>) -> Result<(), String> {
        self.tables
            .get(&QName(vec![table.into()]))
            .ok_or_else(|| format!("no table {table}"))?
            .insert(rows)
            .map_err(|e| e.to_string())
    }

    fn options(&self, run: &Run) -> (Options, SpillDir, Arc<QueryMemory>, Arc<QueryStats>) {
        let id = self.next_query.fetch_add(1, Ordering::Relaxed);
        let spill = SpillDir::new(self.spill_root.join("spill"), id);
        let memory = QueryMemory::fixed(run.memory);
        let stats = QueryStats::new();
        let o = Options {
            memory: Arc::clone(&memory),
            spill: spill.clone(),
            cancel: CancelToken::new(run.timeout.map(|d| Instant::now() + d)),
            progress: Progress::new(),
            stats: Arc::clone(&stats),
            forbid_scans: false,
        };
        (o, spill, memory, stats)
    }

    /// Binds, lowers, plans and runs one query.
    pub fn run(&self, sql: &str, run: Run) -> Outcome {
        let (o, spill, memory, stats) = self.options(&run);
        self.run_with(sql, run, o, spill, memory, stats, self.tables.as_ref())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_with(
        &self,
        sql: &str,
        run: Run,
        o: Options,
        spill: SpillDir,
        memory: Arc<QueryMemory>,
        stats: Arc<QueryStats>,
        tables: &dyn Tables,
    ) -> Outcome {
        let progress = Arc::clone(&o.progress);
        let start = Instant::now();
        let result = self.execute(sql, run, o, tables);
        let elapsed = start.elapsed();
        let mut per_worker = vec![0u64; run.workers.max(1)];
        for p in progress.pipelines() {
            for (w, n) in p.per_worker().into_iter().enumerate() {
                if w >= per_worker.len() {
                    per_worker.resize(w + 1, 0);
                }
                per_worker[w] += n;
            }
        }
        let ops = stats.ops().into_iter().collect();
        let files_after = spill.live_files().len();
        drop(spill);
        Outcome {
            result,
            per_worker,
            ops,
            peak: memory.peak(),
            held_after: memory.held(),
            files_after,
            elapsed,
        }
    }

    fn execute(
        &self,
        sql: &str,
        run: Run,
        o: Options,
        tables: &dyn Tables,
    ) -> Result<(Vec<String>, Vec<Row>), ExecError> {
        let mut cat = self.catalog.clone();
        let mut session = Session::default();
        let mut sts = bind_script(
            sql,
            Dialect::CrossQl1,
            &mut cat,
            &mut session,
            &[],
            &AllowAll,
        )
        .map_err(|e| ExecError::internal(render(sql, &e)))?;
        if sts.len() != 1 {
            return Err(ExecError::internal(format!(
                "type one query at a time ({} statements)",
                sts.len()
            )));
        }
        let st = sts.pop().expect("one statement");
        let ir = crossdb_lower::lower(&st, Dialect::CrossQl1)
            .map_err(|e| ExecError::internal(e.to_string()))?;
        let plan = crossdb_opt::plan(&ir, &cat).map_err(|e| ExecError::internal(e.to_string()))?;
        let workers = ThreadWorkers(run.workers.max(1));
        let mut res = block_on(execute(&ir, &plan, tables, Env::default(), &workers, o))?;
        let r = res
            .pop()
            .ok_or_else(|| ExecError::internal("the statement has no result"))?;
        let names = r.columns.iter().map(|c| c.name.clone()).collect();
        Ok((names, r.rows.values()?))
    }

    /// Starts `sql` on another thread; read the returned progress while it runs.
    pub fn start(self: &Arc<Self>, sql: &str, run: Run) -> Running {
        let (o, spill, memory, stats) = self.options(&run);
        let progress = Arc::clone(&o.progress);
        let demo = Arc::clone(self);
        let sql = sql.to_owned();
        let handle = std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || {
                let tables = Arc::clone(&demo.tables);
                demo.run_with(&sql, run, o, spill, memory, stats, tables.as_ref())
            })
            .expect("a thread");
        Running { progress, handle }
    }

    /// Runs `sql` and cancels it once `after` morsels of `table` were read, as a client's cancel would.
    pub fn run_cancelled(&self, sql: &str, run: Run, table: &str, after: usize) -> Outcome {
        let (o, spill, memory, stats) = self.options(&run);
        let name = QName(vec![table.into()]);
        let inner = match self.tables.source(&name) {
            Some(s) => s,
            None => {
                return Outcome {
                    result: Err(ExecError::internal(format!("no table {table}"))),
                    per_worker: Vec::new(),
                    ops: Vec::new(),
                    peak: 0,
                    held_after: 0,
                    files_after: 0,
                    elapsed: Duration::ZERO,
                };
            }
        };
        let tables = CancelAfter {
            base: Arc::clone(&self.tables),
            name,
            source: Arc::new(Cancelling {
                inner,
                token: o.cancel.clone(),
                after,
                reads: AtomicUsize::new(0),
            }),
        };
        self.run_with(sql, run, o, spill, memory, stats, &tables)
    }
}

/// A table that cancels its query's token once `after` morsels were read.
struct Cancelling {
    inner: Arc<dyn TableSource>,
    token: CancelToken,
    after: usize,
    reads: AtomicUsize,
}

impl TableSource for Cancelling {
    fn types(&self) -> Vec<Type> {
        self.inner.types()
    }
    fn row_count(&self) -> usize {
        self.inner.row_count()
    }
    fn scan(&self, m: usize, cols: &[usize]) -> Result<Vec<Batch>, ExecError> {
        if self.reads.fetch_add(1, Ordering::Relaxed) + 1 >= self.after {
            self.token.cancel();
        }
        self.inner.scan(m, cols)
    }
    fn read(&self, read: &IndexRead, cols: &[usize]) -> Result<Vec<Batch>, ExecError> {
        self.inner.read(read, cols)
    }
    fn rows(&self, ids: &[RowId], cols: &[usize]) -> Result<Vec<Batch>, ExecError> {
        self.inner.rows(ids, cols)
    }
}

struct CancelAfter {
    base: Arc<MemTables>,
    name: QName,
    source: Arc<Cancelling>,
}

impl Tables for CancelAfter {
    fn source(&self, name: &QName) -> Option<Arc<dyn TableSource>> {
        if *name == self.name {
            return Some(Arc::clone(&self.source) as Arc<dyn TableSource>);
        }
        self.base.source(name)
    }
}

fn render(src: &str, e: &ScriptError) -> String {
    match e {
        ScriptError::Parse(d) => d.render(src),
        ScriptError::Bind(b) => b.render(src),
    }
}

/// A value as the demo prints it: NULL, or its canonical text.
pub fn cell(v: &Option<Value>) -> String {
    match v {
        None => "NULL".into(),
        Some(v) => v.to_text(),
    }
}

/// Rows as an aligned table, at most `max` rows, with a count of the rest.
pub fn table(names: &[String], rows: &[Row], max: usize) -> String {
    let shown: Vec<Vec<String>> = rows
        .iter()
        .take(max)
        .map(|r| r.iter().map(cell).collect())
        .collect();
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
        let _ = writeln!(out, "… {} more rows", rows.len() - max);
    }
    let _ = writeln!(
        out,
        "({} row{})",
        rows.len(),
        if rows.len() == 1 { "" } else { "s" }
    );
    out
}

/// Bytes in KiB or MiB.
pub fn bytes(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MiB", n as f64 / f64::from(1 << 20))
    } else if n >= 1 << 10 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

/// The morsels per worker as `w0 3 · w1 4 · …`.
pub fn workers_line(per_worker: &[u64]) -> String {
    per_worker
        .iter()
        .enumerate()
        .map(|(w, n)| format!("w{w} {n}"))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Each operator that spilled, as `sort: 2.3 MiB in 9 files`.
pub fn spill_lines(o: &Outcome) -> Vec<String> {
    o.ops
        .iter()
        .filter(|(_, s)| s.spill_files > 0)
        .map(|(name, s)| {
            format!(
                "{name}: {} in {} file{} ({} {} spilled)",
                bytes(s.spill_bytes),
                s.spill_files,
                if s.spill_files == 1 { "" } else { "s" },
                s.spilled,
                if name.contains("sort") || name.contains("window") || name.contains("match") {
                    "runs"
                } else {
                    "partitions"
                }
            )
        })
        .collect()
}

/// Sorted copies of two results, for comparing a spilled run with an in-memory one.
pub fn same_rows(a: &[Row], b: &[Row]) -> bool {
    let key = |r: &Row| r.iter().map(cell).collect::<Vec<_>>();
    let mut x: Vec<_> = a.iter().map(key).collect();
    let mut y: Vec<_> = b.iter().map(key).collect();
    x.sort();
    y.sort();
    x == y
}

/// The REPL's state: the demo's tables and how queries run.
pub struct Repl {
    pub demo: Arc<Demo>,
    pub run: Run,
}

/// The REPL's help text.
pub const HELP: &str = "Type a CrossQL query, ending with ';' (it may span lines). Commands:
  \\tables            the tables and their row counts
  \\memory <bytes>    the query's memory grant (try 262144 to make sorts, joins and aggregations spill)
  \\workers <n>       the number of workers (default: one per core)
  \\timeout <ms>|off  a deadline: a query still running then is cancelled (CQ-EXEC-0001)
  \\settings          the current grant, workers and deadline
  \\help              this text
  \\quit              leave";

impl Repl {
    pub fn new(demo: Arc<Demo>) -> Repl {
        Repl {
            demo,
            run: Run::all_cores(),
        }
    }

    fn settings(&self) -> String {
        format!(
            "memory {} · workers {} · timeout {}",
            bytes(self.run.memory),
            self.run.workers,
            self.run
                .timeout
                .map(|d| format!("{} ms", d.as_millis()))
                .unwrap_or_else(|| "off".into())
        )
    }

    /// Runs a command (a line starting with `\`): its output, or `None` for `\quit`.
    pub fn command(&mut self, line: &str) -> Option<String> {
        let mut words = line.split_whitespace();
        let cmd = words.next().unwrap_or("");
        let arg = words.next();
        Some(match (cmd, arg) {
            ("\\quit" | "\\q", _) => return None,
            ("\\help" | "\\h", _) => HELP.to_string(),
            ("\\settings", _) => self.settings(),
            ("\\tables", _) => {
                let mut out = String::new();
                for tb in self.demo.catalog.tables() {
                    let q = QName(tb.name.parts.iter().map(|p| p.text.clone()).collect());
                    let n = self
                        .demo
                        .tables
                        .source(&q)
                        .map(|s| s.row_count())
                        .unwrap_or(0);
                    let cols = tb
                        .columns
                        .iter()
                        .map(|c| format!("{} {}", c.name.text, c.ty.name()))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let _ = writeln!(out, "{} ({cols}): {n} rows", q.0.join("."));
                }
                out.trim_end().to_string()
            }
            ("\\memory", Some(a)) => match a.parse::<u64>() {
                Ok(n) if n > 0 => {
                    self.run.memory = n;
                    self.settings()
                }
                _ => format!("not a number of bytes: {a}"),
            },
            ("\\workers", Some(a)) => match a.parse::<usize>() {
                Ok(n) if (1..=256).contains(&n) => {
                    self.run.workers = n;
                    self.settings()
                }
                _ => format!("not a worker count from 1 to 256: {a}"),
            },
            ("\\timeout", Some("off")) => {
                self.run.timeout = None;
                self.settings()
            }
            ("\\timeout", Some(a)) => match a.parse::<u64>() {
                Ok(n) => {
                    self.run.timeout = Some(Duration::from_millis(n));
                    self.settings()
                }
                _ => format!("not a number of milliseconds: {a}"),
            },
            _ => format!("unknown command {line}; \\help lists them"),
        })
    }

    /// Runs one query: its rows (up to 20), then what the executor did.
    pub fn query(&self, sql: &str) -> String {
        let o = self.demo.run(sql, self.run);
        let mut out = String::new();
        match &o.result {
            Ok((names, rows)) => out.push_str(&table(names, rows, 20)),
            Err(e) => {
                let _ = writeln!(out, "{}: {} ({})", e.code, e.message, e.sqlstate);
            }
        }
        let total = o.total();
        let _ = writeln!(
            out,
            "{} ms · morsels per worker: {} · peak grant {}",
            o.elapsed.as_millis(),
            workers_line(&o.per_worker),
            bytes(o.peak)
        );
        for l in spill_lines(&o) {
            let _ = writeln!(out, "spilled: {l}");
        }
        if total.spill_files == 0 {
            out.push_str("no spill\n");
        }
        let _ = writeln!(
            out,
            "after the query: {} granted, {} spill files",
            bytes(o.held_after),
            o.files_after
        );
        out
    }
}
