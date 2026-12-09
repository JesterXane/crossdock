//! DuckDB through its C API, loaded at run time (user decision 2026-12-09): `LoadLibraryW` and `GetProcAddress` on
//! Windows, `dlopen` and `dlsym` elsewhere, from the path in `CROSSDB_DUCKDB_LIB`. Nothing links DuckDB at build
//! time, so the workspace builds without it; benchmarks that need it are refused when the variable is unset.
//! Test-only.
//!
//! The declarations follow `duckdb.h` of DuckDB 2.0.1 (the release's header, which documents every function) and
//! DuckDB's documentation, "C API: Startup & Shutdown" (`duckdb.org/docs/2.0/clients/c/connect`):
//!
//! - `duckdb_open` with a NULL path opens an in-memory database ("Both `nullptr` and `:memory:` open an in-memory
//!   database").
//! - "While individual connections are thread-safe, they will be locked during querying. It is therefore
//!   recommended that each thread uses its own connection": one [`Connection`] per thread.
//!
//! What it uses: queries (`duckdb_query`), prepared statements with `BIGINT` and `BLOB` parameters, results read
//! chunk by chunk (`duckdb_fetch_chunk`) for `BIGINT`, `VARCHAR` and `BLOB` columns, and the appender for loading.
//! DuckDB's concurrency control is optimistic ("Concurrency", `duckdb.org/docs/2.0/connect/concurrency`): a
//! transaction that updates a row another open transaction has updated fails with a conflict error, which
//! [`Error::is_retryable`] recognises by its error type.

use std::ffi::{CStr, CString, c_char, c_void};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

/// `duckdb_state`: `DuckDBSuccess = 0`, `DuckDBError = 1`.
type State = i32;
const SUCCESS: State = 0;
type Handle = *mut c_void;
type Idx = u64;

/// `duckdb_type` values the client reads (`duckdb.h`, `DUCKDB_TYPE`).
/// Other types can be in a result; only these can be read ([`Row::int`], [`Row::bytes`]).
const TYPE_BIGINT: i32 = 5;
const TYPE_VARCHAR: i32 = 17;
const TYPE_BLOB: i32 = 18;
/// `duckdb_error_type`'s `DUCKDB_ERROR_TRANSACTION`.
pub const ERROR_TRANSACTION: i32 = 10;

/// `duckdb_result` (`duckdb.h`): six pointer-sized fields, passed by pointer and, to `duckdb_fetch_chunk`, by value.
#[repr(C)]
struct RawResult {
    column_count: Idx,
    row_count: Idx,
    rows_changed: Idx,
    columns: *mut c_void,
    error_message: *mut c_char,
    internal_data: *mut c_void,
}

impl RawResult {
    fn empty() -> RawResult {
        RawResult {
            column_count: 0,
            row_count: 0,
            rows_changed: 0,
            columns: std::ptr::null_mut(),
            error_message: std::ptr::null_mut(),
            internal_data: std::ptr::null_mut(),
        }
    }
}

/// `duckdb_string_t` (`duckdb.h`): a 4-byte length, then 12 bytes inlined when the length is at most 12, otherwise
/// a 4-byte prefix and a pointer to the bytes.
#[repr(C)]
#[allow(dead_code)] // the layout is read through raw pointers; the struct gives its size
#[derive(Clone, Copy)]
struct RawString {
    length: u32,
    prefix: [u8; 4],
    ptr: *const u8,
}

const INLINE: u32 = 12;

/// Reinterprets a symbol's address as a function pointer of type `F`.
///
/// # Safety
///
/// `p` is the address of a function whose ABI and signature are exactly `F`, a function-pointer type.
unsafe fn function<F: Copy>(p: *mut c_void) -> F {
    assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
    // SAFETY: `F` is a function-pointer type of the same size as `p` (checked above) whose signature is the
    // function's, by the caller's contract.
    unsafe { std::mem::transmute_copy::<*mut c_void, F>(&p) }
}

macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// The C API functions the client calls, looked up once.
        #[allow(non_snake_case)]
        struct Api {
            $(
                /// # Safety
                ///
                /// The DuckDB C function of this name: callers meet its contract in duckdb.h.
                $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,
            )*
        }

        impl Api {
            fn resolve(lib: &sys::Lib) -> io::Result<Api> {
                Ok(Api {
                    $($name: {
                        let p = lib.symbol(concat!(stringify!($name), "\0"))?;
                        // SAFETY: `p` is the non-null address of the exported C function of this name, whose
                        // signature in duckdb.h (DuckDB 2.0.1) is the one declared in this `api!` list; function
                        // pointers and data pointers have the same size on every supported target.
                        // The target type is the field's.
                        unsafe { function(p) }
                    },)*
                })
            }
        }
    };
}

api! {
    duckdb_library_version: fn() -> *const c_char;
    duckdb_open: fn(*const c_char, *mut Handle) -> State;
    duckdb_close: fn(*mut Handle);
    duckdb_connect: fn(Handle, *mut Handle) -> State;
    duckdb_disconnect: fn(*mut Handle);
    duckdb_query: fn(Handle, *const c_char, *mut RawResult) -> State;
    duckdb_destroy_result: fn(*mut RawResult);
    duckdb_result_error: fn(*mut RawResult) -> *const c_char;
    duckdb_result_error_type: fn(*mut RawResult) -> i32;
    duckdb_rows_changed: fn(*mut RawResult) -> Idx;
    duckdb_column_count: fn(*mut RawResult) -> Idx;
    duckdb_column_type: fn(*mut RawResult, Idx) -> i32;
    duckdb_fetch_chunk: fn(RawResult) -> Handle;
    duckdb_data_chunk_get_size: fn(Handle) -> Idx;
    duckdb_data_chunk_get_vector: fn(Handle, Idx) -> Handle;
    duckdb_destroy_data_chunk: fn(*mut Handle);
    duckdb_vector_get_data: fn(Handle) -> *mut c_void;
    duckdb_vector_get_validity: fn(Handle) -> *mut u64;
    duckdb_prepare: fn(Handle, *const c_char, *mut Handle) -> State;
    duckdb_prepare_error: fn(Handle) -> *const c_char;
    duckdb_destroy_prepare: fn(*mut Handle);
    duckdb_bind_int64: fn(Handle, Idx, i64) -> State;
    duckdb_bind_blob: fn(Handle, Idx, *const c_void, Idx) -> State;
    duckdb_execute_prepared: fn(Handle, *mut RawResult) -> State;
    duckdb_appender_create: fn(Handle, *const c_char, *const c_char, *mut Handle) -> State;
    duckdb_append_int64: fn(Handle, i64) -> State;
    duckdb_append_blob: fn(Handle, *const c_void, Idx) -> State;
    duckdb_appender_end_row: fn(Handle) -> State;
    duckdb_appender_close: fn(Handle) -> State;
    duckdb_appender_destroy: fn(*mut Handle) -> State;
    duckdb_appender_error_data: fn(Handle) -> Handle;
    duckdb_error_data_message: fn(Handle) -> *const c_char;
    duckdb_destroy_error_data: fn(*mut Handle);
}

/// A DuckDB error: its `duckdb_error_type` and message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerError {
    pub kind: i32,
    pub message: String,
}

impl ServerError {
    /// A transaction conflict, which the documentation says to handle by running the transaction again.
    pub fn is_retryable(&self) -> bool {
        self.kind == ERROR_TRANSACTION
    }
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Server(ServerError),
}

impl Error {
    pub fn is_retryable(&self) -> bool {
        matches!(self, Error::Server(e) if e.is_retryable())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "duckdb: {e}"),
            Error::Server(e) => write!(f, "duckdb error type {}: {}", e.kind, e.message),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Io(e)
    }
}

impl From<Error> for io::Error {
    fn from(e: Error) -> io::Error {
        match e {
            Error::Io(e) => e,
            Error::Server(s) => {
                io::Error::other(format!("duckdb error type {}: {}", s.kind, s.message))
            }
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn other(message: String) -> Error {
    Error::Server(ServerError { kind: 0, message })
}

/// Copies a C string DuckDB owns, or "" for NULL.
///
/// # Safety
///
/// `p` is NULL or points to a NUL-terminated string that stays valid during the call.
unsafe fn text(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: non-null and NUL-terminated, by the caller's contract.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

/// The loaded library: loaded once per process and never unloaded.
pub struct Library {
    api: Api,
}

static LOADED: OnceLock<Mutex<Option<(std::path::PathBuf, &'static Library)>>> = OnceLock::new();

impl Library {
    /// The library named by `CROSSDB_DUCKDB_LIB`, or `None` when the variable is unset.
    pub fn from_env() -> io::Result<Option<&'static Library>> {
        match std::env::var_os("CROSSDB_DUCKDB_LIB") {
            Some(p) => Library::load(Path::new(&p)).map(Some),
            None => Ok(None),
        }
    }

    /// Loads the shared library at `path`. A process loads one DuckDB library; asking for another path is an error.
    pub fn load(path: &Path) -> io::Result<&'static Library> {
        let mut slot = LOADED
            .get_or_init(|| Mutex::new(None))
            .lock()
            .expect("the DuckDB loader lock is never poisoned");
        if let Some((loaded, lib)) = slot.as_ref() {
            return if loaded == path {
                Ok(lib)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("DuckDB is already loaded from {}", loaded.display()),
                ))
            };
        }
        let raw = sys::Lib::open(path)?;
        let api = Api::resolve(&raw)?;
        // The library stays loaded for the life of the process: `Lib` has no `Drop`, so it is never closed.
        let lib: &'static Library = Box::leak(Box::new(Library { api }));
        *slot = Some((path.to_path_buf(), lib));
        Ok(lib)
    }

    /// The library's version, for example `v2.0.1`.
    pub fn version(&self) -> String {
        // SAFETY: `duckdb_library_version` takes no arguments and returns a static NUL-terminated string.
        unsafe { text((self.api.duckdb_library_version)()) }
    }

    /// Opens a new in-memory database.
    pub fn open_in_memory(&'static self) -> Result<Database> {
        let mut db: Handle = std::ptr::null_mut();
        // SAFETY: a NULL path asks for an in-memory database; `db` is a valid out-pointer.
        let st = unsafe { (self.api.duckdb_open)(std::ptr::null(), &mut db) };
        if st != SUCCESS {
            return Err(other("duckdb_open failed".into()));
        }
        Ok(Database {
            inner: Arc::new(DbInner { lib: self, db }),
        })
    }
}

struct DbInner {
    lib: &'static Library,
    db: Handle,
}

impl Drop for DbInner {
    fn drop(&mut self) {
        // SAFETY: `db` came from `duckdb_open`, and this is the last reference: every connection holds an `Arc` to
        // this value, so all of them were disconnected first.
        unsafe { (self.lib.api.duckdb_close)(&mut self.db) };
    }
}

// SAFETY: the only call made through a shared `DbInner` is `duckdb_close` in `drop`, which runs once, when no other
// reference exists. `duckdb_connect` is called only through `Database`, which is not `Sync`.
unsafe impl Send for DbInner {}
// SAFETY: as above: no method takes `&DbInner` and calls DuckDB.
unsafe impl Sync for DbInner {}

/// An open database.
pub struct Database {
    inner: Arc<DbInner>,
}

impl Database {
    /// A new connection. Each thread should use its own.
    pub fn connect(&self) -> Result<Connection> {
        let mut conn: Handle = std::ptr::null_mut();
        // SAFETY: `db` is open while `inner` lives; `conn` is a valid out-pointer.
        let st = unsafe { (self.inner.lib.api.duckdb_connect)(self.inner.db, &mut conn) };
        if st != SUCCESS {
            return Err(other("duckdb_connect failed".into()));
        }
        Ok(Connection {
            inner: Arc::new(ConnInner {
                db: self.inner.clone(),
                conn,
            }),
        })
    }
}

struct ConnInner {
    db: Arc<DbInner>,
    conn: Handle,
}

impl ConnInner {
    fn api(&self) -> &'static Api {
        &self.db.lib.api
    }
}

impl Drop for ConnInner {
    fn drop(&mut self) {
        // SAFETY: `conn` came from `duckdb_connect`; every statement and appender holds an `Arc` to this value, so
        // all of them were destroyed first.
        unsafe { (self.api().duckdb_disconnect)(&mut self.conn) };
    }
}

// SAFETY: DuckDB documents connections as thread-safe ("individual connections are thread-safe, they will be
// locked during querying"); `ConnInner` is only used through `&mut Connection`, `&mut Statement` and
// `&mut Appender`, so it is never used from two threads at once anyway.
unsafe impl Send for ConnInner {}
// SAFETY: as above.
unsafe impl Sync for ConnInner {}

/// A connection. Autocommit unless a transaction is opened with `BEGIN TRANSACTION`.
pub struct Connection {
    inner: Arc<ConnInner>,
}

impl Connection {
    /// Runs `sql` and returns the number of rows it changed.
    pub fn query(&mut self, sql: &str) -> Result<u64> {
        self.query_rows(sql, |_| {})
    }

    /// Runs `sql`, handing each row to `on_row`; returns the number of rows it changed.
    pub fn query_rows(&mut self, sql: &str, on_row: impl FnMut(&Row<'_>)) -> Result<u64> {
        let sql = CString::new(sql)
            .map_err(|e| Error::Io(io::Error::new(io::ErrorKind::InvalidInput, e)))?;
        let api = self.inner.api();
        let mut r = RawResult::empty();
        // SAFETY: `conn` is open; `sql` is NUL-terminated; `r` is a valid out-pointer, destroyed by `consume`.
        let st = unsafe { (api.duckdb_query)(self.inner.conn, sql.as_ptr(), &mut r) };
        // SAFETY: `r` was filled by `duckdb_query`.
        unsafe { consume(api, st, r, on_row) }
    }

    /// Prepares `sql`, whose parameters are `$1`, `$2` and so on (or `?`).
    pub fn prepare(&mut self, sql: &str) -> Result<Statement> {
        let sql = CString::new(sql)
            .map_err(|e| Error::Io(io::Error::new(io::ErrorKind::InvalidInput, e)))?;
        let api = self.inner.api();
        let mut stmt: Handle = std::ptr::null_mut();
        // SAFETY: `conn` is open; `sql` is NUL-terminated; `stmt` is a valid out-pointer.
        let st = unsafe { (api.duckdb_prepare)(self.inner.conn, sql.as_ptr(), &mut stmt) };
        let s = Statement {
            conn: self.inner.clone(),
            stmt,
        };
        if st != SUCCESS {
            // SAFETY: `duckdb_prepare` sets the statement even on failure, and the error stays valid until it is
            // destroyed (by `s`'s drop, after the copy).
            let message = unsafe { text((api.duckdb_prepare_error)(s.stmt)) };
            return Err(other(message));
        }
        Ok(s)
    }

    /// An appender for `table` in the default schema. Rows become visible when it is closed.
    pub fn appender(&mut self, table: &str) -> Result<Appender> {
        let table = CString::new(table)
            .map_err(|e| Error::Io(io::Error::new(io::ErrorKind::InvalidInput, e)))?;
        let api = self.inner.api();
        let mut app: Handle = std::ptr::null_mut();
        // SAFETY: `conn` is open; a NULL schema is the default schema; `table` is NUL-terminated; `app` is a valid
        // out-pointer.
        let st = unsafe {
            (api.duckdb_appender_create)(
                self.inner.conn,
                std::ptr::null(),
                table.as_ptr(),
                &mut app,
            )
        };
        let a = Appender {
            conn: self.inner.clone(),
            app,
        };
        if st != SUCCESS {
            return Err(a.error());
        }
        Ok(a)
    }
}

/// Reads and destroys a result: the error if `st` failed, otherwise every row, then the rows-changed count.
///
/// # Safety
///
/// `r` was filled by `duckdb_query` or `duckdb_execute_prepared` and is not used again.
unsafe fn consume(
    api: &Api,
    st: State,
    mut r: RawResult,
    mut on_row: impl FnMut(&Row<'_>),
) -> Result<u64> {
    let out = if st != SUCCESS {
        // SAFETY: `r` holds the failed result; the message is copied before `r` is destroyed.
        let (kind, message) = unsafe {
            (
                (api.duckdb_result_error_type)(&mut r),
                text((api.duckdb_result_error)(&mut r)),
            )
        };
        Err(Error::Server(ServerError { kind, message }))
    } else {
        // SAFETY: `r` is a successful result.
        unsafe { rows(api, &mut r, &mut on_row) }
    };
    // SAFETY: `r` came from DuckDB and is destroyed once, here.
    unsafe { (api.duckdb_destroy_result)(&mut r) };
    out
}

/// # Safety
///
/// `r` is a successful, not yet destroyed result.
unsafe fn rows(api: &Api, r: &mut RawResult, on_row: &mut dyn FnMut(&Row<'_>)) -> Result<u64> {
    // SAFETY: `r` is a live result.
    let n = unsafe { (api.duckdb_column_count)(r) } as usize;
    let mut types = Vec::with_capacity(n);
    for c in 0..n {
        // SAFETY: `c` is below the column count.
        let t = unsafe { (api.duckdb_column_type)(r, c as Idx) };
        types.push(t);
    }
    let mut cols = Vec::with_capacity(n);
    loop {
        // SAFETY: `duckdb_fetch_chunk` takes the result struct by value but only reads its internal pointer; the
        // copy aliases `r`, which stays alive until after the loop.
        let mut chunk = unsafe {
            (api.duckdb_fetch_chunk)(RawResult {
                column_count: r.column_count,
                row_count: r.row_count,
                rows_changed: r.rows_changed,
                columns: r.columns,
                error_message: r.error_message,
                internal_data: r.internal_data,
            })
        };
        if chunk.is_null() {
            break;
        }
        // SAFETY: `chunk` is a live chunk of this result.
        let size = unsafe { (api.duckdb_data_chunk_get_size)(chunk) } as usize;
        cols.clear();
        for (c, &ty) in types.iter().enumerate() {
            // SAFETY: `c` is below the column count; the vector and its buffers live as long as `chunk`.
            let (data, validity) = unsafe {
                let v = (api.duckdb_data_chunk_get_vector)(chunk, c as Idx);
                (
                    (api.duckdb_vector_get_data)(v),
                    (api.duckdb_vector_get_validity)(v),
                )
            };
            cols.push(Col { ty, data, validity });
        }
        for i in 0..size {
            on_row(&Row {
                cols: &cols,
                row: i,
                _chunk: std::marker::PhantomData,
            });
        }
        // SAFETY: `chunk` came from `duckdb_fetch_chunk` and is destroyed once; no `Row` outlives this iteration.
        unsafe { (api.duckdb_destroy_data_chunk)(&mut chunk) };
    }
    // SAFETY: `r` is a live result.
    Ok(unsafe { (api.duckdb_rows_changed)(r) })
}

struct Col {
    ty: i32,
    data: *mut c_void,
    /// NULL when every row is valid.
    validity: *mut u64,
}

/// One row of a result chunk, valid during the callback.
pub struct Row<'a> {
    cols: &'a [Col],
    row: usize,
    _chunk: std::marker::PhantomData<&'a ()>,
}

impl<'a> Row<'a> {
    pub fn len(&self) -> usize {
        self.cols.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cols.is_empty()
    }

    fn valid(&self, c: &Col) -> bool {
        if c.validity.is_null() {
            return true;
        }
        // SAFETY: a non-null validity mask has one bit per row of the chunk, in 64-bit words; `row` is below the
        // chunk's size ("duckdb_vector_get_validity" in duckdb.h).
        let word = unsafe { *c.validity.add(self.row / 64) };
        word & (1 << (self.row % 64)) != 0
    }

    /// Column `i` as a `BIGINT`; `None` is NULL. Panics if the column is not a `BIGINT`.
    pub fn int(&self, i: usize) -> Option<i64> {
        let c = &self.cols[i];
        assert_eq!(c.ty, TYPE_BIGINT, "column {i} is not a BIGINT");
        if !self.valid(c) {
            return None;
        }
        // SAFETY: a BIGINT vector's data is an array of `int64_t` with one entry per row of the chunk.
        Some(unsafe { *(c.data as *const i64).add(self.row) })
    }

    /// Column `i`'s bytes, for a `BLOB` or `VARCHAR`; `None` is NULL. Panics for other types.
    pub fn bytes(&self, i: usize) -> Option<&'a [u8]> {
        let c = &self.cols[i];
        assert!(
            matches!(c.ty, TYPE_VARCHAR | TYPE_BLOB),
            "column {i} is not a BLOB or VARCHAR"
        );
        if !self.valid(c) {
            return None;
        }
        // SAFETY: a BLOB or VARCHAR vector's data is an array of 16-byte `duckdb_string_t`, one per row of the
        // chunk; the length is its first 4 bytes. Fields are read through raw pointers, because an inlined string
        // leaves the pointer field's bytes as text.
        unsafe {
            let base = (c.data as *const u8).add(self.row * std::mem::size_of::<RawString>());
            let length = (base as *const u32).read_unaligned() as usize;
            Some(if length <= INLINE as usize {
                // Short strings are inlined in the 12 bytes after the length.
                std::slice::from_raw_parts(base.add(4), length)
            } else {
                // Longer strings point to `length` bytes owned by the chunk, alive while the row is.
                let ptr = (base.add(8) as *const *const u8).read_unaligned();
                std::slice::from_raw_parts(ptr, length)
            })
        }
    }
}

/// A prepared statement.
pub struct Statement {
    conn: Arc<ConnInner>,
    stmt: Handle,
}

impl Statement {
    /// Binds parameter `i` (from 1) to a `BIGINT`.
    pub fn bind_i64(&mut self, i: usize, v: i64) -> Result<()> {
        // SAFETY: `stmt` is a live prepared statement.
        let st = unsafe { (self.conn.api().duckdb_bind_int64)(self.stmt, i as Idx, v) };
        self.bound(st, i)
    }

    /// Binds parameter `i` (from 1) to a `BLOB`; DuckDB copies the bytes.
    pub fn bind_blob(&mut self, i: usize, v: &[u8]) -> Result<()> {
        // SAFETY: `stmt` is live; `v` is readable for its length during the call.
        let st = unsafe {
            (self.conn.api().duckdb_bind_blob)(
                self.stmt,
                i as Idx,
                v.as_ptr().cast(),
                v.len() as Idx,
            )
        };
        self.bound(st, i)
    }

    fn bound(&self, st: State, i: usize) -> Result<()> {
        if st == SUCCESS {
            Ok(())
        } else {
            Err(other(format!("binding parameter {i} failed")))
        }
    }

    /// Runs the statement with its bound parameters, handing each row to `on_row`; returns the rows changed.
    pub fn execute(&mut self, on_row: impl FnMut(&Row<'_>)) -> Result<u64> {
        let api = self.conn.api();
        let mut r = RawResult::empty();
        // SAFETY: `stmt` is live; `r` is a valid out-pointer, destroyed by `consume`.
        let st = unsafe { (api.duckdb_execute_prepared)(self.stmt, &mut r) };
        // SAFETY: `r` was filled by `duckdb_execute_prepared`.
        unsafe { consume(api, st, r, on_row) }
    }
}

impl Drop for Statement {
    fn drop(&mut self) {
        // SAFETY: `stmt` came from `duckdb_prepare` and is destroyed once, before its connection.
        unsafe { (self.conn.api().duckdb_destroy_prepare)(&mut self.stmt) };
    }
}

// SAFETY: a statement belongs to one connection, which DuckDB documents as thread-safe, and is only used through
// `&mut Statement`.
unsafe impl Send for Statement {}

/// An appender: rows are added column by column and become visible when it is closed.
pub struct Appender {
    conn: Arc<ConnInner>,
    app: Handle,
}

impl Appender {
    fn error(&self) -> Error {
        let api = self.conn.api();
        // SAFETY: `app` is live (or NULL, which DuckDB answers with no error data); the error data is copied and
        // destroyed once.
        let message = unsafe {
            let mut e = (api.duckdb_appender_error_data)(self.app);
            if e.is_null() {
                return other("appender failed".into());
            }
            let m = text((api.duckdb_error_data_message)(e));
            (api.duckdb_destroy_error_data)(&mut e);
            m
        };
        other(message)
    }

    fn check(&self, st: State) -> Result<()> {
        if st == SUCCESS {
            Ok(())
        } else {
            Err(self.error())
        }
    }

    pub fn append_i64(&mut self, v: i64) -> Result<()> {
        // SAFETY: `app` is live.
        let st = unsafe { (self.conn.api().duckdb_append_int64)(self.app, v) };
        self.check(st)
    }

    /// DuckDB copies the bytes.
    pub fn append_blob(&mut self, v: &[u8]) -> Result<()> {
        // SAFETY: `app` is live; `v` is readable for its length during the call.
        let st = unsafe {
            (self.conn.api().duckdb_append_blob)(self.app, v.as_ptr().cast(), v.len() as Idx)
        };
        self.check(st)
    }

    pub fn end_row(&mut self) -> Result<()> {
        // SAFETY: `app` is live.
        let st = unsafe { (self.conn.api().duckdb_appender_end_row)(self.app) };
        self.check(st)
    }

    /// Flushes and closes the appender.
    pub fn close(self) -> Result<()> {
        // SAFETY: `app` is live; `drop` destroys it afterwards.
        let st = unsafe { (self.conn.api().duckdb_appender_close)(self.app) };
        self.check(st)
    }
}

impl Drop for Appender {
    fn drop(&mut self) {
        // SAFETY: `app` came from `duckdb_appender_create` and is destroyed once, before its connection. Destroying
        // an appender that is still open flushes it first (duckdb.h, `duckdb_appender_destroy`).
        unsafe { (self.conn.api().duckdb_appender_destroy)(&mut self.app) };
    }
}

// SAFETY: as for `Statement`.
unsafe impl Send for Appender {}

/// Shared-library loading.
mod sys {
    use std::ffi::c_void;
    use std::io;
    use std::path::Path;

    pub struct Lib(*mut c_void);

    #[cfg(windows)]
    mod os {
        use std::ffi::c_void;

        // SAFETY: the signatures match libloaderapi.h as documented by Microsoft (`LoadLibraryW(LPCWSTR) ->
        // HMODULE`, `GetProcAddress(HMODULE, LPCSTR) -> FARPROC`); both are in kernel32, which std links.
        #[link(name = "kernel32")]
        unsafe extern "system" {
            pub fn LoadLibraryW(name: *const u16) -> *mut c_void;
            pub fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
        }
    }

    #[cfg(unix)]
    mod os {
        use std::ffi::{c_char, c_int, c_void};

        pub const RTLD_NOW: c_int = 2;

        // SAFETY: the signatures match POSIX dlfcn.h (`dlopen(const char *, int) -> void *`, `dlsym(void *, const
        // char *) -> void *`, `dlerror(void) -> char *`); glibc 2.34 and later provide them in libc, which std
        // links.
        unsafe extern "C" {
            pub fn dlopen(file: *const c_char, mode: c_int) -> *mut c_void;
            pub fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
            pub fn dlerror() -> *mut c_char;
        }
    }

    impl Lib {
        pub fn open(path: &Path) -> io::Result<Lib> {
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStrExt;
                let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
                // SAFETY: `wide` is a NUL-terminated UTF-16 path. Loading runs the library's initialisation, which
                // is DuckDB's own, from the checksummed release the caller named.
                let h = unsafe { os::LoadLibraryW(wide.as_ptr()) };
                if h.is_null() {
                    return Err(io::Error::other(format!(
                        "LoadLibraryW({}): {}",
                        path.display(),
                        io::Error::last_os_error()
                    )));
                }
                Ok(Lib(h))
            }
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                let c = std::ffi::CString::new(path.as_os_str().as_bytes())
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
                // SAFETY: `c` is a NUL-terminated path; loading runs DuckDB's own initialisation, as above.
                let h = unsafe { os::dlopen(c.as_ptr(), os::RTLD_NOW) };
                if h.is_null() {
                    // SAFETY: `dlerror` returns NULL or a NUL-terminated message valid until the next dl call.
                    let e = unsafe { super::text(os::dlerror()) };
                    return Err(io::Error::other(format!("dlopen({}): {e}", path.display())));
                }
                Ok(Lib(h))
            }
            #[cfg(not(any(windows, unix)))]
            {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!(
                        "no shared-library loading on this platform for {}",
                        path.display()
                    ),
                ))
            }
        }

        /// The address of `name` (NUL-terminated); an error if the library does not export it.
        pub fn symbol(&self, name: &str) -> io::Result<*mut c_void> {
            debug_assert!(name.ends_with('\0'));
            #[cfg(windows)]
            // SAFETY: the module is loaded and `name` is NUL-terminated ASCII.
            let p = unsafe { os::GetProcAddress(self.0, name.as_ptr()) };
            #[cfg(unix)]
            // SAFETY: the handle is open and `name` is NUL-terminated.
            let p = unsafe { os::dlsym(self.0, name.as_ptr().cast()) };
            #[cfg(not(any(windows, unix)))]
            let p: *mut c_void = std::ptr::null_mut();
            if p.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "the DuckDB library does not export {}",
                        name.trim_end_matches('\0')
                    ),
                ));
            }
            Ok(p)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_string_layout_matches_duckdb_h() {
        assert_eq!(std::mem::size_of::<RawString>(), 16);
        assert_eq!(std::mem::size_of::<RawResult>(), 48);
    }

    #[test]
    fn a_missing_library_is_an_error() {
        assert!(sys::Lib::open(Path::new("no-such-duckdb-library.dll")).is_err());
    }

    /// Needs `CROSSDB_DUCKDB_LIB`, the path of DuckDB's shared library.
    #[test]
    #[ignore = "needs DuckDB's shared library (CROSSDB_DUCKDB_LIB)"]
    fn queries_prepared_statements_appender_and_conflicts() {
        let lib = Library::from_env()
            .unwrap()
            .expect("set CROSSDB_DUCKDB_LIB");
        eprintln!("duckdb {}", lib.version());
        let db = lib.open_in_memory().unwrap();
        let mut c = db.connect().unwrap();
        c.query("SET threads = 1").unwrap();
        c.query("CREATE TABLE t (k BIGINT PRIMARY KEY, v BLOB)")
            .unwrap();
        let mut a = c.appender("t").unwrap();
        for k in 0..1000i64 {
            a.append_i64(k).unwrap();
            // Long values (over 12 bytes) are stored out of line; short ones inline.
            let len = if k % 2 == 0 { 100 } else { 3 };
            a.append_blob(&vec![k as u8; len]).unwrap();
            a.end_row().unwrap();
        }
        a.close().unwrap();
        let mut get = c.prepare("SELECT k, v FROM t WHERE k = $1").unwrap();
        for k in [6i64, 7] {
            get.bind_i64(1, k).unwrap();
            let mut got = Vec::new();
            get.execute(|r| got.push((r.int(0), r.bytes(1).map(<[u8]>::to_vec))))
                .unwrap();
            let len = if k % 2 == 0 { 100 } else { 3 };
            assert_eq!(got, vec![(Some(k), Some(vec![k as u8; len]))]);
        }
        let mut set = c.prepare("UPDATE t SET v = $2 WHERE k = $1").unwrap();
        set.bind_i64(1, 5).unwrap();
        set.bind_blob(2, &[9; 100]).unwrap();
        assert_eq!(set.execute(|_| {}).unwrap(), 1);
        let mut n = None;
        c.query_rows("SELECT count(*)::BIGINT FROM t", |r| n = r.int(0))
            .unwrap();
        assert_eq!(n, Some(1000));
        // Two transactions updating the same row: the second fails with a retryable conflict.
        let mut d = db.connect().unwrap();
        c.query("BEGIN TRANSACTION").unwrap();
        c.query("UPDATE t SET v = '\\x01'::BLOB WHERE k = 1")
            .unwrap();
        let e = d
            .query("UPDATE t SET v = '\\x02'::BLOB WHERE k = 1")
            .unwrap_err();
        assert!(e.is_retryable(), "expected a transaction conflict, got {e}");
        c.query("COMMIT").unwrap();
        match c.query("SELECT * FROM no_such_table") {
            Err(Error::Server(e)) => assert!(!e.is_retryable()),
            other => panic!("expected an error, got {other:?}"),
        }
        drop((get, set));
    }
}
