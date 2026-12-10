//! The DB 13 demo runs end to end and shows each step.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::process::Command;

#[test]
fn the_demo_round_trips_quarantines_repairs_and_reports_metrics() {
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
    for line in [
        // 2: quarantined, refused, released.
        "event=page.checksum_failed file=crossdb.data.20 page=20:0 offset=4096 problem=checksum",
        "event=page.quarantined file=crossdb.data.20 page=20:0 code=PageChecksumMismatch",
        "refused\x1b[0m: page 20:0: offset 4096 (checksum): checksum is 0x",
        "refused\x1b[0m: page 20:0: quarantined",
        "write refused\x1b[0m: page 20:0 is quarantined",
        "event=page.released file=crossdb.data.20 page=20:0 reason=\"operator: rewriting the page\"",
        "read 20:0\x1b[0m (1 MiB): lsn 2, tuples [\"rewritten\"]",
        // 3: the misdirected page repaired by the read.
        "event=page.checksum_failed file=crossdb.data.16 page=16:1 offset=69632 problem=misdirected found=16:0",
        "event=page.torn_repaired file=crossdb.data.16 page=16:1 sequence=2",
        // 4: the torn page repaired on reopen.
        "event=page.torn_repaired file=crossdb.data.16 page=16:0 sequence=3",
        "repaired: [16:0]",
        "read 16:0\x1b[0m (64 KiB): lsn 4, tuples [\"order 1000, version 2\", \"status invoiced\"]",
        // 5: metrics.
        "crossdb.page.allocated {class=16} = 2",
        "crossdb.page.allocated {class=20} = 1",
        "crossdb.page.allocated {class=26} = 1",
        "crossdb.page.writes {class=16} = 1",
    ] {
        assert!(stdout.contains(line), "{line}\n{stdout}");
    }
    assert!(stdout.contains("done"), "{stdout}");
    assert!(!work.exists(), "the demo cleans up after itself");
}
