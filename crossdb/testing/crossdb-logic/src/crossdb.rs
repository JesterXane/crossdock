//! CrossDB as an engine under test (DB 42 decision 3): statements run through DB 36's parser and binder, DB 37's
//! lowering, DB 46's planner and DB 41/42's executor, on DB 42's in-memory tables.
//!
//! The catalog lives across statements, so `CREATE TABLE`, `CREATE INDEX` and `DROP` change what later statements
//! see; after each DDL statement the in-memory tables follow the catalog. Each statement runs on a thread with room
//! for the parser.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::Kind;
use crossdb_bind::script::bind_script;
use crossdb_catalog::{Catalog, MemoryCatalog};
use crossdb_crossql::lex::Dialect as CqDialect;
use crossdb_exec::cancel::CancelToken;
use crossdb_exec::eval::expr::Env;
use crossdb_exec::exec::{Options, execute};
use crossdb_exec::grant::QueryMemory;
use crossdb_exec::progress::{Progress, QueryStats};
use crossdb_exec::sched::{ThreadWorkers, block_on};
use crossdb_exec::source::{MemTable, MemTables};
use crossdb_exec::spill::SpillDir;
use crossdb_ir::op::QName;
use crossdb_types::value::Value as Cv;

use crate::ast::{Dialect, Statement};
use crate::engine::{Engine, EngineError};
use crate::value::{Row, Value};

/// The memory each statement may use.
const MEMORY: u64 = 256 << 20;

/// CrossDB on in-memory tables.
pub struct CrossDb {
    cat: MemoryCatalog,
    session: Session,
    tables: Arc<MemTables>,
    workers: usize,
}

impl Default for CrossDb {
    fn default() -> CrossDb {
        CrossDb::new()
    }
}

impl CrossDb {
    /// An empty database, run on two workers (so the parallel paths run too).
    pub fn new() -> CrossDb {
        CrossDb {
            cat: MemoryCatalog::new(),
            session: Session::default(),
            tables: Arc::new(MemTables::new()),
            workers: 2,
        }
    }

    /// Runs CrossQL text (one statement); a query returns its rows, other statements none.
    pub fn sql(&mut self, sql: &str) -> Result<Vec<Row>, EngineError> {
        let sql = sql.to_owned();
        std::thread::scope(|s| {
            std::thread::Builder::new()
                .stack_size(32 << 20)
                .spawn_scoped(s, || self.run(&sql))
                .map_err(EngineError::from)?
                .join()
                .unwrap_or_else(|_| Err(EngineError::new("CrossDB panicked")))
        })
    }

    fn run(&mut self, sql: &str) -> Result<Vec<Row>, EngineError> {
        // Bind against a copy, so a statement that fails leaves the catalog as it was.
        let mut cat = self.cat.clone();
        let mut session = self.session.clone();
        let mut sts = bind_script(
            sql,
            CqDialect::CrossQl1,
            &mut cat,
            &mut session,
            &[],
            &AllowAll,
        )
        .map_err(|e| EngineError::new(format!("{} {e:?}", e.code())))?;
        let st = sts.pop().ok_or_else(|| EngineError::new("no statement"))?;
        match &st.kind {
            Kind::Ddl(_) => {
                self.cat = cat;
                self.session = session;
                self.sync()?;
                Ok(Vec::new())
            }
            Kind::Transaction(_) | Kind::Session(_) => {
                self.session = session;
                Ok(Vec::new())
            }
            Kind::Query | Kind::Change => {
                let ir = crossdb_lower::lower(&st, CqDialect::CrossQl1)
                    .map_err(|e| EngineError::new(e.to_string()))?;
                let plan = crossdb_opt::plan(&ir, &self.cat)
                    .map_err(|e| EngineError::new(e.to_string()))?;
                let mut res = block_on(execute(
                    &ir,
                    &plan,
                    self.tables.as_ref(),
                    Env::default(),
                    &ThreadWorkers(self.workers),
                    options(),
                ))
                .map_err(|e| EngineError::new(e.to_string()))?;
                let Some(last) = res.pop() else {
                    return Ok(Vec::new());
                };
                if matches!(st.kind, Kind::Change) && last.columns.is_empty() {
                    return Ok(Vec::new());
                }
                let rows = last
                    .rows
                    .values()
                    .map_err(|e| EngineError::new(e.to_string()))?;
                Ok(rows
                    .into_iter()
                    .map(|r| r.into_iter().map(value).collect())
                    .collect())
            }
        }
    }

    /// Makes the in-memory tables follow the catalog: new tables, dropped tables and new indexes.
    fn sync(&mut self) -> Result<(), EngineError> {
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
            // A table dropped and created again under the same name is a new table.
            let same = self
                .tables
                .get(&q)
                .is_some_and(|m| m.definition().is_some_and(|d| **d == **t));
            if !same {
                let m = MemTable::for_table(t, &indexes)
                    .map_err(|e| EngineError::new(e.to_string()))?;
                self.tables.insert(q, Arc::new(m));
                continue;
            }
            for i in &indexes {
                // A path or inverted index (DB 18) is added by name, once.
                if !i.is_plain() {
                    if let Some(m) = self.tables.get(&q) {
                        m.add_catalog_index(i)
                            .map_err(|e| EngineError::new(e.to_string()))?;
                    }
                    continue;
                }
                let cols: Vec<usize> = i.columns.iter().map(|c| c.0).collect();
                if !self.tables.has_index(&q, &cols)
                    && let Some(m) = self.tables.get(&q)
                {
                    m.add_index(cols)
                        .map_err(|e| EngineError::new(e.to_string()))?;
                }
            }
        }
        Ok(())
    }
}

fn qname(n: &crossdb_catalog::Name) -> QName {
    QName(n.parts.iter().map(|p| p.text.clone()).collect())
}

fn options() -> Options {
    // Each statement spills under its own query number, so engines on parallel test threads never share a file.
    static QUERY: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!("crossdb-logic-spill-{}", std::process::id()));
    Options {
        memory: QueryMemory::fixed(MEMORY),
        spill: SpillDir::new(dir, QUERY.fetch_add(1, Ordering::Relaxed)),
        cancel: CancelToken::default(),
        progress: Progress::new(),
        stats: QueryStats::new(),
        forbid_scans: false,
    }
}

/// A CrossDB value as the oracles compare it: integers as integers, other numbers as reals, booleans as 0 or 1,
/// everything else as its text.
fn value(v: Option<Cv>) -> Value {
    let Some(v) = v else { return Value::Null };
    match v {
        Cv::Boolean(b) => Value::Int(b as i64),
        Cv::Int8(i) => Value::Int(i.into()),
        Cv::Int16(i) => Value::Int(i.into()),
        Cv::Int32(i) => Value::Int(i.into()),
        Cv::Int64(i) => Value::Int(i),
        Cv::UInt8(i) => Value::Int(i.into()),
        Cv::UInt16(i) => Value::Int(i.into()),
        Cv::UInt32(i) => Value::Int(i.into()),
        Cv::Int128(i) => i64::try_from(i).map_or_else(|_| Value::Text(i.to_string()), Value::Int),
        Cv::UInt64(i) => i64::try_from(i).map_or_else(|_| Value::Text(i.to_string()), Value::Int),
        Cv::Float32(f) => Value::Real(f.into()),
        Cv::Float64(f) => Value::Real(f),
        Cv::Decimal(d) => {
            let s = d.to_string();
            match s.parse::<i64>() {
                Ok(i) if !s.contains('.') => Value::Int(i),
                _ => s.parse::<f64>().map_or(Value::Text(s), Value::Real),
            }
        }
        Cv::Text(s) => Value::Text(s),
        other => Value::Text(format!("{other:?}")),
    }
}

impl Engine for CrossDb {
    fn name(&self) -> &str {
        "crossdb"
    }

    fn dialect(&self) -> Dialect {
        Dialect::CrossQl
    }

    fn execute(&mut self, stmt: &Statement) -> Result<Vec<Row>, EngineError> {
        let text = self.text(stmt);
        self.sql(&text)
    }

    fn reset(&mut self) -> Result<(), EngineError> {
        *self = CrossDb {
            workers: self.workers,
            ..CrossDb::new()
        };
        Ok(())
    }
}

impl crate::slt::SqlEngine for CrossDb {
    fn slt_name(&self) -> &'static str {
        "crossdb"
    }

    fn run_sql(&mut self, sql: &str) -> Result<Vec<Row>, EngineError> {
        self.sql(sql)
    }

    fn fresh(&mut self) -> Result<(), EngineError> {
        Engine::reset(self)
    }
}
