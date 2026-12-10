//! The DB 16 demo runs end to end and shows each step, and the by-hand subcommands work on a directory.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_crossdb-wal-demo"))
        .args(args)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn scratch(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("wal-demo-{name}-{}", std::process::id()))
}

#[test]
fn the_demo_group_commits_keeps_the_wal_rule_cuts_a_torn_tail_holds_and_reports_metrics() {
    let work = scratch("full");
    let output = run(&["--work", work.to_str().unwrap()]);
    let out = stdout(&output);
    assert!(
        output.status.success(),
        "{out}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for line in [
        // 1: every commit returned after its flush.
        "200 commits\x1b[0m, each returned after its record was flushed, in ",
        // 2: the WAL rule.
        "the store flushed the log first",
        // 3: the relaxed commit.
        "the timer flushed it",
        // 4: the torn tail.
        "torn tail cut\x1b[0m at LSN ",
        "txn 1003 is gone",
        "txn 1004 is written where the cut was",
        // 5: the hold and its release.
        "event=wal.hold_set name=demo.reader",
        "event=wal.hold_blocking name=demo.reader",
        "event=wal.hold_released name=demo.reader",
        "released\x1b[0m: ",
        // 6: metrics.
        "crossdb.wal.commits {durability=durable} = 200",
        "crossdb.wal.commits {durability=relaxed} = 1",
        "crossdb.wal.group.size = count ",
        "crossdb.wal.holds = 0",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    assert!(out.contains("event=wal.segment_recycled"), "{out}");
    assert!(out.contains("done"), "{out}");
    assert!(!work.exists(), "the demo cleans up after itself");
}

#[test]
fn the_by_hand_commands_commit_dump_tear_hold_and_release() {
    let dir = scratch("byhand");
    let _ = std::fs::remove_dir_all(&dir);
    let d = dir.to_str().unwrap();
    assert!(run(&["commit", d, "order 1"]).status.success());
    assert!(run(&["commit", d, "order 2", "relaxed"]).status.success());
    let held = run(&["hold", d, "cdc.orders"]);
    assert!(stdout(&held).contains("hold cdc.orders set at LSN 0"));
    let dump = stdout(&run(&["dump", d]));
    assert!(
        dump.contains("txn    1  prev      0  change insert page 16:1 slot 0 \"order 1\""),
        "{dump}"
    );
    assert!(dump.contains("txn    2  prev   4136  commit"), "{dump}");
    assert!(run(&["tear", d]).status.success());
    let dump = stdout(&run(&["dump", d]));
    assert!(dump.contains("end of log at LSN 4096"), "{dump}");
    assert!(!dump.contains("\"order 2\""), "{dump}");
    assert!(run(&["release", d, "cdc.orders"]).status.success());
    let again = run(&["release", d, "cdc.orders"]);
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("no retention hold is named"));
    assert_eq!(run(&["nonsense"]).status.code(), Some(2));
    std::fs::remove_dir_all(&dir).unwrap();
}
