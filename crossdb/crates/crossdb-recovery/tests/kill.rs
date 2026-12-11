//! Kill tests (DB 17 decision 14): this test binary runs itself as a child process that writes to a data directory,
//! and kills it (`SIGKILL` on Linux, `TerminateProcess` on Windows, through `Child::kill`) at five seeded points:
//! after a commit, mid-batch, during a checkpoint, during undo, and during redo of a second recovery. After each
//! kill the directory is recovered and checked: every commit the child acknowledged is there, and no row of a
//! transaction that recovery rolled back is.
//!
//! The 10,000-kill crash harness is machinery (JAM-1035); these few kills prove recovery works in `cargo test`.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

mod common;

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Duration;

use common::*;
use crossdb_recovery::{CheckpointOptions, Checkpointer, recover};
use crossdb_wal::Durability;

const MODE: &str = "CROSSDB_KILL_MODE";
const DIR: &str = "CROSSDB_KILL_DIR";
/// Pages the child writes rows to (page 0 holds nothing).
const PAGES: u64 = 8;

/// A small xorshift generator: the kill points come from a fixed seed, so a failure replays.
struct Seeded(u64);

impl Seeded {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn row(txn: u64) -> String {
    format!("txn {txn:06}")
}

fn out(line: &str) {
    let mut o = std::io::stdout().lock();
    writeln!(o, "{line}").unwrap();
    o.flush().unwrap();
}

/// The child: what it does depends on `CROSSDB_KILL_MODE`. It prints `ack <txn>` after each durable commit, and
/// marker lines the parent waits for.
#[test]
#[ignore = "the child process of the kill tests; they run it"]
fn child() {
    let (Ok(mode), Ok(dir)) = (std::env::var(MODE), std::env::var(DIR)) else {
        return;
    };
    let dir = Path::new(&dir);
    let db = open_raw(dir);
    out("recovering");
    recover(&db.wal, &db.cache, None).unwrap();
    out("recovered");
    let first = db.cache.page(page(1)).unwrap().is_none();
    if first {
        for p in 1..=PAGES {
            format(&db.cache, 1, p);
        }
        db.cache.commit(1, Durability::Durable).unwrap();
    }
    // Transaction IDs go on from the highest row on any page.
    let mut txn = (1..=PAGES)
        .flat_map(|p| rows(&db.cache, p))
        .filter_map(|r| r.strip_prefix("txn ").and_then(|n| n.parse::<u64>().ok()))
        .max()
        .unwrap_or(1)
        + 1_000;
    let mut next = || {
        txn += 1;
        txn
    };
    match mode.as_str() {
        // Commits forever; every 5th transaction is left open, and every 3rd commits relaxed (not acknowledged).
        "commits" | "checkpoint" => {
            let _ckpt = (mode == "checkpoint").then(|| {
                Checkpointer::start(
                    db.wal.clone(),
                    db.cache.clone(),
                    CheckpointOptions {
                        interval: Duration::from_millis(2),
                        log_bytes: 64 * 1024,
                    },
                    None,
                )
                .unwrap()
            });
            // Bounded so the pages never fill; the parent kills the child long before the end.
            for i in 0u64..10_000 {
                let t = next();
                insert(&db.cache, t, 1 + t % PAGES, &row(t));
                if i % 5 == 4 {
                    continue; // left open: a loser if the child dies
                }
                if i % 3 == 2 {
                    db.cache.commit(t, Durability::Relaxed).unwrap();
                } else {
                    db.cache.commit(t, Durability::Durable).unwrap();
                    out(&format!("ack {t}"));
                }
                if mode == "checkpoint" && i % 7 == 0 {
                    db.cache.flush().unwrap();
                }
            }
            std::thread::park();
        }
        // Acknowledges a few commits, then appends a large transaction without committing it.
        "mid-batch" => {
            for _ in 0..20 {
                let t = next();
                insert(&db.cache, t, 1 + t % PAGES, &row(t));
                db.cache.commit(t, Durability::Durable).unwrap();
                out(&format!("ack {t}"));
            }
            let t = next();
            out("open");
            for i in 0u64..10_000 {
                insert(&db.cache, t, 1 + i % PAGES, &row(t));
            }
            std::thread::park();
        }
        // One loser with 12,000 changes, all flushed to the log, none to the pages: the next recovery has a long undo.
        "big-loser" => {
            let t = next();
            for i in 0..12_000u64 {
                insert(&db.cache, t, 1 + i % PAGES, &row(t));
            }
            db.wal.flush_past(db.wal.next_lsn() - 8).unwrap();
            out("ready");
            std::thread::park();
        }
        // 12,001 commits, none written to the pages: the next recovery has a long redo.
        "many-commits" => {
            for _ in 0..12_000 {
                let t = next();
                insert(&db.cache, t, 1 + t % PAGES, &row(t));
                db.cache.commit(t, Durability::Relaxed).unwrap();
            }
            let t = next();
            insert(&db.cache, t, 1, &row(t));
            db.cache.commit(t, Durability::Durable).unwrap();
            out("ready");
            std::thread::park();
        }
        // Only recovers (above), then waits to be killed.
        "recover" => std::thread::park(),
        other => panic!("unknown mode {other}"),
    }
}

struct Running {
    child: Child,
    lines: BufReader<ChildStdout>,
    acked: BTreeSet<u64>,
}

fn spawn(mode: &str, dir: &Path) -> Running {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(MODE, mode)
        .env(DIR, dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let lines = BufReader::new(child.stdout.take().unwrap());
    Running {
        child,
        lines,
        acked: BTreeSet::new(),
    }
}

impl Running {
    /// Reads the child's output until the line `marker`, collecting acknowledgements on the way.
    fn until(&mut self, marker: &str) {
        let mut line = String::new();
        loop {
            line.clear();
            assert!(
                self.lines.read_line(&mut line).unwrap() > 0,
                "the child ended before printing {marker:?}"
            );
            let l = line.trim_end();
            if let Some(t) = l.strip_prefix("ack ") {
                self.acked.insert(t.parse().unwrap());
            }
            // libtest prints `test child ... ` with no newline, so the child's first line ends with its first marker.
            if l == marker || l.ends_with(&format!(" {marker}")) {
                return;
            }
        }
    }

    /// Reads until `n` more acknowledgements.
    fn acks(&mut self, n: usize) {
        let want = self.acked.len() + n;
        let mut line = String::new();
        while self.acked.len() < want {
            line.clear();
            assert!(
                self.lines.read_line(&mut line).unwrap() > 0,
                "the child ended"
            );
            if let Some(t) = line.trim_end().strip_prefix("ack ") {
                self.acked.insert(t.parse().unwrap());
            }
        }
    }

    fn kill(mut self) -> BTreeSet<u64> {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.acked
    }
}

/// Recovers `dir` and checks it: every acknowledged transaction's row is there; no loser's row is.
fn check(dir: &Path, acked: &BTreeSet<u64>) -> crossdb_recovery::RecoveryReport {
    let (db, report) = open(dir, None);
    let present: BTreeSet<u64> = (1..=PAGES)
        .flat_map(|p| rows(&db.cache, p))
        .map(|r| r.strip_prefix("txn ").unwrap().parse().unwrap())
        .collect();
    let missing: Vec<_> = acked.difference(&present).collect();
    assert!(missing.is_empty(), "acknowledged but lost: {missing:?}");
    for l in &report.losers {
        assert!(!present.contains(&l.txn), "loser {} has rows", l.txn);
    }
    assert!(db.cache.active().is_empty());
    report
}

#[test]
fn kills_after_a_commit_mid_batch_and_during_a_checkpoint_lose_no_acknowledged_commit() {
    let mut seed = Seeded(0x00db_1700_0000_0001);
    let dir = scratch("kill-run");
    let mut acked = BTreeSet::new();
    // 1. After a commit: killed right after a seeded number of acknowledgements.
    let mut c = spawn("commits", &dir);
    c.acks(1 + seed.below(40) as usize);
    acked.extend(c.kill());
    check(&dir, &acked);
    // 2. Mid-batch: killed while a large transaction is being appended.
    let mut c = spawn("mid-batch", &dir);
    c.until("open");
    std::thread::sleep(Duration::from_millis(seed.below(20)));
    acked.extend(c.kill());
    check(&dir, &acked);
    // 3. During a checkpoint: checkpoints every 2 ms and on log size, killed after a seeded number of commits.
    let mut c = spawn("checkpoint", &dir);
    c.acks(20 + seed.below(80) as usize);
    acked.extend(c.kill());
    check(&dir, &acked);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn copy_dir(from: &Path, to: &Path) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// What the log holds for transactions other than 1 (which formats the pages), read without recovering: the CLRs
/// and abort records that reached the disk, and whether the control file names a newer checkpoint than `before`.
fn durable(dir: &Path, before: u64) -> (usize, usize, bool) {
    let db = open_raw(dir);
    let from = db
        .wal
        .latest_checkpoint()
        .unwrap()
        .map_or(db.wal.scan_start(), |(_, c)| c.begin_lsn);
    let (mut clrs, mut aborts) = (0, 0);
    for r in db.wal.reader(from).unwrap() {
        let r = r.unwrap();
        match r.body.kind_name() {
            "clr" if r.txn != 1 => clrs += 1,
            "abort" if r.txn != 1 => aborts += 1,
            _ => {}
        }
    }
    (clrs, aborts, db.wal.checkpoint_lsn() != before)
}

fn checkpoint_lsn(dir: &Path) -> u64 {
    open_raw(dir).wal.checkpoint_lsn()
}

/// Recovers a copy of `prepared` in a child and kills it after a delay, growing from `first_ms`, until `landed` says
/// the kill came at the point wanted; returns that copy.
fn kill_recovery_until(
    prepared: &Path,
    first_ms: u64,
    landed: impl Fn(&Path) -> bool,
) -> std::path::PathBuf {
    let copy = prepared.with_extension("attempt");
    for attempt in 0..80u64 {
        copy_dir(prepared, &copy);
        let mut c = spawn("recover", &copy);
        c.until("recovering");
        std::thread::sleep(Duration::from_millis(first_ms + attempt * 25));
        c.kill();
        if landed(&copy) {
            return copy;
        }
    }
    panic!("no kill landed where it was meant to in 80 attempts");
}

#[test]
fn kills_during_undo_and_during_a_second_redo_lose_no_acknowledged_commit() {
    let mut seed = Seeded(0x00db_1700_0000_0002);
    // 4. During undo: a loser of 12,000 changes, all in the log and none in the pages. A recovery is killed after
    //    some of its CLRs reached the disk and before the abort record did.
    let dir = scratch("kill-undo");
    let mut c = spawn("big-loser", &dir);
    c.until("ready");
    let acked = c.kill();
    let copy = kill_recovery_until(&dir, seed.below(50), |d| {
        let (clrs, aborts, _) = durable(d, 0);
        clrs > 0 && aborts == 0
    });
    let (first, _, _) = durable(&copy, 0);
    let report = check(&copy, &acked);
    assert_eq!(
        report.losers.len(),
        1,
        "the second recovery finished the undo"
    );
    assert_eq!(
        first as u64 + report.losers[0].clrs,
        12_000,
        "each change compensated once, never twice"
    );
    std::fs::remove_dir_all(&copy).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    // 5. During redo of a second recovery: 12,000 commits never written to the pages. The first recovery is killed
    //    before its end checkpoint (with no loser, that is during analysis or redo, mostly redo); the second runs to
    //    the end and every commit is there.
    let dir = scratch("kill-redo");
    let mut c = spawn("many-commits", &dir);
    c.until("ready");
    let acked = c.kill(); // this mode prints no acknowledgements: the count of rows below checks its commits
    let before = checkpoint_lsn(&dir);
    let copy = kill_recovery_until(&dir, seed.below(20), |d| !durable(d, before).2);
    check(&copy, &acked);
    let (db, report) = open(&copy, None);
    assert!(report.losers.is_empty());
    let n: usize = (1..=PAGES).map(|p| rows(&db.cache, p).len()).sum();
    assert_eq!(n, 12_001, "every commit survived");
    drop(db);
    std::fs::remove_dir_all(&copy).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}
