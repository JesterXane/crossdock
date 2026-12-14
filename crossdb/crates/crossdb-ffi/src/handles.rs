//! The five handle types and the state behind them (wiki CrossDB-C-ABI, "Handles and threads").
//!
//! - A database handle ([`crossdb_db`]) is shared by any number of threads: its state ([`DbShared`]) is behind
//!   locks and atomics.
//! - A connection handle ([`crossdb_conn`]) is used by one thread at a time. Its state ([`ConnState`]) is behind a
//!   mutex that every call takes with `try_lock`: a second thread that finds it held gets `CROSSDB_MISUSE`. That
//!   mutex is the ABI's "in use" flag. The state its engine threads share ([`ConnShared`]) is separate.
//! - Statement and reply handles hold their connection and an id; their state lives in the connection's state, so
//!   it is reached only under the connection's flag, and `crossdb_disconnect` frees what is left.
//! - Batch handles ([`crossdb_batch`]) own their memory and outlive their connection and database.

#![allow(non_camel_case_types)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crossdb_bind::Session;
use crossdb_catalog::MemoryCatalog;
use crossdb_diag::{Severity, Telemetry};
use crossdb_txn::Engine;

use crate::batch::{BatchData, Pool};
use crate::error::{ErrorRecord, Failure};
use crate::metrics::{Kind, METRICS};
use crate::queue::{CompletionQueue, Workers};
use crate::statement::{Output, Prepared};
use crate::store::RowStore;
use crate::value::Param;

pub use crate::batch::BatchHandle as crossdb_batch;

/// A poison flag and the panic message that set it.
#[derive(Default)]
pub struct Poison {
    set: AtomicBool,
    reason: Mutex<String>,
}

impl Poison {
    /// Sets the flag; the first reason is kept. Returns whether this call set it.
    pub fn poison(&self, reason: &str) -> bool {
        let mut r = self.reason.lock().unwrap_or_else(|p| p.into_inner());
        if self.set.swap(true, Ordering::AcqRel) {
            return false;
        }
        *r = reason.to_string();
        true
    }

    /// The reason, when the flag is set.
    pub fn reason(&self) -> Option<String> {
        if self.set.load(Ordering::Acquire) {
            Some(
                self.reason
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone(),
            )
        } else {
            None
        }
    }
}

/// What every connection of a database shares: the engine, the in-memory catalog, telemetry and the engine
/// threads.
pub struct DbShared {
    pub engine: Mutex<Option<Engine>>,
    catalog: Mutex<MemoryCatalog>,
    pub telemetry: Arc<Telemetry>,
    pub poison: Poison,
    /// Open connections.
    pub connections: AtomicU32,
    pub workers: Workers,
    /// Where the database's CrossQL rows live (decisions 12 to 14).
    pub rows: Box<dyn RowStore>,
    /// How CrossQL statements run: memory, workers and the spill directory (decisions 20 and 21).
    pub run: RunConfig,
    /// CrossQL's parse, bind, lowering and planning metrics, in `telemetry`'s registry (decision 25cs).
    pub crossql: crate::crossql::Metrics,
}

/// How a database runs its CrossQL statements (JAM-1057 decisions 20 and 21).
pub struct RunConfig {
    /// Query memory comes from the engine's buffer-pool budget (DB 41 decision 8).
    pub budget: Arc<dyn crossdb_exec::grant::MemoryBudget>,
    /// The most one statement may hold at once.
    pub memory_limit: u64,
    /// The workers a statement runs on.
    pub workers: usize,
    /// `<data dir>/spill`.
    pub spill: PathBuf,
    /// Each statement spills under its own number.
    next_query: AtomicU64,
}

impl RunConfig {
    /// `memory_limit` 0 is a quarter of the pool's budget, `workers` 0 one per available CPU (decision 21).
    pub fn new(
        budget: Arc<dyn crossdb_exec::grant::MemoryBudget>,
        pool_budget: u64,
        memory_limit: u64,
        workers: u32,
        spill: PathBuf,
    ) -> RunConfig {
        let memory_limit = if memory_limit == 0 {
            (pool_budget / 4).max(1)
        } else {
            memory_limit
        };
        let workers = if workers == 0 {
            std::thread::available_parallelism().map_or(1, |n| n.get())
        } else {
            workers as usize
        };
        RunConfig {
            budget,
            memory_limit,
            workers,
            spill,
            next_query: AtomicU64::new(1),
        }
    }

    /// The executor's options for one statement.
    pub fn options(&self) -> crossdb_exec::exec::Options {
        crossdb_exec::exec::Options {
            memory: crossdb_exec::grant::QueryMemory::new(
                Arc::clone(&self.budget),
                self.memory_limit,
            ),
            spill: crossdb_exec::spill::SpillDir::new(
                self.spill.clone(),
                self.next_query.fetch_add(1, Ordering::Relaxed),
            ),
            cancel: crossdb_exec::cancel::CancelToken::default(),
            progress: crossdb_exec::progress::Progress::new(),
            stats: crossdb_exec::progress::QueryStats::new(),
            // The planner already refused a forbidden full scan (`plan_statement`).
            forbid_scans: false,
            analyze: None,
        }
    }
}

/// Poisons the database if a panic unwinds through shared code.
struct SharedGuard<'a>(&'a DbShared);

impl Drop for SharedGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() && self.0.poison.poison("a panic in shared engine code") {
            METRICS.poisoned_database.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl DbShared {
    pub fn new(
        engine: Engine,
        telemetry: Arc<Telemetry>,
        rows: Box<dyn RowStore>,
        run: RunConfig,
    ) -> DbShared {
        DbShared {
            crossql: crate::crossql::Metrics::new(telemetry.metrics()),
            rows,
            run,
            engine: Mutex::new(Some(engine)),
            catalog: Mutex::new(MemoryCatalog::new()),
            telemetry,
            poison: Poison::default(),
            connections: AtomicU32::new(0),
            workers: Workers::start(),
        }
    }

    /// Runs `f` on the shared catalog inside the shared-code guard: a panic in `f` poisons the database (wiki
    /// CrossDB-C-ABI, "Panics and poisoning").
    pub fn shared<R>(&self, f: impl FnOnce(&mut MemoryCatalog) -> R) -> R {
        let _guard = SharedGuard(self);
        let mut catalog = self.catalog.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut catalog)
    }

    /// Logs a caught panic as `ffi.panic` and counts it.
    pub fn panicked(&self, message: &str, scope: &str) {
        METRICS.panics.fetch_add(1, Ordering::Relaxed);
        self.telemetry.event(
            Severity::Error,
            "ffi.panic",
            vec![
                crossdb_diag::Field::new("message", message),
                crossdb_diag::Field::new("scope", scope),
            ],
            None,
        );
    }
}

/// The database handle. `shared` is `None` for a handle a failed `crossdb_open` returned.
pub struct crossdb_db {
    pub shared: Option<Arc<DbShared>>,
    pub record: Mutex<ErrorRecord>,
}

impl crossdb_db {
    pub fn new(shared: Option<Arc<DbShared>>) -> crossdb_db {
        METRICS.opened(Kind::Database);
        crossdb_db {
            shared,
            record: Mutex::new(ErrorRecord::default()),
        }
    }

    /// Keeps the outcome of a call in the error record and returns its status.
    pub fn finish(&self, r: Result<i32, Failure>) -> i32 {
        let mut record = self.record.lock().unwrap_or_else(|p| p.into_inner());
        match r {
            Ok(status) => {
                record.set(None);
                status
            }
            Err(f) => {
                let s = f.status;
                record.set(Some(f));
                s
            }
        }
    }
}

impl Drop for crossdb_db {
    fn drop(&mut self) {
        METRICS.closed(Kind::Database);
    }
}

/// What a connection shares with the engine threads that run its submissions.
pub struct ConnShared {
    pub db: Arc<DbShared>,
    pub session: Mutex<Session>,
    pub poison: Poison,
    pub queue: CompletionQueue,
    pub pool: Arc<Pool>,
}

impl ConnShared {
    /// Poisons the connection after a panic in its own code.
    pub fn poison(&self, reason: &str) {
        if self.poison.poison(reason) {
            METRICS.poisoned_connection.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The failure a call on a poisoned database or connection returns, if either is.
    pub fn poisoned(&self, free: bool, disconnect: bool) -> Option<Failure> {
        if !free && let Some(r) = self.db.poison.reason() {
            return Some(Failure::poisoned(true, &r));
        }
        if !disconnect && let Some(r) = self.poison.reason() {
            return Some(Failure::poisoned(false, &r));
        }
        None
    }
}

/// A statement's state.
pub struct StmtEntry {
    pub handle: *mut crossdb_stmt,
    pub prepared: Arc<Prepared>,
    /// Index 0 is `$1`.
    pub params: Vec<Option<Param>>,
    /// The batches of the last execute not yet fetched.
    pub output: Option<Output>,
    /// The rows the last `crossdb_execute` changed (decision 19).
    pub changes: u64,
    /// Whether a submission holding the statement is in flight (its completion not yet polled).
    pub in_flight: bool,
}

/// One statement's result in a reply.
pub struct StmtResult {
    pub status: i32,
    pub record: ErrorRecord,
    pub batches: Vec<Arc<BatchData>>,
}

/// A reply's state.
pub struct ReplyEntry {
    pub handle: *mut crossdb_reply,
    pub results: Vec<StmtResult>,
}

/// A connection's state, reached only under its in-use flag.
pub struct ConnState {
    pub record: ErrorRecord,
    pub stmts: HashMap<u64, StmtEntry>,
    pub replies: HashMap<u64, ReplyEntry>,
    pub next_id: u64,
    /// Submissions whose completion has not been polled.
    pub in_flight: u32,
}

impl ConnState {
    pub fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

/// The connection handle.
pub struct crossdb_conn {
    pub shared: Arc<ConnShared>,
    pub state: Mutex<ConnState>,
}

impl crossdb_conn {
    pub fn new(db: Arc<DbShared>) -> std::io::Result<crossdb_conn> {
        let queue = CompletionQueue::new()?;
        db.connections.fetch_add(1, Ordering::AcqRel);
        METRICS.opened(Kind::Connection);
        Ok(crossdb_conn {
            shared: Arc::new(ConnShared {
                db,
                session: Mutex::new(Session::default()),
                poison: Poison::default(),
                queue,
                pool: Arc::new(Pool::default()),
            }),
            state: Mutex::new(ConnState {
                record: ErrorRecord::default(),
                stmts: HashMap::new(),
                replies: HashMap::new(),
                next_id: 0,
                in_flight: 0,
            }),
        })
    }
}

impl Drop for crossdb_conn {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|p| p.into_inner());
        for (_, s) in state.stmts.drain() {
            // SAFETY: every handle in the map came from `Box::into_raw` in `crossdb_prepare`, is freed only here or
            // by `crossdb_finalize` (which removes it from the map first), and is not used after the connection is
            // gone (the ABI's rule).
            drop(unsafe { Box::from_raw(s.handle) });
        }
        for (_, r) in state.replies.drain() {
            // SAFETY: as above, for `crossdb_poll` and `crossdb_reply_release`.
            drop(unsafe { Box::from_raw(r.handle) });
        }
        self.shared.db.connections.fetch_sub(1, Ordering::AcqRel);
        METRICS.closed(Kind::Connection);
    }
}

/// The statement handle: its connection and its id there.
pub struct crossdb_stmt {
    pub conn: *const crossdb_conn,
    pub id: u64,
}

impl crossdb_stmt {
    pub fn new(conn: *const crossdb_conn, id: u64) -> crossdb_stmt {
        METRICS.opened(Kind::Statement);
        crossdb_stmt { conn, id }
    }
}

impl Drop for crossdb_stmt {
    fn drop(&mut self) {
        METRICS.closed(Kind::Statement);
    }
}

/// The reply handle: its connection and its id there.
pub struct crossdb_reply {
    pub conn: *const crossdb_conn,
    pub id: u64,
}

impl crossdb_reply {
    pub fn new(conn: *const crossdb_conn, id: u64) -> crossdb_reply {
        METRICS.opened(Kind::Reply);
        crossdb_reply { conn, id }
    }
}

impl Drop for crossdb_reply {
    fn drop(&mut self) {
        METRICS.closed(Kind::Reply);
    }
}
