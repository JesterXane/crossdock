//! The DB 14 demo runs end to end on a table of orders and shows each scene, and the shell works on a directory.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn exe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_crossdb-buffer-demo"))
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
        .join(format!("buffer-demo-{name}-{}", std::process::id()));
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
            "1. A data set ten times the budget",
            "event=buffer.spill txn=",
            "ok: all 1600 orders read back after a restart, notes intact",
            "ok: memory stayed within the 4-page budget: the clock evicted the rest",
            "ok: re-reading a resident page is a hit",
            "2. The background writer keeps dirty pages under the ratio",
            "ok: the background writer wrote the oldest pages: at most 10% of the budget is dirty",
            "ok: every page on disk is below the log's flushed LSN: the log was flushed first",
            "3. A writer larger than the budget spills; a reader keeps its old versions",
            "spill files: [\"versions.16\"]",
            "ok: the reader still sees its snapshot: all 400 orders placed",
            "ok: a new reader sees the whole commit: all 400 orders shipped",
            "ok: the reader ended: its old versions are dropped from the spill file",
            "ok: spill/ is empty after a clean close",
            "4. Every frame pinned gives OutOfMemory",
            "event=buffer.full needed=65536 budget=131072 pinned=131072",
            "(code OutOfMemory, SQLSTATE 53200, transient: false)",
            "reading order 1120: the buffer pool has no room",
            "ok: the last order now loads: the first leaf's frame was evicted",
            "done",
        ],
    );
    std::fs::remove_dir_all(&work).unwrap();
}

fn shell(dir: &Path, pages: &str, input: &str) -> String {
    let mut child = exe()
        .args(["shell", dir.to_str().unwrap(), pages])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let out = stdout(&output);
    assert!(
        output.status.success(),
        "{out}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    out
}

#[test]
fn the_shell_spills_pins_and_survives_a_crash() {
    let dir = scratch("shell");
    let out = shell(
        &dir,
        "2",
        "write 120 first\nsnap\nhold 120 second\nspill\ncommit\nsnapread 0 1003\nread 1003\n\
         leaves\npin 0\npin 1\nread 1120\nunpin\nread 1120\nstats\ncrash\n",
    );
    assert_has(
        &out,
        &[
            "transaction ",
            "committed 120 orders",
            "snapshot 0 opened",
            "holds 120 changed orders",
            "spill/: [\"txn-",
            "  1003: first",
            "  1003: second",
            "3 leaves, pages ",
            "2 guards held",
            "error: the buffer pool has no room",
            "every guard released",
            "  1120: second",
            "crashed: nothing closed, no page written",
        ],
    );
    let out = shell(&dir, "2", "read 1100\nquit\n");
    assert_has(&out, &["  1100: second", "closed cleanly"]);
    std::fs::remove_dir_all(&dir).unwrap();
}
