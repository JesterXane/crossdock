//! Online index builds over a real data directory (DB 18 decisions 25 and 122 to 124): writes between every step and
//! from another thread, a unique index that meets a repeat, and a crash during a build. Each finished build is
//! compared with an offline build of the same index at the same commit.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crossdb_access::{Direction as Dir, ObjectDirectory, ObjectKind, index_stats};
use crossdb_diag::error::Diagnostic;
use crossdb_diag::metrics::MetricValue;
use crossdb_diag::telemetry::Config;
use crossdb_diag::{Code, Telemetry};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::RecordingSink;
use crossdb_table::{
    ColumnDef, Index, IndexDef, KeyPart, OnlineBuild, OnlineOptions, Table, TableDef, TableStore,
};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-table-online-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Db {
    engine: Engine,
    sink: Arc<RecordingSink>,
}

fn open(dir: &Path) -> Db {
    open_with(dir, None)
}

fn open_with(dir: &Path, telemetry: Option<&Arc<Telemetry>>) -> Db {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
    let options = EngineOptions {
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE,
            ..WalOptions::default()
        },
        ..EngineOptions::default()
    };
    Db {
        engine: Engine::open(storage, telemetry, options).unwrap(),
        sink,
    }
}

fn count(db: &Db, name: &str) -> usize {
    db.sink
        .events()
        .iter()
        .filter(|e| e.kv_line().starts_with(&format!("event={name} ")))
        .count()
}

/// `people(id INT64 PRIMARY KEY, name TEXT NOT NULL, email TEXT NULL)`.
fn people() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("name", Type::Text),
            ColumnDef::nullable("email", Type::Text),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

/// A non-unique index on `name`, including `email`.
fn by_name() -> IndexDef {
    IndexDef {
        key: vec![KeyPart::asc(1)],
        unique: false,
        include: vec![2],
        node_class: 12,
        filter: None,
        path: None,
    }
}

/// A unique index on `email`.
fn by_email() -> IndexDef {
    IndexDef {
        key: vec![KeyPart::asc(2)],
        unique: true,
        include: vec![],
        node_class: 12,
        filter: None,
        path: None,
    }
}

fn row(id: i64, name: &str, email: Option<&str>) -> Vec<Option<Value>> {
    vec![
        Some(Value::Int64(id)),
        Some(Value::Text(name.into())),
        email.map(|e| Value::Text(e.into())),
    ]
}

fn person(id: i64, n: u64) -> Vec<Option<Value>> {
    row(
        id,
        &format!("name{:03}", n % 97),
        Some(&format!("p{id}.{n}@example.test")),
    )
}

/// Creates the table without indexes and inserts ids 1 to `n`, committed.
fn filled(engine: &Engine, n: i64) -> Table {
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, people(), vec![]).unwrap();
    for i in 1..=n {
        t.insert(&mut w, &person(i, i as u64)).unwrap();
    }
    w.commit().unwrap();
    t
}

/// A deterministic pseudo-random sequence (xorshift64*), so failures repeat.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
}

/// One write transaction of `n` random inserts, updates and deletes over ids 1 to 6000, through `t`, which does not
/// know the index being built.
fn churn(engine: &Engine, t: &Table, rng: &mut Rng, n: usize) {
    let mut w = engine.begin_write().unwrap();
    for _ in 0..n {
        let id = (rng.next() % 6_000) as i64 + 1;
        let found = t.get_by_key(&w.pages(), &[Some(Value::Int64(id))]).unwrap();
        match (rng.next() % 3, found) {
            (0, None) | (1, None) => {
                t.insert(&mut w, &person(id, rng.next())).unwrap();
            }
            (0, Some(r)) | (1, Some(r)) => {
                assert!(t.update(&mut w, r.uid, &person(id, rng.next())).unwrap());
            }
            (_, Some(r)) => {
                assert!(t.delete(&mut w, r.uid).unwrap());
            }
            (_, None) => {}
        }
    }
    w.commit().unwrap();
}

fn entries<P: crossdb_access::Pages>(
    tree: crossdb_access::Btree,
    p: &P,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    tree.scan(p, Bound::Unbounded, Bound::Unbounded, Dir::Forward)
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Checks index `i` of `built` against an offline build of the same index on `plain` (the table without it) at the
/// latest commit, in a transaction that is rolled back.
fn same_as_offline(engine: &Engine, built: &Table, plain: &Table, i: usize) {
    let mut w = engine.begin_write().unwrap();
    let mut offline = plain.clone();
    let def = built.index(i).unwrap().def().clone();
    let j = offline.add_index(&mut w, def).unwrap();
    let p = w.pages();
    let online = built.index(i).unwrap().tree();
    online.check(&p).unwrap();
    let want = entries(offline.index(j).unwrap().tree(), &p);
    assert!(!want.is_empty());
    assert_eq!(entries(online, &p), want);
    w.rollback().unwrap();
}

fn small() -> OnlineOptions {
    OnlineOptions {
        chunk_entries: 500,
        ..OnlineOptions::default()
    }
}

#[test]
fn an_online_build_with_writes_between_every_step_matches_an_offline_build() {
    let db = open(&scratch("steps"));
    let e = &db.engine;
    let t = filled(e, 3_000);
    let mut rng = Rng(11);
    let mut b = OnlineBuild::start(e, &t, by_name(), small()).unwrap();
    // The index is registered as Building until it is ready (decision 124).
    let id = b.id();
    let kind = |e: &Engine| {
        let r = e.begin_read();
        ObjectDirectory::get(&r.pages().unwrap(), id)
            .unwrap()
            .map(|o| o.kind)
    };
    assert_eq!(kind(e), Some(ObjectKind::Building));
    churn(e, &t, &mut rng, 50);
    while !b.load_chunk().unwrap() {
        churn(e, &t, &mut rng, 50);
    }
    for _ in 0..3 {
        churn(e, &t, &mut rng, 200);
        assert!(b.catch_up().unwrap() > 0);
    }
    churn(e, &t, &mut rng, 200);
    let mut built = t.clone();
    assert_eq!(b.finish(&mut built).unwrap(), 0);
    assert_eq!(kind(e), Some(ObjectKind::Secondary));
    same_as_offline(e, &built, &t, 0);
    assert_eq!(count(&db, "btree.online_build_done"), 1);
    assert!(e.wal().holds().is_empty());
    // The ready index is kept in step by writes through the table that knows it.
    churn(e, &built, &mut rng, 300);
    same_as_offline(e, &built, &t, 0);
}

#[test]
fn an_online_build_keeps_up_with_a_writer_on_another_thread() {
    let db = open(&scratch("thread"));
    let e = &db.engine;
    let t = filled(e, 4_000);
    let stop = AtomicBool::new(false);
    let mut built = t.clone();
    std::thread::scope(|s| {
        let writer = s.spawn(|| {
            let mut rng = Rng(23);
            let mut commits = 0u32;
            while !stop.load(Ordering::Acquire) || commits < 20 {
                churn(e, &t, &mut rng, 20);
                commits += 1;
            }
            commits
        });
        // Stops the writer however this side ends, so a failure here does not leave it writing.
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let guard = Stop(&stop);
        let mut b = OnlineBuild::start(e, &t, by_name(), small()).unwrap();
        while !b.load_chunk().unwrap() {}
        for _ in 0..4 {
            b.catch_up().unwrap();
        }
        drop(guard);
        assert!(writer.join().unwrap() >= 20);
        b.finish(&mut built).unwrap();
    });
    same_as_offline(e, &built, &t, 0);
}

#[test]
fn add_index_online_runs_every_step_and_a_repeat_in_a_unique_index_leaves_nothing() {
    let db = open(&scratch("unique"));
    let e = &db.engine;
    let mut t = filled(e, 2_000);
    let plain = t.clone();
    let before = {
        let r = e.begin_read();
        ObjectDirectory::list(&r.pages().unwrap()).unwrap()
    };
    // A repeat that comes in during the build is found by a catch-up round, which abandons the build.
    let mut b = OnlineBuild::start(e, &t, by_email(), small()).unwrap();
    while !b.load_chunk().unwrap() {}
    {
        let mut w = e.begin_write().unwrap();
        t.insert(&mut w, &row(9_001, "x", Some("p1.1@example.test")))
            .unwrap();
        w.commit().unwrap();
    }
    let err = b.catch_up().unwrap_err();
    assert_eq!(err.code(), Code::UniqueViolation);
    drop(b);
    let after = {
        let r = e.begin_read();
        ObjectDirectory::list(&r.pages().unwrap()).unwrap()
    };
    assert_eq!(after, before);
    assert_eq!(count(&db, "btree.online_build_abandoned"), 1);
    assert!(e.wal().holds().is_empty());
    // A repeat already in the snapshot is refused at the start.
    let err = t.add_index_online(e, by_email(), small()).err().unwrap();
    assert_eq!(err.code(), Code::UniqueViolation);
    assert_eq!(count(&db, "btree.online_build_abandoned"), 2);
    // Without the repeat, add_index_online builds it.
    {
        let mut w = e.begin_write().unwrap();
        let r = t
            .get_by_key(&w.pages(), &[Some(Value::Int64(9_001))])
            .unwrap()
            .unwrap();
        t.delete(&mut w, r.uid).unwrap();
        w.commit().unwrap();
    }
    assert_eq!(t.add_index_online(e, by_email(), small()).unwrap(), 0);
    same_as_offline(e, &t, &plain, 0);
}

#[test]
fn a_crash_during_an_online_build_frees_its_pages_when_the_database_opens() {
    let dir = scratch("crash");
    let (id, before) = {
        let db = open(&dir);
        let t = filled(&db.engine, 3_000);
        let before = {
            let r = db.engine.begin_read();
            ObjectDirectory::list(&r.pages().unwrap()).unwrap()
        };
        let mut b = OnlineBuild::start(&db.engine, &t, by_name(), small()).unwrap();
        b.load_chunk().unwrap();
        b.load_chunk().unwrap();
        let id = b.id();
        // A crash: the build is never finished or abandoned, and the engine is dropped without closing.
        std::mem::forget(b);
        (id, before)
    };
    let db = open(&dir);
    let r = db.engine.begin_read();
    let p = r.pages().unwrap();
    assert!(ObjectDirectory::get(&p, id).unwrap().is_none());
    assert_eq!(ObjectDirectory::list(&p).unwrap(), before);
    assert_eq!(count(&db, "btree.online_build_abandoned"), 1);
    let line = db
        .sink
        .events()
        .iter()
        .map(|e| e.kv_line())
        .find(|l| l.starts_with("event=btree.online_build_abandoned "))
        .unwrap();
    assert!(line.contains(&format!("index={id} ")), "{line}");
    assert!(db.engine.wal().holds().is_empty());
}

#[test]
fn btree_metrics_and_index_stats_count_each_operation() {
    let t = Arc::new(Telemetry::new(Config::default()));
    let db = open_with(&scratch("stats"), Some(&t));
    let e = &db.engine;
    let mut w = e.begin_write().unwrap();
    let mut table = Table::create(&mut w, people(), vec![by_name()]).unwrap();
    for i in 1..=2_000 {
        table.insert(&mut w, &person(i, i as u64)).unwrap();
    }
    w.commit().unwrap();
    let mut w = e.begin_write().unwrap();
    for i in 1..=1_500 {
        let r = table
            .get_by_key(&w.pages(), &[Some(Value::Int64(i))])
            .unwrap()
            .unwrap();
        table.delete(&mut w, r.uid).unwrap();
    }
    w.commit().unwrap();
    let r = e.begin_read();
    let p = r.pages().unwrap();
    let name = table.index(0).unwrap();
    for n in 0..5u64 {
        let key = [Some(Value::Text(format!("name{n:03}")))];
        name.get(&p, &key).unwrap();
    }
    let st = index_stats(&p, name.id()).unwrap().unwrap();
    assert_eq!(st.kind, ObjectKind::Secondary);
    assert_eq!(st.shape, name.tree().check(&p).unwrap());
    assert_eq!(st.shape.entries, 500);
    assert_eq!(st.ops.inserts, 2_000);
    assert_eq!(st.ops.deletes, 1_500);
    assert_eq!(st.ops.scans, 5);
    assert_eq!(st.ops.lookups, 0);
    assert!(st.ops.splits > 0 && st.ops.merges > 0, "{st:?}");
    assert_eq!(st.bytes, (st.shape.leaves + st.shape.inner) * 4096);
    let fill = st.leaf_fill_percent();
    assert!(fill > 0.0 && fill <= 100.0, "{fill}");
    assert!(index_stats(&p, 999).unwrap().is_none());
    drop(r);
    // An online build counts its bulk-loaded entries and itself.
    table.add_index_online(e, by_email(), small()).unwrap();
    let snap = t.metrics().snapshot(0);
    let get = |name: &str| {
        snap.points
            .iter()
            .find(|p| p.descriptor.name == name)
            .map(|p| p.value.clone())
            .unwrap_or_else(|| panic!("{name}"))
    };
    let counter = |name: &str| match get(name) {
        MetricValue::Counter(n) => n,
        v => panic!("{name}: {v:?}"),
    };
    // Each insert writes the primary tree and the index, and the object directory (a B+tree too) got three entries:
    // the table, its index and the online build. Each delete looks its row up by key first.
    assert_eq!(counter("crossdb.btree.inserts"), 4_003);
    assert_eq!(counter("crossdb.btree.deletes"), 3_000);
    assert!(counter("crossdb.btree.lookups") >= 1_500);
    assert!(counter("crossdb.btree.splits") >= st.ops.splits);
    assert!(counter("crossdb.btree.root_splits") >= 2);
    assert!(counter("crossdb.btree.merges") >= st.ops.merges);
    assert_eq!(counter("crossdb.btree.bulk_loaded_entries"), 500);
    assert_eq!(counter("crossdb.btree.online_builds.done"), 1);
    assert_eq!(counter("crossdb.btree.online_builds.abandoned"), 0);
    assert!(counter("crossdb.btree.scans") >= 6);
    match get("crossdb.btree.scan_entries") {
        MetricValue::Histogram(h) => assert!(h.count >= 6 && h.sum >= 500, "{h:?}"),
        v => panic!("{v:?}"),
    }
}
