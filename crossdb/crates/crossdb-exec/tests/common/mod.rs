//! The harness DB 42's executor tests share: a catalog from a schema script, in-memory tables shaped like its
//! tables, and statements run through the parser, binder, lowering, DB 46's planner and the executor, on several
//! workers. `ir` runs an IR text (wiki CrossDB-IR-Text-Format) straight into the planner and executor, for the IR
//! fields no CrossQL statement produces yet (DB 42 decision 15).
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::script::bind_script;
use crossdb_catalog::{Catalog, MemoryCatalog};
use crossdb_exec::ExecError;
use crossdb_exec::cancel::CancelToken;
use crossdb_exec::eval::expr::Env;
use crossdb_exec::exec::{Options, QueryResult, execute};
use crossdb_exec::grant::QueryMemory;
use crossdb_exec::progress::{Progress, QueryStats};
use crossdb_exec::sched::{ThreadWorkers, block_on};
use crossdb_exec::source::{MemTable, MemTables};
use crossdb_exec::spill::SpillDir;
use crossdb_ir::Ir;
use crossdb_ir::op::QName;
use crossdb_types::value::Value;

pub type Row = Vec<Option<Value>>;

pub fn i(v: i32) -> Option<Value> {
    Some(Value::Int32(v))
}

pub fn l(v: i64) -> Option<Value> {
    Some(Value::Int64(v))
}

pub fn t(s: &str) -> Option<Value> {
    Some(Value::Text(s.into()))
}

pub fn b(v: bool) -> Option<Value> {
    Some(Value::Boolean(v))
}

pub struct Db {
    pub cat: MemoryCatalog,
    pub tables: Arc<MemTables>,
    pub memory: u64,
}

/// Options with `memory` bytes and a fresh spill directory.
pub fn options(memory: u64) -> Options {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "crossdb-exec-ops-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    Options {
        memory: QueryMemory::fixed(memory),
        spill: SpillDir::new(dir, 1),
        cancel: CancelToken::default(),
        progress: Progress::new(),
        stats: QueryStats::new(),
        forbid_scans: false,
        analyze: None,
    }
}

impl Db {
    pub fn new(schema: &str) -> Arc<Db> {
        Db::build(schema, true)
    }

    /// A database whose edge tables keep no adjacency: graph searches read the endpoint columns.
    pub fn without_adjacency(schema: &str) -> Arc<Db> {
        Db::build(schema, false)
    }

    fn build(schema: &str, adjacency: bool) -> Arc<Db> {
        let mut cat = MemoryCatalog::new();
        let mut session = Session::default();
        bind_script(schema, &mut cat, &mut session, &[], &AllowAll).unwrap();
        let tables = Arc::new(MemTables::new());
        for tb in cat.tables() {
            let idx: Vec<crossdb_catalog::Index> = cat
                .indexes_on(&tb.name)
                .iter()
                .map(|x| (**x).clone())
                .collect();
            let m = MemTable::for_table(tb, &idx).unwrap();
            let q = QName(tb.name.parts.iter().map(|p| p.text.clone()).collect());
            tables.insert(q, Arc::new(m));
        }
        if adjacency {
            for g in cat.graphs() {
                tables.add_graph(g).unwrap();
            }
        }
        Arc::new(Db {
            cat,
            tables,
            memory: 1 << 30,
        })
    }

    pub fn insert(&self, table: &str, rows: Vec<Row>) {
        self.tables
            .get(&QName(vec![table.into()]))
            .unwrap()
            .insert(rows)
            .unwrap();
    }

    fn lower(&self, sql: &str) -> Result<Ir, ExecError> {
        let mut cat = self.cat.clone();
        let mut session = Session::default();
        let st = bind_script(sql, &mut cat, &mut session, &[], &AllowAll)
            .map_err(|e| ExecError::internal(format!("{e:?}")))?
            .pop()
            .unwrap();
        crossdb_lower::lower(&st).map_err(|e| ExecError::internal(e.to_string()))
    }

    fn run_ir(&self, ir: &Ir, workers: usize) -> Result<QueryResult, ExecError> {
        self.run_ir_with(ir, workers, Vec::new())
    }

    fn run_ir_with(
        &self,
        ir: &Ir,
        workers: usize,
        params: Vec<Option<Value>>,
    ) -> Result<QueryResult, ExecError> {
        let plan =
            crossdb_opt::plan(ir, &self.cat).map_err(|e| ExecError::internal(e.to_string()))?;
        let mut res = block_on(execute(
            ir,
            &plan,
            self.tables.as_ref(),
            Env {
                params,
                ..Env::default()
            },
            &ThreadWorkers(workers),
            options(self.memory),
        ))?;
        Ok(res.pop().unwrap())
    }
}

/// Runs `f` on a thread with room for the parser and evaluator.
fn big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

/// Runs `sql` on 4 workers.
pub fn try_q(db: &Arc<Db>, sql: &str) -> Result<Vec<Row>, ExecError> {
    let db = Arc::clone(db);
    let sql = sql.to_owned();
    big_stack(move || {
        let ir = db.lower(&sql)?;
        db.run_ir(&ir, 4)?.rows.values()
    })
}

pub fn q(db: &Arc<Db>, sql: &str) -> Vec<Row> {
    try_q(db, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// The IR text `sql` lowers to, without property lines (to build IR-only tests from: the reader derives the
/// properties again).
pub fn ir_text(db: &Arc<Db>, sql: &str) -> String {
    let db = Arc::clone(db);
    let sql = sql.to_owned();
    big_stack(move || {
        crossdb_ir::text::write(
            &db.lower(&sql).unwrap(),
            crossdb_ir::text::WriteOptions {
                names: true,
                props: false,
            },
        )
    })
}

/// Runs an IR text on 4 workers.
pub fn try_ir(db: &Arc<Db>, text: &str) -> Result<Vec<Row>, ExecError> {
    let db = Arc::clone(db);
    let text = text.to_owned();
    big_stack(move || {
        let ir = crossdb_ir::text::read(&text).map_err(|e| ExecError::internal(e.to_string()))?;
        db.run_ir(&ir, 4)?.rows.values()
    })
}

/// Runs an IR text with parameter values on 4 workers.
pub fn try_ir_params(
    db: &Arc<Db>,
    text: &str,
    params: Vec<Option<Value>>,
) -> Result<Vec<Row>, ExecError> {
    let db = Arc::clone(db);
    let text = text.to_owned();
    big_stack(move || {
        let ir = crossdb_ir::text::read(&text).map_err(|e| ExecError::internal(e.to_string()))?;
        db.run_ir_with(&ir, 4, params)?.rows.values()
    })
}

pub fn sorted(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    rows
}

/// The `operator` and `access` columns of `sql`'s plan rows (wiki CrossDB-Plan-Format), as `Operator` or
/// `Operator access`.
pub fn plan_ops(db: &Arc<Db>, sql: &str) -> Vec<String> {
    let db = Arc::clone(db);
    let sql = sql.to_owned();
    big_stack(move || {
        let ir = db.lower(&sql).unwrap();
        let plan = crossdb_opt::plan(&ir, &db.cat).unwrap();
        plan.rows(&ir)
            .into_iter()
            .map(|r| match r.access {
                Some(a) => format!("{} {a}", r.operator),
                None => r.operator,
            })
            .collect()
    })
}

/// Runs a data change on 4 workers: the rows it touched and the rows it returns.
pub fn try_change(db: &Arc<Db>, sql: &str) -> Result<(u64, Vec<Row>), ExecError> {
    let db = Arc::clone(db);
    let sql = sql.to_owned();
    big_stack(move || {
        let ir = db.lower(&sql)?;
        let r = db.run_ir(&ir, 4)?;
        Ok((r.affected.unwrap_or(0), r.rows.values()?))
    })
}

/// Runs a data change and returns how many rows it touched.
pub fn change(db: &Arc<Db>, sql: &str) -> u64 {
    try_change(db, sql)
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .0
}

/// Runs an IR text data change on 4 workers: the rows it touched and the rows it returns.
pub fn try_ir_change(db: &Arc<Db>, text: &str) -> Result<(u64, Vec<Row>), ExecError> {
    let db = Arc::clone(db);
    let text = text.to_owned();
    big_stack(move || {
        let ir = crossdb_ir::text::read(&text).map_err(|e| ExecError::internal(e.to_string()))?;
        let r = db.run_ir(&ir, 4)?;
        Ok((r.affected.unwrap_or(0), r.rows.values()?))
    })
}

/// `EXPLAIN ANALYZE` of `sql` (DB 46b) on 4 workers: each plan row's `operator` (with its `access`) and
/// `actual_rows`. `forbid` sets `SCAN POLICY FORBID`.
pub fn try_analyze(
    db: &Arc<Db>,
    sql: &str,
    forbid: bool,
) -> Result<Vec<(String, Option<i64>)>, ExecError> {
    let db = Arc::clone(db);
    let sql = sql.to_owned();
    big_stack(move || {
        let ir = db.lower(&sql)?;
        let plan =
            crossdb_opt::plan(&ir, &db.cat).map_err(|e| ExecError::internal(e.to_string()))?;
        let mut opts = options(db.memory);
        opts.forbid_scans = forbid;
        let rows = block_on(crossdb_exec::exec::explain_analyze(
            &ir,
            &plan,
            db.tables.as_ref(),
            Env::default(),
            &ThreadWorkers(4),
            opts,
        ))?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let op = match r.access {
                    Some(a) => format!("{} {a}", r.operator),
                    None => r.operator,
                };
                (op, r.actual_rows)
            })
            .collect())
    })
}

pub fn analyze(db: &Arc<Db>, sql: &str) -> Vec<(String, Option<i64>)> {
    try_analyze(db, sql, false).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// `EXPLAIN ANALYZE` of `sql` (DB 46b) on 4 workers, as the plan's rows.
pub fn analyze_rows(db: &Arc<Db>, sql: &str) -> Vec<crossdb_opt::PlanRow> {
    let db = Arc::clone(db);
    let sql = sql.to_owned();
    big_stack(move || {
        let ir = db.lower(&sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let plan = crossdb_opt::plan(&ir, &db.cat).unwrap();
        block_on(crossdb_exec::exec::explain_analyze(
            &ir,
            &plan,
            db.tables.as_ref(),
            Env::default(),
            &ThreadWorkers(4),
            options(db.memory),
        ))
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
    })
}
