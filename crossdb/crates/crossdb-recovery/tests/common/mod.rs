//! Shared by the recovery tests: a data directory with a log, a page store and a page cache, and rows of text.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_buffer::{BufferOptions, BufferPool};
use crossdb_diag::Telemetry;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::row::RowPage;
use crossdb_page::{LogFlush, PageId, PageStore};
use crossdb_recovery::{PageCache, RecoveryReport, recover};
use crossdb_sys::events::RecordingSink;
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{Appended, PageChange, RowOp, Wal, WalOptions};

pub const SEG: u64 = MIN_SEGMENT_SIZE;

pub fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-recovery-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A data directory opened: its log, page store and page cache.
pub struct Db {
    pub wal: Arc<Wal>,
    pub cache: Arc<PageCache>,
    pub sink: Arc<RecordingSink>,
}

/// Opens the directory without recovering it.
pub fn open_raw(dir: &Path) -> Db {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
    let wal = Arc::new(
        Wal::open(
            storage.clone(),
            None,
            WalOptions {
                segment_size: SEG,
                ..WalOptions::default()
            },
        )
        .unwrap(),
    );
    let log: Arc<dyn LogFlush> = wal.clone();
    let (store, _) = PageStore::open(storage, None, Some(log)).unwrap();
    let pool = BufferPool::new(Arc::new(store), BufferOptions::default(), None).unwrap();
    let cache = Arc::new(PageCache::new(pool, wal.clone()));
    Db { wal, cache, sink }
}

/// Opens the directory and recovers it.
pub fn open(dir: &Path, telemetry: Option<&Arc<Telemetry>>) -> (Db, RecoveryReport) {
    let db = open_raw(dir);
    let report = recover(&db.wal, &db.cache, telemetry).unwrap();
    (db, report)
}

pub fn page(index: u64) -> PageId {
    PageId::new(16, index).unwrap()
}

/// A whole tuple holding `body`.
pub fn tuple(body: &[u8]) -> Vec<u8> {
    let mut t = vec![0u8; 8 + body.len()];
    t[2] = 1;
    t[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
    t[8..].copy_from_slice(body);
    t
}

pub fn format(cache: &PageCache, txn: u64, index: u64) -> Appended {
    cache
        .change(
            txn,
            PageChange {
                page: page(index),
                slot: 0,
                op: RowOp::Format.into(),
            },
        )
        .unwrap()
}

/// Inserts `body` into the next new slot of page `index`; returns the slot.
pub fn insert(cache: &PageCache, txn: u64, index: u64, body: &str) -> u32 {
    let bytes = cache.page(page(index)).unwrap().expect("a formatted page");
    let slot = RowPage::trusted(&bytes[..]).slot_count();
    cache
        .change(
            txn,
            PageChange {
                page: page(index),
                slot,
                op: RowOp::Insert {
                    new: tuple(body.as_bytes()),
                }
                .into(),
            },
        )
        .unwrap();
    slot
}

/// The live rows of page `index`, as text, in slot order; empty when the page does not exist.
pub fn rows(cache: &PageCache, index: u64) -> Vec<String> {
    let Some(bytes) = cache.page(page(index)).unwrap() else {
        return Vec::new();
    };
    let p = RowPage::trusted(&bytes[..]);
    p.tuples()
        .map(|(_, t)| String::from_utf8(t.body.to_vec()).unwrap())
        .collect()
}
