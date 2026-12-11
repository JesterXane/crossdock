//! The durability self-test and flush-failure handling, on real storage.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_io::{DurabilityPolicy, Mode, OpenError, Storage, StorageOptions, is_poisoned};
use crossdb_sys::events::{Event, FailureAction, FlushAction, RecordingSink, StorageProblem};
use crossdb_sys::fault::{self, FaultyFile, Op, Rule};
use crossdb_sys::{Create, DirectFile, FileIo, OpenOptions, WindowsIo};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-io-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn entries(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn the_self_test_passes_on_the_build_disk_and_leaves_nothing_behind() {
    for mode in [WindowsIo::Synchronous, WindowsIo::Overlapped] {
        let dir = scratch("pass");
        let sink = Arc::new(RecordingSink::new());
        let storage = Storage::open(
            &dir,
            StorageOptions::new(Mode::Embedded).windows_io(mode),
            sink.clone(),
        )
        .unwrap();
        let report = storage.report();
        assert!(report.passed(), "{report:?}");
        assert_eq!(report.pages, 16);
        assert!(report.page_size >= 4096 && report.page_size.is_power_of_two());
        let alignment = storage.alignment().unwrap();
        assert!(alignment.memory.is_power_of_two() && alignment.offset.is_power_of_two());
        assert_eq!(
            sink.names(),
            vec!["storage.detected", "storage.alignment", "selftest.passed"]
        );
        assert_eq!(
            entries(&dir),
            vec![crossdb_io::LOCK_FILE],
            "the probe file was not deleted"
        );
        eprintln!("{mode:?}: {report:?}");
        drop(storage);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn a_flush_failure_during_the_self_test_refuses_the_directory() {
    let dir = scratch("refuse");
    let _fault = fault::inject(Rule::always(Op::SyncData).under(&dir));
    let sink = Arc::new(RecordingSink::new());
    let error = Storage::open(&dir, StorageOptions::new(Mode::Server), sink.clone())
        .err()
        .expect("the self-test must fail");
    let OpenError::Refused(report) = error else {
        panic!("expected a refusal, got {error}");
    };
    assert!(
        matches!(
            &report.problems[..],
            [StorageProblem::Io { step: "flush", .. }]
        ),
        "{report:?}"
    );
    let failed = sink.events().into_iter().last().unwrap();
    assert!(matches!(
        failed,
        Event::SelfTestFailed {
            action: FailureAction::Refused,
            ..
        }
    ));
    assert!(entries(&dir).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_warn_policy_opens_and_warns_on_every_open() {
    let dir = scratch("warn");
    let _fault = fault::inject(Rule::always(Op::Allocate).under(&dir));
    let sink = Arc::new(RecordingSink::new());
    let options = StorageOptions::new(Mode::Embedded).durability(DurabilityPolicy::Warn);
    for _ in 0..2 {
        let storage = Storage::open(&dir, options, sink.clone()).unwrap();
        assert!(matches!(
            &storage.report().problems[..],
            [StorageProblem::PreallocationUnsupported { .. }]
        ));
    }
    let warnings = sink
        .events()
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                Event::SelfTestFailed {
                    action: FailureAction::Warned,
                    ..
                }
            )
        })
        .count();
    assert_eq!(warnings, 2);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_missing_directory_is_an_error_not_a_refusal() {
    let dir = scratch("missing").join("not-there");
    let error = Storage::open(
        &dir,
        StorageOptions::new(Mode::Server),
        Arc::new(RecordingSink::new()),
    )
    .err()
    .unwrap();
    assert!(matches!(error, OpenError::Directory(_)), "{error}");
}

#[test]
fn an_embedded_flush_failure_poisons_the_instance_until_reopened() {
    let dir = scratch("poison");
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(&dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
    let raw = DirectFile::open(
        &dir.join("wal"),
        &OpenOptions::read_write().create(Create::New),
    )
    .unwrap();
    let file = storage.wrap(FaultyFile::new(raw).with(Rule::nth(Op::SyncData, 2)));

    file.write_all_at(b"first", 0).unwrap();
    file.sync_data().unwrap();
    file.write_all_at(b"second", 5).unwrap();
    let error = file.sync_data().unwrap_err();
    assert!(is_poisoned(&error), "{error}");
    assert!(storage.is_poisoned());

    // Never retried, and nothing else gets through: not this file, not a new file, not a directory flush.
    assert!(is_poisoned(&file.sync_data().unwrap_err()));
    assert!(is_poisoned(&file.read_at(&mut [0u8; 4], 0).unwrap_err()));
    assert!(is_poisoned(
        &storage
            .open_file("other", &OpenOptions::read_write())
            .err()
            .unwrap()
    ));
    assert!(is_poisoned(&storage.sync_dir().unwrap_err()));

    let events = sink.events();
    let flush_failures: Vec<&Event> = events
        .iter()
        .filter(|e| matches!(e, Event::FlushFailed { .. }))
        .collect();
    assert_eq!(flush_failures.len(), 1);
    assert!(matches!(
        flush_failures[0],
        Event::FlushFailed {
            action: FlushAction::Poison,
            ..
        }
    ));
    assert_eq!(
        events
            .iter()
            .filter(|e| e.name() == "instance.poisoned")
            .count(),
        4
    );
    drop(file);
    // The poisoned instance still holds the directory's lock until it is dropped.
    assert!(matches!(
        Storage::open(&dir, StorageOptions::new(Mode::Embedded), sink.clone()),
        Err(OpenError::InUse { .. })
    ));
    drop(storage);

    // Reopening gives a healthy instance.
    let reopened = Storage::open(&dir, StorageOptions::new(Mode::Embedded), sink).unwrap();
    assert!(!reopened.is_poisoned());
    let file = reopened
        .open_file("wal", &OpenOptions::read_write())
        .unwrap();
    file.sync_data().unwrap();
    drop(file);
    // On Windows the held lock file cannot be deleted, so the instance is dropped first.
    drop(reopened);
    std::fs::remove_dir_all(&dir).unwrap();
}

const CHILD_DIR: &str = "CROSSDB_IO_ABORT_CHILD_DIR";

/// Runs only as the child of `a_server_flush_failure_aborts_the_process`.
#[test]
fn abort_child() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let sink = Arc::new(crossdb_sys::events::WriterSink::stderr());
    let storage = Storage::open(&dir, StorageOptions::new(Mode::Server), sink).unwrap();
    let file = storage
        .open_file("wal", &OpenOptions::read_write().create(Create::New))
        .unwrap();
    file.write_all_at(b"record", 0).unwrap();
    fault::inject(Rule::always(Op::SyncData).under(&dir)).forever();
    let _ = file.sync_data();
    eprintln!("UNREACHABLE: the process kept running after a failed flush");
}

#[test]
fn a_server_flush_failure_aborts_the_process() {
    let dir = scratch("abort");
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "abort_child", "--nocapture", "--test-threads=1"])
        .env(CHILD_DIR, &dir)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "the child exited cleanly: {stderr}"
    );
    assert!(!stderr.contains("UNREACHABLE"), "{stderr}");
    let line = stderr
        .lines()
        .find(|l| l.starts_with("event=flush.failed"))
        .unwrap_or_else(|| panic!("no flush.failed event: {stderr}"));
    assert!(line.ends_with("action=abort"), "{line}");
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        // `std::process::abort` raises SIGABRT on Unix.
        assert_eq!(output.status.signal(), Some(6), "{:?}", output.status);
    }
    eprintln!("child status: {:?}", output.status);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A directory on network storage, given by CI (an NFS loopback mount on Linux, an SMB loopback share on Windows).
/// When `CROSSDB_REQUIRE_NETWORK_TESTS` is set, a missing directory is a failure, so CI cannot skip it silently.
#[test]
fn network_storage_is_refused() {
    let Some(dir) = std::env::var_os("CROSSDB_TEST_NETWORK_DIR") else {
        assert!(
            std::env::var_os("CROSSDB_REQUIRE_NETWORK_TESTS").is_none(),
            "CROSSDB_REQUIRE_NETWORK_TESTS is set but CROSSDB_TEST_NETWORK_DIR is not"
        );
        eprintln!("skipped: CROSSDB_TEST_NETWORK_DIR is not set (CI sets it)");
        return;
    };
    let dir = PathBuf::from(dir);
    let sink = Arc::new(RecordingSink::new());
    let error = Storage::open(&dir, StorageOptions::new(Mode::Server), sink.clone())
        .err()
        .expect("network storage must be refused");
    let OpenError::Refused(report) = error else {
        panic!("expected a refusal, got {error}");
    };
    assert!(
        report
            .problems
            .iter()
            .any(|p| matches!(p, StorageProblem::NetworkFileSystem { .. })),
        "{report:?}"
    );
    for event in sink.events() {
        eprintln!("{}", event.kv_line());
    }
}

/// `/dev/shm` is tmpfs on the Ubuntu runners: memory, gone on reboot.
#[cfg(target_os = "linux")]
#[test]
fn tmpfs_is_refused_as_volatile() {
    let shm = Path::new("/dev/shm");
    if !shm.is_dir() {
        eprintln!("skipped: no /dev/shm");
        return;
    }
    let dir = shm.join(format!("crossdb-io-volatile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let report = crossdb_io::selftest::run(&dir, WindowsIo::Synchronous);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        report
            .problems
            .iter()
            .any(|p| matches!(p, StorageProblem::VolatileFileSystem { .. })),
        "{report:?}"
    );
}

#[test]
fn rename_replaces_the_target_even_while_it_is_open() {
    let dir = scratch("rename");
    let storage = Storage::open(
        &dir,
        StorageOptions::new(Mode::Embedded),
        Arc::new(RecordingSink::new()),
    )
    .unwrap();
    std::fs::write(dir.join("a"), b"new").unwrap();
    std::fs::write(dir.join("b"), b"old").unwrap();
    let held = storage
        .open_file("b", &OpenOptions::read_write().create(Create::Existing))
        .unwrap();
    storage.rename("a", "b").unwrap();
    drop(held);
    assert_eq!(std::fs::read(dir.join("b")).unwrap(), b"new");
    assert!(!dir.join("a").exists());
    drop(storage);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_subfolder_is_created_once_and_renames_inside_it_replace_the_target() {
    let dir = scratch("subdir");
    let storage = Storage::open(
        &dir,
        StorageOptions::new(Mode::Embedded),
        Arc::new(RecordingSink::new()),
    )
    .unwrap();
    storage.create_subdir("wal").unwrap();
    // A second create is a no-op.
    storage.create_subdir("wal").unwrap();
    assert!(dir.join("wal").is_dir());
    std::fs::write(dir.join("wal/a.new"), b"new").unwrap();
    std::fs::write(dir.join("wal/a"), b"old").unwrap();
    storage.rename_in("wal", "a.new", "a").unwrap();
    assert_eq!(std::fs::read(dir.join("wal/a")).unwrap(), b"new");
    assert_eq!(entries(&dir.join("wal")), vec!["a"]);
    storage.sync_subdir("wal").unwrap();
    drop(storage);
    std::fs::remove_dir_all(&dir).unwrap();
}
