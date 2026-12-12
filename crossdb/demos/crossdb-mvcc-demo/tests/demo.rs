//! The DB 28 demo runs end to end and shows each scene, and the shell keeps snapshots, reads rows, shows chains and
//! prunes.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn exe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_crossdb-mvcc-demo"))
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
        .join(format!("mvcc-demo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn assert_has(out: &str, lines: &[&str]) {
    for line in lines {
        assert!(out.contains(line), "missing {line:?} in:\n{out}");
    }
}

#[test]
fn the_demo_shows_all_five_scenes() {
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
            "1. Snapshots at several commits each read their own rows",
            "snapshot A             1001: placed | 1002: placed | 1003: placed",
            "snapshot C             1001: shipped | 1003: placed | 1004: placed",
            "a new reader           1001: shipped | 1003: shipped | 1004: placed",
            "ok: each snapshot reads the rows of its own commit",
            "ok: small changes keep row undo: one leaf version, four row versions (one per order changed)",
            "snapshot A reads order 1002 alone: 1002: placed",
            "2. The version store grows to its size alert",
            "the size alert is at 25% of it, 262144 bytes",
            "event=txn.version_store_large bytes=286200 limit=262144",
            "ok: every version is freed with it",
            "3. A snapshot past the age limit fails with SnapshotTooOld",
            "event=txn.snapshot_too_old",
            "(code SnapshotTooOld, SQLSTATE 72000, transient: true)",
            "ok: its pin is released at once, and with it the versions it held",
            "4. GC reclaims what no snapshot reads",
            "the snapshot at commit 5 ends: 1 version(s) freed, 0 left",
            "5. Row undo or a page copy, and the pruner",
            "ok: a small change keeps row undo",
            "ok: a change over half the leaf keeps a page copy",
            "order 1001's chain: 10 versions",
            "event=mvcc.pruned versions=9 bytes=846",
            "old snapshot           1001: picked",
            "new snapshot           1001: revision 10",
            "ok: the versions between the two snapshots are gone, and both still read correctly",
            "done",
        ],
    );
    assert_eq!(out.matches("event=txn.version_store_large").count(), 1);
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
fn the_shell_keeps_snapshots_reads_orders_shows_chains_and_prunes() {
    let dir = scratch("shell");
    let out = shell(
        &dir,
        "begin\ninsert 1 a1\ninsert 2 b1\ncommit\nsnap\n\
         begin\nreplace 1 a2\ncommit\nbegin\nreplace 1 a3\ncommit\nsnap\n\
         read 0\nrow 0 1\nread 1\nread\nchain 1\nprune\nchain 1\n\
         begin\ninsert 3 c1\ninsert 4 d1\ninsert 5 e1\nbig 2 9\nbig 3 9\nbig 4 9\nbig 5 9\ncommit\n\
         begin\nreplace 2 b2\nreplace 3 c2\nreplace 4 d2\nreplace 5 e2\ncommit\n\
         stats\ndrop 0\ndrop 1\nbogus\nquit\n",
    );
    assert_has(
        &out,
        &[
            "snapshot 0 opened at commit 3",
            "snapshot 0 sees        1: a1 | 2: b1",
            "snapshot 0 reads 1: a1",
            "snapshot 1 sees        1: a3 | 2: b1",
            "a new reader sees      1: a3 | 2: b1",
            "changed at commit 4: before, 1: a1",
            "changed at commit 5: before, 1: a2",
            "the pruner freed 1 versions",
            "leaf versions 2",
            "snapshot 1 ended",
            "version store: 0 row versions, 0 bytes of row undo, 0 bytes of page copies, longest chain 0; leaf versions 1",
            "error: unknown command \"bogus\"",
        ],
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
