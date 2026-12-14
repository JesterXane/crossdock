//! CrossDB as an engine under test (DB 42 decision 3). Since JAM-1057 (decision 11), every statement goes through
//! crossdb-ffi's C ABI exports (prepare, execute, fetch) on a database of its own, as a C or C# caller's would:
//! parsing, binding, lowering, planning and execution all run behind the ABI, on DB 42's in-memory tables until DB
//! 18's durable ones exist. The corpus crate's in-process driver ([`crossdb_crossql_corpus::run::Db`]) makes the
//! calls, so the test crates share one ABI driver.
//!
//! The database lives across statements, so `CREATE TABLE`, `CREATE INDEX` and `DROP` change what later statements
//! see. The session allows full scans, as the oracles' generated queries need. Each statement runs on a thread with
//! room for the parser.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crossdb_crossql_corpus::outcome::{TBatch, TValue};
use crossdb_crossql_corpus::run::Db;
use crossdb_types::record::decode_value;
use crossdb_types::ty::Type;
use crossdb_types::value::Value as Cv;

use crate::ast::{Dialect, Statement};
use crate::engine::{Engine, EngineError};
use crate::value::{Row, Value};

/// CrossDB through its C ABI.
pub struct CrossDb {
    db: Option<Db>,
    dir: PathBuf,
}

impl Default for CrossDb {
    fn default() -> CrossDb {
        CrossDb::new()
    }
}

impl CrossDb {
    /// An empty database in a directory of its own, whose session allows full scans.
    pub fn new() -> CrossDb {
        // Engines on parallel test threads never share a directory.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "crossdb-logic-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut e = CrossDb { db: None, dir };
        e.open();
        e
    }

    /// Opens a fresh database (a failure shows on the next statement).
    fn open(&mut self) {
        self.db = None;
        let dir = self.dir.clone();
        self.db = on_big_stack(move || {
            let db = Db::open(&dir).ok()?;
            db.run("SET SESSION SCAN POLICY ALLOW", &[]).ok()?;
            Some(db)
        });
    }

    /// Runs CrossQL text (one statement); a query returns its rows, other statements none.
    pub fn sql(&mut self, sql: &str) -> Result<Vec<Row>, EngineError> {
        let db = self
            .db
            .take()
            .ok_or_else(|| EngineError::new("the database didn't open"))?;
        let sql = sql.to_owned();
        let (db, result) = on_big_stack(move || {
            let r = db.run(&sql, &[]);
            (db, r)
        });
        self.db = Some(db);
        match result {
            Ok((batches, _)) => rows(&batches),
            Err(e) => Err(EngineError::new(format!(
                "{} {}: {}",
                e.sqlstate,
                e.crossql_code.as_deref().unwrap_or(&e.code),
                e.message.as_deref().unwrap_or("")
            ))),
        }
    }
}

/// Runs `f` on a thread with room for CrossDB's parser, which runs on the calling thread behind the ABI.
fn on_big_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(32 << 20)
            .spawn_scoped(s, f)
            .expect("a thread")
            .join()
            .expect("no panic")
    })
}

/// The batches' rows, each value decoded by its column's type.
fn rows(batches: &[TBatch]) -> Result<Vec<Row>, EngineError> {
    let mut out = Vec::new();
    for b in batches {
        let mut types = Vec::with_capacity(b.columns.len());
        for c in &b.columns {
            let (ty, _) = Type::decode_descriptor(&c.descriptor, 0)
                .map_err(|e| EngineError::new(format!("column {}: {e:?}", c.name)))?;
            types.push(ty);
        }
        for r in &b.rows {
            let mut row = Vec::with_capacity(r.len());
            for (v, ty) in r.iter().zip(&types) {
                row.push(match v {
                    TValue::Null => Value::Null,
                    // Decision 35's types come as their canonical text.
                    TValue::Bytes { text: Some(t), .. } => match Cv::parse(ty, t) {
                        Ok(v) => value(Some(v)),
                        Err(_) => Value::Text(t.clone()),
                    },
                    TValue::Bytes { bytes, text: None } => {
                        value(Some(decode_value(ty, bytes).map_err(|e| {
                            EngineError::new(format!("a {} value: {e:?}", ty.name()))
                        })?))
                    }
                    TValue::Element { .. } => Value::Text(format!("{v:?}")),
                });
            }
            out.push(row);
        }
    }
    Ok(out)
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
        self.open();
        match self.db {
            Some(_) => Ok(()),
            None => Err(EngineError::new("the database didn't open")),
        }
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

impl Drop for CrossDb {
    fn drop(&mut self) {
        // The driver closes the database and removes its directory.
        self.db = None;
    }
}
