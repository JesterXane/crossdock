//! The DB 18 documents demo runs end to end and every scene's checks pass, and the shell runs statements and
//! commands typed into it.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn exe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_crossdb-doc-demo"))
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
        .join(format!("doc-demo-{name}-{}", std::process::id()));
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
            "1. doc-binary storage",
            "the small order stays inline in its row's record: no DOC page",
            "reopened: recovery replayed the log, and both orders read back equal",
            "2. Documents in pipe CrossQL: NAVIGATE, HAS and building documents",
            "{\"customer\":\"acme\",\"orders\":[5,10]}",
            "3. Path and inverted indexes",
            "CQ-PLAN-0001 (42Z01)",
            "Scan orders index-seek via orders_sku on doc NAVIGATE lines[*].sku",
            "Scan orders index-range via orders_total on doc NAVIGATE total",
            "seeks ['$.customer', '$.customer[*]', '$[*].customer', '$[*].customer[*]']",
            "seeks ['$.tags[*]']",
            "4. JSON Schema",
            "CQ-DML-0009 (23514)",
            "a schema a column declares can't be dropped: CQ-DDL-0008",
            "All four scenes behaved as they should.",
        ],
    );
    assert_eq!(out.matches("   OK   ").count(), 23, "{out}");
    assert!(!work.exists(), "the demo removes its work directory");
}

#[test]
fn one_scene_runs_alone() {
    let work = scratch("one");
    let output = exe()
        .args(["--work", work.to_str().unwrap(), "--scene", "3"])
        .output()
        .unwrap();
    let out = stdout(&output);
    assert!(output.status.success(), "{out}");
    assert!(out.contains("3. Path and inverted indexes"), "{out}");
    assert!(!out.contains("1. doc-binary storage"), "{out}");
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
            b"FROM orders |> WHERE doc HAS customer[* WHERE @ = 'acme']\n  AND doc NAVIGATE status AS TEXT = 'paid' |> SELECT id;\n\
              \\tables\n\
              VALUES (9, '{\"customer\": \"x\"}'::DOCUMENT) |> INSERT INTO checked_orders;\n\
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
            "doc> FROM orders |> WHERE doc HAS customer[* WHERE @ = 'acme']",
            "(20 rows)",
            "Scan orders index-seek via orders_doc",
            "orders: 300 rows",
            "CQ-DML-0009 (23514)",
        ],
    );
    assert!(
        !out.contains("doc> SELECT 1;"),
        "the shell stops at \\q: {out}"
    );
}

#[test]
fn a_wrong_argument_prints_the_usage() {
    let output = exe().arg("--scene").arg("9").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage: crossdb-doc-demo"));
}
