//! Document chains of `DOC` pages over a real data directory (DB 18 decisions 44, 188, 189, 192 and 193).
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_access::alloc::is_allocated;
use crossdb_access::{Pages, Writer, anchor, doc};
use crossdb_buffer::{BufferOptions, BufferPool};
use crossdb_diag::Code;
use crossdb_diag::error::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::alloc::AllocPage;
use crossdb_page::doc::capacity;
use crossdb_page::{LogFlush, PageId, PageStore};
use crossdb_recovery::{PageCache, recover};
use crossdb_sys::events::RecordingSink;
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{Durability, Wal, WalOptions};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-doc-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Opens (and recovers) the data directory.
fn open(dir: &Path) -> Arc<PageCache> {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink).unwrap();
    let wal = Arc::new(
        Wal::open(
            storage.clone(),
            None,
            WalOptions {
                segment_size: MIN_SEGMENT_SIZE * 4,
                ..WalOptions::default()
            },
        )
        .unwrap(),
    );
    let log: Arc<dyn LogFlush> = wal.clone();
    let (store, _) = PageStore::open(storage, None, Some(log)).unwrap();
    let pool = BufferPool::new(Arc::new(store), BufferOptions::default(), None).unwrap();
    let cache = Arc::new(PageCache::new(pool, wal.clone()));
    recover(&wal, &cache, None).unwrap();
    cache
}

/// Runs `f` as writer transaction `txn` and commits it.
fn commit<T>(cache: &PageCache, txn: u64, f: impl FnOnce(&mut Writer) -> T) -> T {
    cache.begin_private(txn).unwrap();
    let mut w = Writer::new(cache, txn);
    let out = f(&mut w);
    if cache.is_active(txn) {
        cache.commit(txn, Durability::Durable).unwrap();
    } else {
        cache.end_private(txn).unwrap();
    }
    out
}

/// A new database: its anchor, committed.
fn database(name: &str) -> (PathBuf, Arc<PageCache>) {
    let dir = scratch(name);
    let cache = open(&dir);
    commit(&cache, 1, |w| anchor::create(w).unwrap());
    (dir, cache)
}

/// How many pages of `class` are allocated, the `ALLOC` page included.
fn allocated<P: Pages>(p: &P, class: u8) -> u32 {
    match p.page(PageId::new(class, 0).unwrap()).unwrap() {
        None => 0,
        Some(bytes) => AllocPage::trusted(&bytes[..]).allocated(),
    }
}

fn value(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(37).wrapping_add(seed))
        .collect()
}

#[test]
fn chains_of_every_length_round_trip_and_free_every_page() {
    let (_, cache) = database("round-trip");
    let cap = capacity(12);
    for (txn, n) in [1, cap - 1, cap, cap + 1, 3 * cap, 3 * cap + 17]
        .into_iter()
        .enumerate()
    {
        let txn = 10 + 2 * txn as u64;
        let v = value(n, n as u8);
        let first = commit(&cache, txn, |w| doc::write(w, 12, &v).unwrap());
        let r = Writer::new(&cache, 99);
        assert_eq!(doc::read(&r, first, n as u64).unwrap(), v, "{n} bytes");
        let pages = doc::pages(&r, first, n as u64).unwrap();
        assert_eq!(pages.len(), n.div_ceil(cap), "{n} bytes");
        assert_eq!(pages[0], first);
        // A wrong length is refused, longer or shorter.
        for wrong in [n as u64 + 1, n as u64 - 1] {
            if wrong > 0 {
                let e = doc::read(&r, first, wrong).unwrap_err();
                assert_eq!(e.code(), Code::InternalError, "{n} bytes read as {wrong}");
            }
        }
        let freed = commit(&cache, txn + 1, |w| doc::free(w, first, n as u64).unwrap());
        assert_eq!(freed, pages.len() as u64);
        let r = Writer::new(&cache, 99);
        for id in pages {
            assert!(!is_allocated(&r, id).unwrap());
        }
    }
    // Every chain was freed: only the ALLOC page and the anchor stay allocated in class 12.
    assert_eq!(allocated(&Writer::new(&cache, 99), 12), 2);
}

#[test]
fn a_chain_uses_the_class_it_is_given_and_refuses_others() {
    let (_, cache) = database("classes");
    let v = value(40_000, 3);
    let first = commit(&cache, 2, |w| doc::write(w, 14, &v).unwrap());
    assert_eq!(first.class(), 14);
    let r = Writer::new(&cache, 99);
    assert_eq!(doc::pages(&r, first, 40_000).unwrap().len(), 3);
    assert_eq!(doc::read(&r, first, 40_000).unwrap(), v);
    for class in [11, 17] {
        let e = commit(&cache, 3, |w| doc::write(w, class, &v).unwrap_err());
        assert_eq!(e.code(), Code::InvalidArgument);
    }
    let e = commit(&cache, 4, |w| doc::write(w, 12, &[]).unwrap_err());
    assert_eq!(e.code(), Code::InvalidArgument);
    // A page that is not a DOC page (the anchor) does not start a chain.
    let e = doc::read(&r, crossdb_page::anchor::anchor_id(), 10).unwrap_err();
    assert_eq!(e.code(), Code::InternalError);
}

#[test]
fn a_rolled_back_chain_leaves_no_page_allocated() {
    let (_, cache) = database("rollback");
    let before = allocated(&Writer::new(&cache, 99), 12);
    cache.begin_private(2).unwrap();
    let mut w = Writer::new(&cache, 2);
    let first = doc::write(&mut w, 12, &value(10_000, 1)).unwrap();
    cache.rollback(2).unwrap();
    let r = Writer::new(&cache, 99);
    assert_eq!(allocated(&r, 12), before);
    assert!(!is_allocated(&r, first).unwrap());
}

#[test]
fn a_committed_chain_survives_a_crash_and_its_pages_are_reused_after_a_free() {
    let dir = scratch("crash");
    let v = value(9_000, 5);
    let first = {
        let cache = open(&dir);
        commit(&cache, 1, |w| anchor::create(w).unwrap());
        commit(&cache, 2, |w| doc::write(w, 12, &v).unwrap())
    };
    let cache = open(&dir);
    let r = Writer::new(&cache, 99);
    assert_eq!(doc::read(&r, first, 9_000).unwrap(), v);
    let old = doc::pages(&r, first, 9_000).unwrap();
    commit(&cache, 3, |w| doc::free(w, first, 9_000).unwrap());
    // A later transaction gets the freed pages back and formats them as a new chain (decision 193).
    let w2 = value(5_000, 9);
    let again = commit(&cache, 4, |w| doc::write(w, 12, &w2).unwrap());
    let r = Writer::new(&cache, 99);
    assert_eq!(again, old[0]);
    assert_eq!(doc::read(&r, again, 5_000).unwrap(), w2);
    drop(cache);
    let cache = open(&dir);
    assert_eq!(
        doc::read(&Writer::new(&cache, 99), again, 5_000).unwrap(),
        w2
    );
}
