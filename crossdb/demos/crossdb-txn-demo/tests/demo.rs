//! The DB 28a demo runs end to end and shows each scene, and the shell and `rows` subcommands work on a directory.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn exe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_crossdb-txn-demo"))
}

/// Standard output without colour codes.
fn stdout(o: &Output) -> String {
    let raw = String::from_utf8_lossy(&o.stdout);
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("txn-demo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn assert_has(out: &str, lines: &[&str]) {
    for line in lines {
        assert!(out.contains(line), "missing {line:?} in:\n{out}");
    }
}

#[test]
fn the_demo_shows_all_four_scenes() {
    let work = scratch("full");
    let output = exe()
        .args(["--work", work.to_str().unwrap()])
        .output()
        .unwrap();
    let out = stdout(&output);
    assert!(
        output.status.success(),
        "{out}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_has(
        &out,
        &[
            "1. A commit survives a restart",
            "ok: all three orders are back",
            "event=recovery.finished losers=0 records_redone=1",
            "ok: recovery redid the commit: order 1004 is back",
            "2. A rollback leaves no trace",
            "the writer sees        0: order 1001 CANCELLED | 1: order 1005 placed",
            "clrs=3",
            "ok: the committed page is byte for byte what it was, its LSN now the abort record's",
            "3. A reader keeps its snapshot while the writer commits",
            "old reader (after)     0: order 1001 placed",
            "new reader             0: order 1001 shipped",
            "row versions in memory (DB 28): 2",
            "the old reader ends; row versions in memory: 0",
            "4. A second writer waits, then times out with WriterBusy",
            "event=txn.busy waited_ms=",
            "(code WriterBusy, SQLSTATE 55P03, transient: true)",
            "ok: the next writer begins at once",
            "ok: order 1006 left no trace",
            "done",
        ],
    );
    std::fs::remove_dir_all(&work).unwrap();
}

fn shell(dir: &Path, script: &str) -> String {
    let mut child = exe()
        .args(["shell", dir.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let out = stdout(&output);
    assert!(output.status.success(), "{out}");
    out
}

#[test]
fn the_shell_commits_rolls_back_keeps_snapshots_and_survives_a_crash() {
    let dir = scratch("shell");
    let out = shell(
        &dir,
        "begin\ninsert hello\nsnap\ncommit\nread 0\nread\nbegin\ndelete 0\nbusy\nrollback\nbogus\ncrash\n",
    );
    assert_has(
        &out,
        &[
            "inserted into slot 0",
            "snapshot 0 sees        (no rows)",
            "a new reader sees      0: hello",
            "this one did not start",
            "event=txn.rollback",
            "error: unknown command \"bogus\"",
            "crashed: nothing closed, no page written",
        ],
    );
    let output = exe()
        .args(["rows", dir.to_str().unwrap()])
        .output()
        .unwrap();
    let out = stdout(&output);
    assert!(output.status.success(), "{out}");
    assert_has(
        &out,
        &["records_redone=", "rows                   0: hello"],
    );
    let out = shell(&dir, "begin\nreplace 0 bye\nrelaxed\nread\nquit\n");
    assert_has(
        &out,
        &["durability=relaxed", "a new reader sees      0: bye"],
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
