//! What C ABI 1.1 adds (wiki CrossDB-C-ABI, "Versions"; JAM-1057 decisions 10, 19, 21 and 25cd to 25cf): a 1.0
//! caller still works with its 1.0 struct sizes, the error record names the pipe step and the model, the open options
//! carry the statement memory and workers, and `crossdb_changes` counts the rows a change changed.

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

#[test]
fn the_1_1_structs_have_their_declared_sizes() {
    assert_eq!(size_of::<crossdb_open_options>(), 32);
    assert_eq!(size_of::<crossdb_error_info>(), 136);
    assert_eq!(crossdb_abi_version(), (1 << 16) | 1);
}

#[test]
fn a_1_0_caller_opens_and_reads_errors_with_its_1_0_sizes() {
    let dir = scratch("old");
    let (s, db) = open_sized(&dir, 16, 0, |_| {});
    assert_eq!(s, CROSSDB_OK);
    let c = connect(db);
    assert!(prepare(c, "FROM nowhere").is_err());
    let (info, buf) = conn_error_sized(c, 96);
    assert_eq!(info.size, 96, "size says how many bytes were written");
    assert_eq!(
        text(info.crossql_code, info.crossql_code_len),
        "CQ-NAME-0001"
    );
    assert!(
        buf[96..].iter().all(|b| *b == 0xAB),
        "nothing past a 1.0 struct is written"
    );
    // A size below 1.0's is refused.
    let mut small = crossdb_error_info::zeroed();
    small.size = 95;
    // SAFETY: `small` is writable.
    let st = unsafe { crossdb_conn_error(c, &mut small) };
    assert_eq!(st, CROSSDB_INVALID_ARGUMENT);
    disconnect(c);
    close(db);
    let (s, db) = open_sized(&dir, 15, 0, |_| {});
    assert_eq!(s, CROSSDB_INVALID_ARGUMENT, "options smaller than 1.0's");
    close(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reserved2_must_be_zero_and_the_new_options_are_accepted() {
    let dir = scratch("options");
    let (s, db) = open_sized(&dir, 32, 1, |o| o.reserved2 = 1);
    assert_eq!(s, CROSSDB_INVALID_ARGUMENT);
    close(db);
    let (s, db) = open_sized(&dir, 32, 1, |o| {
        o.statement_memory = 8 << 20;
        o.workers = 2;
    });
    assert_eq!(s, CROSSDB_OK);
    close(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_error_record_names_the_pipe_step_and_the_model() {
    let dir = scratch("step");
    let (s, db) = open_sized(&dir, 32, 1, |_| {});
    assert_eq!(s, CROSSDB_OK);
    let c = connect(db);
    run(c, "CREATE TABLE t (id INT32 PRIMARY KEY, a TEXT)");
    let q = "FROM t\n|> WHERE id > 1\n|> SELECT zz";
    assert!(prepare(c, q).is_err());
    let (info, _) = conn_error_sized(c, 136);
    assert_eq!(info.size, 136);
    assert_eq!(
        text(info.crossql_code, info.crossql_code_len),
        "CQ-PIPE-0002"
    );
    assert_eq!((info.span_start_line, info.span_start_column), (3, 11));
    assert_eq!(info.pipe_step, 2);
    assert_eq!(
        text(info.pipe_step_keyword, info.pipe_step_keyword_len),
        "SELECT"
    );
    assert_eq!(text(info.model, info.model_len), "relational");
    // An error in no step, with a code the catalogue gives no model.
    assert!(prepare(c, "FROM t |> SELECT a COLLATE nope").is_err());
    let (info, _) = conn_error_sized(c, 136);
    assert_eq!(
        text(info.crossql_code, info.crossql_code_len),
        "CQ-COLL-0003"
    );
    assert_eq!(
        (info.pipe_step, text(info.model, info.model_len).as_str()),
        (1, "")
    );
    assert!(prepare(c, "FROM nowhere |> SELECT a").is_err());
    let (info, _) = conn_error_sized(c, 136);
    assert_eq!(info.pipe_step, 0);
    assert_eq!(text(info.pipe_step_keyword, info.pipe_step_keyword_len), "");
    disconnect(c);
    close(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "mem-rows")]
#[test]
fn changes_counts_the_rows_the_last_execute_changed() {
    let dir = scratch("changes");
    let (s, db) = open_sized(&dir, 32, 1, |_| {});
    assert_eq!(s, CROSSDB_OK);
    let c = connect(db);
    run(c, "CREATE TABLE t (id INT32 PRIMARY KEY, a TEXT)");
    let changes = |q: &str| {
        let s = prepare(c, q).unwrap_or_else(|st| panic!("prepare {q}: {st}"));
        let mut n = u64::MAX;
        // SAFETY: `s` is live and `n` writable.
        assert_eq!(unsafe { crossdb_changes(s, &mut n) }, CROSSDB_OK);
        assert_eq!(n, 0, "no rows before the first execute");
        assert_eq!(execute(s), CROSSDB_OK, "execute {q}");
        // SAFETY: as above.
        assert_eq!(unsafe { crossdb_changes(s, &mut n) }, CROSSDB_OK);
        finalize(s);
        n
    };
    assert_eq!(
        changes("VALUES (1, 'a'), (2, 'b'), (3, 'c') |> INSERT INTO t"),
        3
    );
    assert_eq!(changes("FROM t |> WHERE id >= 2 |> UPDATE SET a = 'z'"), 2);
    assert_eq!(changes("FROM t |> WHERE id = 1 |> DELETE |> SELECT id"), 1);
    assert_eq!(changes("FROM t |> WHERE id = 2 |> SELECT a"), 0);
    let s = prepare(c, "FROM t |> WHERE id = 2 |> SELECT a").unwrap();
    // SAFETY: `s` is live; a null out pointer is refused.
    let st = unsafe { crossdb_changes(s, std::ptr::null_mut()) };
    assert_eq!(st, CROSSDB_INVALID_ARGUMENT);
    finalize(s);
    disconnect(c);
    close(db);
    let _ = std::fs::remove_dir_all(&dir);
}
