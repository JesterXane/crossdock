//! The DB 18 B+tree demo runs end to end and every scene's checks pass, and the shell writes, reads, scans, rolls
//! back, crashes and recovers.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn exe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_crossdb-btree-demo"))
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
        .join(format!("btree-demo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn assert_has(out: &str, lines: &[&str]) {
    for line in lines {
        assert!(out.contains(line), "missing {line:?} in:\n{out}");
    }
}

#[test]
fn the_demo_shows_all_five_scenes_and_every_check_passes() {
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
    assert!(!out.contains("FAIL"), "{out}");
    assert_has(
        &out,
        &[
            "1. Splits and tree shape",
            "20000 rows in a tree of height 3",
            "2. Secondary indexes and range scans",
            "UniqueViolation (SQLSTATE 23505)",
            "id 100 to 105 backward: [105, 104, 103, 102, 101, 100]",
            "3. Sorted bulk load",
            "the same 20000 entries, in the same order",
            "4. Online build",
            "event=btree.online_build_done",
            "identical to an offline build at the same commit",
            "5. A rolled-back split, a crash and recovery",
            "the rollback undid the splits with the rows",
            "the last commit is there: order 30500",
            "through the buffer pool's prefetch",
        ],
    );
    assert_eq!(out.matches("   OK   ").count(), 14, "{out}");
    let _ = std::fs::remove_dir_all(work);
}

fn shell(dir: &Path, input: &str) -> String {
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
fn the_shell_writes_reads_scans_rolls_back_and_recovers_from_a_crash() {
    let dir = scratch("shell");
    let out = shell(
        &dir,
        "fill 1500\nget 42\nscan 10 12 desc\nput 42 C001 open 99\nget 42\ncustomer C001\n\
         begin\nfill 1000\nstats\nrollback\nstats\ndel 7\nget 7\ncrash\nget 42\nget 1501\ncheck\nbogus\nquit\n",
    );
    assert_has(
        &out,
        &[
            "inserted orders 1 to 1500",
            "uid 42: 42 | PO-000042 |",
            "replaced order 42 (uid 42)",
            "uid 42: 42 | PO-000042 | C001 | open | 99",
            "uid 42 total 99",
            "inserted orders 1501 to 2500",
            "the writer sees:",
            "2500 entries",
            "rolled back",
            "deleted order 7",
            "no order 7",
            "crashed: the engine was dropped without closing; reopening",
            "no order 1501",
            "every tree passes its check",
            "unknown command \"bogus\"",
        ],
    );
    let scan: Vec<&str> = out
        .lines()
        .skip_while(|l| !l.contains("> scan 10 12 desc"))
        .skip(1)
        .take(3)
        .collect();
    assert!(
        scan[0].starts_with("  12 |") && scan[2].starts_with("  10 |"),
        "{scan:?}"
    );
    // The data directory keeps its orders: a second shell reads them.
    let again = shell(&dir, "get 1500\nquit\n");
    assert_has(&again, &["uid 1500: 1500 | PO-001500 |"]);
    let _ = std::fs::remove_dir_all(dir);
}
