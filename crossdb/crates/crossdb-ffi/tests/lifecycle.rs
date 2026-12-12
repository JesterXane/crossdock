//! The lifecycle checks a conformance case can't express (wiki CrossDB-C-ABI, "Conformance"): the refused version,
//! `CROSSDB_IN_USE` from a second process, the misuse flag, the wait handle and `panic shared`. They call the
//! exports directly, as a C caller would.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crossdb::abi::*;
use crossdb::exports::*;

const DIR: &str = "CROSSDB_FFI_LIFECYCLE_DIR";

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("crossdb-ffi-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn options(major: u16, minor: u16) -> crossdb_open_options {
    let mut o = crossdb_open_options::zeroed();
    o.size = size_of::<crossdb_open_options>() as u32;
    o.abi_major = major;
    o.abi_minor = minor;
    o
}

/// Opens `dir` as a caller built for `major.minor`; returns the status and the handle `crossdb_open` wrote.
fn open_as(dir: &Path, major: u16, minor: u16) -> (crossdb_status, *mut crossdb_db) {
    let path = dir.to_string_lossy().into_owned();
    let o = options(major, minor);
    let mut db = std::ptr::null_mut();
    // SAFETY: the path, the options and `db` are live for the call.
    let s = unsafe { crossdb_open(path.as_ptr(), path.len() as u64, &o, &mut db) };
    (s, db)
}

fn open(dir: &Path) -> *mut crossdb_db {
    let (s, db) = open_as(dir, CROSSDB_ABI_MAJOR as u16, CROSSDB_ABI_MINOR as u16);
    assert_eq!(s, CROSSDB_OK, "open: {}", db_error(db).2);
    db
}

fn text(ptr: *const u8, len: u64) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: the library guarantees `len` readable bytes at `ptr` until the next call on the handle.
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(ptr, len as usize) }).into_owned()
}

fn info() -> crossdb_error_info {
    let mut i = crossdb_error_info::zeroed();
    i.size = size_of::<crossdb_error_info>() as u32;
    i
}

/// `(status, code, message, fields)` of a database handle's error record.
fn db_error(db: *mut crossdb_db) -> (i32, String, String, Vec<(String, String)>) {
    let mut i = info();
    // SAFETY: `db` is a live handle and `i` is writable.
    assert_eq!(unsafe { crossdb_db_error(db, &mut i) }, CROSSDB_OK);
    let fields = (0..i.field_count as usize)
        .map(|n| {
            // SAFETY: `fields` holds `field_count` entries until the next call on the handle.
            let f = unsafe { &*i.fields.add(n) };
            (text(f.key, f.key_len), text(f.value, f.value_len))
        })
        .collect();
    (
        i.status,
        text(i.code, i.code_len),
        text(i.message, i.message_len),
        fields,
    )
}

/// `(status, code, message)` of a connection's error record.
fn conn_error(conn: *mut crossdb_conn) -> (i32, String, String) {
    let mut i = info();
    // SAFETY: `conn` is a live handle and `i` is writable.
    assert_eq!(unsafe { crossdb_conn_error(conn, &mut i) }, CROSSDB_OK);
    (
        i.status,
        text(i.code, i.code_len),
        text(i.message, i.message_len),
    )
}

fn connect(db: *mut crossdb_db) -> *mut crossdb_conn {
    let mut c = std::ptr::null_mut();
    // SAFETY: `db` is live and `c` writable.
    assert_eq!(unsafe { crossdb_connect(db, &mut c) }, CROSSDB_OK);
    c
}

fn prepare(conn: *mut crossdb_conn, command: &str) -> *mut crossdb_stmt {
    let mut s = std::ptr::null_mut();
    // SAFETY: `conn` is live, the text is live for the call and `s` writable.
    let st = unsafe {
        crossdb_prepare(
            conn,
            CROSSDB_LANG_COMMAND,
            command.as_ptr(),
            command.len() as u64,
            &mut s,
        )
    };
    assert_eq!(st, CROSSDB_OK, "prepare {command}: {:?}", conn_error(conn));
    s
}

fn submit(conn: *mut crossdb_conn, stmt: *mut crossdb_stmt, tag: u64) -> crossdb_status {
    let statements = [stmt];
    let mut sub = crossdb_submission::zeroed();
    sub.size = size_of::<crossdb_submission>() as u32;
    sub.kind = CROSSDB_SUBMIT_STATEMENT;
    sub.tag = tag;
    sub.statements = statements.as_ptr();
    sub.statement_count = 1;
    // SAFETY: `conn` is live and the submission and its statement array are live for the call.
    unsafe { crossdb_submit(conn, &sub) }
}

/// Polls one completion, releases its reply and returns its status.
fn poll_one(conn: *mut crossdb_conn) -> Option<i32> {
    let mut done = crossdb_completion::zeroed();
    done.size = size_of::<crossdb_completion>() as u32;
    let mut n = 0;
    // SAFETY: `conn` is live; one completion fits.
    let status = unsafe { crossdb_poll(conn, &mut done, 1, &mut n) };
    assert_eq!(status, CROSSDB_OK);
    if n == 0 {
        return None;
    }
    // SAFETY: the reply came from the completion and is released once.
    assert_eq!(unsafe { crossdb_reply_release(done.reply) }, CROSSDB_OK);
    Some(done.status)
}

fn disconnect(conn: *mut crossdb_conn) {
    // SAFETY: `conn` is live and freed once.
    assert_eq!(unsafe { crossdb_disconnect(conn) }, CROSSDB_OK);
}

fn close(db: *mut crossdb_db) {
    // SAFETY: `db` is live and freed once.
    assert_eq!(unsafe { crossdb_close(db) }, CROSSDB_OK);
}

#[test]
#[cfg_attr(miri, ignore = "calls the OS: opens a data directory")]
fn another_major_or_a_newer_minor_version_is_refused() {
    let dir = scratch("version");
    for (major, minor) in [(2, 0), (1, 1)] {
        let (s, db) = open_as(&dir, major, minor);
        assert_eq!(s, CROSSDB_VERSION_MISMATCH);
        assert!(!db.is_null(), "a failed open still writes a handle");
        let (status, code, message, _) = db_error(db);
        assert_eq!(
            (status, code.as_str()),
            (CROSSDB_VERSION_MISMATCH, "AbiVersionMismatch")
        );
        assert_eq!(
            message,
            format!("this library is C ABI 1.0; the caller was built for {major}.{minor}")
        );
        let mut c = std::ptr::null_mut();
        // SAFETY: `db` is a live (failed) handle.
        assert_eq!(unsafe { crossdb_connect(db, &mut c) }, CROSSDB_MISUSE);
        close(db);
    }
    // An older minor of the same major is accepted.
    close(open(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The second process of [`a_second_process_gets_in_use_with_the_holder`]: opens the directory and prints what
/// came back.
#[test]
#[ignore = "the child process of the in-use test; it runs it"]
fn child_open() {
    let Ok(dir) = std::env::var(DIR) else { return };
    let (s, db) = open_as(
        Path::new(&dir),
        CROSSDB_ABI_MAJOR as u16,
        CROSSDB_ABI_MINOR as u16,
    );
    let (status, code, message, fields) = db_error(db);
    let pid = fields
        .iter()
        .find(|(k, _)| k == "pid")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    println!("result {s} {status} {code} pid={pid}");
    println!("message {message}");
    close(db);
}

fn run_child(dir: &Path) -> String {
    let o = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "--exact",
            "child_open",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(DIR, dir)
        .output()
        .expect("the child runs");
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
#[cfg_attr(miri, ignore = "calls the OS: opens a data directory")]
fn a_second_process_gets_in_use_with_the_holder() {
    let dir = scratch("in-use");
    let db = open(&dir);
    let out = run_child(&dir);
    let me = std::process::id();
    assert!(
        out.contains(&format!(
            "result {CROSSDB_IN_USE} {CROSSDB_IN_USE} DirectoryInUse pid={me}"
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!("the data directory is in use by PID {me}")),
        "{out}"
    );
    close(db);
    // Once closed, the lock is gone: the second process opens it.
    let out = run_child(&dir);
    assert!(
        out.contains(&format!("result {CROSSDB_OK} {CROSSDB_OK}")),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg_attr(miri, ignore = "calls the OS: opens a data directory")]
fn misuse_is_refused_and_counted() {
    let dir = scratch("misuse");
    let db = open(&dir);
    let conn = connect(db);
    // Close with a connection open.
    // SAFETY: `db` is live.
    assert_eq!(unsafe { crossdb_close(db) }, CROSSDB_MISUSE);
    assert_eq!(db_error(db).1, "AbiMisuse");
    // Fetch before execute.
    let gen_stmt = prepare(conn, "generate 1");
    let mut batch = std::ptr::null_mut();
    // SAFETY: `gen_stmt` is live and `batch` writable.
    let status = unsafe { crossdb_fetch(gen_stmt, &mut batch) };
    assert_eq!(status, CROSSDB_MISUSE);
    // Two threads on one connection: one call holds the connection while it sleeps; the other is refused.
    let sleeper = prepare(conn, "sleep 2000");
    let (c, s) = (conn as usize, sleeper as usize);
    let held = std::thread::spawn(move || {
        // SAFETY: the statement stays live until this thread is joined.
        unsafe { crossdb_execute(s as *mut crossdb_stmt, std::ptr::null()) }
    });
    std::thread::sleep(Duration::from_millis(300));
    let mut other = std::ptr::null_mut();
    let text = "generate 1";
    // SAFETY: `c` is the live connection; the text is live for the call.
    let refused = unsafe {
        crossdb_prepare(
            c as *mut crossdb_conn,
            CROSSDB_LANG_COMMAND,
            text.as_ptr(),
            text.len() as u64,
            &mut other,
        )
    };
    assert_eq!(refused, CROSSDB_MISUSE);
    assert_eq!(held.join().expect("the sleeper"), CROSSDB_OK);
    // Disconnect with a submission whose completion is not polled.
    assert_eq!(submit(conn, sleeper, 7), CROSSDB_OK);
    // SAFETY: `conn` is live.
    assert_eq!(unsafe { crossdb_disconnect(conn) }, CROSSDB_MISUSE);
    // SAFETY: `conn` is live.
    let status = unsafe { crossdb_wait(conn, CROSSDB_WAIT_FOREVER) };
    assert_eq!(status, CROSSDB_OK);
    assert_eq!(poll_one(conn), Some(CROSSDB_OK));
    let line = crossdb::metrics::METRICS.line();
    let misuse: u64 = line
        .split(' ')
        .find_map(|kv| kv.strip_prefix("misuse="))
        .and_then(|v| v.parse().ok())
        .expect("the metrics line has misuse=");
    assert!(misuse >= 4, "{line}");
    disconnect(conn);
    close(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg_attr(miri, ignore = "calls the OS: opens a data directory")]
fn the_wait_handle_is_signalled_while_the_queue_holds_a_completion() {
    let dir = scratch("wait-handle");
    let db = open(&dir);
    let conn = connect(db);
    let mut handle = 0u64;
    // SAFETY: `conn` is live and `handle` writable.
    let status = unsafe { crossdb_wait_handle(conn, &mut handle) };
    assert_eq!(status, CROSSDB_OK);
    assert_ne!(handle, 0);
    let stmt = prepare(conn, "sleep 200");
    assert_eq!(submit(conn, stmt, 1), CROSSDB_OK);
    #[cfg(target_os = "linux")]
    {
        use crossdb_sys::isolation::{POLL_IN, PollEntry, poll};
        let ready = |timeout| {
            let mut e = [PollEntry {
                fd: handle as i32,
                events: POLL_IN,
                revents: 0,
            }];
            poll(&mut e, timeout).expect("poll") == 1
        };
        assert!(!ready(0), "signalled before the completion");
        assert!(ready(10_000), "not signalled after the completion");
        assert_eq!(poll_one(conn), Some(CROSSDB_OK));
        assert!(!ready(0), "still signalled with the queue empty");
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: `conn` is live.
        let status = unsafe { crossdb_wait(conn, CROSSDB_WAIT_FOREVER) };
        assert_eq!(status, CROSSDB_OK);
        assert_eq!(poll_one(conn), Some(CROSSDB_OK));
    }
    // SAFETY: `conn` is live; nothing is queued.
    assert_eq!(unsafe { crossdb_wait(conn, 0) }, CROSSDB_TIMEOUT);
    disconnect(conn);
    close(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg_attr(miri, ignore = "calls the OS: opens a data directory")]
fn a_panic_in_shared_code_poisons_the_database() {
    let dir = scratch("panic-shared");
    let db = open(&dir);
    let (c1, c2) = (connect(db), connect(db));
    let stmt = prepare(c1, "panic shared");
    // SAFETY: `stmt` is live.
    let status = unsafe { crossdb_execute(stmt, std::ptr::null()) };
    assert_eq!(status, CROSSDB_PANIC);
    assert_eq!(conn_error(c1).1, "DatabasePoisoned");
    let mut s = std::ptr::null_mut();
    let text = "generate 1";
    // SAFETY: `c2` is live; the text is live for the call.
    let st = unsafe {
        crossdb_prepare(
            c2,
            CROSSDB_LANG_COMMAND,
            text.as_ptr(),
            text.len() as u64,
            &mut s,
        )
    };
    assert_eq!(st, CROSSDB_POISONED);
    assert_eq!(conn_error(c2).1, "DatabasePoisoned");
    let mut c3 = std::ptr::null_mut();
    // SAFETY: `db` is live.
    assert_eq!(unsafe { crossdb_connect(db, &mut c3) }, CROSSDB_POISONED);
    disconnect(c1);
    disconnect(c2);
    close(db);
    // Reopening runs recovery and works.
    let db = open(&dir);
    let c = connect(db);
    disconnect(c);
    close(db);
    let _ = std::fs::remove_dir_all(&dir);
}
