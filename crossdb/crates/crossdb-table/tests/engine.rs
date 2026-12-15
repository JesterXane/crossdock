//! The engine's transactions over tables (DB 28a, DB 28, DB 14, through DB 18's tables; DB 18 decision 86): commit,
//! rollback, restart and crash; snapshots and the writer's turn; row undo and page copies in B+tree nodes, the
//! pruner and the size alert; transactions larger than the buffer pool; and a poisoned engine. A "crash" drops the
//! engine without closing it.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crossdb_buffer::BufferOptions;
use crossdb_diag::{Code, Diagnostic};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::RecordingSink;
use crossdb_sys::fault::{self, Op, Rule};
use crossdb_table::{ColumnDef, Direction, KeyPart, Table, TableDef, TableStore};
use crossdb_txn::{Engine, EngineOptions, MvccOptions, ReadTxn, TxnError};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{Durability, WalOptions};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-table-engine-{name}-{}-{}",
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
        mvcc: MvccOptions {
            // The background pruner stays out of the way unless a test asks for it.
            prune_chain: usize::MAX,
            prune_every: Duration::from_secs(3600),
            ..MvccOptions::default()
        },
        ..EngineOptions::default()
    }
}

struct Db {
    engine: Engine,
    sink: Arc<RecordingSink>,
}

fn open_with(dir: &Path, options: EngineOptions) -> Db {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
    Db {
        engine: Engine::open(storage, None, options).unwrap(),
        sink,
    }
}

fn open(dir: &Path) -> Db {
    open_with(dir, options())
}

fn count(db: &Db, name: &str) -> usize {
    db.sink
        .events()
        .iter()
        .filter(|e| e.kv_line().starts_with(&format!("event={name} ")))
        .count()
}

/// `notes(id INT64 PRIMARY KEY, body TEXT NOT NULL)` with nodes of size class `class`.
fn notes(class: u8) -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("body", Type::Text),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: class,
    }
}

fn row(id: i64, body: &str) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(id)), Some(Value::Text(body.into()))]
}

fn key(id: i64) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(id))]
}

/// Creates the table and inserts `bodies` as ids 1, 2, ..., committed. The table is object 1.
fn seed(engine: &Engine, class: u8, bodies: &[&str]) -> Table {
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, notes(class), vec![]).unwrap();
    for (i, b) in bodies.iter().enumerate() {
        t.insert(&mut w, &row(i as i64 + 1, b)).unwrap();
    }
    w.commit().unwrap();
    t
}

fn reopen(engine: &Engine, class: u8) -> Table {
    let r = engine.begin_read();
    Table::open(&r.pages().unwrap(), 1, notes(class), vec![]).unwrap()
}

fn bodies_in(r: &ReadTxn<'_>, t: &Table) -> Result<Vec<String>, TxnError> {
    let p = r.pages()?;
    Ok(
        t.scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
            .unwrap()
            .map(|r| match &r.unwrap().values[1] {
                Some(Value::Text(s)) => s.clone(),
                _ => panic!("not TEXT"),
            })
            .collect(),
    )
}

fn bodies(engine: &Engine, t: &Table) -> Vec<String> {
    bodies_in(&engine.begin_read(), t).unwrap()
}

fn set(engine: &Engine, t: &Table, id: i64, body: &str) {
    let mut w = engine.begin_write().unwrap();
    let uid = t.get_by_key(&w.pages(), &key(id)).unwrap().unwrap().uid;
    t.update(&mut w, uid, &row(id, body)).unwrap();
    w.commit().unwrap();
}

#[test]
fn a_commit_survives_a_clean_restart_and_a_crash() {
    let dir = scratch("commit");
    let db = open(&dir);
    seed(&db.engine, 12, &["order 1001", "order 1002"]);
    db.engine.close().unwrap();

    let db = open(&dir);
    assert_eq!(db.engine.recovery().records_redone, 0);
    let t = reopen(&db.engine, 12);
    assert_eq!(bodies(&db.engine, &t), ["order 1001", "order 1002"]);
    let mut w = db.engine.begin_write().unwrap();
    t.insert(&mut w, &row(3, "order 1003")).unwrap();
    let c = w.commit().unwrap();
    assert!(c.lsn.is_some() && c.pages >= 1);
    drop(db); // the crash: the new leaf version was never written

    let db = open(&dir);
    assert_eq!(db.engine.recovery().committed, [c.txn]);
    assert!(db.engine.recovery().losers.is_empty());
    let t = reopen(&db.engine, 12);
    assert_eq!(
        bodies(&db.engine, &t),
        ["order 1001", "order 1002", "order 1003"]
    );
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_rollback_leaves_no_trace_now_or_after_a_crash() {
    let dir = scratch("rollback");
    let db = open(&dir);
    let t = seed(&db.engine, 12, &["a", "b"]);
    let mut w = db.engine.begin_write().unwrap();
    let a = t.get_by_key(&w.pages(), &key(1)).unwrap().unwrap().uid;
    let b = t.get_by_key(&w.pages(), &key(2)).unwrap().unwrap().uid;
    t.update(&mut w, a, &row(1, "a, replaced")).unwrap();
    t.delete(&mut w, b).unwrap();
    t.insert(&mut w, &row(3, "c")).unwrap();
    let r = w.rollback().unwrap();
    assert!(r.clrs >= 3 && r.abort_lsn.is_some());
    assert_eq!(bodies(&db.engine, &t), ["a", "b"]);
    assert!(db.engine.cache().active().is_empty());
    assert_eq!(count(&db, "txn.rollback"), 1);
    t.tree()
        .check(&db.engine.begin_read().pages().unwrap())
        .unwrap();
    drop(db);

    let db = open(&dir);
    assert!(db.engine.recovery().losers.is_empty());
    let t = reopen(&db.engine, 12);
    assert_eq!(bodies(&db.engine, &t), ["a", "b"]);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A rollback after its changes were flushed and checkpointed, but before its CLRs were (no-steal, DB 14 decision
/// 19), with enough rows to split the tree.
#[test]
fn a_rollback_that_spans_a_checkpoint_survives_a_clean_restart_and_a_crash() {
    for crash in [false, true] {
        let dir = scratch("rollback-checkpoint");
        let db = open(&dir);
        let t = seed(&db.engine, 12, &["a", "b"]);
        let mut w = db.engine.begin_write().unwrap();
        for i in 0..300 {
            t.insert(&mut w, &row(100 + i, &format!("doomed {i}")))
                .unwrap();
        }
        db.engine.checkpoint().unwrap();
        t.insert(&mut w, &row(999, "doomed, after the checkpoint"))
            .unwrap();
        w.rollback().unwrap();
        assert_eq!(bodies(&db.engine, &t), ["a", "b"]);
        if crash {
            db.engine.checkpoint().unwrap();
            drop(db);
        } else {
            db.engine.close().unwrap();
        }

        let db = open(&dir);
        assert!(db.engine.recovery().losers.is_empty());
        let t = reopen(&db.engine, 12);
        assert_eq!(bodies(&db.engine, &t), ["a", "b"]);
        let mut w = db.engine.begin_write().unwrap();
        t.insert(&mut w, &row(3, "c")).unwrap();
        w.commit().unwrap();
        drop(db);
        let db = open(&dir);
        let t = reopen(&db.engine, 12);
        assert_eq!(bodies(&db.engine, &t), ["a", "b", "c"]);
        t.tree()
            .check(&db.engine.begin_read().pages().unwrap())
            .unwrap();
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn dropping_an_uncommitted_write_rolls_it_back_and_frees_the_turn() {
    let dir = scratch("drop");
    let db = open(&dir);
    let t = seed(&db.engine, 12, &["kept"]);
    {
        let mut w = db.engine.begin_write().unwrap();
        t.insert(&mut w, &row(2, "dropped")).unwrap();
    }
    assert_eq!(bodies(&db.engine, &t), ["kept"]);
    assert_eq!(count(&db, "txn.rollback"), 1);
    let mut w = db.engine.begin_write().unwrap();
    assert_eq!(t.get_by_key(&w.pages(), &key(2)).unwrap(), None);
    drop(w);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_reader_keeps_its_snapshot_while_the_writer_commits() {
    let dir = scratch("snapshot");
    let db = open(&dir);
    let t = seed(&db.engine, 12, &["v1"]);
    let old = db.engine.begin_read();
    let mut w = db.engine.begin_write().unwrap();
    let uid = t.get_by_key(&w.pages(), &key(1)).unwrap().unwrap().uid;
    t.update(&mut w, uid, &row(1, "v2")).unwrap();
    t.insert(&mut w, &row(2, "v2, second row")).unwrap();
    // Readers never see the writer's uncommitted changes; the writer sees its own.
    assert_eq!(bodies_in(&old, &t).unwrap(), ["v1"]);
    assert_eq!(bodies(&db.engine, &t), ["v1"]);
    assert_eq!(
        t.get_by_key(&w.pages(), &key(2)).unwrap().unwrap().values,
        row(2, "v2, second row")
    );
    w.commit().unwrap();
    assert_eq!(bodies_in(&old, &t).unwrap(), ["v1"]);
    assert_eq!(bodies(&db.engine, &t), ["v2", "v2, second row"]);
    // A small change keeps row undo by key, not a page copy (DB 18 decisions 93 and 94): one version of the root
    // leaf, and two entry versions, key 1's v1 and key 2's "absent".
    let root = t.tree().root();
    assert_eq!(db.engine.cache().versions(root), 1);
    assert_eq!(db.engine.cache().row_undo_commits(root), 1);
    drop(old);
    assert_eq!(db.engine.cache().row_undo_commits(root), 0);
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
    let t = seed(engine, 12, &["0", "0"]);
    let t = &t;
    std::thread::scope(|s| {
        let readers: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(move || {
                    let mut seen = 0;
                    while seen < 50 {
                        // Each commit writes the same number to both rows: a snapshot sees them equal.
                        let b = bodies_in(&engine.begin_read(), t).unwrap();
                        assert_eq!(b[0], b[1]);
                        seen = b[0].parse().unwrap();
                    }
                })
            })
            .collect();
        for n in 1..=50 {
            let mut w = engine.begin_write().unwrap();
            for id in [1, 2] {
                let uid = t.get_by_key(&w.pages(), &key(id)).unwrap().unwrap().uid;
                t.update(&mut w, uid, &row(id, &n.to_string())).unwrap();
            }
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
fn a_reader_past_the_age_limit_fails_with_snapshot_too_old() {
    let dir = scratch("too-old");
    let db = open_with(
        &dir,
        EngineOptions {
            snapshot_age: Duration::from_millis(50),
            ..options()
        },
    );
    let t = seed(&db.engine, 12, &["v1"]);
    let r = db.engine.begin_read();
    assert_eq!(bodies_in(&r, &t).unwrap(), ["v1"]);
    std::thread::sleep(Duration::from_millis(60));
    let err = bodies_in(&r, &t).unwrap_err();
    assert!(matches!(err, TxnError::SnapshotTooOld { .. }));
    assert_eq!(err.code(), Code::SnapshotTooOld);
    assert_eq!(db.engine.readers(), 0);
    drop(r);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Rows of `n` bytes: 40 of them fill most of a 64 KiB leaf.
fn wide(tag: impl std::fmt::Display, n: usize) -> String {
    format!("{tag}{}", "x".repeat(n))
}

#[test]
fn a_change_over_half_the_node_takes_a_page_copy_and_row_undo_fills_the_gaps() {
    let dir = scratch("copy");
    let db = open(&dir);
    let e = &db.engine;
    let body = wide("", 1000);
    let t = seed(e, 16, &vec![body.as_str(); 40]);
    let root = t.tree().root();
    let s0 = e.begin_read();
    // Rewriting every row changes over half the node: a page copy.
    let mut w = e.begin_write().unwrap();
    for id in 1..=40 {
        let uid = t.get_by_key(&w.pages(), &key(id)).unwrap().unwrap().uid;
        t.update(&mut w, uid, &row(id, &wide("A", 1000))).unwrap();
    }
    w.commit().unwrap();
    assert_eq!(e.cache().versions(root), 2);
    let s1 = e.begin_read();
    // A small change after it keeps row undo; another big one takes a copy again.
    set(e, &t, 7, "small");
    assert_eq!(e.cache().row_undo_commits(root), 1);
    let s2 = e.begin_read();
    let mut w = e.begin_write().unwrap();
    for id in 1..=40 {
        let uid = t.get_by_key(&w.pages(), &key(id)).unwrap().unwrap().uid;
        t.update(&mut w, uid, &row(id, &wide("B", 1000))).unwrap();
    }
    w.commit().unwrap();
    assert_eq!(e.cache().versions(root), 3);
    let first = |r: &ReadTxn<'_>| bodies_in(r, &t).unwrap();
    assert_eq!(first(&s0)[6], body);
    assert_eq!(first(&s1)[6], wide("A", 1000));
    assert_eq!(first(&s2)[6], "small");
    assert_eq!(first(&s2)[5], wide("A", 1000));
    assert_eq!(bodies(e, &t)[6], wide("B", 1000));
    drop((s0, s1, s2));
    assert_eq!(e.cache().versions(root), 1);
    assert_eq!(e.mvcc().stats().versions, 0);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_pruner_removes_versions_between_snapshots() {
    let dir = scratch("prune");
    let db = open(&dir);
    let e = &db.engine;
    let t = seed(e, 12, &["v0"]);
    let root = t.tree().root();
    let old = e.begin_read();
    for n in 1..=10 {
        set(e, &t, 1, &format!("v{n}"));
    }
    let new = e.begin_read();
    let key1 =
        crossdb_types::key::encode(&[crossdb_types::key::KeyColumn::asc(Type::Int64)], &key(1))
            .unwrap();
    let name = crossdb_txn::Name::Key(key1);
    assert_eq!(e.mvcc().chain(root, &name).len(), 10);
    let freed = e.mvcc().prune();
    assert_eq!(freed.versions, 9);
    assert_eq!(e.mvcc().chain(root, &name).len(), 1);
    assert_eq!(bodies_in(&old, &t).unwrap(), ["v0"]);
    assert_eq!(bodies_in(&new, &t).unwrap(), ["v10"]);
    assert_eq!(count(&db, "mvcc.pruned"), 1);
    drop((old, new));
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_size_alert_fires_once_per_crossing() {
    let dir = scratch("alert");
    let db = open_with(
        &dir,
        EngineOptions {
            buffer: BufferOptions {
                budget: 1 << 20, // the alert is 25%: 256 KiB
                ..BufferOptions::default()
            },
            ..options()
        },
    );
    let e = &db.engine;
    let t = seed(e, 16, &vec![wide("", 1500).as_str(); 20]);
    let r = e.begin_read();
    let mut commits = 0;
    while count(&db, "txn.version_store_large") == 0 {
        assert!(commits < 80, "no alert");
        // Five rows a commit: row undo, not a copy.
        let mut w = e.begin_write().unwrap();
        for id in 1..=5 {
            let uid = t.get_by_key(&w.pages(), &key(id)).unwrap().unwrap().uid;
            t.update(&mut w, uid, &row(id, &wide(commits, 1500)))
                .unwrap();
        }
        w.commit().unwrap();
        commits += 1;
    }
    assert!(e.mvcc().stats().undo_bytes > 256 << 10);
    set(e, &t, 9, "more");
    assert_eq!(count(&db, "txn.version_store_large"), 1);
    drop(r);
    assert_eq!(e.mvcc().stats().undo_bytes, 0);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_crash_with_entry_versions_held_recovers_every_commit() {
    let dir = scratch("crash-versions");
    let db = open(&dir);
    let t = seed(&db.engine, 12, &["v0", "w0"]);
    let r = db.engine.begin_read();
    for n in 1..=5 {
        set(&db.engine, &t, 1, &format!("v{n}"));
    }
    assert!(db.engine.mvcc().stats().versions > 0);
    std::mem::forget(r);
    drop(db);
    let db = open(&dir);
    let t = reopen(&db.engine, 12);
    assert_eq!(bodies(&db.engine, &t), ["v5", "w0"]);
    assert_eq!(db.engine.mvcc().stats().versions, 0);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An engine whose buffer pool holds four 64 KiB pages.
fn small(dir: &Path) -> Db {
    open_with(
        dir,
        EngineOptions {
            buffer: BufferOptions {
                budget: 4 * 65536,
                ..BufferOptions::default()
            },
            ..options()
        },
    )
}

/// 40 rows of 1000 bytes fill most of a 64 KiB leaf: 1600 rows take about 40 leaves, ten times the budget.
const BIG: i64 = 1600;

fn fill(engine: &Engine) -> Table {
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, notes(16), vec![]).unwrap();
    for i in 1..=BIG {
        t.insert(&mut w, &row(i, &wide(i, 1000))).unwrap();
    }
    w.commit().unwrap();
    t
}

fn spill_files(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("spill")).map_or(0, |d| d.count())
}

#[test]
fn a_transaction_ten_times_the_budget_spills_commits_and_survives_restarts() {
    let dir = scratch("spill");
    let db = small(&dir);
    let t = fill(&db.engine);
    let s = db.engine.pool().stats();
    assert!(s.spills > 0 && s.evictions > 0, "{s:?}");
    assert!(s.bytes_used <= 4 * 65536);
    assert!(db.sink.names().contains(&"buffer.spill"));
    assert_eq!(bodies(&db.engine, &t).len(), BIG as usize);
    t.tree()
        .check(&db.engine.begin_read().pages().unwrap())
        .unwrap();
    db.engine.close().unwrap();
    assert_eq!(spill_files(&dir), 0);
    let db = small(&dir);
    let t = reopen(&db.engine, 16);
    let b = bodies(&db.engine, &t);
    assert_eq!(b.len(), BIG as usize);
    assert_eq!(b[99], wide(100, 1000));
    drop(db);
    let db = small(&dir); // after a crash too
    let t = reopen(&db.engine, 16);
    assert_eq!(bodies(&db.engine, &t).len(), BIG as usize);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn rolling_back_a_spilled_transaction_leaves_no_trace() {
    let dir = scratch("spill-rollback");
    let db = small(&dir);
    let mut w = db.engine.begin_write().unwrap();
    let t = Table::create(&mut w, notes(16), vec![]).unwrap();
    w.commit().unwrap();
    let mut w = db.engine.begin_write().unwrap();
    for i in 1..=BIG {
        t.insert(&mut w, &row(i, &wide(i, 1000))).unwrap();
    }
    w.rollback().unwrap();
    assert!(bodies(&db.engine, &t).is_empty());
    drop(db);
    let db = small(&dir);
    let t = reopen(&db.engine, 16);
    assert!(bodies(&db.engine, &t).is_empty());
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_reader_keeps_its_snapshot_through_a_commit_larger_than_the_budget() {
    let dir = scratch("spill-snapshot");
    let db = small(&dir);
    let t = seed(&db.engine, 16, &["before"]);
    let r = db.engine.begin_read();
    let mut w = db.engine.begin_write().unwrap();
    for i in 2..=BIG {
        t.insert(&mut w, &row(i, &wide(i, 1000))).unwrap();
    }
    w.commit().unwrap();
    assert_eq!(bodies_in(&r, &t).unwrap(), ["before"]);
    drop(r);
    assert_eq!(bodies(&db.engine, &t).len(), BIG as usize);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_poisoned_engine_refuses_reads_and_writes_until_it_is_reopened() {
    // DB 18 decision 99: a commit's pages are published before its log flush, so once that flush fails nothing in
    // memory may be served.
    let dir = scratch("poisoned");
    let db = open(&dir);
    let t = seed(&db.engine, 16, &["first"]);
    let before = db.engine.begin_read();
    let fault = fault::inject(Rule::nth(Op::SyncData, 1).under(&dir));
    let mut w = db.engine.begin_write().unwrap();
    t.insert(&mut w, &row(2, "second")).unwrap();
    let failed = w.commit().unwrap_err();
    drop(fault);
    assert!(failed.to_string().contains("poisoned"), "{failed}");
    let refused = db.engine.begin_write().err().unwrap();
    assert!(refused.to_string().contains("poisoned"), "{refused}");
    assert_eq!(refused.code(), Code::IoError);
    assert!(db.engine.begin_read().pages().is_err());
    assert!(
        before.pages().is_err(),
        "a reader from before is refused too"
    );
    assert!(count(&db, "instance.poisoned") >= 3);
    drop(before);
    drop(db);
    // Reopening recovers: the acknowledged row is there; the failed commit may or may not be (it was never
    // acknowledged).
    let db = open(&dir);
    let t = reopen(&db.engine, 16);
    let b = bodies(&db.engine, &t);
    assert!(b == ["first"] || b == ["first", "second"], "{b:?}");
    db.engine.close().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}
