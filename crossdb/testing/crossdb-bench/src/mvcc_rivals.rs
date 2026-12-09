//! The MVCC spike's rival products (JAM-954, decision 4 and the user's answers of 2026-12-09, Q1 to Q9), driven by
//! the same YCSB A driver, threads and timing as the spike's designs ([`crate::mvcc`]). Their numbers are context:
//! each is a full engine with SQL, so no "faster than" claim is made against them.
//!
//! **Setup per run** (Q6): the table is dropped, created and bulk-loaded fresh before every run, with the same bytes
//! as the spike's stores (Q8): a `BIGINT` key and `field0`..`field9` of 100 bytes, field `f` of row `r` filled with
//! [`initial_byte`]`(r, f)`. Loading uses each product's native bulk path (Q7) and is not measured.
//!
//! | Product | Table (Q4, lowest overhead) | Isolation | Statements | Load |
//! | -- | -- | -- | -- | -- |
//! | PostgreSQL | `UNLOGGED`, `synchronous_commit = off` per session | `REPEATABLE READ` (the session default) | prepared (extended query protocol) | binary `COPY`, then the primary key and `VACUUM ANALYZE`, as pgbench's initialisation does |
//! | SQL Server, disk | clustered primary key; database `DELAYED_DURABILITY = FORCED`, `ALLOW_SNAPSHOT_ISOLATION ON` | `SNAPSHOT` (the session's level) | `sp_prepare` / `sp_execute` | `INSERT BULK` |
//! | SQL Server, In-Memory OLTP | `MEMORY_OPTIMIZED = ON, DURABILITY = SCHEMA_ONLY`; `HASH` index, `BUCKET_COUNT` = 2 x records rounded up to a power of two | `SNAPSHOT` (each procedure's atomic block) | natively compiled procedures, called by RPC | `INSERT BULK` |
//! | DuckDB | in-memory database, `threads = 1` | DuckDB's snapshot isolation (its only level) | prepared | appender |
//!
//! Every operation is one autocommit statement; a conflict (PostgreSQL 40001, SQL Server 3960 and 41302, DuckDB's
//! transaction error) is retried on the same key by the driver. The long reader is one explicit transaction at the
//! product's snapshot isolation, whose first read is issued before the writers start (PostgreSQL and SQL Server take
//! the snapshot at the first data access).
//!
//! **Where the work runs** (Q9): the driver's threads are pinned as for the designs; each PostgreSQL backend and the
//! SQL Server process are restricted to both logical CPUs of every P-core ([`pcore_cpus`]); DuckDB runs with one
//! thread, so its queries run on the calling, pinned thread.
//!
//! **Configuration** (approved names): PostgreSQL `CROSSDB_PG_SOCKET_DIR` and `CROSSDB_PG_PORT` (a Unix socket) or
//! `CROSSDB_PG_TCP`, user and database `postgres`, trust authentication; SQL Server `CROSSDB_MSSQL_ADDR` (default
//! `127.0.0.1:1433`) and `CROSSDB_MSSQL_SA_PASSWORD_FILE`, the path of a file holding the `sa` password; DuckDB
//! `CROSSDB_DUCKDB_LIB`. A product whose variables are unset is refused.

use std::io;
use std::sync::Mutex;

use crossdb_mvcc_spike::Schema;
use crossdb_mvcc_spike::core::initial_byte;
use crossdb_rival_clients::{duckdb, pg, process, tds};

use crate::mvcc::{Design, Driven, OpError};

/// Every logical CPU of the P-cores, both SMT siblings of each (Q9).
///
/// Stand-in until crossdb-sys reports the P-cores' sibling CPUs: the comma-separated logical CPU indices in
/// `CROSSDB_PCORE_CPUS`.
pub fn pcore_cpus() -> io::Result<Vec<usize>> {
    let v = std::env::var("CROSSDB_PCORE_CPUS").map_err(|_| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "set CROSSDB_PCORE_CPUS to every logical CPU of the P-cores, comma-separated",
        )
    })?;
    v.split(',')
        .map(|s| {
            s.trim()
                .parse::<usize>()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
        })
        .collect()
}

/// Whether `design` can run here: always for the spike's designs; for a rival, when its product is configured.
pub fn available(design: Design) -> Result<(), String> {
    let need = |vars: &[&str]| -> Result<(), String> {
        if vars.iter().any(|v| std::env::var_os(v).is_some()) {
            Ok(())
        } else {
            Err(format!(
                "{} is not configured: set {}",
                design.label(),
                vars.join(" or ")
            ))
        }
    };
    match design {
        Design::Postgres => need(&["CROSSDB_PG_PORT", "CROSSDB_PG_TCP"])?,
        Design::SqlServerDisk | Design::SqlServerInMemory => {
            need(&["CROSSDB_MSSQL_SA_PASSWORD_FILE"])?
        }
        Design::DuckDb => need(&["CROSSDB_DUCKDB_LIB"])?,
        _ => return Ok(()),
    }
    pcore_cpus().map(|_| ()).map_err(|e| e.to_string())
}

/// The table every product uses (YCSB's default table name, `CoreWorkload.TABLENAME_PROPERTY_DEFAULT`).
const TABLE: &str = "usertable";
/// The SQL Server database the spike creates.
const MSSQL_DB: &str = "crossdb_mvcc";

/// One connection's operations.
trait Session: Send {
    /// Reads every field of `key` into `out`.
    fn read(&mut self, key: u64, out: &mut [u8]) -> Result<(), OpError>;
    fn update(&mut self, key: u64, field: usize, value: &[u8]) -> Result<(), OpError>;
    /// Opens the long reader's transaction and takes its snapshot with a first read.
    fn begin_snapshot(&mut self, out: &mut [u8]) -> io::Result<()>;
    fn end_snapshot(&mut self) -> io::Result<()>;
}

/// A rival product with one session per worker, set up fresh for one run.
pub struct Rival {
    schema: Schema,
    sessions: Vec<Mutex<Box<dyn Session>>>,
    /// The long reader's worker index, when the cell has one.
    reader: Option<usize>,
    /// Keeps an in-process database open for the sessions.
    _db: Option<duckdb::Database>,
    /// SQL Server: the process affinity was set for this run and is reset to `AUTO` when the run ends.
    reset_affinity: bool,
}

impl Drop for Rival {
    fn drop(&mut self) {
        if self.reset_affinity {
            reset_mssql_affinity();
        }
    }
}

impl Rival {
    /// Creates and loads the table and opens `writers` sessions plus one for the long reader. `_cores` are the
    /// driver's pinned CPUs; the products' own processes go to [`pcore_cpus`].
    pub fn open(
        design: Design,
        schema: Schema,
        writers: usize,
        _cores: &[usize],
    ) -> io::Result<Rival> {
        let cpus = pcore_cpus()?;
        let n = writers + 1;
        let (sessions, db): (Vec<Box<dyn Session>>, _) = match design {
            Design::Postgres => (postgres(&schema, n, &cpus)?, None),
            Design::SqlServerDisk | Design::SqlServerInMemory => {
                let in_memory = design == Design::SqlServerInMemory;
                match sqlserver(&schema, n, &cpus, in_memory) {
                    Ok(s) => (s, None),
                    Err(e) => {
                        // The affinity may already be set; don't leave it behind.
                        reset_mssql_affinity();
                        return Err(e);
                    }
                }
            }
            Design::DuckDb => {
                let (s, db) = duck(&schema, n)?;
                (s, Some(db))
            }
            d => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} is not a rival", d.label()),
                ));
            }
        };
        Ok(Rival {
            schema,
            sessions: sessions.into_iter().map(Mutex::new).collect(),
            reader: Some(writers),
            _db: db,
            reset_affinity: matches!(design, Design::SqlServerDisk | Design::SqlServerInMemory),
        })
    }

    fn session(&self, w: usize) -> std::sync::MutexGuard<'_, Box<dyn Session>> {
        // Each worker uses only its own session, so the lock is never contended.
        self.sessions[w]
            .lock()
            .expect("a session lock is never poisoned")
    }
}

impl Driven for Rival {
    /// The worker index.
    type Txn = usize;

    fn schema(&self) -> &Schema {
        &self.schema
    }

    fn begin(&self, worker: usize) -> io::Result<usize> {
        if self.reader == Some(worker) {
            let mut buf = vec![0u8; self.schema.row_len()];
            self.session(worker).begin_snapshot(&mut buf)?;
        }
        Ok(worker)
    }

    fn read(&self, w: &mut usize, row: u64, out: &mut [u8]) -> Result<(), OpError> {
        self.session(*w).read(row, out)
    }

    fn update(&self, w: &mut usize, row: u64, field: usize, value: &[u8]) -> Result<(), OpError> {
        self.session(*w).update(row, field, value)
    }

    fn commit(&self, w: usize) -> io::Result<()> {
        if self.reader == Some(w) {
            self.session(w).end_snapshot()?;
        }
        Ok(())
    }

    /// The failed statement was rolled back by the product; nothing is left open.
    fn abort(&self, _w: usize) -> io::Result<()> {
        Ok(())
    }

    fn version_bytes(&self) -> Option<u64> {
        None
    }
}

/// `field0 <type> NOT NULL, ..., field9 <type> NOT NULL`.
fn field_columns(schema: &Schema, ty: &str) -> String {
    (0..schema.fields)
        .map(|f| format!("field{f} {ty} NOT NULL"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn field_list(schema: &Schema) -> String {
    (0..schema.fields)
        .map(|f| format!("field{f}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn fatal(e: impl Into<io::Error>) -> OpError {
    OpError::Fatal(e.into())
}

fn wrong_row(what: &str) -> OpError {
    OpError::Fatal(io::Error::new(io::ErrorKind::InvalidData, what.to_string()))
}

// ---------------------------------------------------------------------------------------------------------------
// PostgreSQL

fn pg_target() -> io::Result<pg::Target> {
    match (
        std::env::var("CROSSDB_PG_SOCKET_DIR"),
        std::env::var("CROSSDB_PG_PORT"),
    ) {
        (Ok(dir), Ok(port)) => Ok(pg::Target::Unix {
            dir: dir.into(),
            port: port
                .parse()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?,
        }),
        _ => std::env::var("CROSSDB_PG_TCP")
            .map(pg::Target::Tcp)
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "set CROSSDB_PG_SOCKET_DIR and CROSSDB_PG_PORT, or CROSSDB_PG_TCP",
                )
            }),
    }
}

/// PostgreSQL's `bigint` and `bytea` type OIDs (`pg_type.dat`: `int8` 20, `bytea` 17).
const INT8: u32 = 20;
const BYTEA: u32 = 17;

fn postgres(schema: &Schema, n: usize, cpus: &[usize]) -> io::Result<Vec<Box<dyn Session>>> {
    let target = pg_target()?;
    let mut admin = pg::Pg::connect(&target, "postgres", "postgres")?;
    eprintln!("postgresql: transport {}", admin.transport());
    admin.simple(&format!(
        "DROP TABLE IF EXISTS {TABLE}; CREATE UNLOGGED TABLE {TABLE} (k bigint NOT NULL, {})",
        field_columns(schema, "bytea")
    ))?;
    let mut row = 0u64;
    let mut fields = vec![vec![0u8; schema.field_len]; schema.fields];
    admin.copy_in(&format!("{TABLE} (k, {})", field_list(schema)), |b| {
        if row == schema.rows {
            return false;
        }
        for (f, v) in fields.iter_mut().enumerate() {
            v.fill(initial_byte(row, f));
        }
        let key = (row as i64).to_be_bytes();
        let mut cols: Vec<Option<&[u8]>> = Vec::with_capacity(schema.fields + 1);
        cols.push(Some(&key));
        cols.extend(fields.iter().map(|v| Some(&v[..])));
        pg::copy_row(b, &cols);
        row += 1;
        row < schema.rows
    })?;
    // As pgbench's initialisation: the primary key after the load, then VACUUM ANALYZE (PostgreSQL documentation,
    // pgbench, `--init-steps`).
    // A multi-statement simple query is one implicit transaction, which VACUUM refuses: two queries.
    admin.simple(&format!("ALTER TABLE {TABLE} ADD PRIMARY KEY (k)"))?;
    admin.simple(&format!("VACUUM ANALYZE {TABLE}"))?;
    let mut out: Vec<Box<dyn Session>> = Vec::with_capacity(n);
    for _ in 0..n {
        let mut c = pg::Pg::connect(&target, "postgres", "postgres")?;
        c.simple(
            "SET synchronous_commit = off; \
             SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        )?;
        c.prepare(
            "r",
            &format!("SELECT {} FROM {TABLE} WHERE k = $1", field_list(schema)),
            &[INT8],
        )?;
        for f in 0..schema.fields {
            c.prepare(
                &format!("u{f}"),
                &format!("UPDATE {TABLE} SET field{f} = $2 WHERE k = $1"),
                &[INT8, BYTEA],
            )?;
        }
        let mut pid = String::new();
        c.simple_rows("SELECT pg_backend_pid()", |r| {
            pid = String::from_utf8_lossy(r.columns().next().flatten().unwrap_or_default())
                .into_owned()
        })?;
        let pid: u32 = pid
            .parse()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        process::set_affinity(pid, cpus)?;
        out.push(Box::new(PgSession {
            c,
            field_len: schema.field_len,
            names: (0..schema.fields).map(|f| format!("u{f}")).collect(),
        }));
    }
    Ok(out)
}

struct PgSession {
    c: pg::Pg,
    field_len: usize,
    names: Vec<String>,
}

fn pg_op(e: pg::Error) -> OpError {
    match e {
        pg::Error::Server(s) if s.is_retryable() => OpError::Conflict,
        e => fatal(e),
    }
}

impl Session for PgSession {
    fn read(&mut self, key: u64, out: &mut [u8]) -> Result<(), OpError> {
        let mut rows = 0;
        let mut bad = false;
        let len = self.field_len;
        self.c
            .execute("r", &[Some(&(key as i64).to_be_bytes())], |r| {
                rows += 1;
                for (f, v) in r.columns().enumerate() {
                    match v {
                        Some(v) if v.len() == len => out[f * len..(f + 1) * len].copy_from_slice(v),
                        _ => bad = true,
                    }
                }
            })
            .map_err(pg_op)?;
        if rows != 1 || bad {
            return Err(wrong_row("postgresql: a read did not return one full row"));
        }
        Ok(())
    }

    fn update(&mut self, key: u64, field: usize, value: &[u8]) -> Result<(), OpError> {
        self.c
            .execute(
                &self.names[field],
                &[Some(&(key as i64).to_be_bytes()), Some(value)],
                |_| {},
            )
            .map_err(pg_op)
    }

    fn begin_snapshot(&mut self, out: &mut [u8]) -> io::Result<()> {
        self.c
            .simple("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")?;
        self.read(0, out).map_err(OpError::into_io)
    }

    fn end_snapshot(&mut self) -> io::Result<()> {
        Ok(self.c.simple("COMMIT")?)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// SQL Server

/// Resets SQL Server's process affinity to `AUTO` (user decision 2026-12-09: the server is not left pinned after
/// the suite's SQL Server cells). A failure is reported, not raised, because it runs on cleanup paths.
fn reset_mssql_affinity() {
    let reset = mssql_connect("master").and_then(|mut c| {
        c.batch("ALTER SERVER CONFIGURATION SET PROCESS AFFINITY CPU = AUTO")?;
        Ok(())
    });
    if let Err(e) = reset {
        eprintln!("sql server: resetting the process affinity to AUTO failed: {e}");
    }
}

fn mssql_connect(database: &str) -> io::Result<tds::Tds> {
    let addr = std::env::var("CROSSDB_MSSQL_ADDR").unwrap_or_else(|_| "127.0.0.1:1433".to_string());
    let file = std::env::var("CROSSDB_MSSQL_SA_PASSWORD_FILE").map_err(|_| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "set CROSSDB_MSSQL_SA_PASSWORD_FILE",
        )
    })?;
    let password = std::fs::read_to_string(&file)?;
    let login = tds::Login {
        user: "sa",
        password: password.trim(),
        database,
        app: "crossdb-bench mvcc",
        // Q2: no TLS; the client fails if the server requires encryption.
        encryption: tds::Encryption::NotSupported,
        packet_size: tds::DEFAULT_PACKET_SIZE,
    };
    Ok(tds::Tds::connect(&addr, &login)?)
}

fn sqlserver(
    schema: &Schema,
    n: usize,
    cpus: &[usize],
    in_memory: bool,
) -> io::Result<Vec<Box<dyn Session>>> {
    let mut admin = mssql_connect("master")?;
    admin.batch(&format!(
        "IF DB_ID('{MSSQL_DB}') IS NULL CREATE DATABASE {MSSQL_DB}"
    ))?;
    admin.batch(&format!(
        "ALTER DATABASE {MSSQL_DB} SET ALLOW_SNAPSHOT_ISOLATION ON; \
         ALTER DATABASE {MSSQL_DB} SET DELAYED_DURABILITY = FORCED; \
         ALTER DATABASE {MSSQL_DB} SET MEMORY_OPTIMIZED_ELEVATE_TO_SNAPSHOT = ON"
    ))?;
    // Q9: the whole SQL Server process on the P-cores' logical CPUs. The setting persists in the server's
    // configuration, so `Rival`'s drop resets it to AUTO when the run ends.
    let list: Vec<String> = cpus.iter().map(usize::to_string).collect();
    admin.batch(&format!(
        "ALTER SERVER CONFIGURATION SET PROCESS AFFINITY CPU = {}",
        list.join(", ")
    ))?;
    let mut db = mssql_connect(MSSQL_DB)?;
    // In-Memory OLTP needs a memory-optimized filegroup with one container (Microsoft Learn, "The memory
    // optimized filegroup"), here under the instance's default data path.
    db.batch(&format!(
        "IF NOT EXISTS (SELECT 1 FROM sys.filegroups WHERE type = 'FX') \
         BEGIN \
           ALTER DATABASE {MSSQL_DB} ADD FILEGROUP {MSSQL_DB}_mod CONTAINS MEMORY_OPTIMIZED_DATA; \
           DECLARE @p nvarchar(4000) = CAST(SERVERPROPERTY('InstanceDefaultDataPath') AS nvarchar(4000)) \
             + N'{MSSQL_DB}_mod'; \
           EXEC (N'ALTER DATABASE {MSSQL_DB} ADD FILE (NAME = ''{MSSQL_DB}_mod'', FILENAME = ''' + @p \
             + N''') TO FILEGROUP {MSSQL_DB}_mod'); \
         END"
    ))?;
    let updates: Vec<String> = (0..schema.fields)
        .map(|f| format!("ycsb_update{f}"))
        .collect();
    let mut drops = String::from("DROP PROCEDURE IF EXISTS dbo.ycsb_read; ");
    for u in &updates {
        drops.push_str(&format!("DROP PROCEDURE IF EXISTS dbo.{u}; "));
    }
    drops.push_str(&format!("DROP TABLE IF EXISTS dbo.{TABLE};"));
    db.batch(&drops)?;
    let fields = field_columns(schema, &format!("binary({})", schema.field_len));
    if in_memory {
        let buckets = (2 * schema.rows).next_power_of_two();
        db.batch(&format!(
            "CREATE TABLE dbo.{TABLE} (k bigint NOT NULL PRIMARY KEY NONCLUSTERED HASH WITH (BUCKET_COUNT = \
             {buckets}), {fields}) WITH (MEMORY_OPTIMIZED = ON, DURABILITY = SCHEMA_ONLY)"
        ))?;
    } else {
        db.batch(&format!(
            "CREATE TABLE dbo.{TABLE} (k bigint NOT NULL PRIMARY KEY CLUSTERED, {fields})"
        ))?;
    }
    let mut columns: Vec<(String, String)> = vec![("k".into(), "bigint".into())];
    for f in 0..schema.fields {
        columns.push((format!("field{f}"), format!("binary({})", schema.field_len)));
    }
    let columns: Vec<(&str, &str)> = columns
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let mut row = 0u64;
    let mut value = vec![0u8; schema.field_len];
    let loaded = db.bulk_load(&format!("dbo.{TABLE}"), &columns, |r| {
        r.int(row as i64)?;
        for f in 0..schema.fields {
            value.fill(initial_byte(row, f));
            r.bytes(&value)?;
        }
        row += 1;
        Ok(row < schema.rows)
    })?;
    if loaded != schema.rows {
        return Err(io::Error::other(format!(
            "sql server loaded {loaded} of {} rows",
            schema.rows
        )));
    }
    let list = field_list(schema);
    let binary = format!("binary({})", schema.field_len);
    if in_memory {
        // Natively compiled procedures (Microsoft Learn, "Creating Natively Compiled Stored Procedures"): an atomic
        // block at SNAPSHOT isolation each.
        db.batch(&format!(
            "CREATE PROCEDURE dbo.ycsb_read @k bigint WITH NATIVE_COMPILATION, SCHEMABINDING AS \
             BEGIN ATOMIC WITH (TRANSACTION ISOLATION LEVEL = SNAPSHOT, LANGUAGE = N'us_english') \
             SELECT {list} FROM dbo.{TABLE} WHERE k = @k; END"
        ))?;
        for (f, u) in updates.iter().enumerate() {
            db.batch(&format!(
                "CREATE PROCEDURE dbo.{u} @k bigint, @v {binary} WITH NATIVE_COMPILATION, SCHEMABINDING AS \
                 BEGIN ATOMIC WITH (TRANSACTION ISOLATION LEVEL = SNAPSHOT, LANGUAGE = N'us_english') \
                 UPDATE dbo.{TABLE} SET field{f} = @v WHERE k = @k; END"
            ))?;
        }
    }
    drop(admin);
    let mut out: Vec<Box<dyn Session>> = Vec::with_capacity(n);
    for _ in 0..n {
        let mut c = mssql_connect(MSSQL_DB)?;
        let s = if in_memory {
            MsSession {
                c,
                field_len: schema.field_len,
                kind: MsKind::InMemory {
                    updates: updates.clone(),
                },
            }
        } else {
            c.batch("SET TRANSACTION ISOLATION LEVEL SNAPSHOT")?;
            let read = c.prepare(
                "@k bigint",
                &format!("SELECT {list} FROM dbo.{TABLE} WHERE k = @k"),
            )?;
            let mut upd = Vec::with_capacity(schema.fields);
            for f in 0..schema.fields {
                upd.push(c.prepare(
                    &format!("@k bigint, @v {binary}"),
                    &format!("UPDATE dbo.{TABLE} SET field{f} = @v WHERE k = @k"),
                )?);
            }
            MsSession {
                c,
                field_len: schema.field_len,
                kind: MsKind::Disk { read, updates: upd },
            }
        };
        out.push(Box::new(s));
    }
    Ok(out)
}

enum MsKind {
    Disk { read: i32, updates: Vec<i32> },
    InMemory { updates: Vec<String> },
}

struct MsSession {
    c: tds::Tds,
    field_len: usize,
    kind: MsKind,
}

fn ms_op(e: tds::Error) -> OpError {
    match e {
        tds::Error::Server(s) if s.is_retryable() => OpError::Conflict,
        e => fatal(e),
    }
}

impl Session for MsSession {
    fn read(&mut self, key: u64, out: &mut [u8]) -> Result<(), OpError> {
        let mut rows = 0;
        let mut bad = false;
        let len = self.field_len;
        let mut on_row = |r: &tds::Row<'_>| {
            rows += 1;
            for f in 0..r.len() {
                match r.get(f) {
                    Some(v) if v.len() == len => out[f * len..(f + 1) * len].copy_from_slice(v),
                    _ => bad = true,
                }
            }
        };
        let k = tds::Param::BigInt(Some(key as i64));
        match &self.kind {
            MsKind::Disk { read, .. } => self.c.execute(*read, &[k], &mut on_row),
            MsKind::InMemory { .. } => {
                self.c
                    .rpc(tds::Proc::Name("dbo.ycsb_read"), &[k], &mut on_row)
            }
        }
        .map_err(ms_op)?;
        if rows != 1 || bad {
            return Err(wrong_row("sql server: a read did not return one full row"));
        }
        Ok(())
    }

    fn update(&mut self, key: u64, field: usize, value: &[u8]) -> Result<(), OpError> {
        let params = [
            tds::Param::BigInt(Some(key as i64)),
            tds::Param::VarBinary(Some(value)),
        ];
        let out = match &self.kind {
            MsKind::Disk { updates, .. } => self.c.execute(updates[field], &params, |_| {}),
            MsKind::InMemory { updates } => {
                let name = format!("dbo.{}", updates[field]);
                self.c.rpc(tds::Proc::Name(&name), &params, |_| {})
            }
        }
        .map_err(ms_op)?;
        if out.rows != Some(1) {
            return Err(wrong_row("sql server: an update did not change one row"));
        }
        Ok(())
    }

    fn begin_snapshot(&mut self, out: &mut [u8]) -> io::Result<()> {
        // Disk tables: the session is at SNAPSHOT. Memory-optimized tables: the database elevates an explicit
        // transaction's access to SNAPSHOT (MEMORY_OPTIMIZED_ELEVATE_TO_SNAPSHOT), and the procedure's atomic block
        // runs inside it.
        self.c.batch("BEGIN TRANSACTION")?;
        self.read(0, out).map_err(OpError::into_io)
    }

    fn end_snapshot(&mut self) -> io::Result<()> {
        self.c.batch("COMMIT")?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------------------------
// DuckDB

fn duck(schema: &Schema, n: usize) -> io::Result<(Vec<Box<dyn Session>>, duckdb::Database)> {
    let lib = duckdb::Library::from_env()?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "set CROSSDB_DUCKDB_LIB"))?;
    eprintln!("duckdb: {}", lib.version());
    let db = lib.open_in_memory()?;
    let mut admin = db.connect()?;
    admin.query("SET threads = 1")?;
    admin.query(&format!(
        "CREATE TABLE {TABLE} (k BIGINT PRIMARY KEY, {})",
        field_columns(schema, "BLOB")
    ))?;
    {
        let mut a = admin.appender(TABLE)?;
        let mut value = vec![0u8; schema.field_len];
        for row in 0..schema.rows {
            a.append_i64(row as i64)?;
            for f in 0..schema.fields {
                value.fill(initial_byte(row, f));
                a.append_blob(&value)?;
            }
            a.end_row()?;
        }
        a.close()?;
    }
    let list = field_list(schema);
    let mut out: Vec<Box<dyn Session>> = Vec::with_capacity(n);
    for _ in 0..n {
        let mut c = db.connect()?;
        let read = c.prepare(&format!("SELECT {list} FROM {TABLE} WHERE k = $1"))?;
        let mut updates = Vec::with_capacity(schema.fields);
        for f in 0..schema.fields {
            updates.push(c.prepare(&format!("UPDATE {TABLE} SET field{f} = $2 WHERE k = $1"))?);
        }
        out.push(Box::new(DuckSession {
            c,
            read,
            updates,
            field_len: schema.field_len,
        }));
    }
    Ok((out, db))
}

struct DuckSession {
    // Field order is drop order: the statements before their connection.
    read: duckdb::Statement,
    updates: Vec<duckdb::Statement>,
    c: duckdb::Connection,
    field_len: usize,
}

fn duck_op(e: duckdb::Error) -> OpError {
    if e.is_retryable() {
        OpError::Conflict
    } else {
        fatal(e)
    }
}

impl Session for DuckSession {
    fn read(&mut self, key: u64, out: &mut [u8]) -> Result<(), OpError> {
        let mut rows = 0;
        let mut bad = false;
        let len = self.field_len;
        self.read.bind_i64(1, key as i64).map_err(duck_op)?;
        self.read
            .execute(|r| {
                rows += 1;
                for f in 0..r.len() {
                    match r.bytes(f) {
                        Some(v) if v.len() == len => out[f * len..(f + 1) * len].copy_from_slice(v),
                        _ => bad = true,
                    }
                }
            })
            .map_err(duck_op)?;
        if rows != 1 || bad {
            return Err(wrong_row("duckdb: a read did not return one full row"));
        }
        Ok(())
    }

    fn update(&mut self, key: u64, field: usize, value: &[u8]) -> Result<(), OpError> {
        let s = &mut self.updates[field];
        s.bind_i64(1, key as i64).map_err(duck_op)?;
        s.bind_blob(2, value).map_err(duck_op)?;
        let n = s.execute(|_| {}).map_err(duck_op)?;
        if n != 1 {
            return Err(wrong_row("duckdb: an update did not change one row"));
        }
        Ok(())
    }

    fn begin_snapshot(&mut self, out: &mut [u8]) -> io::Result<()> {
        self.c.query("BEGIN TRANSACTION")?;
        self.read(0, out).map_err(OpError::into_io)
    }

    fn end_snapshot(&mut self) -> io::Result<()> {
        self.c.query("COMMIT")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_and_lists() {
        let s = Schema {
            rows: 3,
            fields: 2,
            field_len: 100,
        };
        assert_eq!(
            field_columns(&s, "bytea"),
            "field0 bytea NOT NULL, field1 bytea NOT NULL"
        );
        assert_eq!(field_list(&s), "field0, field1");
    }

    #[test]
    #[cfg(not(windows))]
    fn sql_server_is_refused_off_windows() {
        for d in [Design::SqlServerDisk, Design::SqlServerInMemory] {
            assert!(available(d).unwrap_err().contains("Windows only"));
        }
    }

    #[test]
    fn bucket_counts_round_up_to_a_power_of_two() {
        assert_eq!((2 * 10_000_000u64).next_power_of_two(), 1 << 25);
        assert_eq!((2 * 1_000_000u64).next_power_of_two(), 1 << 21);
    }

    /// Runs one short YCSB A cell against every rival that is configured (see the module documentation), with
    /// `CROSSDB_PCORES` (two CPUs) and `CROSSDB_PCORE_CPUS` set. A plumbing check, not a measurement.
    #[test]
    #[ignore = "needs the rival products and the P-core variables; runs real threads for about a second each"]
    fn a_short_cell_on_every_configured_rival() {
        use crate::harness::driver::MacroRun;
        let mut ran = 0;
        for design in Design::RIVALS {
            if let Err(why) = available(design) {
                eprintln!("skipped: {why}");
                continue;
            }
            let mut c = crate::mvcc::Cell {
                design,
                records: 10_000,
                writers: 1,
                long_reader: true,
                runs: 1,
                warmup: std::time::Duration::from_millis(200),
                duration: std::time::Duration::from_millis(300),
            };
            let out = c.run_all("mvcc", 1, 0.0, None, None).unwrap();
            assert!(out[0].refused.is_none(), "{:?}", out[0].refused);
            assert!(!out[0].samples.is_empty(), "{}", c.name());
            assert_eq!(out.len(), 2, "throughput and the old-snapshot read");
            ran += 1;
        }
        // The nightly's timing-tests step runs every ignored test; a leg with no rival configured passes.
        if ran == 0 {
            eprintln!("no rival is configured: nothing ran");
        }
    }
}
