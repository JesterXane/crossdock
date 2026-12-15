//! Prefetch (DB 18 decisions 30 and 74): pages read in the background through crossdb-rt, used by later reads,
//! counted when evicted unused, and dropped without harm when a read fails its checks.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossdb_buffer::{BufferOptions, BufferPool, Key, PrefetchOptions, ReactorChoice};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::{LogFlush, PageId, PageStore, RowPage};
use crossdb_sys::events::RecordingSink;

const PAGE: u64 = 1 << 12;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-prefetch-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[derive(Default)]
struct Log(AtomicU64);

impl LogFlush for Log {
    fn flushed_lsn(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    fn flush_past(&self, lsn: u64) -> Result<(), crossdb_diag::Error> {
        self.0.fetch_max(lsn + 1, Ordering::SeqCst);
        Ok(())
    }
}

fn open(dir: &Path, pages: u64) -> Arc<BufferPool> {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink).unwrap();
    let log: Arc<dyn LogFlush> = Arc::new(Log::default());
    let (store, _) = PageStore::open(storage, None, Some(log)).unwrap();
    BufferPool::new(
        Arc::new(store),
        BufferOptions {
            budget: pages * PAGE,
            ..BufferOptions::default()
        },
        None,
    )
    .unwrap()
}

fn id(index: u64) -> PageId {
    PageId::new(12, index).unwrap()
}

fn page(index: u64) -> Vec<u8> {
    let mut p = RowPage::init(vec![0u8; PAGE as usize], id(index), 1);
    p.insert(format!("page {index}").as_bytes(), 0).unwrap();
    p.seal();
    p.into_inner()
}

/// A data directory whose class-12 pages 1 to `n` are on disk, and a fresh pool over it holding none of them.
fn with_pages(name: &str, n: u64, budget: u64) -> (PathBuf, Arc<BufferPool>) {
    let dir = scratch(name);
    {
        let pool = open(&dir, n + 8);
        for i in 1..=n {
            let seq = pool.declare(id(i));
            pool.set(Key::committed(id(i), seq), page(i), Some(1))
                .unwrap();
        }
        pool.flush().unwrap();
        pool.close().unwrap();
    }
    let pool = open(&dir, budget);
    (dir, pool)
}

fn keys(pool: &BufferPool, range: std::ops::RangeInclusive<u64>) -> Vec<Key> {
    range
        .map(|i| Key::committed(id(i), pool.declare(id(i))))
        .collect()
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn reads_ahead_and_the_reads_use_them(reactor: ReactorChoice) {
    let (_dir, pool) = with_pages("ahead", 32, 64);
    let ks = keys(&pool, 1..=32);
    // Nothing happens before the prefetcher runs.
    assert_eq!(pool.prefetch(&ks), 0);
    pool.start_prefetcher(PrefetchOptions {
        reactor,
        ..PrefetchOptions::default()
    })
    .unwrap();
    assert_eq!(pool.prefetch(&ks), 32);
    // A frame already loading or loaded is not queued again.
    assert_eq!(pool.prefetch(&ks[..4]), 0);
    wait_for("the prefetched pages", || {
        ks.iter().all(|k| pool.is_resident(*k))
    });
    for (i, k) in ks.iter().enumerate() {
        let b = pool.get(*k).unwrap().unwrap();
        let p = RowPage::open(&b[..], id(i as u64 + 1), 0).unwrap();
        assert_eq!(p.get(0).unwrap().body, format!("page {}", i + 1).as_bytes());
    }
    let s = pool.stats();
    assert_eq!(s.prefetch_issued, 32);
    assert_eq!(s.prefetch_used, 32);
    assert_eq!(s.prefetch_failed, 0);
    assert_eq!(s.misses, 0, "every read was served by a prefetched frame");
    pool.stop_prefetcher();
}

#[test]
fn prefetched_pages_are_read_ahead_and_used_with_the_default_reactor() {
    reads_ahead_and_the_reads_use_them(ReactorChoice::Auto);
}

#[test]
fn prefetched_pages_are_read_ahead_and_used_with_the_fallback_reactor() {
    reads_ahead_and_the_reads_use_them(ReactorChoice::Fallback);
}

#[test]
fn a_prefetched_page_evicted_before_use_is_counted_unused() {
    let (_dir, pool) = with_pages("unused", 16, 8);
    pool.start_prefetcher(PrefetchOptions::default()).unwrap();
    let first = keys(&pool, 1..=8);
    assert_eq!(pool.prefetch(&first), 8);
    wait_for("the first eight", || {
        first.iter().all(|k| pool.is_resident(*k))
    });
    // Reading eight other pages needs all the room: the unused prefetched frames go first.
    for k in keys(&pool, 9..=16) {
        pool.get(k).unwrap().unwrap();
    }
    assert_eq!(pool.stats().prefetch_unused, 8);
    assert_eq!(pool.stats().prefetch_used, 0);
}

#[test]
fn a_damaged_page_fails_its_prefetch_and_the_normal_read_repairs_it() {
    let (dir, pool) = with_pages("damaged", 4, 16);
    // Flip a byte inside page 2's body on disk.
    let path = dir.join(crossdb_page::data_file::file_name(12));
    let mut bytes = std::fs::read(&path).unwrap();
    let at = id(2).offset().unwrap() as usize + 200;
    bytes[at] ^= 0xff;
    std::fs::write(&path, bytes).unwrap();
    pool.start_prefetcher(PrefetchOptions::default()).unwrap();
    let ks = keys(&pool, 1..=4);
    assert_eq!(pool.prefetch(&ks), 4);
    wait_for("the prefetches", || {
        let s = pool.stats();
        s.prefetch_issued == 4
            && ks.iter().filter(|k| pool.is_resident(**k)).count() == 3
            && s.prefetch_failed == 1
    });
    assert!(!pool.is_resident(ks[1]));
    // The normal read meets the damage itself and repairs the page from the doublewrite file (DB 13).
    let b = pool.get(ks[1]).unwrap().unwrap();
    assert_eq!(
        RowPage::open(&b[..], id(2), 0)
            .unwrap()
            .get(0)
            .unwrap()
            .body,
        b"page 2"
    );
    assert!(pool.get(ks[0]).unwrap().is_some());
}

#[test]
fn stopping_the_prefetcher_gives_back_frames_still_loading() {
    let (_dir, pool) = with_pages("stop", 64, 128);
    pool.start_prefetcher(PrefetchOptions::default()).unwrap();
    let ks = keys(&pool, 1..=64);
    pool.prefetch(&ks);
    pool.stop_prefetcher();
    // Every frame is either loaded or back to unloaded; none is left loading, so every read finishes.
    for k in &ks {
        assert!(pool.get(*k).unwrap().is_some());
    }
    let s = pool.stats();
    assert_eq!(s.prefetch_issued, 64);
    assert_eq!(s.prefetch_used + s.misses, 64);
    assert_eq!(s.misses, s.prefetch_failed, "{s:?}");
    // The prefetcher starts again after a stop.
    pool.start_prefetcher(PrefetchOptions::default()).unwrap();
    pool.stop_prefetcher();
}
