//! The demo's scenes 1 to 4 and its shell, run as a user would. Scene 5 runs the drivers' own tests, which CI runs
//! directly.

#![forbid(unsafe_code)]

use std::io::Write;
use std::process::{Command, Stdio};

fn demo(args: &[&str], input: Option<&str>) -> (bool, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_crossdb-ffi-demo"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the demo runs");
    let mut stdin = child.stdin.take().expect("stdin");
    if let Some(input) = input {
        stdin.write_all(input.as_bytes()).expect("write stdin");
    }
    drop(stdin);
    let out = child.wait_with_output().expect("the demo ends");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn scene(n: &str) -> String {
    let (ok, out) = demo(&["--scene", n], None);
    assert!(ok, "{out}");
    assert!(out.ends_with("behaved as it should\n\n"), "{out}");
    assert!(!out.contains("FAILED"), "{out}");
    out
}

#[test]
#[cfg_attr(miri, ignore = "runs the demo as a process")]
fn scene_1_refuses_other_versions() {
    let out = scene("1");
    assert!(out.contains("crossdb_abi_version() = 1.0"), "{out}");
    assert!(
        out.contains("open as 2.0 -> CROSSDB_VERSION_MISMATCH 0A000 AbiVersionMismatch"),
        "{out}"
    );
}

#[test]
#[cfg_attr(miri, ignore = "runs the demo as a process")]
fn scene_2_names_the_holder() {
    let out = scene("2");
    assert!(out.contains("second process -> CROSSDB_IN_USE"), "{out}");
    assert!(
        out.contains("after close, second process -> CROSSDB_OK"),
        "{out}"
    );
}

#[test]
#[cfg_attr(miri, ignore = "runs the demo as a process")]
fn scene_3_round_trips_every_type() {
    let out = scene("3");
    assert_eq!(out.matches("\n   ok bind").count(), 35, "{out}");
    assert!(!out.contains("!!"), "{out}");
}

#[test]
#[cfg_attr(miri, ignore = "runs the demo as a process")]
fn scene_4_poisons_a_connection_then_the_database() {
    let out = scene("4");
    assert!(
        out.contains("c1: generate 1   -> CROSSDB_POISONED"),
        "{out}"
    );
    assert!(
        out.contains("c2: panic shared -> CROSSDB_PANIC XX000 DatabasePoisoned"),
        "{out}"
    );
    assert!(out.contains("poisoned.database=1"), "{out}");
}

#[test]
#[cfg_attr(miri, ignore = "runs the demo as a process")]
fn no_arguments_runs_scenes_1_to_4() {
    let (ok, out) = demo(&[], None);
    assert!(ok, "{out}");
    assert_eq!(out.matches("behaved as it should").count(), 4, "{out}");
    assert!(!out.contains("== Scene 5"), "{out}");
}

#[test]
#[cfg_attr(miri, ignore = "runs the demo as a process")]
fn the_shell_runs_typed_commands() {
    let (ok, out) = demo(
        &["shell"],
        Some(
            "roundtrip INT128 -5\ncmd generate 5 2\nsql SELEC 1\nconn c1\ncmd panic\nconn main\ncmd generate 1\nstatus\nbogus\nquit\n",
        ),
    );
    assert!(ok, "{out}");
    assert!(
        out.contains("main> roundtrip INT128 -5\np1 INT128\n-5\n"),
        "{out}"
    );
    assert!(out.contains("(5 rows, 3 batches)"), "{out}");
    assert!(out.contains("CQ-SYN-0001 at 1:1-1:6"), "{out}");
    assert!(out.contains("c1> cmd panic\nCROSSDB_PANIC"), "{out}");
    assert!(
        out.contains("connection c1: poisoned (ConnectionPoisoned)"),
        "{out}"
    );
    assert!(out.contains("unknown command `bogus`"), "{out}");
    assert!(out.ends_with("closed\n"), "{out}");
}

#[test]
#[cfg_attr(miri, ignore = "runs the demo as a process")]
fn bad_arguments_are_refused() {
    assert!(!demo(&["--scene", "9"], None).0);
    assert!(!demo(&["frobnicate"], None).0);
}
