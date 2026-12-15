//! The C ABI's exports (wiki CrossDB-C-ABI, "Exports"): the crate's unsafe boundary.
//!
//! Each export checks its pointers, lengths and struct sizes, takes the connection's in-use flag where it has a
//! connection, runs its body under `catch_unwind` (unwinding out of an `extern "C"` function aborts the process:
//! the Rust Reference, "Behavior considered undefined"), keeps the outcome in the handle's error record, and returns
//! a status. `crate::abi` checks each signature against `crossdb.abi` at compile time.
//!
//! Every pointer argument is the caller's promise, as in every C library: a non-null pointer points to memory of the
//! documented size, and a handle is one this library returned and has not freed. The library checks for null; it
//! cannot check the rest.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, TryLockError};

use crossdb_diag::telemetry::Config;
use crossdb_diag::{Code, SpanId, Telemetry, TraceContext, TraceId};
use crossdb_io::{Mode, OpenError, Storage, StorageOptions};
use crossdb_sys::diag::TelemetrySink;
use crossdb_txn::{Engine, EngineOptions};

use crate::abi::*;
use crate::batch::BatchHandle;
use crate::error::{ErrorRecord, Failure, panic_message};
use crate::handles::{ConnState, DbShared, ReplyEntry, StmtEntry, StmtResult};
use crate::metrics::METRICS;
use crate::queue::{Submission, panic_failure, run_submission};
use crate::statement;

// ------------------------------------------------------------------------------------------------------- helpers

/// Runs `f`, turning a panic into `CROSSDB_PANIC`.
fn guard(f: impl FnOnce() -> crossdb_status) -> crossdb_status {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(CROSSDB_PANIC)
}

/// Counts a `CROSSDB_MISUSE` outcome.
fn counted(status: crossdb_status) -> crossdb_status {
    if status == CROSSDB_MISUSE {
        METRICS.misuse.fetch_add(1, Relaxed);
    }
    status
}

/// Keeps a call's outcome in `record` and returns its status.
fn finish(record: &mut ErrorRecord, r: Result<crossdb_status, Failure>) -> crossdb_status {
    match r {
        Ok(s) => {
            record.set(None);
            s
        }
        Err(f) => {
            let s = f.status;
            record.set(Some(f));
            counted(s)
        }
    }
}

/// The caller's bytes.
///
/// # Safety
///
/// A non-null `ptr` points to `len` readable bytes that stay unchanged during the call.
unsafe fn bytes<'a>(ptr: *const u8, len: u64, what: &str) -> Result<&'a [u8], Failure> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(Failure::invalid(format!(
            "{what} is null but its length is {len}"
        )));
    }
    let len = usize::try_from(len)
        .ok()
        .filter(|&l| l <= isize::MAX as usize)
        .ok_or_else(|| Failure::invalid(format!("{what}'s length {len} is too large")))?;
    // SAFETY: the caller's contract above; the length fits in isize (checked).
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// The caller's UTF-8 string.
///
/// # Safety
///
/// As [`bytes`].
unsafe fn utf8<'a>(ptr: *const u8, len: u64, what: &str) -> Result<&'a str, Failure> {
    // SAFETY: the caller's contract, passed on.
    let b = unsafe { bytes(ptr, len, what) }?;
    std::str::from_utf8(b).map_err(|e| Failure::invalid(format!("{what} is not valid UTF-8: {e}")))
}

/// The 1.0 sizes of the input structs that grew in a later minor version.
const OPEN_OPTIONS_1_0: usize = 16;
/// The 1.0 size of `crossdb_error_info`.
const ERROR_INFO_1_0: usize = 96;

/// Reads a caller's input struct that starts with a `uint32_t size` (wiki CrossDB-C-ABI, "Conventions"). `None` for
/// a null pointer. `min` is the struct's 1.0 size: a smaller `size` is refused. Fields past the caller's `size` read
/// as zero, and fields past this library's struct are ignored.
///
/// # Safety
///
/// A non-null `ptr` points to at least `size` readable bytes, where `size` is the struct's first field.
unsafe fn input<T: Copy + Zeroed>(
    ptr: *const T,
    min: usize,
    what: &str,
) -> Result<Option<T>, Failure> {
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: every input struct starts with a u32 `size`, readable by the caller's contract; any alignment is
    // tolerated.
    let size = unsafe { ptr.cast::<u32>().read_unaligned() };
    if (size as usize) < min {
        return Err(Failure::invalid(format!(
            "{what}.size is {size}, smaller than the {min} bytes of its version 1.0"
        )));
    }
    let n = (size as usize).min(size_of::<T>());
    let mut value = T::zeroed();
    // SAFETY: the caller's struct has at least `size` readable bytes and `n <= size`; `value` is a `T`, so it has
    // `size_of::<T>() >= n` writable bytes; the two don't overlap. Every field of these structs is an integer or a
    // pointer, so any bytes, and zero, are valid values.
    unsafe {
        std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), (&raw mut value).cast::<u8>(), n);
    }
    Ok(Some(value))
}

/// An input struct that can start as all zeros.
trait Zeroed {
    fn zeroed() -> Self;
}

macro_rules! zeroed {
    ($($t:ty),*) => {$(
        impl Zeroed for $t {
            fn zeroed() -> Self {
                <$t>::zeroed()
            }
        }
    )*};
}
zeroed!(
    crossdb_open_options,
    crossdb_exec_options,
    crossdb_value,
    crossdb_submission
);

/// Writes an out parameter.
///
/// # Safety
///
/// `out` is non-null (callers check) and points to writable memory for a `T`.
unsafe fn write<T>(out: *mut T, value: T) {
    // SAFETY: the caller's contract above; any alignment is tolerated.
    unsafe { out.write_unaligned(value) }
}

/// Copies an error record into the caller's `crossdb_error_info`.
///
/// # Safety
///
/// A non-null `out` points to a writable `crossdb_error_info` whose `size` field the caller set.
unsafe fn write_info(out: *mut crossdb_error_info, record: &ErrorRecord) -> crossdb_status {
    if out.is_null() {
        return CROSSDB_INVALID_ARGUMENT;
    }
    // SAFETY: the caller set `size`, the struct's first field.
    let size = unsafe { out.cast::<u32>().read_unaligned() };
    if (size as usize) < ERROR_INFO_1_0 {
        return CROSSDB_INVALID_ARGUMENT;
    }
    // A 1.0 caller's struct is shorter than ours: only its own bytes are written, and `size` says how many.
    let n = (size as usize).min(size_of::<crossdb_error_info>());
    let mut info = record.info();
    info.size = n as u32;
    // SAFETY: the caller's struct has at least `size >= n` writable bytes (its contract); `info` is a
    // `crossdb_error_info`, so it has `n` readable bytes; the two don't overlap.
    unsafe { std::ptr::copy_nonoverlapping((&raw const info).cast::<u8>(), out.cast::<u8>(), n) };
    CROSSDB_OK
}

/// The caller's trace block: `None` for an all-zero trace ID.
fn trace(t: &crossdb_trace) -> Result<Option<TraceContext>, Failure> {
    if t.reserved != [0; 7] {
        return Err(Failure::invalid("crossdb_trace.reserved must be zero"));
    }
    if t.trace_id == [0; 16] {
        if t.span_id != [0; 8] || t.flags != 0 {
            return Err(Failure::invalid(
                "with no trace ID, crossdb_trace's span_id and flags must be zero",
            ));
        }
        return Ok(None);
    }
    if t.span_id == [0; 8] {
        return Err(Failure::invalid(
            "crossdb_trace has a trace ID but an all-zero span ID",
        ));
    }
    Ok(Some(TraceContext {
        trace_id: TraceId(t.trace_id),
        span_id: SpanId(t.span_id),
        flags: t.flags,
        remote: true,
    }))
}

/// Reads `crossdb_exec_options` (null: no flags, no trace).
///
/// # Safety
///
/// As [`input`].
unsafe fn exec_options(
    options: *const crossdb_exec_options,
) -> Result<Option<TraceContext>, Failure> {
    // SAFETY: the caller's contract, passed on.
    let Some(o) = (unsafe {
        input(
            options,
            size_of::<crossdb_exec_options>(),
            "crossdb_exec_options",
        )
    })?
    else {
        return Ok(None);
    };
    if o.flags != 0 {
        return Err(Failure::invalid(
            "crossdb_exec_options.flags must be 0 in C ABI 1.0",
        ));
    }
    trace(&o.trace)
}

/// Which calls work on a poisoned handle.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    /// Refused when the connection or the database is poisoned.
    Normal,
    /// A free call (`crossdb_finalize`, `crossdb_reply_release`): works when the database is poisoned.
    Free,
    /// Draining the completion queue (`crossdb_poll`, `crossdb_wait`, `crossdb_wait_handle`) and reading replies:
    /// works when the connection or the database is poisoned, so the completion that reports the panic can be
    /// collected (decision 45).
    Drain,
}

/// Runs a connection call: takes the in-use flag, refuses poisoned handles, catches panics and keeps the outcome
/// in the connection's error record.
///
/// # Safety
///
/// `conn` is null or a live connection handle.
unsafe fn conn_call(
    conn: *const crossdb_conn,
    access: Access,
    f: impl FnOnce(&crossdb_conn, &mut ConnState) -> Result<crossdb_status, Failure>,
) -> crossdb_status {
    // SAFETY: the caller's contract above.
    let Some(c) = (unsafe { conn.as_ref() }) else {
        return CROSSDB_INVALID_ARGUMENT;
    };
    let mut state = match c.state.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(p)) => p.into_inner(),
        Err(TryLockError::WouldBlock) => return counted(CROSSDB_MISUSE),
    };
    let (free, drain) = match access {
        Access::Normal => (false, false),
        Access::Free => (true, false),
        Access::Drain => (true, true),
    };
    if let Some(f) = c.shared.poisoned(free, drain) {
        return finish(&mut state.record, Err(f));
    }
    let r = match catch_unwind(AssertUnwindSafe(|| f(c, &mut state))) {
        Ok(r) => r,
        Err(payload) => {
            let message = panic_message(&*payload);
            let database = c.shared.db.poison.reason().is_some();
            if !database {
                c.shared.poison(&message);
            }
            c.shared
                .db
                .panicked(&message, if database { "database" } else { "connection" });
            Err(panic_failure(database, &message))
        }
    };
    finish(&mut state.record, r)
}

/// Runs a statement call: [`conn_call`] on the statement's connection, with its entry.
///
/// # Safety
///
/// `stmt` is null or a live statement handle.
unsafe fn stmt_call(
    stmt: *const crossdb_stmt,
    access: Access,
    f: impl FnOnce(&crossdb_conn, &mut ConnState, u64) -> Result<crossdb_status, Failure>,
) -> crossdb_status {
    // SAFETY: the caller's contract above.
    let Some(s) = (unsafe { stmt.as_ref() }) else {
        return CROSSDB_INVALID_ARGUMENT;
    };
    let id = s.id;
    // SAFETY: a live statement's connection is live (statements are freed with their connection).
    unsafe {
        conn_call(s.conn, access, |c, st| {
            if !st.stmts.contains_key(&id) {
                return Err(Failure::misuse(
                    "the statement is not open on its connection",
                ));
            }
            f(c, st, id)
        })
    }
}

/// Runs a reply call: [`conn_call`] on the reply's connection, with its entry.
///
/// # Safety
///
/// `reply` is null or a live reply handle.
unsafe fn reply_call(
    reply: *const crossdb_reply,
    access: Access,
    f: impl FnOnce(&mut ConnState, u64) -> Result<crossdb_status, Failure>,
) -> crossdb_status {
    // SAFETY: the caller's contract above.
    let Some(r) = (unsafe { reply.as_ref() }) else {
        return CROSSDB_INVALID_ARGUMENT;
    };
    let id = r.id;
    // SAFETY: a live reply's connection is live.
    unsafe {
        conn_call(r.conn, access, |_, st| {
            if !st.replies.contains_key(&id) {
                return Err(Failure::misuse("the reply is not open on its connection"));
            }
            f(st, id)
        })
    }
}

fn reply_index(st: &ConnState, id: u64, index: u32) -> Result<usize, Failure> {
    let n = st.replies[&id].results.len();
    if (index as usize) < n {
        Ok(index as usize)
    } else {
        Err(Failure::invalid(format!(
            "statement index {index} is past the reply's {n} statements"
        )))
    }
}

/// Copies `text` into the caller's buffer under the buffer rule: too small writes nothing, sets the length needed
/// and returns `CROSSDB_INVALID_ARGUMENT`.
///
/// # Safety
///
/// A non-null `buffer` points to `capacity` writable bytes; `out_len` is non-null and writable.
unsafe fn copy_text(
    text: &str,
    buffer: *mut u8,
    capacity: u64,
    out_len: *mut u64,
) -> crossdb_status {
    // SAFETY: the caller's contract above.
    unsafe { write(out_len, text.len() as u64) };
    if (text.len() as u64) > capacity {
        return CROSSDB_INVALID_ARGUMENT;
    }
    if !text.is_empty() {
        if buffer.is_null() {
            return CROSSDB_INVALID_ARGUMENT;
        }
        // SAFETY: `buffer` holds at least `text.len()` bytes (checked against `capacity`); the regions are distinct.
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), buffer, text.len()) };
    }
    CROSSDB_OK
}

// ------------------------------------------------------------------------------------------------------- version

/// `(major << 16) | minor`.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub extern "C" fn crossdb_abi_version() -> u32 {
    crate::ABI_VERSION
}

// ------------------------------------------------------------------------------------------------------ database

fn open_failure_in_use(holder: Option<crossdb_io::HolderRecord>) -> Failure {
    METRICS.lock_conflicts.fetch_add(1, Relaxed);
    match holder {
        Some(h) => Failure::new(
            CROSSDB_IN_USE,
            Code::DirectoryInUse,
            format!("the data directory is in use by {h}"),
        )
        .field("pid", h.pid)
        .field("host", &h.host)
        .field("mode", crossdb_io::holder::mode_label(h.mode))
        .field("version", &h.version)
        .field(
            "started",
            crossdb_io::holder::utc_civil(h.started_unix_nanos),
        ),
        None => Failure::new(
            CROSSDB_IN_USE,
            Code::DirectoryInUse,
            "the data directory is in use by another process; its holder record is missing or unreadable",
        ),
    }
}

fn open_database(path: &str, options: Option<crossdb_open_options>) -> Result<DbShared, Failure> {
    let o = options.ok_or_else(|| {
        Failure::invalid("crossdb_open_options is required: it carries the caller's ABI version")
    })?;
    if o.abi_major as u32 != CROSSDB_ABI_MAJOR || o.abi_minor as u32 > CROSSDB_ABI_MINOR {
        METRICS.version_refusals.fetch_add(1, Relaxed);
        return Err(Failure::new(
            CROSSDB_VERSION_MISMATCH,
            Code::AbiVersionMismatch,
            format!(
                "this library is C ABI {CROSSDB_ABI_MAJOR}.{CROSSDB_ABI_MINOR}; the caller was built for {}.{}",
                o.abi_major, o.abi_minor
            ),
        ));
    }
    if o.flags != 0 || o.reserved != 0 || o.reserved2 != 0 {
        return Err(Failure::invalid(
            "crossdb_open_options.flags, .reserved and .reserved2 must be 0",
        ));
    }
    if path.is_empty() {
        return Err(Failure::invalid("the data directory path is empty"));
    }
    let dir = Path::new(path);
    std::fs::create_dir_all(dir).map_err(|e| {
        Failure::new(
            CROSSDB_ERROR,
            crossdb_diag::error::io_code(&e),
            format!("cannot create the data directory {path}: {e}"),
        )
    })?;
    let telemetry = Arc::new(Telemetry::new(Config::default()));
    crate::metrics::register(&telemetry);
    let storage = Storage::open(
        dir,
        StorageOptions::new(Mode::Embedded),
        Arc::new(TelemetrySink(telemetry.clone())),
    )
    .map_err(|e| match e {
        OpenError::InUse { holder } => open_failure_in_use(holder),
        other => Failure::from_diag(CROSSDB_ERROR, &crossdb_diag::Error::from_diagnostic(other)),
    })?;
    let engine = Engine::open(storage, Some(&telemetry), EngineOptions::default())
        .map_err(|e| Failure::from_diag(CROSSDB_ERROR, &crossdb_diag::Error::from(e)))?;
    // Storage::open holds the directory lock, so no other process uses the spill directory: what a crash left
    // there is emptied (decision 20).
    let spill = dir.join("spill");
    let io = |what: &str, e: std::io::Error| {
        Failure::new(
            CROSSDB_ERROR,
            crossdb_diag::error::io_code(&e),
            format!("cannot {what} the spill directory {}: {e}", spill.display()),
        )
    };
    match std::fs::remove_dir_all(&spill) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io("empty", e)),
    }
    std::fs::create_dir_all(&spill).map_err(|e| io("create", e))?;
    let pool = Arc::clone(engine.pool());
    let pool_budget = pool.options().budget;
    // 0 is the default for each (decision 21): a quarter of the pool, and one worker per available CPU.
    let run =
        crate::handles::RunConfig::new(pool, pool_budget, o.statement_memory, o.workers, spill);
    Ok(DbShared::new(
        engine,
        telemetry,
        crate::store::open_store(),
        run,
    ))
}

/// Opens a database. Writes a handle to `*out_db` even on failure (except a null `out_db`).
///
/// # Safety
///
/// `path` points to `path_len` readable bytes; `options` is null or a readable `crossdb_open_options`; `out_db` is
/// null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_open(
    path: *const u8,
    path_len: u64,
    options: *const crossdb_open_options,
    out_db: *mut *mut crossdb_db,
) -> crossdb_status {
    guard(|| {
        if out_db.is_null() {
            return CROSSDB_INVALID_ARGUMENT;
        }
        let r = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: the export's contract.
            let path = unsafe { utf8(path, path_len, "path") }?;
            // SAFETY: the export's contract.
            let options = unsafe { input(options, OPEN_OPTIONS_1_0, "crossdb_open_options") }?;
            open_database(path, options)
        }))
        .unwrap_or_else(|payload| Err(panic_failure(true, &panic_message(&*payload))));
        let (handle, r) = match r {
            Ok(shared) => (crossdb_db::new(Some(Arc::new(shared))), Ok(CROSSDB_OK)),
            Err(f) => (crossdb_db::new(None), Err(f)),
        };
        let status = handle.finish(r);
        // SAFETY: `out_db` is non-null (checked) and writable by the contract.
        unsafe { write(out_db, Box::into_raw(Box::new(handle))) };
        counted(status)
    })
}

/// Closes a database: the shutdown checkpoint, then every file and the directory lock.
///
/// # Safety
///
/// `db` is null or a live database handle, not used again after `CROSSDB_OK`.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_close(db: *mut crossdb_db) -> crossdb_status {
    guard(|| {
        // SAFETY: the export's contract.
        let Some(d) = (unsafe { db.as_ref() }) else {
            return CROSSDB_INVALID_ARGUMENT;
        };
        if let Some(shared) = &d.shared {
            let open = shared.connections.load(Relaxed);
            if open > 0 {
                return counted(d.finish(Err(Failure::misuse(format!(
                    "{open} connections of the database are still open"
                )))));
            }
            shared.workers.stop();
            let engine = shared
                .engine
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some(engine) = engine {
                let poisoned = shared.poison.reason().is_some();
                let closed = catch_unwind(AssertUnwindSafe(|| {
                    if poisoned {
                        drop(engine);
                        Ok(None)
                    } else {
                        engine.close()
                    }
                }));
                match closed {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => {
                        return d.finish(Err(Failure::from_diag(
                            CROSSDB_ERROR,
                            &crossdb_diag::Error::from(e),
                        )));
                    }
                    Err(payload) => {
                        return d.finish(Err(panic_failure(true, &panic_message(&*payload))));
                    }
                }
            }
        }
        // SAFETY: `db` came from `Box::into_raw` in `crossdb_open` and is freed once, here.
        drop(unsafe { Box::from_raw(db) });
        CROSSDB_OK
    })
}

/// The database handle's error record.
///
/// # Safety
///
/// `db` is null or a live database handle; `out_info` is null or a writable `crossdb_error_info` with `size` set.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_db_error(
    db: *mut crossdb_db,
    out_info: *mut crossdb_error_info,
) -> crossdb_status {
    guard(|| {
        // SAFETY: the export's contract.
        let Some(d) = (unsafe { db.as_ref() }) else {
            return CROSSDB_INVALID_ARGUMENT;
        };
        let record = d.record.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: the export's contract.
        unsafe { write_info(out_info, &record) }
    })
}

/// The `ffi.*` metrics as one `key=value` line.
///
/// # Safety
///
/// `db` is null or a live database handle; `buffer` is null or `capacity` writable bytes; `out_len` is null or
/// writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_metrics(
    db: *mut crossdb_db,
    buffer: *mut u8,
    capacity: u64,
    out_len: *mut u64,
) -> crossdb_status {
    guard(|| {
        // SAFETY: the export's contract.
        let Some(d) = (unsafe { db.as_ref() }) else {
            return CROSSDB_INVALID_ARGUMENT;
        };
        if d.shared.is_none() {
            return counted(d.finish(Err(Failure::misuse(
                "the database failed to open; only crossdb_db_error and crossdb_close work",
            ))));
        }
        if out_len.is_null() {
            return d.finish(Err(Failure::invalid("out_len is null")));
        }
        let line = METRICS.line();
        // SAFETY: the export's contract; `out_len` is non-null (checked).
        let s = unsafe { copy_text(&line, buffer, capacity, out_len) };
        let r = if s == CROSSDB_OK {
            Ok(s)
        } else {
            Err(Failure::invalid(format!(
                "the buffer holds {capacity} bytes; the line needs {}",
                line.len()
            )))
        };
        d.finish(r)
    })
}

// ---------------------------------------------------------------------------------------------------- connection

/// Opens a connection.
///
/// # Safety
///
/// `db` is null or a live database handle; `out_conn` is null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_connect(
    db: *mut crossdb_db,
    out_conn: *mut *mut crossdb_conn,
) -> crossdb_status {
    guard(|| {
        // SAFETY: the export's contract.
        let Some(d) = (unsafe { db.as_ref() }) else {
            return CROSSDB_INVALID_ARGUMENT;
        };
        let r = (|| {
            if out_conn.is_null() {
                return Err(Failure::invalid("out_conn is null"));
            }
            let shared = d.shared.as_ref().ok_or_else(|| {
                Failure::misuse(
                    "the database failed to open; only crossdb_db_error and crossdb_close work",
                )
            })?;
            if let Some(reason) = shared.poison.reason() {
                return Err(Failure::poisoned(true, &reason));
            }
            if shared
                .engine
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none()
            {
                return Err(Failure::misuse(
                    "the database is closing; only crossdb_db_error and crossdb_close work",
                ));
            }
            let conn = crossdb_conn::new(shared.clone()).map_err(|e| {
                Failure::new(
                    CROSSDB_ERROR,
                    crossdb_diag::error::io_code(&e),
                    format!("cannot create the connection's wait handle: {e}"),
                )
            })?;
            // SAFETY: `out_conn` is non-null (checked) and writable by the contract.
            unsafe { write(out_conn, Box::into_raw(Box::new(conn))) };
            Ok(CROSSDB_OK)
        })();
        d.finish(r)
    })
}

/// Closes a connection, freeing its statements and replies.
///
/// # Safety
///
/// `conn` is null or a live connection handle, not used again after `CROSSDB_OK`.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_disconnect(conn: *mut crossdb_conn) -> crossdb_status {
    guard(|| {
        // SAFETY: the export's contract.
        let Some(c) = (unsafe { conn.as_ref() }) else {
            return CROSSDB_INVALID_ARGUMENT;
        };
        {
            let mut state = match c.state.try_lock() {
                Ok(g) => g,
                Err(TryLockError::Poisoned(p)) => p.into_inner(),
                Err(TryLockError::WouldBlock) => return counted(CROSSDB_MISUSE),
            };
            if state.in_flight > 0 {
                let n = state.in_flight;
                return finish(
                    &mut state.record,
                    Err(Failure::misuse(format!(
                        "{n} submissions are in flight or not yet polled"
                    ))),
                );
            }
        }
        // SAFETY: `conn` came from `Box::into_raw` in `crossdb_connect` and is freed once, here; its lock is released.
        drop(unsafe { Box::from_raw(conn) });
        CROSSDB_OK
    })
}

/// The connection's error record.
///
/// # Safety
///
/// `conn` is null or a live connection handle; `out_info` is null or a writable `crossdb_error_info` with `size`
/// set.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_conn_error(
    conn: *mut crossdb_conn,
    out_info: *mut crossdb_error_info,
) -> crossdb_status {
    guard(|| {
        // SAFETY: the export's contract.
        let Some(c) = (unsafe { conn.as_ref() }) else {
            return CROSSDB_INVALID_ARGUMENT;
        };
        let state = match c.state.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return counted(CROSSDB_MISUSE),
        };
        // SAFETY: the export's contract.
        unsafe { write_info(out_info, &state.record) }
    })
}

// ----------------------------------------------------------------------------------------------------- statements

/// Prepares one statement in `language`.
///
/// # Safety
///
/// `conn` is null or a live connection handle; `text` points to `text_len` readable bytes; `out_stmt` is null or
/// writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_prepare(
    conn: *mut crossdb_conn,
    language: u32,
    text: *const u8,
    text_len: u64,
    out_stmt: *mut *mut crossdb_stmt,
) -> crossdb_status {
    guard(|| {
        let body = |c: &crossdb_conn, st: &mut ConnState| {
            if out_stmt.is_null() {
                return Err(Failure::invalid("out_stmt is null"));
            }
            // SAFETY: the export's contract.
            let text = unsafe { utf8(text, text_len, "text") }?;
            let prepared = statement::prepare(language, text, &c.shared)?;
            let id = st.id();
            let handle = Box::into_raw(Box::new(crossdb_stmt::new(conn, id)));
            st.stmts.insert(
                id,
                StmtEntry {
                    handle,
                    prepared: Arc::new(prepared),
                    params: Vec::new(),
                    output: None,
                    changes: 0,
                    in_flight: false,
                },
            );
            // SAFETY: `out_stmt` is non-null (checked) and writable by the contract.
            unsafe { write(out_stmt, handle) };
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { conn_call(conn, Access::Normal, body) }
    })
}

/// Frees a statement.
///
/// # Safety
///
/// `stmt` is null or a live statement handle, not used again after `CROSSDB_OK`.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_finalize(stmt: *mut crossdb_stmt) -> crossdb_status {
    guard(|| {
        let body = |_: &crossdb_conn, st: &mut ConnState, id: u64| {
            if st.stmts[&id].in_flight {
                return Err(Failure::misuse(
                    "the statement is in a submission whose completion is not yet polled",
                ));
            }
            let entry = st.stmts.remove(&id).expect("checked by stmt_call");
            // SAFETY: the handle came from `Box::into_raw` in `crossdb_prepare`; removed from the map, it is freed
            // once, here.
            drop(unsafe { Box::from_raw(entry.handle) });
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { stmt_call(stmt, Access::Free, body) }
    })
}

fn set_param(st: &mut ConnState, id: u64, index: u32, param: crate::value::Param) {
    let params = &mut st.stmts.get_mut(&id).expect("checked by stmt_call").params;
    let i = index as usize - 1;
    if params.len() <= i {
        params.resize(i + 1, None);
    }
    params[i] = Some(param);
}

fn check_index(index: u32) -> Result<(), Failure> {
    if index == 0 {
        return Err(Failure::invalid("parameter indexes count from 1"));
    }
    Ok(())
}

/// Binds a parameter from its descriptor and value bytes.
///
/// # Safety
///
/// `stmt` is null or a live statement handle; `value` is null or a readable `crossdb_value` whose pointers point to
/// their lengths of readable bytes.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_bind(
    stmt: *mut crossdb_stmt,
    index: u32,
    value: *const crossdb_value,
) -> crossdb_status {
    guard(|| {
        let body = |_: &crossdb_conn, st: &mut ConnState, id: u64| {
            check_index(index)?;
            // SAFETY: the export's contract.
            let v = unsafe { input(value, size_of::<crossdb_value>(), "crossdb_value") }?
                .ok_or_else(|| Failure::invalid("value is null"))?;
            if v.is_null > 1 {
                return Err(Failure::invalid("crossdb_value.is_null must be 0 or 1"));
            }
            let (ptr, len) = (v.descriptor, v.descriptor_len);
            // SAFETY: the export's contract.
            let descriptor = unsafe { bytes(ptr, len, "crossdb_value.descriptor") }?;
            let data: &[u8] = if v.is_null == 1 {
                &[]
            } else {
                // SAFETY: the export's contract.
                unsafe { bytes(v.bytes, v.bytes_len, "crossdb_value.bytes") }?
            };
            set_param(
                st,
                id,
                index,
                crate::value::from_bytes(index, descriptor, v.is_null == 1, data)?,
            );
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { stmt_call(stmt, Access::Normal, body) }
    })
}

/// Binds a parameter from its descriptor and canonical text.
///
/// # Safety
///
/// `stmt` is null or a live statement handle; `descriptor` and `text` point to their lengths of readable bytes.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_bind_text(
    stmt: *mut crossdb_stmt,
    index: u32,
    descriptor: *const u8,
    descriptor_len: u64,
    text: *const u8,
    text_len: u64,
) -> crossdb_status {
    guard(|| {
        let body = |_: &crossdb_conn, st: &mut ConnState, id: u64| {
            check_index(index)?;
            // SAFETY: the export's contract.
            let d = unsafe { bytes(descriptor, descriptor_len, "descriptor") }?;
            // SAFETY: the export's contract.
            let t = unsafe { utf8(text, text_len, "text") }?;
            set_param(st, id, index, crate::value::from_text(index, d, t)?);
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { stmt_call(stmt, Access::Normal, body) }
    })
}

/// Unbinds every parameter.
///
/// # Safety
///
/// `stmt` is null or a live statement handle.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_clear_bindings(stmt: *mut crossdb_stmt) -> crossdb_status {
    guard(|| {
        let body = |_: &crossdb_conn, st: &mut ConnState, id: u64| {
            st.stmts
                .get_mut(&id)
                .expect("checked by stmt_call")
                .params
                .clear();
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { stmt_call(stmt, Access::Normal, body) }
    })
}

/// Runs a statement on the calling thread.
///
/// # Safety
///
/// `stmt` is null or a live statement handle; `options` is null or a readable `crossdb_exec_options`.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_execute(
    stmt: *mut crossdb_stmt,
    options: *const crossdb_exec_options,
) -> crossdb_status {
    guard(|| {
        let body = |c: &crossdb_conn, st: &mut ConnState, id: u64| {
            // SAFETY: the export's contract.
            let trace = unsafe { exec_options(options) }?;
            let entry = st.stmts.get_mut(&id).expect("checked by stmt_call");
            if entry.in_flight {
                return Err(Failure::misuse(
                    "the statement is in a submission whose completion is not yet polled",
                ));
            }
            entry.output = None;
            entry.changes = 0;
            let (prepared, params) = (entry.prepared.clone(), entry.params.clone());
            let executed =
                statement::run(&prepared, &params, &c.shared).map_err(|f| f.traced(trace))?;
            let entry = st.stmts.get_mut(&id).expect("still open");
            entry.output = Some(executed.output);
            entry.changes = executed.changes;
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { stmt_call(stmt, Access::Normal, body) }
    })
}

/// The executed statement's next batch, or `CROSSDB_DONE`.
///
/// # Safety
///
/// `stmt` is null or a live statement handle; `out_batch` is null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_fetch(
    stmt: *mut crossdb_stmt,
    out_batch: *mut *mut crossdb_batch,
) -> crossdb_status {
    guard(|| {
        let body = |c: &crossdb_conn, st: &mut ConnState, id: u64| {
            if out_batch.is_null() {
                return Err(Failure::invalid("out_batch is null"));
            }
            let entry = st.stmts.get_mut(&id).expect("checked by stmt_call");
            let output = entry
                .output
                .as_mut()
                .ok_or_else(|| Failure::misuse("the statement has not been executed"))?;
            match output.next(&c.shared.pool)? {
                Some(b) => {
                    let h = Box::into_raw(Box::new(BatchHandle::new(Arc::new(b))));
                    // SAFETY: `out_batch` is non-null (checked) and writable by the contract.
                    unsafe { write(out_batch, h) };
                    Ok(CROSSDB_OK)
                }
                None => Ok(CROSSDB_DONE),
            }
        };
        // SAFETY: the export's contract.
        unsafe { stmt_call(stmt, Access::Normal, body) }
    })
}

/// The rows the statement's last execute changed (since C ABI 1.1; JAM-1057 decision 19).
///
/// # Safety
///
/// `stmt` is null or a live statement handle; `out_changes` is null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_changes(
    stmt: *mut crossdb_stmt,
    out_changes: *mut u64,
) -> crossdb_status {
    guard(|| {
        let body = |_: &crossdb_conn, st: &mut ConnState, id: u64| {
            if out_changes.is_null() {
                return Err(Failure::invalid("out_changes is null"));
            }
            let entry = st.stmts.get(&id).expect("checked by stmt_call");
            // SAFETY: `out_changes` is non-null (checked) and writable by the contract.
            unsafe { write(out_changes, entry.changes) };
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { stmt_call(stmt, Access::Normal, body) }
    })
}

/// A CrossQL statement's plan, as one batch of `crossdb-plan` rows (version 4).
///
/// # Safety
///
/// `conn` is null or a live connection handle; `text` points to `text_len` readable bytes; `options` is null or a
/// readable `crossdb_exec_options`; `out_batch` is null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_explain(
    conn: *mut crossdb_conn,
    text: *const u8,
    text_len: u64,
    options: *const crossdb_exec_options,
    out_batch: *mut *mut crossdb_batch,
) -> crossdb_status {
    guard(|| {
        let body = |c: &crossdb_conn, _: &mut ConnState| {
            if out_batch.is_null() {
                return Err(Failure::invalid("out_batch is null"));
            }
            // SAFETY: the export's contract.
            let trace = unsafe { exec_options(options) }?;
            // SAFETY: the export's contract.
            let text = unsafe { utf8(text, text_len, "text") }?;
            let session = c
                .shared
                .session
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let rows = c
                .shared
                .db
                .shared(|cat| crate::crossql::explain(text, cat, &session, &c.shared.db.crossql))
                .map_err(|f| f.traced(trace))?;
            let b = crate::batch::build(
                &crate::crossql::plan_columns(),
                &crate::crossql::plan_rows(&rows),
                Some(&c.shared.pool),
            )?;
            let h = Box::into_raw(Box::new(BatchHandle::new(Arc::new(b))));
            // SAFETY: `out_batch` is non-null (checked) and writable by the contract.
            unsafe { write(out_batch, h) };
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { conn_call(conn, Access::Normal, body) }
    })
}

// ------------------------------------------------------------------------------------------------- the queue

/// Submits a statement or a statement batch to the connection's completion queue.
///
/// # Safety
///
/// `conn` is null or a live connection handle; `submission` is null or a readable `crossdb_submission` whose
/// `statements` points to `statement_count` statement handles.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_submit(
    conn: *mut crossdb_conn,
    submission: *const crossdb_submission,
) -> crossdb_status {
    guard(|| {
        let body = |c: &crossdb_conn, st: &mut ConnState| {
            // SAFETY: the export's contract.
            let s = unsafe {
                input(
                    submission,
                    size_of::<crossdb_submission>(),
                    "crossdb_submission",
                )
            }?
            .ok_or_else(|| Failure::invalid("submission is null"))?;
            let n = s.statement_count;
            match s.kind {
                CROSSDB_SUBMIT_STATEMENT if n != 1 => {
                    return Err(Failure::invalid(
                        "a STATEMENT submission holds exactly 1 statement",
                    ));
                }
                CROSSDB_SUBMIT_STATEMENT if s.flags != 0 => {
                    return Err(Failure::invalid("a STATEMENT submission takes no flags"));
                }
                CROSSDB_SUBMIT_BATCH if n == 0 || n > CROSSDB_MAX_BATCH_STATEMENTS => {
                    return Err(Failure::invalid(
                        "a BATCH submission holds 1 to 4096 statements",
                    ));
                }
                CROSSDB_SUBMIT_BATCH if s.flags & !CROSSDB_SUBMIT_COMMIT != 0 => {
                    return Err(Failure::invalid(
                        "a BATCH submission's only flag is CROSSDB_SUBMIT_COMMIT",
                    ));
                }
                CROSSDB_SUBMIT_STATEMENT | CROSSDB_SUBMIT_BATCH => {}
                other => {
                    return Err(Failure::invalid(format!(
                        "submission kind {other} is not STATEMENT (1) or BATCH (2)"
                    )));
                }
            }
            if s.reserved != 0 {
                return Err(Failure::invalid("crossdb_submission.reserved must be 0"));
            }
            let trace = trace(&s.trace)?;
            if s.statements.is_null() {
                return Err(Failure::invalid("crossdb_submission.statements is null"));
            }
            // SAFETY: `statements` points to `statement_count` handles by the contract; n is at most 4096.
            let handles = unsafe { std::slice::from_raw_parts(s.statements, n as usize) };
            let mut statements = Vec::with_capacity(handles.len());
            for (i, &h) in handles.iter().enumerate() {
                // SAFETY: each entry is null or a live statement handle, by the contract.
                let Some(stmt) = (unsafe { h.as_ref() }) else {
                    return Err(Failure::invalid(format!(
                        "statement {} of the submission is null",
                        i + 1
                    )));
                };
                if !std::ptr::eq(stmt.conn, conn) {
                    return Err(Failure::invalid(format!(
                        "statement {} belongs to another connection",
                        i + 1
                    )));
                }
                let e = st
                    .stmts
                    .get(&stmt.id)
                    .ok_or_else(|| Failure::misuse(format!("statement {} is not open", i + 1)))?;
                if e.in_flight {
                    return Err(Failure::misuse(format!(
                        "statement {} is already in a submission in flight",
                        i + 1
                    )));
                }
                statements.push((stmt.id, e.prepared.clone(), e.params.clone()));
            }
            if st.in_flight >= CROSSDB_MAX_IN_FLIGHT {
                return Err(Failure::new(
                    CROSSDB_QUEUE_FULL,
                    Code::QueueFull,
                    "the connection already has 1024 submissions in flight",
                ));
            }
            for (id, _, _) in &statements {
                st.stmts.get_mut(id).expect("checked above").in_flight = true;
            }
            st.in_flight += 1;
            let shared = c.shared.clone();
            let job = Submission {
                tag: s.tag,
                statements,
                trace,
            };
            if !c
                .shared
                .db
                .workers
                .submit(Box::new(move || run_submission(&shared, job)))
            {
                return Err(Failure::misuse("the database is closing"));
            }
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { conn_call(conn, Access::Normal, body) }
    })
}

/// Copies up to `capacity` completions; never blocks.
///
/// # Safety
///
/// `conn` is null or a live connection handle; `completions` is null or `capacity` writable completions;
/// `out_count` is null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_poll(
    conn: *mut crossdb_conn,
    completions: *mut crossdb_completion,
    capacity: u32,
    out_count: *mut u32,
) -> crossdb_status {
    guard(|| {
        let body = |c: &crossdb_conn, st: &mut ConnState| {
            if out_count.is_null() || (capacity > 0 && completions.is_null()) {
                return Err(Failure::invalid(
                    "out_count is null, or completions is null with a capacity above 0",
                ));
            }
            let done = c.shared.queue.take(capacity as usize);
            for (i, d) in done.into_iter().enumerate() {
                for id in &d.stmts {
                    if let Some(e) = st.stmts.get_mut(id) {
                        e.in_flight = false;
                    }
                }
                st.in_flight -= 1;
                let id = st.id();
                let handle = Box::into_raw(Box::new(crossdb_reply::new(conn, id)));
                let results = d
                    .results
                    .into_iter()
                    .map(|r| {
                        let mut record = ErrorRecord::default();
                        record.set(r.failure);
                        StmtResult {
                            status: r.status,
                            record,
                            batches: r.batches,
                        }
                    })
                    .collect();
                st.replies.insert(id, ReplyEntry { handle, results });
                let completion = crossdb_completion {
                    size: size_of::<crossdb_completion>() as u32,
                    status: d.status,
                    tag: d.tag,
                    reply: handle,
                };
                // SAFETY: `completions` holds `capacity` entries and i < capacity (take returns at most that).
                unsafe { write(completions.add(i), completion) };
                // SAFETY: `out_count` is non-null (checked).
                unsafe { write(out_count, i as u32 + 1) };
            }
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { conn_call(conn, Access::Drain, body) }
    })
}

/// Blocks until a completion is ready (`CROSSDB_OK`) or `timeout_ms` passes (`CROSSDB_TIMEOUT`).
///
/// # Safety
///
/// `conn` is null or a live connection handle.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_wait(conn: *mut crossdb_conn, timeout_ms: u32) -> crossdb_status {
    guard(|| {
        // SAFETY: the export's contract.
        unsafe {
            conn_call(conn, Access::Drain, |c, _| {
                Ok(if c.shared.queue.wait(timeout_ms) {
                    CROSSDB_OK
                } else {
                    CROSSDB_TIMEOUT
                })
            })
        }
    })
}

/// The OS object that is signalled while the queue is not empty.
///
/// # Safety
///
/// `conn` is null or a live connection handle; `out_handle` is null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_wait_handle(
    conn: *mut crossdb_conn,
    out_handle: *mut u64,
) -> crossdb_status {
    guard(|| {
        let body = |c: &crossdb_conn, _: &mut ConnState| {
            if out_handle.is_null() {
                return Err(Failure::invalid("out_handle is null"));
            }
            // SAFETY: non-null (checked) and writable by the contract.
            unsafe { write(out_handle, c.shared.queue.raw()) };
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { conn_call(conn, Access::Drain, body) }
    })
}

// ------------------------------------------------------------------------------------------------------ replies

/// How many statements the reply holds.
///
/// # Safety
///
/// `reply` is null or a live reply handle; `out_count` is null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_reply_count(
    reply: *mut crossdb_reply,
    out_count: *mut u32,
) -> crossdb_status {
    guard(|| {
        let body = |st: &mut ConnState, id: u64| {
            if out_count.is_null() {
                return Err(Failure::invalid("out_count is null"));
            }
            // SAFETY: non-null (checked) and writable by the contract.
            unsafe { write(out_count, st.replies[&id].results.len() as u32) };
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { reply_call(reply, Access::Drain, body) }
    })
}

/// Statement `index`'s status.
///
/// # Safety
///
/// `reply` is null or a live reply handle; `out_status` is null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_reply_status(
    reply: *mut crossdb_reply,
    index: u32,
    out_status: *mut i32,
) -> crossdb_status {
    guard(|| {
        let body = |st: &mut ConnState, id: u64| {
            let i = reply_index(st, id, index)?;
            if out_status.is_null() {
                return Err(Failure::invalid("out_status is null"));
            }
            // SAFETY: non-null (checked) and writable by the contract.
            unsafe { write(out_status, st.replies[&id].results[i].status) };
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { reply_call(reply, Access::Drain, body) }
    })
}

/// Statement `index`'s error record. Its pointers stay valid until the reply is released.
///
/// # Safety
///
/// `reply` is null or a live reply handle; `out_info` is null or a writable `crossdb_error_info` with `size` set.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_reply_error(
    reply: *mut crossdb_reply,
    index: u32,
    out_info: *mut crossdb_error_info,
) -> crossdb_status {
    guard(|| {
        let body = |st: &mut ConnState, id: u64| {
            let i = reply_index(st, id, index)?;
            // SAFETY: the export's contract.
            match unsafe { write_info(out_info, &st.replies[&id].results[i].record) } {
                CROSSDB_OK => Ok(CROSSDB_OK),
                _ => Err(Failure::invalid(
                    "out_info is null or its size is smaller than crossdb_error_info",
                )),
            }
        };
        // SAFETY: the export's contract.
        unsafe { reply_call(reply, Access::Drain, body) }
    })
}

/// Batch `batch_index` of statement `index`, or `CROSSDB_DONE` past the last.
///
/// # Safety
///
/// `reply` is null or a live reply handle; `out_batch` is null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_reply_batch(
    reply: *mut crossdb_reply,
    index: u32,
    batch_index: u32,
    out_batch: *mut *mut crossdb_batch,
) -> crossdb_status {
    guard(|| {
        let body = |st: &mut ConnState, id: u64| {
            let i = reply_index(st, id, index)?;
            if out_batch.is_null() {
                return Err(Failure::invalid("out_batch is null"));
            }
            match st.replies[&id].results[i].batches.get(batch_index as usize) {
                Some(b) => {
                    let h = Box::into_raw(Box::new(BatchHandle::new(b.clone())));
                    // SAFETY: non-null (checked) and writable by the contract.
                    unsafe { write(out_batch, h) };
                    Ok(CROSSDB_OK)
                }
                None => Ok(CROSSDB_DONE),
            }
        };
        // SAFETY: the export's contract.
        unsafe { reply_call(reply, Access::Drain, body) }
    })
}

/// Frees a reply.
///
/// # Safety
///
/// `reply` is null or a live reply handle, not used again after `CROSSDB_OK`.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_reply_release(reply: *mut crossdb_reply) -> crossdb_status {
    guard(|| {
        let body = |st: &mut ConnState, id: u64| {
            let entry = st.replies.remove(&id).expect("checked by reply_call");
            // SAFETY: the handle came from `Box::into_raw` in `crossdb_poll`; removed from the map, it is freed
            // once, here.
            drop(unsafe { Box::from_raw(entry.handle) });
            Ok(CROSSDB_OK)
        };
        // SAFETY: the export's contract.
        unsafe { reply_call(reply, Access::Drain, body) }
    })
}

// ------------------------------------------------------------------------------------------------------ batches

/// The batch's header. Valid until the batch is released.
///
/// # Safety
///
/// `batch` is null or a live batch handle; `out_header` is null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_batch_info(
    batch: *mut crossdb_batch,
    out_header: *mut *const crossdb_batch_header,
) -> crossdb_status {
    guard(|| {
        // SAFETY: the export's contract.
        let Some(b) = (unsafe { batch.as_ref() }) else {
            return CROSSDB_INVALID_ARGUMENT;
        };
        if out_header.is_null() {
            return CROSSDB_INVALID_ARGUMENT;
        }
        // SAFETY: non-null (checked) and writable by the contract.
        unsafe { write(out_header, b.data.header() as *const crossdb_batch_header) };
        CROSSDB_OK
    })
}

/// Releases a batch.
///
/// # Safety
///
/// `batch` is null or a live batch handle, not used again.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_batch_release(batch: *mut crossdb_batch) -> crossdb_status {
    guard(|| {
        if batch.is_null() {
            return CROSSDB_INVALID_ARGUMENT;
        }
        // SAFETY: the handle came from `Box::into_raw` in `crossdb_fetch`, `crossdb_reply_batch` or
        // `crossdb_explain`, and is released once, by the contract.
        drop(unsafe { Box::from_raw(batch) });
        CROSSDB_OK
    })
}

/// The bytes behind a value handle. Valid until the batch is released.
///
/// # Safety
///
/// `batch` is null or a live batch handle; `out_bytes` and `out_len` are null or writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_value_fetch(
    batch: *mut crossdb_batch,
    handle: u64,
    out_bytes: *mut *const u8,
    out_len: *mut u64,
) -> crossdb_status {
    guard(|| {
        // SAFETY: the export's contract.
        let Some(b) = (unsafe { batch.as_ref() }) else {
            return CROSSDB_INVALID_ARGUMENT;
        };
        if out_bytes.is_null() || out_len.is_null() {
            return CROSSDB_INVALID_ARGUMENT;
        }
        let Some(bytes) = b.data.fetch(handle) else {
            return CROSSDB_INVALID_ARGUMENT;
        };
        // SAFETY: both are non-null (checked) and writable by the contract.
        unsafe {
            write(out_bytes, bytes.as_ptr());
            write(out_len, bytes.len() as u64);
        }
        CROSSDB_OK
    })
}

/// A value's canonical text, under the buffer rule.
///
/// # Safety
///
/// `batch` is null or a live batch handle; `buffer` is null or `capacity` writable bytes; `out_len` is null or
/// writable.
// SAFETY: every exported symbol starts with `crossdb_` and is defined once in the library.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn crossdb_value_text(
    batch: *mut crossdb_batch,
    column: u32,
    row: u64,
    buffer: *mut u8,
    capacity: u64,
    out_len: *mut u64,
) -> crossdb_status {
    guard(|| {
        // SAFETY: the export's contract.
        let Some(b) = (unsafe { batch.as_ref() }) else {
            return CROSSDB_INVALID_ARGUMENT;
        };
        if out_len.is_null() {
            return CROSSDB_INVALID_ARGUMENT;
        }
        match b.data.text(column, row) {
            // SAFETY: the export's contract; `out_len` is non-null (checked).
            Ok(text) => unsafe { copy_text(&text, buffer, capacity, out_len) },
            Err(f) => f.status,
        }
    })
}

// The handle types under the names the generated `abi.rs` uses.
pub use crate::handles::crossdb_batch;
pub use crate::handles::{crossdb_conn, crossdb_db, crossdb_reply, crossdb_stmt};
