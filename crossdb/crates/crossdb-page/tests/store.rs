//! `PageStore` against a real data directory: round trips per size class, a flipped byte, a misdirected write, a
//! torn write repaired from the doublewrite file, and the ring wrapping and growing. Then DB 11's integration: a
//! damaged page repaired on read, quarantine and release, the events and the metrics. Then DB 16's WAL rule: the log
//! flushed past a page's LSN before the page is written, and a page with an LSN refused by a store with no log.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crossdb_diag::metrics::MetricValue;
use crossdb_diag::telemetry::Config;
use crossdb_diag::{Code, Diagnostic, Telemetry};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::data_file;
use crossdb_page::doublewrite;
use crossdb_page::row::Tuple;
use crossdb_page::{LogFlush, PageError, PageId, PageStore, Recovery, RowPage};
use crossdb_sys::events::{Event, NoopSink, RecordingSink};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-page-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A write-ahead log in memory: it records every flush it is asked for, and fails them when told to.
#[derive(Default)]
struct TestLog {
    flushed: AtomicU64,
    requests: Mutex<Vec<u64>>,
    fail: AtomicBool,
}

impl LogFlush for TestLog {
    fn flushed_lsn(&self) -> u64 {
        self.flushed.load(Ordering::SeqCst)
    }

    fn flush_past(&self, lsn: u64) -> Result<(), crossdb_diag::Error> {
        self.requests.lock().unwrap().push(lsn);
        if self.fail.load(Ordering::SeqCst) {
            return Err(crossdb_diag::Error::new(
                Code::IoError,
                "the log's flush failed",
            ));
        }
        self.flushed.fetch_max(lsn + 1, Ordering::SeqCst);
        Ok(())
    }
}

fn open_with_log(dir: &Path, log: Option<Arc<dyn LogFlush>>) -> (PageStore, Recovery) {
    let storage =
        Storage::open(dir, StorageOptions::new(Mode::Embedded), Arc::new(NoopSink)).unwrap();
    PageStore::open(storage, None, log).unwrap()
}

fn open(dir: &Path) -> (PageStore, Recovery) {
    open_with_log(dir, Some(Arc::new(TestLog::default())))
}

fn row_page(id: PageId, lsn: u64, body: &[u8]) -> Vec<u8> {
    let mut p = RowPage::init(vec![0u8; id.size()], id, lsn);
    p.insert(body, 0).unwrap();
    p.seal();
    p.into_inner()
}

fn first_body(store: &PageStore, id: PageId) -> Vec<u8> {
    let bytes = store.read(id).unwrap();
    let p = RowPage::open(&bytes[..], id, id.offset().unwrap()).unwrap();
    let Tuple { body, .. } = p.get(0).unwrap();
    body.to_vec()
}

#[test]
fn pages_of_every_mvp_class_round_trip_across_a_reopen() {
    let dir = scratch("roundtrip");
    let ids = [
        PageId::new(16, 0).unwrap(),
        PageId::new(16, 3).unwrap(),
        PageId::new(20, 1).unwrap(),
        PageId::new(26, 0).unwrap(),
    ];
    let pages: Vec<Vec<u8>> = ids
        .iter()
        .map(|id| row_page(*id, 1, format!("page {id}").as_bytes()))
        .collect();
    {
        let (store, recovery) = open(&dir);
        assert_eq!(recovery, Recovery::default());
        let refs: Vec<&[u8]> = pages.iter().map(|p| &p[..]).collect();
        store.write(&refs).unwrap();
        for (id, page) in ids.iter().zip(&pages) {
            assert_eq!(&store.read(*id).unwrap(), page);
        }
    }
    let (store, recovery) = open(&dir);
    // The batch is still in the ring, and every page in it is intact in place.
    assert_eq!(recovery.batches, 1);
    assert_eq!(recovery.intact, 4);
    assert!(recovery.repaired.is_empty());
    for id in ids {
        assert_eq!(first_body(&store, id), format!("page {id}").into_bytes());
    }
    let never = PageId::new(16, 1).unwrap();
    assert!(matches!(store.read(never), Err(PageError::NeverWritten { page }) if page == never));
    let past_end = PageId::new(16, 99).unwrap();
    assert!(matches!(
        store.read(past_end),
        Err(PageError::NeverWritten { .. })
    ));
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn poke(dir: &Path, id: PageId, at: u64, f: impl FnOnce(&mut [u8])) {
    let path = dir.join(data_file::file_name(id.class()));
    let mut bytes = std::fs::read(&path).unwrap();
    let from = (id.offset().unwrap() + at) as usize;
    f(&mut bytes[from..]);
    std::fs::write(&path, bytes).unwrap();
}

#[test]
fn a_flipped_byte_is_refused_with_the_page_and_both_checksums() {
    let dir = scratch("flip");
    let id = PageId::new(16, 2).unwrap();
    {
        let (store, _) = open(&dir);
        store.write(&[&row_page(id, 5, b"balance 100")]).unwrap();
    }
    // Without the doublewrite file, recovery has no copy to restore, so the read shows detection alone.
    std::fs::remove_file(dir.join(doublewrite::FILE_NAME)).unwrap();
    poke(&dir, id, 40_000, |b| b[0] ^= 0x10);
    let (store, recovery) = open(&dir);
    assert_eq!(recovery, Recovery::default());
    let err = store.read(id).unwrap_err();
    let text = err.to_string();
    match err {
        PageError::Format {
            page: Some(page),
            error,
        } => {
            assert_eq!(page, id);
            assert_eq!(error.field, "checksum");
            assert_eq!(error.offset, id.offset().unwrap());
        }
        other => panic!("{other:?}"),
    }
    assert!(text.starts_with("page 16:2: offset "), "{text}");
    assert!(text.contains("checksum is 0x"), "{text}");
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_page_written_to_the_wrong_place_is_misdirected() {
    let dir = scratch("misdirected");
    let a = PageId::new(16, 0).unwrap();
    let b = PageId::new(16, 1).unwrap();
    {
        let (store, _) = open(&dir);
        store
            .write(&[&row_page(a, 1, b"a"), &row_page(b, 1, b"b")])
            .unwrap();
    }
    std::fs::remove_file(dir.join(doublewrite::FILE_NAME)).unwrap();
    // Copy page a's bytes over page b, as a misdirected write would.
    let path = dir.join(data_file::file_name(16));
    let mut bytes = std::fs::read(&path).unwrap();
    let (ao, bo, size) = (
        a.offset().unwrap() as usize,
        b.offset().unwrap() as usize,
        a.size(),
    );
    let page_a = bytes[ao..ao + size].to_vec();
    bytes[bo..bo + size].copy_from_slice(&page_a);
    std::fs::write(&path, bytes).unwrap();
    let (store, _) = open(&dir);
    match store.read(b) {
        Err(PageError::Misdirected { expected, found }) => {
            assert_eq!((expected, found), (b, a.raw()));
        }
        other => panic!("{other:?}"),
    }
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_torn_in_place_write_is_repaired_from_the_doublewrite_file() {
    let dir = scratch("torn");
    let id = PageId::new(16, 4).unwrap();
    let old = row_page(id, 1, b"old version");
    let new = row_page(id, 2, b"new version");
    {
        let (store, _) = open(&dir);
        store.write(&[&old]).unwrap();
        // The crash: the batch is durable, but only the first half of the page reached its place.
        store.write_torn(&[&new], id.size() / 2).unwrap();
    }
    let (store, recovery) = open(&dir);
    assert_eq!(recovery.repaired, vec![id]);
    assert_eq!(recovery.batches, 2);
    assert_eq!(first_body(&store, id), b"new version");
    // Writes go on after recovery: the next batch follows the last one in the ring.
    let next = row_page(id, 3, b"third");
    store.write(&[&next]).unwrap();
    drop(store);
    let (store, recovery) = open(&dir);
    assert_eq!(recovery.batches, 3);
    assert!(recovery.repaired.is_empty());
    assert_eq!(first_body(&store, id), b"third");
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_ring_wraps_and_grows() {
    let dir = scratch("ring");
    // Two 32 MiB batches do not both fit in the 64 MiB ring: the second wraps to its start.
    let a = PageId::new(25, 0).unwrap();
    let b = PageId::new(25, 1).unwrap();
    {
        let (store, _) = open(&dir);
        store.write(&[&row_page(a, 1, b"a")]).unwrap();
        store.write(&[&row_page(b, 1, b"b")]).unwrap();
    }
    {
        let (store, recovery) = open(&dir);
        assert_eq!(recovery.batches, 1, "the wrapped batch overwrote the first");
        assert_eq!(recovery.intact, 1);
        assert_eq!(first_body(&store, a), b"a");
        assert_eq!(first_body(&store, b), b"b");
        // A 64 MiB page makes a batch bigger than the ring: it grows first.
        let big = PageId::new(26, 0).unwrap();
        store.write(&[&row_page(big, 1, b"big")]).unwrap();
    }
    let header = std::fs::read(dir.join(doublewrite::FILE_NAME)).unwrap();
    assert_eq!(
        doublewrite::decode_header(&header[..4096]).unwrap(),
        (64 << 20) + 4096
    );
    let (store, recovery) = open(&dir);
    assert_eq!(recovery.intact, 1);
    assert_eq!(first_body(&store, PageId::new(26, 0).unwrap()), b"big");
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn files_left_by_a_crash_during_creation_are_ignored() {
    let dir = scratch("creation");
    // A crash after `<name>.new` was written but before the rename: the real files do not exist yet.
    std::fs::write(dir.join("crossdb.dwb.new"), b"torn").unwrap();
    std::fs::write(dir.join("crossdb.data.16.new"), b"torn").unwrap();
    let id = PageId::new(16, 0).unwrap();
    {
        let (store, recovery) = open(&dir);
        assert_eq!(recovery, Recovery::default());
        store
            .write(&[&row_page(id, 1, b"after the crash")])
            .unwrap();
    }
    let (store, _) = open(&dir);
    assert_eq!(first_body(&store, id), b"after the crash");
    assert!(!dir.join("crossdb.dwb.new").exists());
    assert!(!dir.join("crossdb.data.16.new").exists());
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn concurrent_writers_that_wrap_the_ring_leave_every_page_readable() {
    let dir = scratch("concurrent");
    // 4 MiB pages: about 15 batches fit in the 64 MiB ring, and 4 writers write 40, so the ring wraps while other
    // writers' pages are in flight.
    let (store, _) = open(&dir);
    std::thread::scope(|s| {
        for t in 0..4u64 {
            let store = &store;
            s.spawn(move || {
                for round in 0..10u64 {
                    let id = PageId::new(22, t).unwrap();
                    let text = format!("writer {t} round {round}");
                    store
                        .write(&[&row_page(id, round + 1, text.as_bytes())])
                        .unwrap();
                }
            });
        }
    });
    drop(store);
    let (store, recovery) = open(&dir);
    assert!(recovery.repaired.is_empty());
    for t in 0..4u64 {
        let id = PageId::new(22, t).unwrap();
        assert_eq!(
            first_body(&store, id),
            format!("writer {t} round 9").into_bytes()
        );
    }
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn open_recording(
    dir: &Path,
    telemetry: Option<&Arc<Telemetry>>,
) -> (PageStore, Arc<RecordingSink>) {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
    let log: Arc<dyn LogFlush> = Arc::new(TestLog::default());
    let (store, _) = PageStore::open(storage, telemetry, Some(log)).unwrap();
    (store, sink)
}

/// The page events among `sink`'s, as their names.
fn page_events(sink: &RecordingSink) -> Vec<Event> {
    sink.events()
        .into_iter()
        .filter(|e| e.name().starts_with("page."))
        .collect()
}

fn copy_page(dir: &Path, from: PageId, to: PageId) {
    let path = dir.join(data_file::file_name(from.class()));
    let mut bytes = std::fs::read(&path).unwrap();
    let (fo, to_at, size) = (
        from.offset().unwrap() as usize,
        to.offset().unwrap() as usize,
        from.size(),
    );
    let page = bytes[fo..fo + size].to_vec();
    bytes[to_at..to_at + size].copy_from_slice(&page);
    std::fs::write(&path, bytes).unwrap();
}

#[test]
fn a_damaged_page_with_a_copy_in_the_ring_is_repaired_by_the_read() {
    let dir = scratch("read-repair");
    let a = PageId::new(16, 0).unwrap();
    let b = PageId::new(16, 1).unwrap();
    {
        let (store, _) = open(&dir);
        store
            .write(&[&row_page(a, 1, b"a"), &row_page(b, 1, b"b")])
            .unwrap();
    }
    copy_page(&dir, a, b);
    let (store, sink) = open_recording(&dir, None);
    assert_eq!(first_body(&store, b), b"b");
    let events = page_events(&sink);
    assert_eq!(
        events,
        vec![
            Event::PageChecksumFailed {
                file: "crossdb.data.16".into(),
                page: "16:1".into(),
                offset: b.offset().unwrap(),
                problem: "misdirected".into(),
                found: Some("16:0".into()),
            },
            Event::PageTornDetected {
                file: "crossdb.data.16".into(),
                page: "16:1".into(),
                offset: b.offset().unwrap(),
                sequence: 1,
            },
            Event::PageTornRepaired {
                file: "crossdb.data.16".into(),
                page: "16:1".into(),
                sequence: 1,
            },
        ]
    );
    assert!(store.quarantined().is_empty());
    drop(store);
    // The repair was written in place and flushed: the bytes on disk are right again.
    let (store, sink) = open_recording(&dir, None);
    assert_eq!(first_body(&store, b), b"b");
    assert!(page_events(&sink).is_empty());
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_damaged_page_with_no_copy_is_quarantined_until_released() {
    let dir = scratch("quarantine");
    let id = PageId::new(16, 2).unwrap();
    {
        let (store, _) = open(&dir);
        store.write(&[&row_page(id, 5, b"balance 100")]).unwrap();
    }
    std::fs::remove_file(dir.join(doublewrite::FILE_NAME)).unwrap();
    poke(&dir, id, 40_000, |b| b[0] ^= 0x10);
    {
        let (store, sink) = open_recording(&dir, None);
        let err = store.read(id).unwrap_err();
        assert_eq!(err.code(), Code::PageChecksumMismatch);
        assert_eq!(
            page_events(&sink),
            vec![
                Event::PageChecksumFailed {
                    file: "crossdb.data.16".into(),
                    page: "16:2".into(),
                    offset: id.offset().unwrap(),
                    problem: "checksum".into(),
                    found: None,
                },
                Event::PageQuarantined {
                    file: "crossdb.data.16".into(),
                    page: "16:2".into(),
                    code: "PageChecksumMismatch".into(),
                },
            ]
        );
        assert_eq!(store.quarantined(), vec![id]);
    }
    // The quarantine is durable: after a reopen the page is still refused, without being read.
    poke(&dir, id, 40_000, |b| b[0] ^= 0x10);
    let (store, sink) = open_recording(&dir, None);
    let err = store.read(id).unwrap_err();
    assert!(
        matches!(err, PageError::Quarantined { page } if page == id),
        "{err:?}"
    );
    assert_eq!(err.code(), Code::PageQuarantined);
    let fixed = row_page(id, 6, b"balance 100, restored");
    assert!(matches!(
        store.write(&[&fixed]),
        Err(PageError::Quarantined { .. })
    ));
    // A write naming a quarantined page writes none of its pages.
    let other = PageId::new(16, 3).unwrap();
    assert!(
        store
            .write(&[&row_page(other, 1, b"other"), &fixed])
            .is_err()
    );
    assert!(matches!(
        store.read(other),
        Err(PageError::NeverWritten { .. })
    ));
    store.release(id, "restored from backup").unwrap();
    assert!(store.quarantined().is_empty());
    assert_eq!(
        page_events(&sink),
        vec![Event::PageReleased {
            file: "crossdb.data.16".into(),
            page: "16:2".into(),
            reason: "restored from backup".into(),
        }]
    );
    store.write(&[&fixed]).unwrap();
    assert_eq!(first_body(&store, id), b"balance 100, restored");
    // Releasing a page that is not quarantined is refused.
    let err = store.release(id, "again").unwrap_err();
    assert_eq!(err.code(), Code::UnitNotQuarantined);
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn errors_carry_their_registry_codes() {
    let dir = scratch("codes");
    let a = PageId::new(16, 0).unwrap();
    let b = PageId::new(16, 1).unwrap();
    {
        let (store, _) = open(&dir);
        store
            .write(&[&row_page(a, 1, b"a"), &row_page(b, 1, b"b")])
            .unwrap();
    }
    std::fs::remove_file(dir.join(doublewrite::FILE_NAME)).unwrap();
    copy_page(&dir, a, b);
    let (store, _) = open(&dir);
    let err = store.read(b).unwrap_err();
    assert_eq!(err.code(), Code::PageMisdirected);
    let mut fields = Vec::new();
    err.fields(&mut fields);
    let fields: Vec<String> = fields
        .iter()
        .map(|f| format!("{}={}", f.key, f.value))
        .collect();
    assert_eq!(fields, ["page=16:1", "found=16:0"]);
    let never = PageId::new(16, 9).unwrap();
    assert_eq!(
        store.read(never).unwrap_err().code(),
        Code::PageNeverWritten
    );
    assert_eq!(
        PageError::BadId { raw: u64::MAX }.code(),
        Code::InvalidArgument
    );
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_metrics_count_allocated_and_written_pages_per_class() {
    let dir = scratch("metrics");
    {
        let (store, _) = open(&dir);
        let pages = [
            row_page(PageId::new(16, 0).unwrap(), 1, b"x"),
            row_page(PageId::new(16, 4).unwrap(), 1, b"x"),
            row_page(PageId::new(20, 0).unwrap(), 1, b"x"),
        ];
        store.write(&[&pages[0], &pages[1], &pages[2]]).unwrap();
    }
    let telemetry = Arc::new(Telemetry::new(Config::default()));
    let (store, _) = open_recording(&dir, Some(&telemetry));
    store
        .write(&[&row_page(PageId::new(16, 1).unwrap(), 2, b"y")])
        .unwrap();
    let mut points: Vec<String> = telemetry
        .metrics()
        .snapshot(telemetry.now())
        .points
        .into_iter()
        .filter(|p| p.descriptor.name.starts_with("crossdb.page."))
        .map(|p| {
            let value = match p.value {
                MetricValue::Counter(n) => format!("counter {n}"),
                MetricValue::Gauge(n) => format!("gauge {n}"),
                other => panic!("{other:?}"),
            };
            format!(
                "{} {}={} {value}",
                p.descriptor.name, p.attributes[0].key, p.attributes[0].value
            )
        })
        .collect();
    points.sort();
    // The gauge counts what the files held at open (16:0 to 16:4, and 20:0); the counter, the writes since.
    assert_eq!(
        points,
        [
            "crossdb.page.allocated class=16 gauge 5",
            "crossdb.page.allocated class=20 gauge 1",
            "crossdb.page.writes class=16 counter 1",
        ]
    );
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_log_is_flushed_past_the_highest_page_lsn_before_the_pages_are_written() {
    let dir = scratch("walrule");
    let log = Arc::new(TestLog::default());
    let (store, _) = open_with_log(&dir, Some(log.clone()));
    let a = PageId::new(16, 0).unwrap();
    let b = PageId::new(16, 1).unwrap();
    store
        .write(&[&row_page(a, 7, b"a"), &row_page(b, 12, b"b")])
        .unwrap();
    assert_eq!(*log.requests.lock().unwrap(), vec![12]);
    assert_eq!(log.flushed_lsn(), 13);
    // Already durable: no flush is asked for.
    store.write(&[&row_page(a, 9, b"a2")]).unwrap();
    assert_eq!(*log.requests.lock().unwrap(), vec![12]);
    // A page never logged (LSN 0) needs no flush either.
    store.write(&[&row_page(b, 0, b"b2")]).unwrap();
    assert_eq!(*log.requests.lock().unwrap(), vec![12]);
    // At the flushed LSN is not durable yet.
    store.write(&[&row_page(a, 13, b"a3")]).unwrap();
    assert_eq!(*log.requests.lock().unwrap(), vec![12, 13]);
    assert_eq!(first_body(&store, a), b"a3");
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_failed_log_flush_writes_nothing_and_keeps_the_logs_code() {
    let dir = scratch("walfail");
    let log = Arc::new(TestLog::default());
    let (store, _) = open_with_log(&dir, Some(log.clone()));
    let a = PageId::new(16, 0).unwrap();
    store.write(&[&row_page(a, 1, b"old")]).unwrap();
    log.fail.store(true, Ordering::SeqCst);
    let e = store.write(&[&row_page(a, 5, b"new")]).unwrap_err();
    assert!(matches!(e, PageError::Log(_)), "{e}");
    assert_eq!(e.code(), Code::IoError);
    assert_eq!(first_body(&store, a), b"old");
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_store_with_no_log_writes_only_pages_never_logged() {
    let dir = scratch("nolog");
    let (store, _) = open_with_log(&dir, None);
    let a = PageId::new(16, 0).unwrap();
    let b = PageId::new(16, 1).unwrap();
    store.write(&[&row_page(a, 0, b"never logged")]).unwrap();
    assert_eq!(first_body(&store, a), b"never logged");
    let e = store
        .write(&[&row_page(a, 0, b"x"), &row_page(b, 4, b"y")])
        .unwrap_err();
    assert!(
        matches!(e, PageError::LogMissing { page, lsn: 4 } if page == b),
        "{e}"
    );
    assert_eq!(e.code(), Code::PageLogMissing);
    // Nothing of the refused write reached the disk.
    assert_eq!(first_body(&store, a), b"never logged");
    assert!(matches!(store.read(b), Err(PageError::NeverWritten { .. })));
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}
