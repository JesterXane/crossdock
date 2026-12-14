//! The DB 18 placement demo runs end to end and every scene's checks pass, and the shell places orders, tracks
//! reads, re-places the group, plans and runs jobs and switches the scheduler.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn exe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_crossdb-placement-demo"))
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
        .join(format!("placement-demo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn assert_has(out: &str, lines: &[&str]) {
    for line in lines {
        assert!(out.contains(line), "missing {line:?} in:\n{out}");
    }
}

#[test]
fn the_demo_shows_all_four_scenes_and_every_check_passes() {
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
            "1. One placement group",
            "3.00 leaves on average",
            "2. The tracker and graph bisection",
            "40 of 40 pairs read together now share a leaf, against 0 before",
            "3. Forecasts, the scheduler and the decision journal",
            "event=crossdb.decisions",
            "undone by its ID",
            "4. Cold leaves",
            "all 2,002 rows read back",
        ],
    );
    assert_eq!(out.matches("   OK   ").count(), 10, "{out}");
    let _ = std::fs::remove_dir_all(work);
}

#[test]
fn the_shell_tracks_reads_and_re_places_the_pairs_into_one_leaf() {
    let dir = scratch("shell");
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
        .write_all(
            b"orders 600\nfamily 7\nread 7 307 8\ntracker\nreplace\nread 7 307\nplan\njournal\n\
              off\non\nbogus\nquit\n",
        )
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let out = stdout(&output);
    assert!(
        output.status.success(),
        "{out}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_has(
        &out,
        &[
            "added orders 1 to 600",
            "read orders 7 and 307 8 times: 2 distinct leaves each time",
            "8 transactions sampled",
            "re-placed 3600 records",
            "read orders 7 and 307 once: 1 distinct leaves each time",
            "reason=switched-off",
            "the scheduler is off",
            "reason=switched-on",
            "unknown command \"bogus\"",
        ],
    );
    let _ = std::fs::remove_dir_all(dir);
}
