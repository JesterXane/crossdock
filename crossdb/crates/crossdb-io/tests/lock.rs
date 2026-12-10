//! The data-directory lock (DB 17a, JAM-953), across real processes: a second process is refused and told who holds
//! the directory; the lock is released when the holder exits or is killed; a stale or unreadable holder record never
//! decides anything.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_io::{HolderRecord, LOCK_FILE, Mode, OpenError, Storage, StorageOptions};
use crossdb_sys::events::{Event, RecordingSink};

const CHILD_DIR: &str = "CROSSDB_IO_LOCK_CHILD_DIR";
const CHILD_MODE: &str = "CROSSDB_IO_LOCK_CHILD_MODE";

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-io-lock-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(dir: &Path, mode: Mode, sink: &Arc<RecordingSink>) -> Result<Storage, OpenError> {
    Storage::open(dir, StorageOptions::new(mode), sink.clone())
}

/// Runs only as the child of the tests below: holds the directory, says so, and waits for its stdin to close.
#[test]
fn holder_child() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let mode = match std::env::var(CHILD_MODE).as_deref() {
        Ok("server") => Mode::Server,
        _ => Mode::Embedded,
    };
    let storage = Storage::open(
        Path::new(&dir),
        StorageOptions::new(mode),
        Arc::new(RecordingSink::new()),
    )
    .unwrap();
    println!("HELD");
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    drop(storage);
}

/// Starts a child that holds `dir` in `mode` and returns once it holds it.
fn spawn_holder(dir: &Path, mode: &str) -> Child {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "holder_child", "--nocapture", "--test-threads=1"])
        .env(CHILD_DIR, dir)
        .env(CHILD_MODE, mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    // A thread reads the child's output to its end, so the child's later lines never meet a closed pipe; it reports
    // once the child says it holds the directory.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            // The harness prints "test holder_child ... " just before, on the same line.
            if line.ends_with("HELD") {
                let _ = tx.send(());
            }
        }
    });
    let held = rx.recv().is_ok();
    assert!(held, "the child exited before it held the directory");
    child
}

fn assert_refused_by(dir: &Path, child: &Child, mode: Mode) -> HolderRecord {
    let sink = Arc::new(RecordingSink::new());
    let error = open(dir, Mode::Embedded, &sink)
        .err()
        .expect("a held directory must be refused");
    let OpenError::InUse {
        holder: Some(holder),
    } = &error
    else {
        panic!("expected an in-use refusal naming the holder, got {error}");
    };
    assert_eq!(holder.pid, child.id());
    assert_eq!(holder.mode, mode);
    assert_eq!(holder.host, crossdb_sys::lock::host_name().unwrap());
    assert_eq!(holder.version, env!("CARGO_PKG_VERSION"));
    assert!(
        error
            .to_string()
            .starts_with(&format!("in use by PID {} on ", child.id())),
        "{error}"
    );
    let line = sink
        .events()
        .iter()
        .find(|e| e.name() == "storage.in_use")
        .map(Event::kv_line)
        .expect("no storage.in_use event");
    assert!(line.contains(&format!(" pid={} ", child.id())), "{line}");
    eprintln!("{error}\n{line}");
    holder.clone()
}

#[test]
fn a_second_process_is_refused_and_named_until_the_holder_is_killed() {
    let dir = scratch("killed");
    let mut child = spawn_holder(&dir, "embedded");
    assert_refused_by(&dir, &child, Mode::Embedded);

    child.kill().unwrap();
    child.wait().unwrap();
    // The killed holder's record is still in the file, but only the OS lock decides: the directory opens at once.
    let sink = Arc::new(RecordingSink::new());
    let storage =
        open(&dir, Mode::Server, &sink).expect("a killed holder's directory must open at once");
    let record = HolderRecord::decode(&std::fs::read(dir.join(LOCK_FILE)).unwrap()).unwrap();
    assert_eq!(record.pid, std::process::id());
    assert_eq!(record.mode, Mode::Server);
    drop(storage);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_second_process_is_refused_until_the_holder_exits() {
    let dir = scratch("exited");
    let mut child = spawn_holder(&dir, "server");
    assert_refused_by(&dir, &child, Mode::Server);

    drop(child.stdin.take()); // the child drops its Storage and exits cleanly
    assert!(child.wait().unwrap().success());
    let sink = Arc::new(RecordingSink::new());
    drop(open(&dir, Mode::Embedded, &sink).expect("an exited holder's directory must open"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_second_open_in_the_same_process_is_refused_until_every_clone_is_dropped() {
    let dir = scratch("clones");
    let sink = Arc::new(RecordingSink::new());
    let first = open(&dir, Mode::Embedded, &sink).unwrap();
    let clone = first.clone();
    let error = open(&dir, Mode::Embedded, &sink).err().unwrap();
    let OpenError::InUse {
        holder: Some(holder),
    } = error
    else {
        panic!("expected an in-use refusal naming the holder, got {error}");
    };
    assert_eq!(holder.pid, std::process::id());
    drop(first);
    assert!(matches!(
        open(&dir, Mode::Embedded, &sink),
        Err(OpenError::InUse { .. })
    ));
    drop(clone);
    drop(open(&dir, Mode::Embedded, &sink).unwrap());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_stale_or_unreadable_record_never_decides() {
    let dir = scratch("stale");
    let sink = Arc::new(RecordingSink::new());

    // A record left by a holder that is gone, and then bytes that are not a record: neither blocks an open.
    let stale = HolderRecord {
        pid: 1,
        mode: Mode::Server,
        started_unix_nanos: 0,
        host: "elsewhere".into(),
        version: "0.0.1".into(),
    };
    for bytes in [stale.encode(), b"not a holder record".to_vec()] {
        std::fs::write(dir.join(LOCK_FILE), &bytes).unwrap();
        let storage = open(&dir, Mode::Embedded, &sink).unwrap();
        let record = HolderRecord::decode(&std::fs::read(dir.join(LOCK_FILE)).unwrap()).unwrap();
        assert_eq!(
            record.pid,
            std::process::id(),
            "the record was not replaced"
        );
        drop(storage);
    }

    // A held directory whose record does not decode is still held: the refusal names no holder.
    let storage = open(&dir, Mode::Embedded, &sink).unwrap();
    std::fs::write(dir.join(LOCK_FILE), b"garbage").unwrap();
    let error = open(&dir, Mode::Embedded, &sink).err().unwrap();
    assert!(
        matches!(error, OpenError::InUse { holder: None }),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        "in use by another process (holder record unreadable)"
    );
    let event = sink
        .events()
        .into_iter()
        .rfind(|e| e.name() == "storage.in_use")
        .unwrap();
    assert!(
        event.kv_line().ends_with(" holder=unreadable"),
        "{}",
        event.kv_line()
    );
    drop(storage);
    std::fs::remove_dir_all(&dir).unwrap();
}
