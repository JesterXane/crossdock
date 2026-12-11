//! Recovery, rollback and checkpoints in one process (DB 17). A "crash" here drops the cache without writing its
//! pages: the log holds every record appended (dropping the log flushes its open batch), the data files hold none of
//! the changes. `kill.rs` kills a real child process.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use crossdb_diag::metrics::MetricValue;
use crossdb_diag::telemetry::Config;
use crossdb_diag::{Code, Diagnostic, Telemetry};
use crossdb_page::{CheckpointSource, PageId};
use crossdb_recovery::{CheckpointOptions, Checkpointer, RecoveryError, Trigger, recover};
use crossdb_wal::{Durability, PageChange, RecordBody, RowOp};

fn names(db: &Db, prefix: &str) -> Vec<&'static str> {
    db.sink
        .events()
        .iter()
        .map(|e| e.name())
        .filter(|n| n.starts_with(prefix))
        .collect()
}

#[test]
fn a_new_directory_recovers_to_nothing_and_takes_a_checkpoint() {
    let dir = scratch("new");
    let (db, report) = open(&dir, None);
    assert_eq!(report.checkpoint, 0);
    assert!(report.losers.is_empty() && report.committed.is_empty());
    assert_eq!(report.records_redone, 0);
    let taken = report.taken.expect("a checkpoint at the end of recovery");
    assert_eq!(db.wal.checkpoint_lsn(), taken.lsn);
    let mut ours = names(&db, "recovery.");
    ours.extend(names(&db, "checkpoint."));
    assert_eq!(
        ours,
        ["recovery.started", "recovery.finished", "checkpoint.taken"]
    );
    drop(db);
    // The next recovery starts from that checkpoint.
    let (_, report) = open(&dir, None);
    assert_eq!(report.checkpoint, taken.lsn);
    assert_eq!(report.analysis_start, taken.checkpoint.begin_lsn);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn committed_changes_are_redone_and_a_loser_is_undone() {
    let dir = scratch("redo-undo");
    let (db, _) = open(&dir, None);
    format(&db.cache, 1, 0);
    insert(&db.cache, 1, 0, "order 1001");
    db.cache.commit(1, Durability::Durable).unwrap();
    insert(&db.cache, 2, 0, "order 1002");
    db.cache.commit(2, Durability::Relaxed).unwrap();
    // Transaction 3 never commits: a loser.
    insert(&db.cache, 3, 0, "order 1003, never committed");
    insert(&db.cache, 3, 0, "order 1004, never committed");
    assert_eq!(rows(&db.cache, 0).len(), 4);
    drop(db); // the crash: no page was written

    let (db, report) = open(&dir, None);
    assert_eq!(report.committed, [1, 2]);
    assert_eq!(report.losers.len(), 1);
    assert_eq!((report.losers[0].txn, report.losers[0].clrs), (3, 2));
    assert_eq!(report.records_redone, 5);
    assert_eq!(report.pages_redone, [page(0)]);
    assert_eq!(rows(&db.cache, 0), ["order 1001", "order 1002"]);
    let undone = names(&db, "recovery.loser_undone");
    assert_eq!(undone.len(), 1);
    // The CLRs and the abort record are in the log, after transaction 3's changes.
    let kinds: Vec<_> = db
        .wal
        .reader(report.redo_start)
        .unwrap()
        .map(Result::unwrap)
        .filter(|r| r.txn == 3)
        .map(|r| r.body.kind_name())
        .collect();
    assert_eq!(kinds, ["change", "change", "clr", "clr", "abort"]);
    drop(db);

    // A second recovery redoes the same history (pages still unwritten) and finds no loser.
    let (db, report) = open(&dir, None);
    assert!(report.losers.is_empty());
    assert_eq!(rows(&db.cache, 0), ["order 1001", "order 1002"]);
    drop(db); // Windows refuses to delete files that are still open
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pages_written_before_the_crash_are_not_redone() {
    let dir = scratch("written");
    let (db, _) = open(&dir, None);
    format(&db.cache, 1, 0);
    insert(&db.cache, 1, 0, "kept");
    db.cache.commit(1, Durability::Durable).unwrap();
    assert_eq!(db.cache.flush().unwrap(), 1);
    assert!(db.cache.capture().pages.is_empty(), "the page is clean");
    drop(db);
    let (db, report) = open(&dir, None);
    assert_eq!(report.records_redone, 0, "the page LSN is the record's");
    assert_eq!(rows(&db.cache, 0), ["kept"]);
    drop(db); // Windows refuses to delete files that are still open
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_runtime_rollback_undoes_insert_replace_and_delete_with_clrs() {
    let dir = scratch("rollback");
    let (db, _) = open(&dir, None);
    format(&db.cache, 1, 0);
    insert(&db.cache, 1, 0, "a");
    insert(&db.cache, 1, 0, "b");
    db.cache.commit(1, Durability::Durable).unwrap();
    let before = db.cache.page(page(0)).unwrap().unwrap();
    insert(&db.cache, 2, 0, "c");
    db.cache
        .change(
            2,
            PageChange {
                page: page(0),
                slot: 0,
                op: RowOp::Replace {
                    old: tuple(b"a"),
                    new: tuple(b"a, replaced"),
                }
                .into(),
            },
        )
        .unwrap();
    db.cache
        .change(
            2,
            PageChange {
                page: page(0),
                slot: 1,
                op: RowOp::Delete { old: tuple(b"b") }.into(),
            },
        )
        .unwrap();
    assert_eq!(rows(&db.cache, 0), ["a, replaced", "c"]);
    let abort = db.cache.rollback(2).unwrap().abort_lsn;
    assert_eq!(rows(&db.cache, 0), ["a", "b"]);
    assert!(db.cache.active().is_empty());
    let r = db.wal.read_at(abort).unwrap();
    assert!(matches!(r.body, RecordBody::Abort));
    // The page holds the same rows in the same slots; only its LSN moved on.
    let after = db.cache.page(page(0)).unwrap().unwrap();
    assert_eq!(rows(&db.cache, 0), ["a", "b"]);
    assert_eq!(before.len(), after.len());
    drop(db);
    let (db, report) = open(&dir, None);
    assert!(report.losers.is_empty());
    assert_eq!(rows(&db.cache, 0), ["a", "b"]);
    drop(db); // Windows refuses to delete files that are still open
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_change_that_does_not_apply_is_refused_and_not_logged() {
    let dir = scratch("refused");
    let (db, _) = open(&dir, None);
    let next = db.wal.next_lsn();
    // Page 0 is not formatted yet.
    let e = db
        .cache
        .change(
            1,
            PageChange {
                page: page(0),
                slot: 0,
                op: RowOp::Insert { new: tuple(b"x") }.into(),
            },
        )
        .unwrap_err();
    assert_eq!(e.code(), Code::InvalidArgument);
    assert_eq!(db.wal.next_lsn(), next, "nothing was appended");
    assert!(db.cache.active().is_empty());
    assert_eq!(
        db.cache.commit(9, Durability::Durable).unwrap_err().code(),
        Code::InvalidArgument
    );
    drop(db); // Windows refuses to delete files that are still open
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_fuzzy_checkpoint_keeps_an_older_loser_and_recovery_starts_at_its_begin_lsn() {
    let dir = scratch("fuzzy");
    let (db, _) = open(&dir, None);
    for p in 0..=10 {
        format(&db.cache, 1, p);
    }
    db.cache.commit(1, Durability::Durable).unwrap();
    // Transaction 2 starts before the checkpoint and never commits.
    insert(&db.cache, 2, 0, "loser");
    let ckpt = Checkpointer::start(
        db.wal.clone(),
        db.cache.clone(),
        CheckpointOptions::default(),
        None,
    )
    .unwrap();
    let taken = ckpt.take(Trigger::Request).unwrap().unwrap();
    assert_eq!(taken.checkpoint.txns.len(), 1);
    assert_eq!(taken.checkpoint.txns[0].txn, 2);
    assert_eq!(taken.checkpoint.pages.len(), 11);
    // Many commits after it: about six segments, so the scan start moves far past the loser.
    let body = "x".repeat(3000);
    for t in 3..140 {
        insert(&db.cache, t, 1 + t % 10, &body[..]);
        db.cache
            .commit(t, Durability::Durable)
            .unwrap_or_else(|_| panic!("{t}"));
    }
    drop(ckpt);
    drop(db);
    let (db, report) = open(&dir, None);
    assert_eq!(report.checkpoint, taken.lsn);
    assert_eq!(report.analysis_start, taken.checkpoint.begin_lsn);
    assert!(report.redo_start < report.analysis_start || report.redo_start == 0);
    assert_eq!(report.losers.len(), 1);
    assert_eq!(report.losers[0].txn, 2);
    assert!(rows(&db.cache, 0).is_empty());
    drop(db); // Windows refuses to delete files that are still open
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_change_to_a_page_with_no_format_record_is_a_log_gap() {
    let dir = scratch("gap");
    let (db, _) = open(&dir, None);
    // Bypass the cache: a change to page 5, which was never formatted.
    let a = db
        .wal
        .append(
            1,
            0,
            &RecordBody::Change(PageChange {
                page: page(5),
                slot: 0,
                op: RowOp::Insert { new: tuple(b"x") }.into(),
            }),
        )
        .unwrap();
    db.wal.commit(1, a.lsn, Durability::Durable).unwrap();
    drop(db);
    let db = open_raw(&dir);
    let e = recover(&db.wal, &db.cache, None).unwrap_err();
    assert_eq!(e.code(), Code::RecoveryLogGap, "{e}");
    assert!(matches!(e, RecoveryError::LogGap { lsn, .. } if lsn == a.lsn));
    drop(db); // Windows refuses to delete files that are still open
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_checkpointer_takes_checkpoints_by_time_and_by_log_size() {
    let wait = |db: &Db, n: usize| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while names(db, "checkpoint.taken").len() < n {
            assert!(Instant::now() < deadline, "no checkpoint");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let dir = scratch("trigger");
    let (db, _) = open(&dir, None);
    let start = names(&db, "checkpoint.taken").len();
    let by_time = Checkpointer::start(
        db.wal.clone(),
        db.cache.clone(),
        CheckpointOptions {
            interval: Duration::from_millis(20),
            log_bytes: 1 << 40,
        },
        None,
    )
    .unwrap();
    wait(&db, start + 2);
    drop(by_time);
    let n = names(&db, "checkpoint.taken").len();
    let by_log = Checkpointer::start(
        db.wal.clone(),
        db.cache.clone(),
        CheckpointOptions {
            interval: Duration::from_secs(3600),
            log_bytes: 2 * SEG,
        },
        None,
    )
    .unwrap();
    format(&db.cache, 1, 0);
    db.cache.commit(1, Durability::Durable).unwrap();
    let body = "y".repeat(3000);
    for t in 2..60 {
        insert(&db.cache, t, 0, &body[..]);
        db.cache.rollback(t).unwrap();
        db.wal.flush_past(db.wal.next_lsn() - 8).unwrap();
    }
    wait(&db, n + 1);
    assert!(by_log.last_error().is_none());
    let triggers: Vec<_> = db
        .sink
        .events()
        .iter()
        .filter_map(|e| match e {
            crossdb_sys::events::Event::CheckpointTaken { trigger, .. } => Some(*trigger),
            _ => None,
        })
        .collect();
    assert!(
        triggers.contains(&"time") && triggers.contains(&"log"),
        "{triggers:?}"
    );
    drop(by_log);
    drop(db); // Windows refuses to delete files that are still open
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn recovery_and_checkpoint_metrics_reach_the_telemetry_hub() {
    let dir = scratch("metrics");
    let t = Arc::new(Telemetry::new(Config::default()));
    let (db, _) = open(&dir, Some(&t));
    format(&db.cache, 1, 0);
    insert(&db.cache, 1, 0, "metered");
    insert(&db.cache, 2, 0, "loser");
    db.cache.commit(1, Durability::Durable).unwrap();
    drop(db);
    let (db, report) = open(&dir, Some(&t));
    assert_eq!(report.losers.len(), 1);
    let snap = t.metrics().snapshot(0);
    let find = |name: &str, attr: Option<(&str, &str)>| {
        snap.points
            .iter()
            .find(|p| {
                p.descriptor.name == name
                    && attr.is_none_or(|(k, v)| {
                        p.attributes
                            .iter()
                            .any(|f| f.key == k && f.value.to_string() == v)
                    })
            })
            .map(|p| p.value.clone())
            .unwrap_or_else(|| panic!("{name} {attr:?}"))
    };
    assert_eq!(
        find("crossdb.recovery.txns_undone", None),
        MetricValue::Counter(1)
    );
    assert_eq!(
        find("crossdb.recovery.pages_redone", None),
        MetricValue::Counter(1)
    );
    assert!(matches!(
        find("crossdb.recovery.log_bytes", None),
        MetricValue::Counter(n) if n > 0
    ));
    assert_eq!(
        find("crossdb.checkpoint.count", Some(("trigger", "recovery"))),
        MetricValue::Counter(2)
    );
    for phase in ["analysis", "redo", "undo"] {
        assert!(matches!(
            find("crossdb.recovery.phase.duration", Some(("phase", phase))),
            MetricValue::Histogram(h) if h.count == 2
        ));
    }
    assert!(matches!(
        find("crossdb.checkpoint.lsn", None),
        MetricValue::Gauge(n) if n > 0
    ));
    // Registered once, however many recoveries report to the hub.
    let phases = snap
        .points
        .iter()
        .filter(|p| p.descriptor.name == "crossdb.recovery.phase.duration")
        .count();
    assert_eq!(phases, 3);
    let _: PageId = page(0);
    drop(db); // Windows refuses to delete files that are still open
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_writers_changes_stay_private_until_commit_and_pins_keep_old_versions() {
    let dir = scratch("versions");
    let (db, _) = open(&dir, None);
    format(&db.cache, 1, 0);
    insert(&db.cache, 1, 0, "v1");
    db.cache.commit(1, Durability::Durable).unwrap();
    let old = db.cache.pin();
    db.cache.begin_private(2).unwrap();
    // A second writer, and changes by any other transaction, are refused while transaction 2 is the writer.
    assert!(db.cache.begin_private(3).is_err());
    let other = PageChange {
        page: page(0),
        slot: 1,
        op: RowOp::Insert { new: tuple(b"x") }.into(),
    };
    assert!(db.cache.change(3, other.clone()).is_err());
    db.cache.change(2, other).unwrap();
    assert_eq!(rows(&db.cache, 0), ["v1"]);
    let mine = db.cache.page_for(2, page(0)).unwrap().unwrap();
    assert_eq!(
        crossdb_page::row::RowPage::trusted(&mine[..]).slot_count(),
        2
    );
    // Nothing private is written by a flush.
    db.cache.flush().unwrap();
    assert_eq!(db.cache.commit_pages(2, Durability::Durable).unwrap().1, 1);
    assert_eq!(rows(&db.cache, 0), ["v1", "x"]);
    let at = db.cache.page_at(old, page(0)).unwrap().unwrap();
    assert_eq!(crossdb_page::row::RowPage::trusted(&at[..]).slot_count(), 1);
    assert_eq!(db.cache.versions(page(0)), 2);
    db.cache.unpin(old);
    assert_eq!(db.cache.versions(page(0)), 1);
    assert!(db.cache.page_at(old, page(0)).is_err());
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
