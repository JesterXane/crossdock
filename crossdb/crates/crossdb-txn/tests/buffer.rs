//! The engine on a buffer pool far smaller than its data (DB 14): a write transaction larger than the budget spills
//! its private pages and commits; a reader's snapshot keeps its old versions in the versions spill file; rollbacks,
//! restarts and crashes keep every committed row; `spill/` is empty after a clean close.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_buffer::BufferOptions;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::PageId;
use crossdb_sys::events::RecordingSink;
use crossdb_txn::{Engine, EngineOptions, MvccOptions, tuple};
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

const PAGE: u64 = 1 << 16;
/// Pages the tests write: ten times the budget.
const PAGES: u64 = 40;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-txn-buffer-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An engine with a budget of four 64 KiB pages.
fn open(dir: &Path) -> (Engine, Arc<RecordingSink>) {
    open_with(dir, MvccOptions::default())
}

fn open_with(dir: &Path, mvcc: MvccOptions) -> (Engine, Arc<RecordingSink>) {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
    let options = EngineOptions {
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE,
            ..WalOptions::default()
        },
        buffer: BufferOptions {
            budget: 4 * PAGE,
            ..BufferOptions::default()
        },
        mvcc,
        ..EngineOptions::default()
    };
    (Engine::open(storage, None, options).unwrap(), sink)
}

fn page(index: u64) -> PageId {
    PageId::new(16, index).unwrap()
}

fn rows(engine: &Engine, index: u64) -> Vec<String> {
    engine
        .begin_read()
        .rows(page(index))
        .unwrap()
        .iter()
        .map(|r| String::from_utf8(r.body().to_vec()).unwrap())
        .collect()
}

/// One write transaction formats `PAGES` pages and inserts `row <i>` into each.
fn seed(engine: &Engine) {
    let mut w = engine.begin_write().unwrap();
    for i in 0..PAGES {
        w.format(page(i)).unwrap();
        w.insert(page(i), &tuple(format!("row {i}").as_bytes()))
            .unwrap();
    }
    let c = w.commit().unwrap();
    assert_eq!(c.pages, PAGES as usize);
}

fn spill_files(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("spill")).map_or(0, |d| d.count())
}

#[test]
fn a_transaction_ten_times_the_budget_spills_commits_and_survives_restarts() {
    let dir = scratch("big");
    let (engine, sink) = open(&dir);
    seed(&engine);
    let s = engine.pool().stats();
    assert!(s.spills > 0 && s.evictions > 0, "{s:?}");
    assert!(s.bytes_used <= 4 * PAGE);
    assert!(sink.names().contains(&"buffer.spill"));
    for i in 0..PAGES {
        assert_eq!(rows(&engine, i), [format!("row {i}")]);
    }
    engine.close().unwrap();
    assert_eq!(spill_files(&dir), 0);

    let (engine, _) = open(&dir);
    assert_eq!(engine.recovery().records_redone, 0);
    for i in 0..PAGES {
        assert_eq!(rows(&engine, i), [format!("row {i}")]);
    }
    drop(engine);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_crash_after_eviction_recovers_every_committed_row() {
    let dir = scratch("crash");
    let (engine, _) = open(&dir);
    seed(&engine);
    drop(engine); // the crash: some pages were written back by eviction, the rest only in the log

    let (engine, _) = open(&dir);
    for i in 0..PAGES {
        assert_eq!(rows(&engine, i), [format!("row {i}")]);
    }
    drop(engine);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_reader_keeps_its_snapshot_through_a_commit_larger_than_the_budget() {
    let dir = scratch("snapshot");
    // Every change takes a page copy (DB 28 decision 11 with a 0% threshold), so the old versions are whole pages.
    let (engine, _) = open_with(
        &dir,
        MvccOptions {
            copy_percent: 0,
            ..MvccOptions::default()
        },
    );
    seed(&engine);
    let reader = engine.begin_read();
    let mut w = engine.begin_write().unwrap();
    for i in 0..PAGES {
        w.insert(page(i), &tuple(format!("new {i}").as_bytes()))
            .unwrap();
    }
    w.commit().unwrap();
    assert!(dir.join("spill/versions.16").exists());
    for i in 0..PAGES {
        let old: Vec<String> = reader
            .rows(page(i))
            .unwrap()
            .iter()
            .map(|r| String::from_utf8(r.body().to_vec()).unwrap())
            .collect();
        assert_eq!(old, [format!("row {i}")]);
        assert_eq!(rows(&engine, i), [format!("row {i}"), format!("new {i}")]);
    }
    drop(reader);
    // With the snapshot released, the old versions are dropped.
    assert!((0..PAGES).all(|i| engine.cache().versions(page(i)) == 1));
    assert_eq!(engine.pool().stats().spilled_bytes, 0);
    engine.close().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn rolling_back_a_spilled_transaction_leaves_no_trace() {
    let dir = scratch("rollback");
    let (engine, _) = open(&dir);
    seed(&engine);
    let mut w = engine.begin_write().unwrap();
    for i in 0..PAGES {
        w.insert(page(i), &tuple(b"doomed")).unwrap();
    }
    assert!(engine.pool().stats().spills > 0);
    w.rollback().unwrap();
    let txn_files = std::fs::read_dir(dir.join("spill"))
        .unwrap()
        .filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with("txn-")
        })
        .count();
    assert_eq!(
        txn_files, 0,
        "the transaction's spill files are deleted when it ends"
    );
    for i in 0..PAGES {
        assert_eq!(rows(&engine, i), [format!("row {i}")]);
    }
    engine.close().unwrap();
    let (engine, _) = open(&dir);
    for i in 0..PAGES {
        assert_eq!(rows(&engine, i), [format!("row {i}")]);
    }
    drop(engine);
    std::fs::remove_dir_all(&dir).unwrap();
}
