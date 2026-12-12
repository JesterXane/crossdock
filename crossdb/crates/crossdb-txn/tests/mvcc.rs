//! Multi-version reads (DB 28): row undo and page copies (the hybrid), snapshots at several commits, inline GC, the
//! pruner, the size alert, the has-older-versions flag across restarts, and a crash with row versions held.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crossdb_buffer::BufferOptions;
use crossdb_diag::Telemetry;
use crossdb_diag::metrics::MetricValue;
use crossdb_diag::telemetry::Config;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::PageId;
use crossdb_page::row::{HAS_OLDER_VERSIONS, RowPage};
use crossdb_sys::events::RecordingSink;
use crossdb_txn::{Engine, EngineOptions, MvccOptions, Name, ReadTxn, tuple};
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-mvcc-{name}-{}-{}",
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

fn open_with(dir: &Path, options: EngineOptions, telemetry: Option<&Arc<Telemetry>>) -> Db {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
    let engine = Engine::open(storage, telemetry, options).unwrap();
    Db { engine, sink }
}

fn open(dir: &Path) -> Db {
    open_with(dir, options(), None)
}

/// Page `index` of class 16: 64 KiB.
fn page(index: u64) -> PageId {
    PageId::new(16, index).unwrap()
}

fn texts(r: &ReadTxn<'_>, id: PageId) -> Vec<String> {
    r.rows(id)
        .unwrap()
        .iter()
        .map(|row| String::from_utf8(row.body().to_vec()).unwrap())
        .collect()
}

fn row_text(r: &ReadTxn<'_>, id: PageId, slot: u32) -> Option<String> {
    r.row(id, slot)
        .unwrap()
        .map(|t| String::from_utf8(t[crossdb_page::row::TUPLE_HEADER_LEN..].to_vec()).unwrap())
}

/// The bodies of the live tuples of a page as `ReadTxn::page` rebuilds it.
fn page_texts(r: &ReadTxn<'_>, id: PageId) -> Vec<String> {
    let Some(bytes) = r.page(id).unwrap() else {
        return Vec::new();
    };
    let p = RowPage::trusted(&bytes[..]);
    (0..p.slot_count())
        .filter_map(|n| {
            p.get(n)
                .map(|t| String::from_utf8(t.body.to_vec()).unwrap())
        })
        .collect()
}

fn count(db: &Db, name: &str) -> usize {
    db.sink
        .events()
        .iter()
        .filter(|e| e.kv_line().starts_with(&format!("event={name} ")))
        .count()
}

fn metric(t: &Telemetry, name: &str) -> MetricValue {
    t.metrics()
        .snapshot(0)
        .points
        .iter()
        .find(|p| p.descriptor.name == name)
        .map(|p| p.value.clone())
        .unwrap_or_else(|| panic!("no metric {name}"))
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

fn replace(engine: &Engine, slot: u32, body: &str) {
    let mut w = engine.begin_write().unwrap();
    w.replace(page(0), slot, &tuple(body.as_bytes())).unwrap();
    w.commit().unwrap();
}

#[test]
fn snapshots_at_several_commits_each_read_their_own_rows() {
    let dir = scratch("several");
    let db = open(&dir);
    let e = &db.engine;
    seed(e, &["a1", "b1", "c1"]);
    let r1 = e.begin_read();
    replace(e, 0, "a2");
    let r2 = e.begin_read();
    {
        let mut w = e.begin_write().unwrap();
        w.delete(page(0), 1).unwrap();
        w.replace(page(0), 0, &tuple(b"a3")).unwrap();
        w.insert(page(0), &tuple(b"d3")).unwrap(); // reuses slot 1
        w.commit().unwrap();
    }
    let r3 = e.begin_read();
    replace(e, 2, "c4");

    assert_eq!(texts(&r1, page(0)), ["a1", "b1", "c1"]);
    assert_eq!(texts(&r2, page(0)), ["a2", "b1", "c1"]);
    assert_eq!(texts(&r3, page(0)), ["a3", "d3", "c1"]);
    assert_eq!(texts(&e.begin_read(), page(0)), ["a3", "d3", "c4"]);
    // One row at a time reads the same.
    assert_eq!(row_text(&r1, page(0), 1).as_deref(), Some("b1"));
    assert_eq!(row_text(&r2, page(0), 0).as_deref(), Some("a2"));
    assert_eq!(row_text(&r3, page(0), 2).as_deref(), Some("c1"));
    assert_eq!(row_text(&r3, page(0), 7), None);
    // The whole page is rebuilt for an old snapshot too.
    assert_eq!(page_texts(&r1, page(0)), ["a1", "b1", "c1"]);
    assert_eq!(page_texts(&r2, page(0)), ["a2", "b1", "c1"]);
    // Every commit was small: row undo, one page version.
    assert_eq!(e.cache().versions(page(0)), 1);
    assert_eq!(e.cache().row_undo_commits(page(0)), 3);
    // Slot 0 holds a1 (before commit 2) and a2 (before commit 3); slot 1 b1; slot 2 c1.
    assert_eq!(e.mvcc().chain(page(0), &Name::Slot(0)).len(), 2);
    assert_eq!(e.mvcc().stats().versions, 4);

    // Inline GC: the oldest snapshot ends, so the versions only it read go.
    drop(r1);
    assert_eq!(texts(&r2, page(0)), ["a2", "b1", "c1"]);
    assert_eq!(e.mvcc().chain(page(0), &Name::Slot(0)).len(), 1);
    drop(r2);
    drop(r3);
    assert_eq!(e.mvcc().stats().versions, 0);
    assert_eq!(e.cache().row_undo_commits(page(0)), 0);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_change_over_half_the_page_and_a_new_page_take_page_copies() {
    let dir = scratch("hybrid");
    let t = Arc::new(Telemetry::new(Config::default()));
    let db = open_with(&dir, options(), Some(&t));
    let e = &db.engine;
    let big = "x".repeat(20 * 1024);
    seed(e, &[&big, &big, "small"]);
    let r = e.begin_read();
    // 40 KiB of before-images is over half the 64 KiB page: a page copy.
    {
        let mut w = e.begin_write().unwrap();
        w.replace(page(0), 0, &tuple(b"y")).unwrap();
        w.replace(page(0), 1, &tuple(b"z")).unwrap();
        // A page created while a snapshot is pinned: its old version is empty, so a copy.
        w.format(page(1)).unwrap();
        w.insert(page(1), &tuple(b"new page")).unwrap();
        w.commit().unwrap();
    }
    assert_eq!(e.cache().versions(page(0)), 2);
    assert_eq!(e.cache().versions(page(1)), 2);
    assert_eq!(e.cache().row_undo_commits(page(0)), 0);
    assert_eq!(e.mvcc().stats().versions, 0);
    // A small change after it, with no snapshot after the copy: nothing needs the old version.
    replace(e, 2, "small 2");
    assert_eq!(e.cache().row_undo_commits(page(0)), 0);
    // With one: row undo.
    let r2 = e.begin_read();
    replace(e, 2, "small 3");
    assert_eq!(e.cache().versions(page(0)), 2);
    assert_eq!(e.cache().row_undo_commits(page(0)), 1);
    assert_eq!(
        metric(&t, "crossdb.mvcc.page_copies"),
        MetricValue::Counter(2)
    );
    assert_eq!(metric(&t, "crossdb.mvcc.row_undo"), MetricValue::Counter(1));

    assert_eq!(texts(&r, page(0)), [big.as_str(), big.as_str(), "small"]);
    assert!(texts(&r, page(1)).is_empty());
    assert!(r.page(page(1)).unwrap().is_none());
    assert_eq!(texts(&r2, page(0)), ["y", "z", "small 2"]);
    let now = e.begin_read();
    assert_eq!(texts(&now, page(0)), ["y", "z", "small 3"]);
    assert_eq!(texts(&now, page(1)), ["new page"]);
    drop((now, r2));
    drop(r);
    assert_eq!(e.cache().versions(page(0)), 1);
    assert_eq!(e.cache().versions(page(1)), 1);
    assert_eq!(e.mvcc().stats().copy_bytes, 0);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn row_undo_fills_the_gaps_between_page_copies() {
    let dir = scratch("gaps");
    let db = open(&dir);
    let e = &db.engine;
    let big = "x".repeat(40 * 1024);
    seed(e, &["a1", "b1"]);
    let r1 = e.begin_read();
    replace(e, 0, "a2"); // row undo
    let r2 = e.begin_read();
    {
        let mut w = e.begin_write().unwrap();
        w.insert(page(0), &tuple(big.as_bytes())).unwrap(); // an "absent" record: small
        w.commit().unwrap();
    }
    let r3 = e.begin_read();
    {
        let mut w = e.begin_write().unwrap();
        w.delete(page(0), 2).unwrap(); // 40 KiB before-image: a page copy
        w.replace(page(0), 1, &tuple(b"b4")).unwrap();
        w.commit().unwrap();
    }
    let r4 = e.begin_read();
    replace(e, 0, "a5"); // row undo again

    assert_eq!(texts(&r1, page(0)), ["a1", "b1"]);
    assert_eq!(texts(&r2, page(0)), ["a2", "b1"]);
    assert_eq!(texts(&r3, page(0)), ["a2", "b1", big.as_str()]);
    assert_eq!(texts(&r4, page(0)), ["a2", "b4"]);
    assert_eq!(texts(&e.begin_read(), page(0)), ["a5", "b4"]);
    assert_eq!(page_texts(&r1, page(0)), ["a1", "b1"]);
    assert_eq!(e.cache().versions(page(0)), 2);
    drop((r1, r2, r3, r4));
    assert_eq!(e.cache().versions(page(0)), 1);
    assert_eq!(e.mvcc().stats().versions, 0);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_pruner_removes_versions_between_snapshots() {
    let dir = scratch("prune");
    let t = Arc::new(Telemetry::new(Config::default()));
    let db = open_with(&dir, options(), Some(&t));
    let e = &db.engine;
    seed(e, &["v0"]);
    let old = e.begin_read();
    for n in 1..=10 {
        replace(e, 0, &format!("v{n}"));
    }
    let new = e.begin_read();
    assert_eq!(e.mvcc().chain(page(0), &Name::Slot(0)).len(), 10);
    // Only v0 is read (by `old`); `new` reads the current page. Inline GC keeps the nine between, the pruner does not.
    let freed = e.mvcc().prune();
    assert_eq!(freed.versions, 9);
    assert_eq!(e.mvcc().chain(page(0), &Name::Slot(0)).len(), 1);
    assert_eq!(texts(&old, page(0)), ["v0"]);
    assert_eq!(texts(&new, page(0)), ["v10"]);
    assert_eq!(count(&db, "mvcc.pruned"), 1);
    assert_eq!(
        metric(&t, "crossdb.mvcc.prune.freed_versions"),
        MetricValue::Counter(9)
    );
    drop((old, new));
    assert_eq!(
        metric(&t, "crossdb.mvcc.gc.freed_versions"),
        MetricValue::Counter(1)
    );
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_long_chain_wakes_the_background_pruner() {
    let dir = scratch("pruner");
    let db = open_with(
        &dir,
        EngineOptions {
            mvcc: MvccOptions {
                prune_chain: 4,
                prune_every: Duration::from_secs(3600),
                ..MvccOptions::default()
            },
            ..options()
        },
        None,
    );
    let e = &db.engine;
    assert!(e.mvcc().pruner_running());
    seed(e, &["v0"]);
    let old = e.begin_read();
    for n in 1..=5 {
        replace(e, 0, &format!("v{n}"));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while e.mvcc().chain(page(0), &Name::Slot(0)).len() != 1 {
        assert!(Instant::now() < deadline, "the pruner did not run");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(texts(&old, page(0)), ["v0"]);
    drop(old);
    db.engine.close().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_size_alert_fires_once_per_crossing() {
    let dir = scratch("alert");
    let t = Arc::new(Telemetry::new(Config::default()));
    let db = open_with(
        &dir,
        EngineOptions {
            buffer: BufferOptions {
                budget: 1 << 20, // the alert is 25%: 256 KiB
                ..BufferOptions::default()
            },
            ..options()
        },
        Some(&t),
    );
    let e = &db.engine;
    assert_eq!(e.mvcc().options().alert_bytes, 256 << 10);
    let body = "r".repeat(1500);
    seed(e, &vec![body.as_str(); 20]);
    let r = e.begin_read();
    let mut commits = 0;
    while count(&db, "txn.version_store_large") == 0 {
        assert!(commits < 50, "no alert");
        let mut w = e.begin_write().unwrap();
        for slot in 0..20 {
            w.replace(page(0), slot, &tuple(format!("{commits}{body}").as_bytes()))
                .unwrap();
        }
        w.commit().unwrap();
        commits += 1;
    }
    // About 30 KiB of row undo per commit: the alert fires after the ninth.
    assert!(e.mvcc().stats().undo_bytes > 256 << 10);
    replace(e, 0, "more");
    assert_eq!(count(&db, "txn.version_store_large"), 1);
    assert_eq!(
        metric(&t, "crossdb.mvcc.store_large"),
        MetricValue::Counter(1)
    );
    drop(r);
    assert_eq!(
        metric(&t, "crossdb.mvcc.store_bytes"),
        MetricValue::Gauge(0)
    );
    // Below the limit again, a new crossing fires again.
    let r = e.begin_read();
    for n in 0..commits + 1 {
        let mut w = e.begin_write().unwrap();
        for slot in 0..20 {
            w.replace(page(0), slot, &tuple(format!("{n}{body}").as_bytes()))
                .unwrap();
        }
        w.commit().unwrap();
    }
    assert_eq!(count(&db, "txn.version_store_large"), 2);
    drop(r);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_has_older_versions_flag_is_a_hint_that_never_reaches_disk_or_callers() {
    let dir = scratch("flag");
    let db = open(&dir);
    let e = &db.engine;
    seed(e, &["a1", "b1"]);
    let r = e.begin_read();
    replace(e, 0, "a2");
    // The current page marks slot 0, which has an older version; slot 1 has none.
    let now = e.begin_read();
    let bytes = now.page(page(0)).unwrap().unwrap();
    let p = RowPage::trusted(&bytes[..]);
    assert_eq!(p.get(0).unwrap().flags & HAS_OLDER_VERSIONS, 1);
    assert_eq!(p.get(1).unwrap().flags & HAS_OLDER_VERSIONS, 0);
    // Rows handed to callers never carry it, and a writer's replace of a marked tuple logs a clean old image.
    assert!(
        now.rows(page(0))
            .unwrap()
            .iter()
            .all(|row| row.tuple[0] & 1 == 0)
    );
    assert!(now.row(page(0), 0).unwrap().unwrap()[0] & 1 == 0);
    {
        let w = e.begin_write().unwrap();
        assert!(
            w.rows(page(0))
                .unwrap()
                .iter()
                .all(|row| row.tuple[0] & 1 == 0)
        );
    }
    replace(e, 0, "a3");
    drop((r, now));
    db.engine.close().unwrap();

    // Read back from the data file: the flag is cleared at load.
    let db = open(&dir);
    let r = db.engine.begin_read();
    let bytes = r.page(page(0)).unwrap().unwrap();
    let p = RowPage::trusted(&bytes[..]);
    assert!((0..p.slot_count()).all(|n| p.get(n).is_none_or(|t| t.flags == 0)));
    assert_eq!(texts(&r, page(0)), ["a3", "b1"]);
    drop(r);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_crash_with_row_versions_held_recovers_every_commit() {
    let dir = scratch("crash");
    let db = open(&dir);
    let e = &db.engine;
    seed(e, &["a1", "b1"]);
    let r = e.begin_read();
    replace(e, 0, "a2");
    e.checkpoint().unwrap();
    replace(e, 0, "a3"); // its old image, a2, was marked on the page when it was logged
    {
        let mut w = e.begin_write().unwrap();
        w.delete(page(0), 1).unwrap();
        w.commit().unwrap();
    }
    e.cache().flush().unwrap(); // the marked page reaches the data file
    {
        let mut w = e.begin_write().unwrap();
        w.replace(page(0), 0, &tuple(b"lost")).unwrap();
        // the crash: this writer never commits
        std::mem::forget(w);
    }
    drop(r);
    drop(db);

    let db = open(&dir);
    assert_eq!(texts(&db.engine.begin_read(), page(0)), ["a3"]);
    assert_eq!(db.engine.mvcc().stats().versions, 0);
    // The recovered engine keeps versions as before.
    let r = db.engine.begin_read();
    replace(&db.engine, 0, "a4");
    assert_eq!(texts(&r, page(0)), ["a3"]);
    drop(r);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
