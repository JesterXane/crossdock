//! The DB 18 graph, key-value and wide-column demo runs end to end and every scene's checks pass, and the shell runs
//! statements and commands typed into it.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn exe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_crossdb-graph-demo"))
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
        .join(format!("graph-demo-{name}-{}", std::process::id()));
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
            "1. MATCH and GRAPH_TABLE over a property graph on tables",
            " 11 paths: WALK of 1 to 4 lanes (DIFFERENT EDGES)",
            " 15 paths: WALK of 1 to 4 lanes, REPEATABLE ELEMENTS",
            " 19 paths: TRAIL",
            "  6 paths: ACYCLIC",
            "  7 paths: SIMPLE",
            "2. The CSR adjacency index on disk: delta, crash, rebuild",
            "after the rebuild the deltas are empty and the CSR pages hold all 401 edges",
            "3. Key-value tables",
            "a read by a value column is a refused full scan",
            "4. Wide-column tables: MAX_VERSIONS and VERSIONS n",
            "All four scenes behaved as they should.",
        ],
    );
    assert_eq!(out.matches("   OK   ").count(), 20, "{out}");
    assert!(!work.exists(), "the demo removes its work directory");
}

#[test]
fn one_scene_runs_alone() {
    let work = scratch("one");
    let output = exe()
        .args(["--work", work.to_str().unwrap(), "--scene", "2"])
        .output()
        .unwrap();
    let out = stdout(&output);
    assert!(output.status.success(), "{out}");
    assert!(out.contains("2. The CSR adjacency index on disk"), "{out}");
    assert!(!out.contains("1. MATCH and GRAPH_TABLE"), "{out}");
    assert!(out.contains("The scene behaved as it should."), "{out}");
}

#[test]
fn the_shell_runs_statements_and_commands() {
    let work = scratch("shell");
    let mut child = exe()
        .args(["shell", "--work", work.to_str().unwrap()])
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
            b"USE freight MATCH TRAIL (a WHERE a.code = 'ATL')\n  -[]->+(b) RETURN b.code AS b;\n\
              \\tables\n\
              SELECT id FROM sessions WHERE state = 'x';\n\
              \\q\n\
              SELECT 1;\n",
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
            "graph> USE freight MATCH TRAIL (a WHERE a.code = 'ATL')",
            "(19 rows)",
            "ElementScan lane index-seek via lane_src on src",
            "lane: 9 rows",
            "sessions: 20 rows",
        ],
    );
    assert!(
        !out.contains("graph> SELECT 1;"),
        "the shell stops at \\q: {out}"
    );
}

#[test]
fn a_wrong_argument_prints_the_usage() {
    let output = exe().arg("--scene").arg("9").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage: crossdb-graph-demo"));
}
