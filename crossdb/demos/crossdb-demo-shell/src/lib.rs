//! The CrossQL runner and shell the DB 18 visual demos share (decision 273): `crossdb-doc-demo` and
//! `crossdb-graph-demo`.
//!
//! - [`Db`] runs CrossQL text end to end, through DB 36's parser and binder, DB 37's lowering, DB 46's planner and
//!   the executor, on in-memory tables that follow the catalog. A query gives its rows and its plan rows
//!   (wiki CrossDB-Plan-Format), so a scene can show which index a read used and, for an inverted index, its seeks.
//! - [`table`] prints rows as an aligned table, and [`plan_lines`] prints the plan rows as a tree.
//! - [`Shell`] is the interactive mode: statements end at `;`, backslash commands are handled between them, and
//!   [`Shell::run`] reads them from any line source, printing the prompt only on a terminal.
//!
//! The parser and binder recurse, so every call that runs a statement needs [`STACK`]; [`on_big_stack`] runs a
//! closure on a thread that has it.
#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::Kind;
use crossdb_bind::script::{ScriptError, bind_script};
use crossdb_catalog::{Catalog, MemoryCatalog};
use crossdb_exec::cancel::CancelToken;
use crossdb_exec::eval::expr::Env;
use crossdb_exec::exec::{Options, execute};
use crossdb_exec::grant::QueryMemory;
use crossdb_exec::jsonschema::CatalogCompiler;
use crossdb_exec::progress::{Progress, QueryStats};
use crossdb_exec::sched::{ThreadWorkers, block_on};
use crossdb_exec::source::{MemTable, MemTables, TableSource};
use crossdb_exec::spill::SpillDir;
use crossdb_ir::op::QName;
use crossdb_opt::{PlanRow, Planned};
use crossdb_types::value::Value;

/// The stack the parser and binder need.
pub const STACK: usize = 32 << 20;

/// The memory each statement may use.
pub const MEMORY: u64 = 256 << 20;

/// Runs `f` on a thread with [`STACK`] and returns its result.
pub fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(f)
        .expect("a thread for the demo")
        .join()
        .unwrap_or_else(|p| std::panic::resume_unwind(p))
}

/// A statement that failed: its code (a CrossQL code such as `CQ-PLAN-0001`, or an engine code), its SQLSTATE when
/// it failed while running, and its message (located in the statement for a parse or bind error).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: String,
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

impl std::error::Error for Failure {}

/// What a statement gave.
#[derive(Debug, Default)]
pub struct Outcome {
    /// The result's column names; empty for DDL, session statements and data changes.
    pub names: Vec<String>,
    /// The rows, each value as [`cell`] prints it.
    pub rows: Vec<Vec<String>>,
    /// The rows a data change touched.
    pub affected: Option<u64>,
    /// The plan rows of a query or data change, and all an `EXPLAIN` gives.
    pub plan: Vec<PlanRow>,
}

impl Outcome {
    /// The plan rows that read a table: `Scan` and `ElementScan`.
    pub fn reads(&self) -> impl Iterator<Item = &PlanRow> {
        self.plan.iter().filter(|r| r.access.is_some())
    }
}

/// A value as the demos print it: NULL, or its canonical text.
pub fn cell(v: &Option<Value>) -> String {
    match v {
        None => "NULL".into(),
        Some(v) => v.to_text(),
    }
}

/// CrossDB on in-memory tables, with a catalog and a session that live across statements.
pub struct Db {
    cat: MemoryCatalog,
    session: Session,
    tables: Arc<MemTables>,
    workers: usize,
    spill_root: PathBuf,
    next: AtomicU64,
}

impl Db {
    /// An empty database on `workers` workers; spill files go under `spill_root`. Its session starts with
    /// `SCAN POLICY FORBID`, as every session does (wiki CrossDB-CrossQL-Reference, "Scan policy"); a demo that
    /// wants full scans runs `SET SESSION SCAN POLICY ALLOW` first.
    pub fn new(spill_root: impl Into<PathBuf>, workers: usize) -> Db {
        Db {
            // CREATE JSON SCHEMA is checked by the executor's JSON Schema compiler (DB 18 decision 229).
            cat: MemoryCatalog::new().with_json_schema_compiler(CatalogCompiler::shared()),
            session: Session::default(),
            tables: Arc::new(MemTables::new()),
            workers: workers.max(1),
            spill_root: spill_root.into(),
            next: AtomicU64::new(1),
        }
    }

    /// The tables and their row counts, by name.
    pub fn tables(&self) -> Vec<(String, u64)> {
        let mut v: Vec<(String, u64)> = self
            .tables
            .names()
            .into_iter()
            .map(|q| {
                let n = self.tables.get(&q).map_or(0, |t| t.row_count() as u64);
                (q.0.join("."), n)
            })
            .collect();
        v.sort();
        v
    }

    /// The catalog, for scenes that show what DDL created.
    pub fn catalog(&self) -> &MemoryCatalog {
        &self.cat
    }

    /// Runs each statement in turn, stopping at the first failure.
    pub fn run_all(&mut self, sql: &[&str]) -> Result<(), Failure> {
        for s in sql {
            self.run(s)?;
        }
        Ok(())
    }

    /// Runs one statement. DDL and session statements change the catalog or the session, and the tables follow the
    /// catalog; a query or data change is planned under the session's scan policy and run, and `EXPLAIN` gives
    /// only the plan rows. A failed statement changes nothing. Needs [`STACK`].
    pub fn run(&mut self, sql: &str) -> Result<Outcome, Failure> {
        let text = sql.trim().trim_end_matches(';').trim_end();
        let mut cat = self.cat.clone();
        let mut session = self.session.clone();
        let mut sts =
            bind_script(text, &mut cat, &mut session, &[], &AllowAll).map_err(|e| Failure {
                code: e.code().to_owned(),
                sqlstate: None,
                message: render(text, &e),
            })?;
        if sts.len() != 1 {
            return Err(demo(format!(
                "one statement at a time: the text holds {}",
                sts.len()
            )));
        }
        let st = sts.remove(0);
        match &st.kind {
            Kind::Ddl(_) => {
                let before = std::mem::replace(&mut self.cat, cat);
                if let Err(e) = self.sync() {
                    self.cat = before;
                    return Err(demo(e));
                }
                self.session = session;
                Ok(Outcome::default())
            }
            Kind::Transaction(_) | Kind::Session(_) => {
                self.session = session;
                Ok(Outcome::default())
            }
            Kind::Query | Kind::Change => {
                let ir = crossdb_lower::lower(&st).map_err(|e| Failure {
                    code: e.code.to_owned(),
                    sqlstate: Some(e.sqlstate.to_owned()),
                    message: e.message.clone(),
                })?;
                // Planned under the session's scan policy: under FORBID, a refused full scan is CQ-PLAN-0001.
                let planned = crossdb_opt::plan_statement(&st, &ir, &self.cat, session.scan_policy)
                    .map_err(|e| Failure {
                        code: e.code.to_owned(),
                        sqlstate: Some(e.sqlstate.to_owned()),
                        message: e.message.clone(),
                    })?;
                let plan = match planned {
                    Planned::Explain(rows) => {
                        return Ok(Outcome {
                            plan: rows,
                            ..Outcome::default()
                        });
                    }
                    Planned::Run(plan) => plan,
                };
                let rows = plan.rows(&ir);
                let stats = QueryStats::new();
                let mut res = block_on(execute(
                    &ir,
                    &plan,
                    self.tables.as_ref(),
                    self.env(),
                    &ThreadWorkers(self.workers),
                    self.options(&stats),
                ))
                .map_err(|e| Failure {
                    code: e.code.to_owned(),
                    sqlstate: Some(e.sqlstate.to_owned()),
                    message: e.message.clone(),
                })?;
                let last = res.pop().ok_or_else(|| demo("no result".into()))?;
                let values = last.rows.values().map_err(|e| demo(e.to_string()))?;
                Ok(Outcome {
                    names: last.columns.iter().map(|c| c.name.clone()).collect(),
                    rows: values
                        .iter()
                        .map(|r| r.iter().map(cell).collect())
                        .collect(),
                    affected: last.affected,
                    plan: rows,
                })
            }
        }
    }

    /// The statement's environment: `JSON_SCHEMA_VALID` resolves a `$id` against the registered schemas.
    fn env(&self) -> Env {
        let schemas: Vec<_> = self.cat.json_schemas().cloned().collect();
        Env {
            json_schemas: Arc::from(schemas),
            ..Env::default()
        }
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
            analyze: None,
        }
    }

    /// Makes the in-memory tables follow the catalog: new and changed tables, dropped tables, new indexes, the
    /// registered JSON Schemas and the property graphs' adjacency.
    fn sync(&mut self) -> Result<(), String> {
        // INSERT and UPDATE check a column's JSON Schema against the schemas registered now.
        self.tables
            .set_json_schemas(self.cat.json_schemas().cloned().collect());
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
            let Some(m) = self.tables.get(&q) else {
                continue;
            };
            for i in &indexes {
                // A path or inverted index (DB 18) is added by name; adding it again does nothing.
                if !i.is_plain() {
                    m.add_catalog_index(i).map_err(|e| e.to_string())?;
                    continue;
                }
                let cols: Vec<usize> = i.columns.iter().map(|c| c.0).collect();
                if !self.tables.has_index(&q, &cols) {
                    m.add_index(cols).map_err(|e| e.to_string())?;
                }
            }
        }
        // Each property graph's edge tables keep their adjacency (DB 18 decision 235); the tables a graph names may
        // have been replaced above, so every graph is wired again.
        for g in self.cat.graphs() {
            self.tables.add_graph(g).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

fn demo(message: String) -> Failure {
    Failure {
        code: "demo".into(),
        sqlstate: None,
        message,
    }
}

fn render(src: &str, e: &ScriptError) -> String {
    match e {
        ScriptError::Parse(d) => d.render(src),
        ScriptError::Bind(b) => b.render(src),
    }
}

fn qname(n: &crossdb_catalog::Name) -> QName {
    QName(n.parts.iter().map(|p| p.text.clone()).collect())
}

/// Rows as an aligned table: at most `max` rows, then a count of the rest.
pub fn table(names: &[String], rows: &[Vec<String>], max: usize) -> String {
    let shown = &rows[..rows.len().min(max)];
    let mut width: Vec<usize> = names.iter().map(|n| n.chars().count()).collect();
    for r in shown {
        for (c, v) in r.iter().enumerate() {
            if let Some(w) = width.get_mut(c) {
                *w = (*w).max(v.chars().count());
            }
        }
    }
    let line = |cells: &[String]| {
        let mut s = String::new();
        for (c, v) in cells.iter().enumerate() {
            let w = width.get(c).copied().unwrap_or(0);
            let _ = write!(s, "{v:<w$}  ");
        }
        s.trim_end().to_owned()
    };
    let mut out = line(names);
    out.push('\n');
    let rule: Vec<String> = width.iter().map(|w| "-".repeat(*w)).collect();
    out.push_str(&rule.join("  "));
    out.push('\n');
    for r in shown {
        out.push_str(&line(r));
        out.push('\n');
    }
    if rows.len() > max {
        let _ = writeln!(out, "... {} more rows", rows.len() - max);
    }
    out
}

/// The plan rows as a tree, one line per row, indented under its parent: the operator, then for a read its table,
/// access, index, seek columns and seeks.
pub fn plan_lines(rows: &[PlanRow]) -> Vec<String> {
    let depth = |r: &PlanRow| {
        let mut d = 0;
        let mut p = r.parent;
        while let Some(id) = p {
            d += 1;
            p = rows.iter().find(|x| x.node == id).and_then(|x| x.parent);
        }
        d
    };
    rows.iter()
        .map(|r| {
            let mut s = format!("{}{}", "  ".repeat(depth(r)), r.operator);
            if let Some(o) = &r.object {
                let _ = write!(s, " {o}");
            }
            if let Some(a) = &r.access {
                let _ = write!(s, " {a}");
            }
            if let Some(i) = &r.index {
                let _ = write!(s, " via {i}");
            }
            if let Some(c) = &r.seek_columns {
                let _ = write!(s, " on {c}");
            }
            if let Some(k) = &r.seeks {
                let _ = write!(s, " seeks [{k}]");
            }
            s
        })
        .collect()
}

/// The shell's help, before the demo's own lines.
pub const HELP: &str = "Type CrossQL statements ending in ';'.
\\tables      the tables and their rows
\\plan        show or hide each statement's plan (shown at first)
\\help        this help
\\q           quit";

/// The interactive mode: statements run against one [`Db`], which keeps its tables between them.
pub struct Shell {
    pub db: Db,
    /// Whether each statement's plan is printed.
    pub plan: bool,
    /// The prompt, without its trailing space.
    pub prompt: String,
    /// Extra help lines the demo adds after [`HELP`].
    pub help: String,
    /// The most rows a statement prints.
    pub max_rows: usize,
}

impl Shell {
    pub fn new(db: Db, prompt: &str) -> Shell {
        Shell {
            db,
            plan: true,
            prompt: prompt.to_owned(),
            help: String::new(),
            max_rows: 20,
        }
    }

    /// The help text: [`HELP`] and the demo's lines.
    pub fn help_text(&self) -> String {
        if self.help.is_empty() {
            HELP.to_owned()
        } else {
            format!("{HELP}\n{}", self.help)
        }
    }

    /// A backslash command's output, or `None` for `\q`.
    pub fn command(&mut self, c: &str) -> Option<String> {
        Some(match c.trim() {
            "\\q" | "\\quit" => return None,
            "\\tables" => {
                let t = self.db.tables();
                if t.is_empty() {
                    "no tables".to_owned()
                } else {
                    t.into_iter()
                        .map(|(t, n)| format!("{t}: {n} rows"))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
            "\\plan" => {
                self.plan = !self.plan;
                format!("plans {}", if self.plan { "on" } else { "off" })
            }
            "\\help" => self.help_text(),
            other => format!("unknown command {other}; \\help lists them"),
        })
    }

    /// A statement's output: its rows, the rows it changed and its plan, or its error.
    pub fn statement(&mut self, sql: &str) -> String {
        match self.db.run(sql) {
            Err(e) => format!("{e}\n"),
            Ok(o) => {
                let mut out = String::new();
                if !o.names.is_empty() {
                    // A change step's output is the rows it changed.
                    out.push_str(&table(&o.names, &o.rows, self.max_rows));
                    match o.affected {
                        Some(n) => {
                            let _ = writeln!(out, "{n} rows changed");
                        }
                        None => {
                            let _ = writeln!(out, "({} rows)", o.rows.len());
                        }
                    }
                } else if let Some(n) = o.affected {
                    let _ = writeln!(out, "{n} rows changed");
                } else {
                    out.push_str("ok\n");
                }
                if self.plan && !o.plan.is_empty() {
                    out.push_str("plan:\n");
                    for l in plan_lines(&o.plan) {
                        let _ = writeln!(out, "  {l}");
                    }
                }
                out
            }
        }
    }

    /// Reads statements and commands from `input` until it ends or `\q`, writing their output to `out`. A statement
    /// may span lines and ends at a line ending in `;`; a command is a line starting with `\` between statements.
    /// With `echo` (input that isn't a terminal, as in a recording), each statement line is printed after the
    /// prompt; without it, the prompt is printed before each line is read.
    pub fn run(
        &mut self,
        input: impl BufRead,
        out: &mut impl Write,
        echo: bool,
    ) -> std::io::Result<()> {
        let mut buf = String::new();
        let prompt = |buf: &str, p: &str| {
            if buf.is_empty() {
                format!("{p}> ")
            } else {
                format!("{}> ", " ".repeat(p.chars().count()))
            }
        };
        if !echo {
            write!(out, "{}", prompt(&buf, &self.prompt))?;
            out.flush()?;
        }
        for line in input.lines() {
            let line = line?;
            let t = line.trim();
            if buf.is_empty() && t.starts_with('\\') {
                if echo {
                    writeln!(out, "{}{t}", prompt(&buf, &self.prompt))?;
                }
                match self.command(t) {
                    Some(text) => writeln!(out, "{text}")?,
                    None => return Ok(()),
                }
            } else if !t.is_empty() {
                if echo {
                    writeln!(out, "{}{t}", prompt(&buf, &self.prompt))?;
                }
                buf.push_str(&line);
                buf.push('\n');
                if t.ends_with(';') {
                    write!(out, "{}", self.statement(buf.trim()))?;
                    buf.clear();
                }
            }
            if !echo {
                write!(out, "{}", prompt(&buf, &self.prompt))?;
                out.flush()?;
            }
        }
        if !buf.trim().is_empty() {
            write!(out, "{}", self.statement(buf.trim()))?;
        }
        writeln!(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        Db::new(std::env::temp_dir().join("crossdb-demo-shell-unit"), 1)
    }

    #[test]
    fn statements_run_and_a_failed_one_changes_nothing() {
        on_big_stack(|| {
            let mut d = db();
            d.run_all(&[
                "CREATE TABLE t (id BIGINT PRIMARY KEY, name TEXT NOT NULL)",
                "VALUES (1, 'a'), (2, 'b') |> INSERT INTO t",
            ])
            .unwrap();
            let e = d
                .run("VALUES (3, 'c'), (1, 'd') |> INSERT INTO t")
                .unwrap_err();
            assert_eq!(e.sqlstate.as_deref(), Some("23505"), "{e}");
            let o = d.run("FROM t |> WHERE id = 2 |> SELECT name").unwrap();
            assert_eq!(o.rows, vec![vec!["b".to_owned()]]);
            let read = o.reads().next().expect("a read");
            assert_eq!(read.access.as_deref(), Some("index-seek"));
            assert_eq!(d.tables(), vec![("t".to_owned(), 2)]);
            assert_eq!(
                d.run("FROM t |> SELECT nope").unwrap_err().code,
                "CQ-PIPE-0002"
            );
            // Every session starts with SCAN POLICY FORBID.
            assert_eq!(
                d.run("FROM t |> WHERE name = 'a' |> SELECT id")
                    .unwrap_err()
                    .code,
                "CQ-PLAN-0001"
            );
            d.run("SET SESSION SCAN POLICY ALLOW").unwrap();
            assert_eq!(
                d.run("FROM t |> WHERE name = 'a' |> SELECT id")
                    .unwrap()
                    .rows,
                vec![vec!["1".to_owned()]]
            );
            let e = d.run("EXPLAIN FROM t |> SELECT id").unwrap();
            assert!(
                e.rows.is_empty() && e.reads().any(|r| r.access.as_deref() == Some("full-scan"))
            );
        });
    }

    #[test]
    fn the_shell_reads_multi_line_statements_and_commands() {
        on_big_stack(|| {
            let mut s = Shell::new(db(), "demo");
            let input = "SET SESSION SCAN POLICY ALLOW;\nCREATE TABLE t (id BIGINT PRIMARY KEY);\n\\plan\nVALUES (7)\n  |> INSERT INTO t;\n\
                         FROM t |> SELECT id;\n\\tables\n\\q\nSELECT 1;\n";
            let mut out = Vec::new();
            s.run(input.as_bytes(), &mut out, true).unwrap();
            let out = String::from_utf8(out).unwrap();
            assert!(out.contains("demo> CREATE TABLE"), "{out}");
            assert!(out.contains("plans off"), "{out}");
            assert!(out.contains("    > |> INSERT INTO t;"), "{out}");
            assert!(out.contains("1 rows changed"), "{out}");
            assert!(out.contains("(1 rows)"), "{out}");
            assert!(out.contains("t: 1 rows"), "{out}");
            assert!(!out.contains("SELECT 1"), "the shell stops at \\q: {out}");
        });
    }

    #[test]
    fn rows_print_aligned_and_cut_at_the_limit() {
        let t = table(
            &["id".into(), "name".into()],
            &[
                vec!["1".into(), "alpha".into()],
                vec!["22".into(), "b".into()],
                vec!["3".into(), "c".into()],
            ],
            2,
        );
        assert_eq!(
            t,
            "id  name\n--  -----\n1   alpha\n22  b\n... 1 more rows\n"
        );
    }
}
