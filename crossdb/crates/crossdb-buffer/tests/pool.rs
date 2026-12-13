//! The buffer pool (DB 14): eviction under the budget, the WAL rule on write-back, spill files for private pages and
//! old versions, `OutOfMemory` when every frame is pinned, and the background writer's dirty ratios.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossdb_buffer::{BufferError, BufferOptions, BufferPool, Key};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::{LogFlush, PageError, PageId, PageStore, RowPage};
use crossdb_sys::events::{Event, RecordingSink};

const PAGE: u64 = 1 << 16;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-buffer-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A log that records what the page store asked it to flush. Its flushed LSN only moves when a write asks.
#[derive(Default)]
struct Log {
    flushed: AtomicU64,
    asked: Mutex<Vec<u64>>,
}

impl LogFlush for Log {
    fn flushed_lsn(&self) -> u64 {
        self.flushed.load(Ordering::SeqCst)
    }

    fn flush_past(&self, lsn: u64) -> Result<(), crossdb_diag::Error> {
        self.asked.lock().unwrap().push(lsn);
        self.flushed.fetch_max(lsn + 1, Ordering::SeqCst);
        Ok(())
    }
}

struct Db {
    pool: Arc<BufferPool>,
    log: Arc<Log>,
    sink: Arc<RecordingSink>,
    dir: PathBuf,
}

fn open_with(dir: &Path, options: BufferOptions) -> Db {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
    let log = Arc::new(Log::default());
    let flush: Arc<dyn LogFlush> = log.clone();
    let (store, _) = PageStore::open(storage, None, Some(flush)).unwrap();
    let pool = BufferPool::new(Arc::new(store), options, None).unwrap();
    Db {
        pool,
        log,
        sink,
        dir: dir.to_path_buf(),
    }
}

fn open(name: &str, pages: u64) -> Db {
    open_with(
        &scratch(name),
        BufferOptions {
            budget: pages * PAGE,
            ..BufferOptions::default()
        },
    )
}

fn id(index: u64) -> PageId {
    PageId::new(16, index).unwrap()
}

/// A sealed class-16 `ROW` page holding one tuple, `text`.
fn page(index: u64, lsn: u64, text: &str) -> Vec<u8> {
    let mut p = RowPage::init(vec![0u8; PAGE as usize], id(index), lsn);
    p.insert(text.as_bytes(), 0).unwrap();
    p.seal();
    p.into_inner()
}

fn text(bytes: &[u8], index: u64) -> String {
    let p = RowPage::open(bytes, id(index), 0).unwrap();
    String::from_utf8(p.get(0).unwrap().body.to_vec()).unwrap()
}

/// Sets page `index`'s current version (its first, seq 0) to a page holding `body`, dirty from `lsn`.
fn write_current(db: &Db, index: u64, lsn: u64, body: &str) {
    let seq = db.pool.declare(id(index));
    db.pool
        .set(
            Key::committed(id(index), seq),
            page(index, lsn, body),
            Some(lsn),
        )
        .unwrap();
}

#[test]
fn ten_times_the_budget_of_dirty_pages_is_evicted_written_back_and_read_again() {
    let db = open("tenfold", 4);
    for i in 0..40 {
        write_current(&db, i, 10 + i, &format!("page {i}"));
        assert!(db.pool.stats().bytes_used <= 4 * PAGE);
    }
    let s = db.pool.stats();
    assert!(s.evictions >= 36, "{s:?}");
    assert!(s.writebacks >= 36, "{s:?}");
    for i in 0..40 {
        let b = db.pool.get(Key::committed(id(i), 0)).unwrap().unwrap();
        assert_eq!(text(&b, i), format!("page {i}"));
        drop(b);
        assert!(db.pool.stats().bytes_used <= 4 * PAGE);
    }
    assert!(db.pool.stats().misses >= 36);
}

#[test]
fn a_dirty_page_reaches_its_data_file_only_on_write_back_and_only_after_its_log_records() {
    let db = open("walrule", 2);
    write_current(&db, 0, 500, "first");
    // Dirty and resident: nothing on disk yet, and the log was not asked to flush.
    assert!(matches!(
        db.pool.store().read(id(0)),
        Err(PageError::NeverWritten { .. })
    ));
    assert!(db.log.asked.lock().unwrap().is_empty());
    assert_eq!(db.pool.dirty_pages(), vec![(id(0), 500)]);
    // Two more pages push page 0 out: it is written back, after the log is flushed past its LSN.
    write_current(&db, 1, 600, "second");
    write_current(&db, 2, 700, "third");
    let on_disk = db.pool.store().read(id(0)).unwrap();
    assert_eq!(text(&on_disk, 0), "first");
    let lsn = RowPage::open(&on_disk[..], id(0), 0).unwrap().header().lsn;
    assert_eq!(lsn, 500);
    assert!(db.log.flushed_lsn() > lsn);
    assert!(db.log.asked.lock().unwrap().contains(&500));
    assert!(!db.pool.dirty_pages().contains(&(id(0), 500)));
}

#[test]
fn flush_writes_every_dirty_page_and_clears_the_dirty_list() {
    let db = open("flush", 8);
    for i in 0..3 {
        write_current(&db, i, 20 + i, "x");
    }
    assert_eq!(db.pool.dirty_pages().len(), 3);
    assert_eq!(db.pool.flush().unwrap(), 3);
    assert!(db.pool.dirty_pages().is_empty());
    assert_eq!(db.pool.stats().dirty_bytes, 0);
    for i in 0..3 {
        assert_eq!(text(&db.pool.store().read(id(i)).unwrap(), i), "x");
    }
}

#[test]
fn a_page_never_written_reads_as_empty() {
    let db = open("empty", 2);
    db.pool.declare(id(9));
    let b = db.pool.get(Key::committed(id(9), 0)).unwrap().unwrap();
    assert!(b.is_empty());
    assert_eq!(db.pool.get(Key::committed(id(10), 0)).unwrap(), None);
}

#[test]
fn private_pages_spill_to_their_transaction_file_and_read_back() {
    let db = open("private", 2);
    for i in 0..6 {
        db.pool
            .set(
                Key::private(id(i), 7),
                page(i, 30 + i, &format!("private {i}")),
                None,
            )
            .unwrap();
    }
    assert!(db.pool.stats().spills >= 4);
    assert!(db.dir.join("spill/txn-7.16").exists());
    let spills: Vec<Event> = db
        .sink
        .events()
        .into_iter()
        .filter(|e| matches!(e, Event::BufferSpill { .. }))
        .collect();
    assert_eq!(
        spills.len(),
        1,
        "one event at the transaction's first spill"
    );
    for i in 0..6 {
        let b = db.pool.get(Key::private(id(i), 7)).unwrap().unwrap();
        assert_eq!(text(&b, i), format!("private {i}"));
    }
    // Private pages never reach the data files (no-steal).
    for i in 0..6 {
        assert!(matches!(
            db.pool.store().read(id(i)),
            Err(PageError::NeverWritten { .. })
        ));
    }
    db.pool.end_txn(7, (0..6).map(id)).unwrap();
    assert!(!db.dir.join("spill/txn-7.16").exists());
    assert_eq!(db.pool.stats().spilled_bytes, 0);
}

#[test]
fn publishing_a_spilled_private_page_makes_it_the_current_dirty_version() {
    let db = open("publish", 1);
    db.pool.declare(id(0));
    db.pool
        .set(Key::private(id(0), 3), page(0, 40, "new"), None)
        .unwrap();
    db.pool
        .set(Key::private(id(1), 3), page(1, 41, "other"), None)
        .unwrap();
    assert!(db.pool.is_spilled(Key::private(id(0), 3)));
    db.pool.publish(id(0), 3, 1, 40, false).unwrap();
    assert_eq!(db.pool.current(id(0)), Some(1));
    let b = db.pool.get(Key::committed(id(0), 1)).unwrap().unwrap();
    assert_eq!(text(&b, 0), "new");
    drop(b);
    assert!(db.pool.dirty_pages().contains(&(id(0), 40)));
    db.pool.end_txn(3, [id(1)]).unwrap();
}

#[test]
fn an_old_version_kept_for_a_reader_spills_to_the_versions_file() {
    let db = open("versions", 2);
    write_current(&db, 0, 50, "version 0");
    db.pool
        .set(Key::private(id(0), 9), page(0, 51, "version 1"), None)
        .unwrap();
    db.pool.publish(id(0), 9, 1, 51, true).unwrap();
    // Version 0's change at LSN 50 was never written, so the new current version is dirty from 50.
    assert_eq!(db.pool.dirty_pages(), vec![(id(0), 50)]);
    // The old version is still readable under its own name; fill the pool so it spills.
    for i in 1..5 {
        write_current(&db, i, 60 + i, "filler");
    }
    assert!(db.pool.is_spilled(Key::committed(id(0), 0)));
    assert!(db.dir.join("spill/versions.16").exists());
    let old = db.pool.get(Key::committed(id(0), 0)).unwrap().unwrap();
    assert_eq!(text(&old, 0), "version 0");
    drop(old);
    let new = db.pool.get(Key::committed(id(0), 1)).unwrap().unwrap();
    assert_eq!(text(&new, 0), "version 1");
    drop(new);
    db.pool.remove(Key::committed(id(0), 0));
    assert_eq!(db.pool.get(Key::committed(id(0), 0)).unwrap(), None);
}

#[test]
fn a_read_fails_with_out_of_memory_when_every_frame_is_pinned() {
    let db = open("full", 1);
    write_current(&db, 0, 1, "held");
    db.pool.flush().unwrap();
    write_current(&db, 1, 2, "other");
    db.pool.flush().unwrap();
    let held = db.pool.get(Key::committed(id(1), 0)).unwrap().unwrap();
    let err = db.pool.get(Key::committed(id(0), 0)).unwrap_err();
    assert!(
        matches!(err, BufferError::OutOfMemory { needed, budget, pinned } if needed == PAGE && budget == PAGE && pinned == PAGE),
        "{err:?}"
    );
    let e: crossdb_diag::Error = err.into();
    assert_eq!(e.sqlstate(), "53200");
    assert!(db.sink.names().contains(&"buffer.full"));
    drop(held);
    let b = db.pool.get(Key::committed(id(0), 0)).unwrap().unwrap();
    assert_eq!(text(&b, 0), "held");
}

#[test]
fn writing_never_fails_for_room_it_bypasses_the_pool() {
    let db = open("bypass", 1);
    write_current(&db, 0, 1, "pinned");
    let held = db.pool.get(Key::committed(id(0), 0)).unwrap().unwrap();
    // No room and nothing evictable: the current version goes straight to its data file, the private page to spill.
    write_current(&db, 1, 2, "direct");
    assert_eq!(text(&db.pool.store().read(id(1)).unwrap(), 1), "direct");
    db.pool
        .set(Key::private(id(2), 5), page(2, 3, "spilled"), None)
        .unwrap();
    assert!(db.pool.is_spilled(Key::private(id(2), 5)));
    drop(held);
    let b = db.pool.get(Key::private(id(2), 5)).unwrap().unwrap();
    assert_eq!(text(&b, 2), "spilled");
}

#[test]
fn write_down_writes_the_oldest_dirty_pages_until_under_the_stop_ratio() {
    let db = open_with(
        &scratch("ratio"),
        BufferOptions {
            budget: 20 * PAGE,
            dirty_start: 0.10,
            dirty_stop: 0.05,
            writer_period: Duration::from_secs(3600),
        },
    );
    // Two dirty pages are exactly 10%: not past the start ratio.
    write_current(&db, 0, 100, "a");
    write_current(&db, 1, 90, "b");
    assert_eq!(db.pool.write_down().unwrap(), 0);
    for (i, lsn) in [(2, 80), (3, 110), (4, 70)] {
        write_current(&db, i, lsn, "c");
    }
    // Five dirty pages (25%): written down to one page (5%), lowest recovery LSN first.
    assert_eq!(db.pool.write_down().unwrap(), 4);
    assert_eq!(db.pool.dirty_pages(), vec![(id(3), 110)]);
}

#[test]
fn the_background_writer_wakes_past_the_start_ratio_and_stops_on_request() {
    let db = open_with(
        &scratch("bgwriter"),
        BufferOptions {
            budget: 20 * PAGE,
            dirty_start: 0.10,
            dirty_stop: 0.05,
            writer_period: Duration::from_secs(3600),
        },
    );
    db.pool.start_writer().unwrap();
    for i in 0..5 {
        write_current(&db, i, 10 + i, "w");
    }
    // Each time the dirty pages pass 10% (two pages) the writer brings them down to 5% (one page). Once the last
    // nudge is handled, at most two pages are dirty.
    let deadline = Instant::now() + Duration::from_secs(10);
    while db.pool.dirty_pages().len() > 2 || db.pool.stats().writebacks < 3 {
        assert!(Instant::now() < deadline, "the writer did not run");
        std::thread::sleep(Duration::from_millis(5));
    }
    db.pool.stop_writer();
    let after = db.pool.stats().writebacks;
    // Stopped: past the start ratio again, nothing is written.
    for i in 5..10 {
        write_current(&db, i, 10 + i, "w");
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(db.pool.stats().writebacks, after);
}

#[test]
fn concurrent_readers_of_one_page_load_it_once() {
    let db = open("stall", 4);
    write_current(&db, 0, 1, "shared");
    db.pool.flush().unwrap();
    // Evict it by filling the pool.
    for i in 1..6 {
        write_current(&db, i, 1 + i, "f");
    }
    assert!(!db.pool.is_resident(Key::committed(id(0), 0)));
    let misses = db.pool.stats().misses;
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                let b = db.pool.get(Key::committed(id(0), 0)).unwrap().unwrap();
                assert_eq!(text(&b, 0), "shared");
            });
        }
    });
    assert_eq!(db.pool.stats().misses, misses + 1);
}

#[test]
fn spill_is_emptied_at_open_and_at_close() {
    let dir = scratch("emptied");
    std::fs::create_dir_all(dir.join("spill")).unwrap();
    std::fs::write(dir.join("spill/txn-1.16"), b"left by a crash").unwrap();
    let db = open_with(
        &dir,
        BufferOptions {
            budget: PAGE,
            ..BufferOptions::default()
        },
    );
    assert!(!dir.join("spill/txn-1.16").exists());
    db.pool
        .set(Key::private(id(0), 2), page(0, 1, "a"), None)
        .unwrap();
    db.pool
        .set(Key::private(id(1), 2), page(1, 2, "b"), None)
        .unwrap();
    assert!(dir.join("spill/txn-2.16").exists());
    db.pool.close().unwrap();
    assert_eq!(std::fs::read_dir(dir.join("spill")).unwrap().count(), 0);
}

#[test]
fn bad_options_are_refused() {
    let dir = scratch("options");
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(&dir, StorageOptions::new(Mode::Embedded), sink).unwrap();
    let (store, _) = PageStore::open(storage, None, None).unwrap();
    let store = Arc::new(store);
    for options in [
        BufferOptions {
            budget: 0,
            ..BufferOptions::default()
        },
        BufferOptions {
            dirty_start: 0.05,
            dirty_stop: 0.10,
            ..BufferOptions::default()
        },
        BufferOptions {
            writer_period: Duration::ZERO,
            ..BufferOptions::default()
        },
    ] {
        assert!(matches!(
            BufferPool::new(Arc::clone(&store), options, None),
            Err(BufferError::InvalidArgument { .. })
        ));
    }
}

#[test]
fn query_memory_reservations_share_the_budget_with_pages() {
    // DB 41 decision 8: a reservation evicts unpinned frames as a load does, and fails only when pinned pages leave
    // no room.
    let db = open("reserve", 4);
    for i in 0..4 {
        write_current(&db, i, 10 + i, &format!("page {i}"));
    }
    assert_eq!(db.pool.stats().bytes_used, 4 * PAGE);
    db.pool.reserve(2 * PAGE).unwrap();
    let s = db.pool.stats();
    assert_eq!(
        (s.reserved_bytes, s.bytes_used),
        (2 * PAGE, 2 * PAGE),
        "{s:?}"
    );
    assert!(s.evictions >= 2, "{s:?}");
    // Pinned pages leave no room for more.
    let a = db.pool.get(Key::committed(id(2), 0)).unwrap().unwrap();
    let b = db.pool.get(Key::committed(id(3), 0)).unwrap().unwrap();
    let err = db.pool.reserve(PAGE).unwrap_err();
    assert!(matches!(err, BufferError::OutOfMemory { .. }), "{err:?}");
    assert_eq!(db.pool.stats().reserved_bytes, 2 * PAGE);
    drop((a, b));
    // Released bytes are room for pages again; releasing too much stops at zero.
    db.pool.release(2 * PAGE);
    db.pool.release(PAGE);
    let s = db.pool.stats();
    assert_eq!(s.reserved_bytes, 0, "{s:?}");
    for i in 0..4 {
        let p = db.pool.get(Key::committed(id(i), 0)).unwrap().unwrap();
        assert_eq!(text(&p, i), format!("page {i}"));
    }
}
