//! The `crossdb-fuzz` binary end to end: `list`, and `replay` classifying every crash kind in a supervised child
//! (DB 6, JAM-733). Runs on every OS; coverage-guided `run` is Linux-only and runs in the nightly fuzz job. Not under
//! Miri, which cannot start processes.
#![cfg(not(miri))]

use std::path::PathBuf;
use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_crossdb-fuzz"))
}

fn input(name: &str, data: &[u8]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("crossdb-fuzz-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    path
}

fn replay(target: &str, file: &PathBuf) -> (i32, String) {
    // Only the hang waits for its limit; the others get the default 5 s, so a loaded machine cannot turn a slow
    // abort into a timeout.
    let timeout = if target == "selftest-hang" {
        "500"
    } else {
        "5000"
    };
    let out = bin()
        .args(["replay", target])
        .arg(file)
        .args(["--timeout-ms", timeout, "--memory-mb", "64"])
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn list_shows_the_targets_but_not_the_self_tests() {
    let out = bin().arg("list").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.lines().any(|l| l == "planted"), "{text}");
    assert!(!text.contains("selftest-"), "{text}");
}

#[test]
fn replay_classifies_each_crash_kind() {
    for (target, kind) in [
        ("selftest-hang", "timeout"),
        ("selftest-oom", "oom"),
        ("selftest-abort", "abort"),
    ] {
        let (code, text) = replay(target, &input(target, b"!"));
        assert_eq!(code, 1, "{target}: {text}");
        assert!(text.contains(&format!("kind={kind}")), "{target}: {text}");
        let (code, text) = replay(target, &input(&format!("{target}-ok"), b"ok"));
        assert_eq!(code, 0, "{target} on a good input: {text}");
    }
}

#[test]
fn replay_reports_a_panic_with_its_location() {
    // The planted bug: records 0x10, 0x20, then 0x30 with a 4-byte value.
    let mut data = b"PTLV\x01\x03\x00\x10\x00\x00\x20\x00\x00\x30\x04\x00abcd".to_vec();
    let crc = crc32c(&data);
    data.extend_from_slice(&crc.to_le_bytes());
    let (code, text) = replay("planted", &input("planted", &data));
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("kind=panic"), "{text}");
    assert!(text.contains("planted.rs:"), "{text}");
    assert!(text.contains("index out of bounds"), "{text}");
}

/// CRC-32C (Castagnoli), bitwise, so this test does not share code with the target it checks.
fn crc32c(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    !crc
}
