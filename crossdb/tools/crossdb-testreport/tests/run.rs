//! End to end: `crossdb-testreport run` runs a real libtest binary (this test file's own executable, filtered to
//! one helper test), streams its output, writes the log and the summary, and passes the exit code through.
#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// Run only through `crossdb-testreport` (see below): prints a cargo-style "Running" line so the report has a suite,
/// then passes, or fails when `CROSSDB_TESTREPORT_FAIL` is set.
#[test]
#[ignore = "helper, run by the tests below"]
fn helper() {
    // With --nocapture, libtest has already printed "test helper ... " on this line, so start a new one.
    println!("\n     Running unittests src/lib.rs (target/debug/deps/crossdb_fake-0123)");
    assert!(
        std::env::var_os("CROSSDB_TESTREPORT_FAIL").is_none(),
        "asked to fail"
    );
}

fn scratch(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("crossdb-testreport-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn report(fail: bool, name: &str) -> (Option<i32>, String, String) {
    let dir = scratch(name);
    let (summary, log) = (dir.join("summary.md"), dir.join("test.log"));
    fs::write(&summary, "existing line\n").unwrap();
    let me = std::env::current_exe().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_crossdb-testreport"));
    cmd.args(["run", "--title", "Fake tests", "--summary"])
        .arg(&summary)
        .arg("--log")
        .arg(&log)
        .arg("--")
        .arg(&me)
        .args([
            "helper",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ]);
    if fail {
        cmd.env("CROSSDB_TESTREPORT_FAIL", "1");
    }
    let out = cmd.output().unwrap();
    let streamed = String::from_utf8_lossy(&out.stdout).into_owned();
    let md = fs::read_to_string(&summary).unwrap();
    let logged = fs::read_to_string(&log).unwrap();
    assert_eq!(streamed, logged, "the log holds exactly what was streamed");
    let _ = fs::remove_dir_all(&dir);
    (out.status.code(), md, logged)
}

#[test]
fn reports_a_passing_run() {
    let (code, md, log) = report(false, "pass");
    assert_eq!(code, Some(0), "{log}");
    assert!(
        md.starts_with("existing line\n## Fake tests\n"),
        "the summary is appended to: {md}"
    );
    assert!(md.contains("passed (exit code 0)"), "{md}");
    assert!(
        md.contains("**1 passed, 0 failed, 0 ignored** in 1 test binaries"),
        "{md}"
    );
    assert!(
        md.contains("| `crossdb-fake` | unittests src/lib.rs | 1 | 0 | 0 |"),
        "{md}"
    );
}

#[test]
fn reports_a_failing_run_and_passes_its_exit_code_through() {
    let (code, md, log) = report(true, "fail");
    assert_eq!(code, Some(101), "libtest exits with 101 on failure: {log}");
    assert!(md.contains("FAILED (exit code 101)"), "{md}");
    assert!(
        md.contains("- `crossdb-fake` unittests src/lib.rs: `helper`"),
        "{md}"
    );
    assert!(log.contains("asked to fail"), "{log}");
}

#[test]
fn rejects_bad_usage() {
    let out = Command::new(env!("CARGO_BIN_EXE_crossdb-testreport"))
        .arg("run")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("expected '--'"));
}
