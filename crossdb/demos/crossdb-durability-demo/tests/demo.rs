//! The demo's parts behave as the demo says, and the binary runs end to end.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_durability_demo::{
    BATCHES, Step, embedded_flush_failure, recovery_is_sound, restart, run_server_child, self_test,
};
use crossdb_sys::events::RecordingSink;

const EXE: &str = env!("CARGO_BIN_EXE_crossdb-durability-demo");

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-durability-demo-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_local_self_test_passes() {
    let dir = scratch("local");
    let sink = Arc::new(RecordingSink::new());
    let storage = self_test(&dir, sink.clone()).unwrap();
    assert!(storage.report().passed());
    assert_eq!(
        sink.names(),
        vec!["storage.detected", "storage.alignment", "selftest.passed"]
    );
    // On Windows the held lock file (DB 17a) cannot be deleted, so the instance is dropped first.
    drop(storage);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_embedded_part_poisons_then_recovers_every_acknowledged_record() {
    let dir = scratch("embedded");
    let mut printed = 0;
    let steps =
        embedded_flush_failure(&dir, Arc::new(RecordingSink::new()), |_| printed += 1).unwrap();
    assert_eq!(printed, steps.len());
    let Some(Step::Recovered(recovery)) = steps.last() else {
        panic!("{steps:?}");
    };
    assert!(recovery_is_sound(recovery, BATCHES * 2, BATCHES * 2 + 2));
    assert_eq!(recovery.records.len() as u64, BATCHES * 2);
    assert!(
        steps
            .iter()
            .filter(|s| matches!(
                s,
                Step::Failed { poisoned: true, .. } | Step::Refused { poisoned: true, .. }
            ))
            .count()
            == 3,
        "{steps:?}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_server_child_aborts_and_the_restart_recovers() {
    let dir = scratch("server");
    let child = run_server_child(Path::new(EXE), &dir).unwrap();
    assert!(child.aborted(), "{:?}", child.lines);
    assert_eq!(child.acknowledged, (BATCHES + 1) * 2);
    let (passed, recovery) = restart(&dir, Arc::new(RecordingSink::new())).unwrap();
    assert!(passed);
    assert!(recovery_is_sound(
        &recovery,
        child.acknowledged,
        child.acknowledged + 2
    ));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_binary_runs_end_to_end() {
    let work = scratch("binary");
    let out = Command::new(EXE).arg("--work").arg(&work).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("Every part behaved as expected."), "{text}");
    assert!(text.contains("PASS: 16 pages"), "{text}");
    assert_eq!(
        text.matches("no acknowledged record lost, no torn record kept")
            .count(),
        2,
        "{text}"
    );
    assert!(text.contains("skipped: pass --network"), "{text}");
    std::fs::remove_dir_all(&work).unwrap();
}

#[test]
fn bad_arguments_print_the_usage() {
    let out = Command::new(EXE).arg("--frobnicate").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("usage: crossdb-durability-demo"));
}
