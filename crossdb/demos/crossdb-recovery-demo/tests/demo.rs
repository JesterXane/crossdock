//! The DB 17 demo runs end to end on a table of orders and shows each step, and the by-hand subcommands work on a directory.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_crossdb-recovery-demo"))
        .args(args)
        .output()
        .unwrap()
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

fn scratch(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("recovery-demo-{name}-{}", std::process::id()))
}

#[test]
fn the_demo_kills_a_writer_recovers_every_acknowledged_order_and_undoes_the_loser_on_a_table() {
    let work = scratch("full");
    let output = run(&["--work", work.to_str().unwrap()]);
    let out = stdout(&output);
    assert!(
        output.status.success(),
        "{out}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for line in [
        // 1: the child, its fuzzy checkpoint and the kill.
        "fuzzy checkpoint at LSN ",
        "taken while commits ran: ",
        "loser: transaction ",
        "placed orders 11001 and 11002 and stays open",
        "killed the child with its loser open: 60 acknowledged orders",
        // 2: the three passes and the checkpoint that ends recovery.
        "event=recovery.started checkpoint=",
        "analysis: from the checkpoint at LSN ",
        "1 loser(s)",
        "redo: from LSN ",
        "rolled back with 4 CLR(s)",
        "event=recovery.loser_undone txn=",
        "clrs=4",
        "event=checkpoint.taken",
        "trigger=recovery",
        // 3: the orders.
        "all 60 acknowledged orders read back (orders 1001..=1060)",
        "'s orders are gone: no order 11001 or 11002; 60 orders in all",
        // 4: metrics and the freed segments.
        "crossdb.recovery.txns_undone = 1",
        "crossdb.recovery.phase.duration {phase=redo} = count 1",
        "crossdb.checkpoint.count {trigger=recovery} = 1",
        "segment(s) no longer kept",
        "event=wal.segment_recycled",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    assert!(out.contains("done"), "{out}");
    assert!(!work.exists(), "the demo cleans up after itself");
}

#[test]
fn the_by_hand_subcommands_write_kill_recover_checkpoint_and_dump() {
    let dir = scratch("hand");
    let d = dir.to_str().unwrap();
    let w = run(&["write", d, "5"]);
    assert!(w.status.success());
    assert!(stdout(&w).contains("committed orders 1001..=1005"));
    assert!(stdout(&w).contains("trigger=shutdown"));
    let k = run(&["kill-during", d]);
    assert!(stdout(&k).contains("killed the child with its loser open: 60 acknowledged orders"));
    let r = run(&["recover", d]);
    assert!(
        stdout(&r).contains("rolled back with 4 CLR(s)"),
        "{}",
        stdout(&r)
    );
    let c = run(&["checkpoint", d]);
    assert!(
        stdout(&c).contains("0 active transaction(s)"),
        "{}",
        stdout(&c)
    );
    let dump = run(&["dump", d]);
    let out = stdout(&dump);
    assert!(
        out.contains("65 orders")
            && out.contains("  1001: placed")
            && out.contains("  1065: placed"),
        "{out}"
    );
    assert!(!out.contains("11006"), "{out}");
    assert_eq!(run(&["bogus"]).status.code(), Some(2));
    std::fs::remove_dir_all(&dir).unwrap();
}
