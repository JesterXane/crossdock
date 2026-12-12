//! Single-writer transactions (DB 28a): commit, rollback, snapshots, the writer queue, the age limit, restarts and
//! crashes. A "crash" drops the engine without closing it: the log keeps every record appended (dropping the log
//! flushes its open batch), the data files keep only what a flush or close wrote.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crossdb_diag::metrics::MetricValue;
use crossdb_diag::telemetry::Config;
use crossdb_diag::{Code, Diagnostic, Telemetry};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::{CheckpointSource, PageId};
use crossdb_sys::events::RecordingSink;
use crossdb_txn::{Engine, EngineOptions, TxnError, tuple};
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{Durability, RecordBody, WalOptions};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-txn-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn options() -> EngineOptions {
    EngineOptions {
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE,
            ..WalOptions::default()
        },
        ..EngineOptions::default()
    }
}

struct Db {
    engine: Engine,
    sink: Arc<RecordingSink>,
}

fn open_with(dir: &Path, options: EngineOptions, telemetry: Option<&Arc<Telemetry>>) -> Db {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
    let engine = Engine::open(storage, telemetry, options).unwrap();
    Db { engine, sink }
}

fn open(dir: &Path) -> Db {
    open_with(dir, options(), None)
}

fn page(index: u64) -> PageId {
    PageId::new(16, index).unwrap()
}

fn text(rows: Vec<crossdb_txn::Row>) -> Vec<String> {
    rows.iter()
        .map(|r| String::from_utf8(r.body().to_vec()).unwrap())
        .collect()
}

fn names(db: &Db, prefix: &str) -> Vec<String> {
    db.sink
        .events()
        .iter()
        .map(|e| e.kv_line())
        .filter(|l| l.starts_with(&format!("event={prefix}")))
        .collect()
}

/// Formats page 0 and inserts `rows`, committed.
fn seed(engine: &Engine, rows: &[&str]) {
    let mut w = engine.begin_write().unwrap();
    w.format(page(0)).unwrap();
    for r in rows {
        w.insert(page(0), &tuple(r.as_bytes())).unwrap();
    }
    w.commit().unwrap();
}

fn read_rows(engine: &Engine) -> Vec<String> {
    text(engine.begin_read().rows(page(0)).unwrap())
}

#[test]
fn a_commit_survives_a_clean_restart_and_a_crash() {
    let dir = scratch("commit");
    let db = open(&dir);
    seed(&db.engine, &["order 1001", "order 1002"]);
    let taken = db.engine.close().unwrap().expect("a shutdown checkpoint");
    assert!(taken.checkpoint.txns.is_empty() && taken.checkpoint.pages.is_empty());

    let db = open(&dir);
    assert_eq!(db.engine.recovery().records_redone, 0);
    assert_eq!(read_rows(&db.engine), ["order 1001", "order 1002"]);
    let mut w = db.engine.begin_write().unwrap();
    w.insert(page(0), &tuple(b"order 1003")).unwrap();
    let c = w.commit().unwrap();
    assert!(c.lsn.is_some() && c.pages == 1);
    drop(db); // the crash: page 0's new version was never written

    let db = open(&dir);
    assert_eq!(db.engine.recovery().committed, [c.txn]);
    assert!(db.engine.recovery().losers.is_empty());
    assert_eq!(
        read_rows(&db.engine),
        ["order 1001", "order 1002", "order 1003"]
    );
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_rollback_leaves_no_trace_now_or_after_a_crash() {
    let dir = scratch("rollback");
    let db = open(&dir);
    seed(&db.engine, &["a", "b"]);
    let before = db.engine.cache().page(page(0)).unwrap().unwrap();
    let mut w = db.engine.begin_write().unwrap();
    w.replace(page(0), 0, &tuple(b"a, replaced")).unwrap();
    w.delete(page(0), 1).unwrap();
    w.insert(page(0), &tuple(b"c")).unwrap();
    assert_eq!(text(w.rows(page(0)).unwrap()), ["a, replaced", "c"]);
    let r = w.rollback().unwrap();
    assert_eq!(r.clrs, 3);
    let abort = r.abort_lsn.unwrap();
    assert!(matches!(
        db.engine.wal().read_at(abort).unwrap().body,
        RecordBody::Abort
    ));
    // The committed page's content did not change; only its LSN moved to the abort record (DB 14 decision 19).
    let after = db.engine.cache().page(page(0)).unwrap().unwrap();
    let mut expected = before.to_vec();
    crossdb_page::header::set_lsn(&mut expected, abort);
    assert_eq!(after.to_vec(), expected);
    assert_eq!(read_rows(&db.engine), ["a", "b"]);
    assert!(db.engine.cache().active().is_empty());
    assert_eq!(names(&db, "txn.rollback").len(), 1);
    drop(db);

    let db = open(&dir);
    assert!(db.engine.recovery().losers.is_empty());
    assert_eq!(read_rows(&db.engine), ["a", "b"]);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A rollback after its changes were flushed and checkpointed, but before its CLRs were: the next checkpoint begins
/// past the changes, so restart must not redo the CLRs on pages that never held them (no-steal, DB 14 decision 19).
#[test]
fn a_rollback_that_spans_a_checkpoint_survives_a_clean_restart_and_a_crash() {
    for crash in [false, true] {
        let dir = scratch("rollback-checkpoint");
        let db = open(&dir);
        seed(&db.engine, &["a", "b"]);
        let mut w = db.engine.begin_write().unwrap();
        for i in 0..40 {
            w.insert(page(0), &tuple(format!("doomed {i}").as_bytes()))
                .unwrap();
        }
        db.engine.checkpoint().unwrap();
        w.insert(page(0), &tuple(b"doomed, after the checkpoint"))
            .unwrap();
        w.rollback().unwrap();
        assert_eq!(read_rows(&db.engine), ["a", "b"]);
        if crash {
            db.engine.checkpoint().unwrap();
            drop(db);
        } else {
            db.engine.close().unwrap();
        }

        let db = open(&dir);
        assert!(db.engine.recovery().losers.is_empty());
        assert_eq!(read_rows(&db.engine), ["a", "b"]);
        let mut w = db.engine.begin_write().unwrap();
        w.insert(page(0), &tuple(b"c")).unwrap();
        w.commit().unwrap();
        drop(db);
        let db = open(&dir);
        assert_eq!(read_rows(&db.engine), ["a", "b", "c"]);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn dropping_an_uncommitted_write_rolls_it_back_and_frees_the_turn() {
    let dir = scratch("drop");
    let db = open(&dir);
    seed(&db.engine, &["kept"]);
    {
        let mut w = db.engine.begin_write().unwrap();
        w.insert(page(0), &tuple(b"dropped")).unwrap();
    }
    assert_eq!(read_rows(&db.engine), ["kept"]);
    let rolled = names(&db, "txn.rollback");
    assert_eq!(rolled.len(), 1);
    assert!(rolled[0].contains("clrs=1"), "{rolled:?}");
    // The next writer gets the turn at once.
    let w = db.engine.begin_write().unwrap();
    assert_eq!(text(w.rows(page(0)).unwrap()), ["kept"]);
    drop(w);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_reader_keeps_its_snapshot_while_the_writer_commits() {
    let dir = scratch("snapshot");
    let db = open(&dir);
    seed(&db.engine, &["v1"]);
    let old = db.engine.begin_read();
    let mut w = db.engine.begin_write().unwrap();
    w.replace(page(0), 0, &tuple(b"v2")).unwrap();
    w.insert(page(0), &tuple(b"v2, second row")).unwrap();
    // Readers never see the writer's uncommitted changes; the writer sees its own.
    assert_eq!(text(old.rows(page(0)).unwrap()), ["v1"]);
    assert_eq!(read_rows(&db.engine), ["v1"]);
    assert_eq!(text(w.rows(page(0)).unwrap()), ["v2", "v2, second row"]);
    w.commit().unwrap();
    // The old reader still sees v1; a new one sees the whole commit.
    assert_eq!(text(old.rows(page(0)).unwrap()), ["v1"]);
    assert_eq!(read_rows(&db.engine), ["v2", "v2, second row"]);
    // A small change keeps row undo, not a page copy (DB 28 decision 11): one page version, and two row versions,
    // slot 0's v1 and slot 1's "no tuple".
    assert_eq!(db.engine.cache().versions(page(0)), 1);
    assert_eq!(db.engine.cache().row_undo_commits(page(0)), 1);
    assert_eq!(db.engine.mvcc().stats().versions, 2);
    drop(old);
    // Nothing can see v1 any more: its row versions are dropped.
    assert_eq!(db.engine.cache().row_undo_commits(page(0)), 0);
    assert_eq!(db.engine.mvcc().stats().versions, 0);
    assert_eq!(db.engine.readers(), 0);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn readers_on_other_threads_never_see_a_partial_commit() {
    let dir = scratch("threads");
    let db = open(&dir);
    let engine = &db.engine;
    let mut w = engine.begin_write().unwrap();
    w.format(page(0)).unwrap();
    w.format(page(1)).unwrap();
    w.insert(page(0), &tuple(b"0")).unwrap();
    w.insert(page(1), &tuple(b"0")).unwrap();
    w.commit().unwrap();
    std::thread::scope(|s| {
        let readers: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(move || {
                    let mut seen = 0;
                    while seen < 50 {
                        let r = engine.begin_read();
                        // Each commit writes the same number to both pages: a snapshot sees them equal.
                        let a = text(r.rows(page(0)).unwrap());
                        let b = text(r.rows(page(1)).unwrap());
                        assert_eq!(a, b);
                        seen = a[0].parse().unwrap();
                    }
                })
            })
            .collect();
        for n in 1..=50 {
            let mut w = engine.begin_write().unwrap();
            let v = tuple(n.to_string().as_bytes());
            w.replace(page(0), 0, &v).unwrap();
            w.replace(page(1), 0, &v).unwrap();
            w.commit_with(Durability::Relaxed).unwrap();
        }
        for r in readers {
            r.join().unwrap();
        }
    });
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_second_writer_waits_then_fails_with_writer_busy() {
    let dir = scratch("busy");
    let db = open_with(
        &dir,
        EngineOptions {
            writer_wait: Duration::from_millis(100),
            ..options()
        },
        None,
    );
    let engine = &db.engine;
    let first = engine.begin_write().unwrap();
    let started = Instant::now();
    let err = std::thread::scope(|s| s.spawn(|| engine.begin_write().err()).join().unwrap())
        .expect("the second writer gives up");
    assert!(started.elapsed() >= Duration::from_millis(100));
    assert!(matches!(err, TxnError::WriterBusy { .. }));
    assert_eq!(err.code(), Code::WriterBusy);
    assert_eq!(err.code().sqlstate(), "55P03");
    assert!(err.code().transient());
    assert_eq!(names(&db, "txn.busy").len(), 1);
    drop(first);
    engine.begin_write().unwrap();
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_waiting_writer_gets_the_turn_when_the_first_commits() {
    let dir = scratch("wait");
    let db = open(&dir);
    seed(&db.engine, &[]);
    let engine = &db.engine;
    let mut first = engine.begin_write().unwrap();
    first.insert(page(0), &tuple(b"first")).unwrap();
    std::thread::scope(|s| {
        let second = s.spawn(|| {
            let mut w = engine.begin_write().unwrap();
            // It begins after the first commit, so it sees it.
            assert_eq!(text(w.rows(page(0)).unwrap()), ["first"]);
            w.insert(page(0), &tuple(b"second")).unwrap();
            w.commit().unwrap()
        });
        while engine.writers_waiting() != 1 {
            std::thread::yield_now();
        }
        let c1 = first.commit().unwrap();
        let c2 = second.join().unwrap();
        assert!(c2.txn > c1.txn);
    });
    assert_eq!(read_rows(engine), ["first", "second"]);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_reader_past_the_age_limit_fails_with_snapshot_too_old() {
    let dir = scratch("too-old");
    let t = Arc::new(Telemetry::new(Config::default()));
    let db = open_with(
        &dir,
        EngineOptions {
            snapshot_age: Duration::from_millis(50),
            ..options()
        },
        Some(&t),
    );
    seed(&db.engine, &["v1"]);
    let r = db.engine.begin_read();
    assert_eq!(text(r.rows(page(0)).unwrap()), ["v1"]);
    std::thread::sleep(Duration::from_millis(60));
    let err = r.rows(page(0)).unwrap_err();
    assert!(matches!(err, TxnError::SnapshotTooOld { .. }));
    assert_eq!(err.code(), Code::SnapshotTooOld);
    assert_eq!(err.code().sqlstate(), "72000");
    assert!(err.code().transient());
    // Its pin was released at once, and every later read fails the same way.
    assert_eq!(db.engine.readers(), 0);
    assert!(r.page(page(0)).is_err());
    drop(r);
    assert_eq!(names(&db, "txn.snapshot_too_old").len(), 1);

    // An idle reader's snapshot is released at the next commit, so old versions do not pile up.
    let idle = db.engine.begin_read();
    std::thread::sleep(Duration::from_millis(60));
    let mut w = db.engine.begin_write().unwrap();
    w.replace(page(0), 0, &tuple(b"v2")).unwrap();
    w.commit().unwrap();
    assert_eq!(db.engine.readers(), 0);
    assert_eq!(db.engine.cache().versions(page(0)), 1);
    assert_eq!(db.engine.mvcc().stats().versions, 0);
    assert!(idle.rows(page(0)).is_err());
    drop(idle);
    let snap = t.metrics().snapshot(0);
    let get = |name: &str| {
        snap.points
            .iter()
            .find(|p| p.descriptor.name == name)
            .map(|p| p.value.clone())
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert_eq!(get("crossdb.txn.snapshot_too_old"), MetricValue::Counter(2));
    // Two here, plus the commit that created the anchor when the database was new (DB 18 decision 76).
    assert_eq!(get("crossdb.txn.commits"), MetricValue::Counter(3));
    assert_eq!(get("crossdb.txn.readers"), MetricValue::Gauge(0));
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn transaction_ids_only_grow_across_restarts() {
    let dir = scratch("ids");
    let db = open(&dir);
    seed(&db.engine, &["x"]);
    let mut w = db.engine.begin_write().unwrap();
    w.insert(page(0), &tuple(b"y")).unwrap();
    let before = w.commit().unwrap().txn;
    drop(db);
    let db = open(&dir);
    let w = db.engine.begin_write().unwrap();
    assert!(w.txn() > before);
    assert!(w.txn() > db.engine.recovery().end);
    drop(w);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_transaction_that_changes_nothing_writes_no_record() {
    let dir = scratch("empty");
    let db = open(&dir);
    let end = db.engine.wal().next_lsn();
    let c = db.engine.begin_write().unwrap().commit().unwrap();
    assert_eq!((c.lsn, c.pages), (None, 0));
    let r = db.engine.begin_write().unwrap().rollback().unwrap();
    assert_eq!((r.abort_lsn, r.clrs), (None, 0));
    assert_eq!(db.engine.wal().next_lsn(), end);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn format_refuses_an_existing_page_and_writes_need_a_formatted_page() {
    let dir = scratch("format");
    let db = open(&dir);
    seed(&db.engine, &["x"]);
    let mut w = db.engine.begin_write().unwrap();
    let err = w.format(page(0)).unwrap_err();
    assert_eq!(err.code(), Code::InvalidArgument);
    assert!(w.insert(page(1), &tuple(b"y")).is_err());
    assert!(w.delete(page(0), 5).is_err());
    w.format(page(1)).unwrap();
    // Formatted in this transaction: a second format is refused too.
    assert!(w.format(page(1)).is_err());
    drop(w);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_page_a_rolled_back_transaction_formatted_stays_empty() {
    let dir = scratch("format-rollback");
    let db = open(&dir);
    let mut w = db.engine.begin_write().unwrap();
    w.format(page(3)).unwrap();
    w.insert(page(3), &tuple(b"gone")).unwrap();
    w.rollback().unwrap();
    // As recovery would leave it (DB 17: undoing a format logs no CLR): the page exists, with no rows.
    let r = db.engine.begin_read();
    assert!(r.page(page(3)).unwrap().is_some());
    assert!(r.rows(page(3)).unwrap().is_empty());
    drop(r);
    drop(db);
    let db = open(&dir);
    assert!(read_rows_of(&db.engine, 3).is_empty());
    assert!(db.engine.begin_read().page(page(3)).unwrap().is_some());
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn read_rows_of(engine: &Engine, index: u64) -> Vec<String> {
    text(engine.begin_read().rows(page(index)).unwrap())
}

#[test]
fn a_checkpoint_lists_the_writers_private_pages_and_recovery_undoes_them() {
    let dir = scratch("checkpoint");
    let db = open(&dir);
    seed(&db.engine, &["committed"]);
    db.engine.cache().flush().unwrap();
    let mut w = db.engine.begin_write().unwrap();
    let first = db
        .engine
        .cache()
        .change(
            w.txn(),
            crossdb_wal::PageChange {
                page: page(0),
                slot: 1,
                op: crossdb_wal::RowOp::Insert {
                    new: tuple(b"never committed"),
                }
                .into(),
            },
        )
        .unwrap();
    // Flush, so the checkpoint below begins in a later batch than the writer's first change.
    db.engine.wal().flush_past(first.lsn).unwrap();
    // The capture lists the private page with the batch of the writer's first change.
    let capture = db.engine.cache().capture();
    assert_eq!(capture.pages, [(page(0), first.batch)]);
    assert_eq!(capture.txns.len(), 1);
    let taken = db.engine.checkpoint().unwrap().expect("a checkpoint");
    assert!(taken.checkpoint.begin_lsn > first.lsn);
    w.insert(page(0), &tuple(b"also never committed")).unwrap();
    std::mem::forget(w); // the crash: no rollback, no abort record
    drop(db);

    let db = open(&dir);
    let report = db.engine.recovery();
    assert_eq!(report.checkpoint, taken.lsn);
    // Redo started early enough to replay the writer's first record, so undo found it.
    assert!(report.redo_start <= first.batch);
    assert_eq!(report.losers.len(), 1);
    assert_eq!(report.losers[0].clrs, 2);
    assert_eq!(read_rows(&db.engine), ["committed"]);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_relaxed_commit_is_visible_at_once_and_events_are_reported() {
    let dir = scratch("relaxed");
    let db = open(&dir);
    let mut w = db.engine.begin_write().unwrap();
    w.format(page(0)).unwrap();
    w.insert(page(0), &tuple(b"fast")).unwrap();
    let c = w.commit_with(Durability::Relaxed).unwrap();
    assert_eq!(read_rows(&db.engine), ["fast"]);
    let mut commits = names(&db, "txn.commit");
    // The first commit created the anchor when the database was new (DB 18 decision 76).
    assert!(commits.remove(0).contains("durability=durable"));
    assert_eq!(
        commits,
        [format!(
            "event=txn.commit txn={} lsn={} pages=1 durability=relaxed",
            c.txn,
            c.lsn.unwrap()
        )]
    );
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
