//! JAM-1057 decision 9: constructs whose ticket is not built yet are refused with `CQ-EXEC-0006`; the steps built
//! in this ticket (decisions 25ci to 25co) run through the C ABI.

use std::path::{Path, PathBuf};

use crossdb::abi::*;
use crossdb::exports::*;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("crossdb-ffi-1-1-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn text(ptr: *const u8, len: u64) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: the library guarantees `len` readable bytes at `ptr` until the next call on the handle.
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(ptr, len as usize) }).into_owned()
}

/// Opens `dir` with options of `size` bytes, built for `1.minor`.
fn open_sized(
    dir: &Path,
    size: u32,
    minor: u16,
    edit: impl Fn(&mut crossdb_open_options),
) -> (i32, *mut crossdb_db) {
    let path = dir.to_string_lossy().into_owned();
    let mut o = crossdb_open_options::zeroed();
    o.size = size;
    o.abi_major = 1;
    o.abi_minor = minor;
    edit(&mut o);
    let mut db = std::ptr::null_mut();
    // SAFETY: the path, the options (at least `size` bytes: the struct is 32) and `db` are live for the call.
    let s = unsafe { crossdb_open(path.as_ptr(), path.len() as u64, &o, &mut db) };
    (s, db)
}

fn close(db: *mut crossdb_db) {
    // SAFETY: `db` is live and not used again.
    assert_eq!(unsafe { crossdb_close(db) }, CROSSDB_OK);
}

fn connect(db: *mut crossdb_db) -> *mut crossdb_conn {
    let mut c = std::ptr::null_mut();
    // SAFETY: `db` is live and `c` writable.
    assert_eq!(unsafe { crossdb_connect(db, &mut c) }, CROSSDB_OK);
    c
}

fn disconnect(c: *mut crossdb_conn) {
    // SAFETY: `c` is live and not used again.
    assert_eq!(unsafe { crossdb_disconnect(c) }, CROSSDB_OK);
}

/// Prepares CrossQL `q`: the statement, or the status.
fn prepare(c: *mut crossdb_conn, q: &str) -> Result<*mut crossdb_stmt, i32> {
    let mut s = std::ptr::null_mut();
    let (text, len) = (q.as_ptr(), q.len() as u64);
    // SAFETY: `c` is live, the text is live for the call and `s` writable.
    let st = unsafe { crossdb_prepare(c, CROSSDB_LANG_CROSSQL, text, len, &mut s) };
    if st == CROSSDB_OK { Ok(s) } else { Err(st) }
}

fn execute(s: *mut crossdb_stmt) -> i32 {
    // SAFETY: `s` is live; null options are allowed.
    unsafe { crossdb_execute(s, std::ptr::null()) }
}

fn finalize(s: *mut crossdb_stmt) {
    // SAFETY: `s` is live and not used again.
    assert_eq!(unsafe { crossdb_finalize(s) }, CROSSDB_OK);
}

fn run(c: *mut crossdb_conn, q: &str) {
    let s = prepare(c, q).unwrap_or_else(|st| panic!("prepare {q}: {st}"));
    assert_eq!(execute(s), CROSSDB_OK, "execute {q}");
    finalize(s);
}

/// The connection's error record read with a struct of `size` bytes, the rest of a 160-byte buffer filled with 0xAB.
fn conn_error_sized(c: *mut crossdb_conn, size: u32) -> (crossdb_error_info, Vec<u8>) {
    let mut buf = vec![0xABu8; 160];
    buf[..4].copy_from_slice(&size.to_ne_bytes());
    let mut info = crossdb_error_info::zeroed();
    // SAFETY: `buf` has 160 writable bytes, more than `size` (at most 136).
    let st = unsafe { crossdb_conn_error(c, buf.as_mut_ptr().cast()) };
    assert_eq!(st, CROSSDB_OK);
    let n = (size as usize).min(size_of::<crossdb_error_info>());
    // SAFETY: `info` has `size_of::<crossdb_error_info>() >= n` writable bytes; `buf` has `n` readable ones.
    unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), (&raw mut info).cast::<u8>(), n) };
    (info, buf)
}

fn crossql_error(c: *mut crossdb_conn) -> (String, String, u32, u32, String) {
    let (i, _) = conn_error_sized(c, 136);
    (
        text(i.crossql_code, i.crossql_code_len),
        text(i.message, i.message_len),
        i.span_start_column,
        i.pipe_step,
        text(i.pipe_step_keyword, i.pipe_step_keyword_len),
    )
}

/// Executes `q`: CROSSDB_OK, or the failing status.
fn exec_status(c: *mut crossdb_conn, q: &str) -> i32 {
    let s = prepare(c, q).unwrap_or_else(|st| panic!("{q}: prepare {st}"));
    let st = execute(s);
    if st == CROSSDB_OK {
        finalize(s);
        return st;
    }
    // The error stays on the connection after finalize only until the next call, so read it first.
    st
}

fn changes(c: *mut crossdb_conn, q: &str) -> u64 {
    let s = prepare(c, q).unwrap();
    assert_eq!(execute(s), CROSSDB_OK, "{q}");
    let mut n = 0u64;
    // SAFETY: `s` is live and `n` writable.
    let st = unsafe { crossdb_changes(s, &mut n) };
    assert_eq!(st, CROSSDB_OK);
    finalize(s);
    n
}

const SETUP: &[&str] = &[
    "SET SESSION SCAN POLICY ALLOW",
    "CREATE TABLE customers (id TEXT PRIMARY KEY, name TEXT NOT NULL)",
    "CREATE TABLE warehouses (id TEXT PRIMARY KEY, city TEXT NOT NULL)",
    "CREATE TABLE ships_to (id BIGINT PRIMARY KEY, customer_id TEXT NOT NULL REFERENCES customers (id), \
     warehouse_id TEXT NOT NULL REFERENCES warehouses (id))",
    "CREATE INDEX ships_to_customer ON ships_to (customer_id)",
    "CREATE INDEX ships_to_warehouse ON ships_to (warehouse_id)",
    "CREATE PROPERTY GRAPH supply NODE TABLES (customers KEY (id) LABEL Customer PROPERTIES (id, name), \
     warehouses KEY (id) LABEL Warehouse PROPERTIES (id, city)) EDGE TABLES (ships_to KEY (id) \
     SOURCE KEY (customer_id) REFERENCES customers (id) DESTINATION KEY (warehouse_id) REFERENCES warehouses (id) \
     LABEL SHIPS_TO)",
    "CREATE TABLE o (id BIGINT PRIMARY KEY, status TEXT NOT NULL, total DECIMAL(10,2) NOT NULL, tags INT32 ARRAY)",
    "VALUES (1, 'late', 1.00, [1, 2]), (2, 'open', 2.00, [3]) |> INSERT INTO o",
];

/// Decision 9: a construct whose ticket isn't built yet is refused with CQ-EXEC-0006 at its span and pipe step,
/// before anything runs; plain EXPLAIN still plans it.
#[cfg(feature = "mem-rows")]
#[test]
fn unbuilt_constructs_are_refused_at_their_span() {
    let dir = scratch("unbuilt");
    let (s, db) = open_sized(&dir, 32, 1, |_| {});
    assert_eq!(s, CROSSDB_OK);
    let c = connect(db);
    for q in SETUP {
        run(c, q);
    }
    let cases: &[(&str, &str, u32, u32, &str)] = &[
        (
            "FROM o |> WHERE id > 0 |> PIVOT (SUM(total) AS spent FOR status IN ('late' AS late)) AS p",
            "not yet supported: PIVOT (planned in DB 86)",
            27,
            2,
            "PIVOT",
        ),
        (
            "FROM o |> TABLESAMPLE SYSTEM (10 PERCENT)",
            "not yet supported: TABLESAMPLE (planned in DB 86)",
            11,
            1,
            "TABLESAMPLE",
        ),
    ];
    for (q, message, column, step, keyword) in cases {
        assert_ne!(exec_status(c, q), CROSSDB_OK, "{q}");
        let (code, msg, col, st, kw) = crossql_error(c);
        assert_eq!(code, "CQ-EXEC-0006", "{q}");
        assert_eq!(&msg, message, "{q}");
        assert_eq!((col, st, kw.as_str()), (*column, *step, *keyword), "{q}");
    }
    // Plain EXPLAIN plans it; EXPLAIN ANALYZE runs it, so it is refused.
    assert_eq!(
        exec_status(c, "EXPLAIN FROM o |> TABLESAMPLE SYSTEM (10 PERCENT)"),
        CROSSDB_OK
    );
    assert_ne!(
        exec_status(
            c,
            "EXPLAIN ANALYZE FROM o |> TABLESAMPLE SYSTEM (10 PERCENT)"
        ),
        CROSSDB_OK
    );
    assert_eq!(crossql_error(c).0, "CQ-EXEC-0006");
    // DB 18 built the graph reads, so MATCH, FOLLOW and REACH run.
    for q in [
        "MATCH ON supply NODE c IS Customer |> SELECT c",
        "MATCH ON supply NODE c IS Customer |> FOLLOW OUT SHIPS_TO TO w |> SELECT c, w",
        "MATCH ON supply NODE c IS Customer |> REACH OUT SHIPS_TO 1 TO 2 TIMES TO w |> SELECT c, w",
        // And the graph writes (decision 25dn).
        "ADD NODE ON supply c IS Customer WITH (id = 'C-99', name = 'Cog')",
        "MATCH ON supply NODE c IS Customer WHERE c.id = 'C-99' |> CHANGE c SET name = 'Cogs'",
        "MATCH ON supply NODE c IS Customer WHERE c.id = 'C-99' |> REMOVE NODE c",
    ] {
        assert_eq!(exec_status(c, q), CROSSDB_OK, "{q}");
    }
    disconnect(c);
    close(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Decisions 25ci, 25cj and 25cm: UNNEST, RECURSIVE UNION, ASSERT, IF and TRUNCATE run through the C ABI.
#[cfg(feature = "mem-rows")]
#[test]
fn the_new_steps_run() {
    let dir = scratch("steps");
    let (s, db) = open_sized(&dir, 32, 1, |_| {});
    assert_eq!(s, CROSSDB_OK);
    let c = connect(db);
    for q in SETUP {
        run(c, q);
    }
    for q in [
        "FROM o |> UNNEST tags AS t WITH ORDINALITY AS n",
        "VALUES (1 AS n) |> RECURSIVE UNION ALL (FROM r |> WHERE n < 3 |> SELECT n + 1 AS n) AS r",
        "FROM o |> ASSERT id > 0, 'ids are positive'",
        "FROM o |> IF TRUE THEN (|> LIMIT 1)",
    ] {
        assert_eq!(exec_status(c, q), CROSSDB_OK, "{q}");
    }
    assert_ne!(
        exec_status(c, "FROM o |> ASSERT id > 1, 'id', id"),
        CROSSDB_OK
    );
    let (code, msg, ..) = crossql_error(c);
    assert_eq!((code.as_str(), msg.as_str()), ("CQ-PIPE-0004", "id 1"));
    assert_eq!(changes(c, "TRUNCATE o"), 2);
    // customers is referenced by ships_to's foreign key (decision 25cl).
    assert!(prepare(c, "TRUNCATE customers").is_err());
    assert_eq!(crossql_error(c).0, "CQ-DML-0012");
    disconnect(c);
    close(db);
    let _ = std::fs::remove_dir_all(&dir);
}
