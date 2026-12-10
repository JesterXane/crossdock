//! The DB 13 demo runs end to end and shows each step.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::process::Command;

#[test]
fn the_demo_round_trips_refuses_both_corruptions_and_repairs_the_torn_write() {
    let work = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("page-demo-{}", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_crossdb-page-demo"))
        .arg("--work")
        .arg(&work)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for (id, n, size) in [
        ("16:0", 1000, "64 KiB"),
        ("16:1", 1001, "64 KiB"),
        ("20:0", 1000, "1 MiB"),
        ("26:0", 1000, "64 MiB"),
    ] {
        let line = format!("read {id}\x1b[0m ({size}): lsn 1, tuples [\"order {n} on page {id}\"");
        assert!(stdout.contains(&line), "{line}\n{stdout}");
    }
    assert!(
        stdout.contains("refused\x1b[0m: page 20:0: offset "),
        "{stdout}"
    );
    assert!(stdout.contains("checksum is 0x"), "{stdout}");
    assert!(
        stdout.contains("refused\x1b[0m: page 16:1: misdirected write, the bytes are page 16:0"),
        "{stdout}"
    );
    assert!(stdout.contains("repaired: [16:0]"), "{stdout}");
    assert!(
        stdout.contains("read 16:0\x1b[0m (64 KiB): lsn 4, tuples [\"order 1000, version 2\", \"status invoiced\"]"),
        "{stdout}"
    );
    assert!(stdout.contains("done"), "{stdout}");
    assert!(!work.exists(), "the demo cleans up after itself");
}
