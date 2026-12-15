//! The write-ahead log against a real data directory (DB 16): records read back in order across a reopen, group
//! commit from many threads, a batch spanning segments, a torn tail cut on reopen, a relaxed commit flushed by the
//! timer, retention holds and recycling, the archive hook, the WAL rule through `PageStore`, and the open-time
//! checks (control file missing, a foreign segment, a spare left by an interrupted recycle).
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossdb_diag::metrics::MetricValue;
use crossdb_diag::telemetry::Config;
use crossdb_diag::{Code, Diagnostic, Telemetry};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::row::RowPage;
use crossdb_page::{LogFlush, PageId, PageStore};
use crossdb_sys::events::{Event, RecordingSink};
use crossdb_wal::format::{self, MIN_SEGMENT_SIZE};
use crossdb_wal::wal::{CONTROL_FILE, DIR};
use crossdb_wal::{
    ArchivedSegment, Durability, PageChange, RecordBody, RowOp, Wal, WalError, WalOptions,
};

const SEG: u64 = MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-wal-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn small() -> WalOptions {
    WalOptions {
        segment_size: SEG,
        ..WalOptions::default()
    }
}

fn storage(dir: &Path) -> (Storage, Arc<RecordingSink>) {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
    (storage, sink)
}

fn open(dir: &Path, options: WalOptions) -> (Wal, Arc<RecordingSink>) {
    let (storage, sink) = storage(dir);
    (Wal::open(storage, None, options).unwrap(), sink)
}

fn tuple(body: &[u8]) -> Vec<u8> {
    let mut t = vec![0u8; 8 + body.len()];
    t[2] = 1;
    t[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
    t[8..].copy_from_slice(body);
    t
}

fn insert(page: u64, slot: u32, body: &[u8]) -> RecordBody {
    RecordBody::Change(PageChange {
        page: PageId::new(16, page).unwrap(),
        slot,
        op: RowOp::Insert { new: tuple(body) }.into(),
    })
}

fn wal_events(sink: &RecordingSink) -> Vec<Event> {
    sink.events()
        .into_iter()
        .filter(|e| e.name().starts_with("wal."))
        .collect()
}

/// Writes `n` durable transactions of one insert each and returns the LSN after the last.
fn fill(wal: &Wal, first_txn: u64, n: u64, body: &[u8]) -> u64 {
    for t in first_txn..first_txn + n {
        let a = wal.append(t, 0, &insert(t, 0, body)).unwrap().lsn;
        wal.commit(t, a, Durability::Durable).unwrap();
    }
    wal.flushed_lsn()
}

#[test]
fn records_read_back_in_order_across_a_reopen() {
    let dir = scratch("roundtrip");
    let (wal, _) = open(&dir, small());
    assert!(wal.opened().created);
    let a = wal.append(1, 0, &insert(0, 0, b"order 1000")).unwrap().lsn;
    let b = wal.append(1, a, &insert(0, 1, b"order 1001")).unwrap().lsn;
    let c = wal.commit(1, b, Durability::Durable).unwrap();
    assert_eq!(a, 40, "the first record follows the first batch's header");
    assert!(wal.flushed_lsn() > c);
    let d = wal.append(2, 0, &insert(1, 0, b"order 1002")).unwrap().lsn;
    let e = wal.abort(2, d).unwrap();
    // Not yet flushed, still readable from the open batch.
    assert_eq!(wal.read_at(e).unwrap().body, RecordBody::Abort);
    wal.flush_past(e).unwrap();
    drop(wal);

    let (wal, _) = open(&dir, small());
    let opened = wal.opened().clone();
    assert!(!opened.created);
    assert_eq!((opened.batches, opened.cut), (2, None));
    assert_eq!(opened.end, wal.flushed_lsn());
    let records: Vec<_> = wal.reader(0).unwrap().map(Result::unwrap).collect();
    let summary: Vec<_> = records
        .iter()
        .map(|r| (r.lsn, r.txn, r.prev_lsn, r.body.kind_name()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (a, 1, 0, "change"),
            (b, 1, a, "change"),
            (c, 1, b, "commit"),
            (d, 2, 0, "change"),
            (e, 2, d, "abort"),
        ]
    );
    // Undo follows the previous-LSN chain backward with direct reads.
    assert_eq!(wal.read_at(b).unwrap().prev_lsn, a);
    assert_eq!(wal.read_at(a).unwrap().body, insert(0, 0, b"order 1000"));
    assert_eq!(
        wal.read_at(a + 8).unwrap_err().code(),
        Code::FormatFieldInvalid
    );
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn eight_threads_commit_durably_and_every_commit_survives_a_reopen() {
    let dir = scratch("group");
    let telemetry = Arc::new(Telemetry::new(Config::default()));
    let (storage, _) = storage(&dir);
    let wal = Arc::new(Wal::open(storage, Some(&telemetry), small()).unwrap());
    // Without it, the segments behind the scan start would be recycled before they are read back.
    wal.set_hold("test.reader", 0).unwrap();
    let per_thread = 50u64;
    let threads: Vec<_> = (0..8u64)
        .map(|t| {
            let wal = Arc::clone(&wal);
            std::thread::spawn(move || {
                let mut lsns = Vec::new();
                for i in 0..per_thread {
                    let txn = t * 1000 + i + 1;
                    let a = wal.append(txn, 0, &insert(t, i as u32, b"x")).unwrap().lsn;
                    let c = wal.commit(txn, a, Durability::Durable).unwrap();
                    // Acknowledged means durable.
                    assert!(wal.flushed_lsn() > c);
                    lsns.push(c);
                }
                lsns
            })
        })
        .collect();
    let mut acknowledged: Vec<u64> = threads
        .into_iter()
        .flat_map(|t| t.join().unwrap())
        .collect();
    acknowledged.sort_unstable();
    let points = telemetry.metrics().snapshot(telemetry.now()).points;
    let counter = |name: &str| {
        points
            .iter()
            .find(|p| p.descriptor.name == name)
            .map(|p| match &p.value {
                MetricValue::Counter(n) => *n,
                other => panic!("{other:?}"),
            })
            .unwrap()
    };
    assert_eq!(counter("crossdb.wal.commits"), 8 * per_thread);
    let flushes = counter("crossdb.wal.flushes");
    assert!(flushes <= 8 * per_thread, "{flushes} flushes");
    let group = points
        .iter()
        .find(|p| p.descriptor.name == "crossdb.wal.group.size")
        .unwrap();
    let MetricValue::Histogram(h) = &group.value else {
        panic!()
    };
    assert_eq!(
        h.sum,
        8 * per_thread,
        "every commit was in one flushed group"
    );
    drop(wal);

    let (wal, _) = open(&dir, small());
    let commits: Vec<u64> = wal
        .reader(0)
        .unwrap()
        .map(Result::unwrap)
        .filter(|r| r.body == RecordBody::Commit)
        .map(|r| r.lsn)
        .collect();
    assert_eq!(commits, acknowledged);
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn one_flush_makes_every_waiting_commit_durable() {
    let dir = scratch("onegroup");
    let (wal, _) = open(&dir, small());
    for t in 1..=5 {
        wal.commit(t, 0, Durability::Relaxed).unwrap();
    }
    let last = wal.commit(6, 0, Durability::Durable).unwrap();
    assert!(wal.flushed_lsn() > last);
    drop(wal);
    let (wal, _) = open(&dir, small());
    assert_eq!(wal.opened().batches, 1, "six commits, one batch");
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_record_larger_than_a_segment_spans_segments_and_reads_back() {
    let dir = scratch("span");
    let (wal, _) = open(&dir, small());
    wal.set_hold("test.reader", 0).unwrap();
    let body: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
    let a = wal.append(1, 0, &insert(0, 0, &body)).unwrap().lsn;
    wal.commit(1, a, Durability::Durable).unwrap();
    let after = fill(&wal, 2, 3, b"small");
    assert!(after > 2 * SEG);
    drop(wal);
    let (wal, _) = open(&dir, small());
    assert_eq!(wal.opened().end, after);
    assert_eq!(wal.read_at(a).unwrap().body, insert(0, 0, &body));
    assert_eq!(wal.reader(0).unwrap().count(), 2 + 3 * 2);
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn segment_path(dir: &Path, lsn: u64) -> PathBuf {
    dir.join(DIR).join(format::segment_name(lsn - lsn % SEG))
}

fn patch(dir: &Path, lsn: u64, f: impl FnOnce(&mut [u8])) {
    let path = segment_path(dir, lsn);
    let mut bytes = std::fs::read(&path).unwrap();
    let at = (4096 + lsn % SEG) as usize;
    f(&mut bytes[at..]);
    std::fs::write(&path, bytes).unwrap();
}

#[test]
fn a_torn_tail_is_cut_on_reopen_zeroed_and_written_over() {
    let dir = scratch("torn");
    let (wal, _) = open(&dir, small());
    fill(&wal, 1, 1, b"kept");
    let torn_at = wal.flushed_lsn();
    let end = fill(&wal, 2, 2, b"torn away");
    drop(wal);
    // A crash left the second batch with a damaged record; the third is intact but follows it.
    patch(&dir, torn_at + 60, |b| b[0] ^= 0xff);
    let (wal, _) = open(&dir, small());
    let opened = wal.opened().clone();
    assert_eq!(opened.end, torn_at);
    assert_eq!(opened.batches, 1);
    let cut = opened.cut.unwrap();
    assert_eq!(cut.field, "batch checksum");
    // The rest of the segment was zeroed: the intact batch behind the torn one is gone.
    let bytes = std::fs::read(segment_path(&dir, torn_at)).unwrap();
    let from = (4096 + torn_at % SEG) as usize;
    let to = (4096 + end % SEG) as usize;
    assert!(bytes[from..to].iter().all(|&b| b == 0));
    // New batches go where the cut was, chained to the last accepted batch.
    let new = fill(&wal, 10, 1, b"after the cut");
    assert!(new > torn_at);
    drop(wal);
    let (wal, _) = open(&dir, small());
    assert_eq!((wal.opened().batches, wal.opened().cut), (2, None));
    let txns: Vec<u64> = wal.reader(0).unwrap().map(|r| r.unwrap().txn).collect();
    assert_eq!(txns, vec![1, 1, 10, 10]);
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_damaged_batch_at_the_scan_start_is_an_error_not_a_torn_tail() {
    let dir = scratch("scanstart");
    let (wal, _) = open(&dir, small());
    // Move the scan start into the second segment.
    let body = vec![7u8; 40_000];
    fill(&wal, 1, 3, &body);
    let scan = wal.scan_start();
    assert!(scan >= SEG);
    drop(wal);
    patch(&dir, scan + 50, |b| b[0] ^= 1);
    let (storage, _) = storage(&dir);
    let e = Wal::open(storage, None, small()).err().unwrap();
    assert_eq!(e.code(), Code::FormatChecksumMismatch, "{e}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_relaxed_commit_returns_at_once_and_the_timer_flushes_it() {
    let dir = scratch("relaxed");
    let telemetry = Arc::new(Telemetry::new(Config::default()));
    let (storage, _) = storage(&dir);
    let options = WalOptions {
        relaxed_delay: Duration::from_millis(50),
        ..small()
    };
    let wal = Wal::open(storage, Some(&telemetry), options).unwrap();
    let lsn = wal.commit(1, 0, Durability::Relaxed).unwrap();
    assert!(wal.flushed_lsn() <= lsn, "a relaxed commit does not wait");
    let started = Instant::now();
    while wal.flushed_lsn() <= lsn {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the timer never flushed"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let points = telemetry.metrics().snapshot(telemetry.now()).points;
    let relaxed = points
        .iter()
        .find(|p| {
            p.descriptor.name == "crossdb.wal.commits"
                && p.attributes[0].value.to_string() == "relaxed"
        })
        .unwrap();
    assert_eq!(relaxed.value, MetricValue::Counter(1));
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_hold_keeps_segments_until_it_is_released_then_they_are_recycled() {
    let dir = scratch("hold");
    let options = WalOptions {
        hold_blocking_segments: 1,
        ..small()
    };
    let (wal, sink) = open(&dir, options.clone());
    wal.set_hold("cdc.orders", 0).unwrap();
    let body = vec![1u8; 30_000];
    fill(&wal, 1, 12, &body);
    // About 6 segments written; the hold keeps every one.
    assert!(wal.scan_start() >= 4 * SEG);
    assert_eq!(wal.segments()[0], format::segment_name(0));
    assert_eq!(wal.holds()[0].lsn, 0);
    // Moving forward is kept in memory; backward is refused.
    wal.move_hold("cdc.orders", SEG).unwrap();
    assert_eq!(
        wal.move_hold("cdc.orders", 0).unwrap_err().code(),
        Code::InvalidArgument
    );
    let before = wal.segments().len();
    wal.release_hold("cdc.orders").unwrap();
    let after = wal.segments();
    assert!(after.len() < before, "{after:?}");
    assert!(
        format::segment_start(&after[0]).unwrap() + SEG > wal.scan_start() - SEG,
        "{after:?}"
    );
    let names: Vec<&str> = wal_events(&sink).iter().map(|e| e.name()).collect();
    assert_eq!(names[0], "wal.hold_set");
    assert!(names.contains(&"wal.hold_blocking"), "{names:?}");
    assert!(names.contains(&"wal.hold_released"), "{names:?}");
    assert!(names.contains(&"wal.segment_recycled"), "{names:?}");
    // The blocking warning fired once, not once per segment.
    assert_eq!(
        names.iter().filter(|&&n| n == "wal.hold_blocking").count(),
        1
    );
    // At most two segments are ahead of the one being written (decision 31).
    let cur = wal.flushed_lsn() - wal.flushed_lsn() % SEG;
    let ahead = after
        .iter()
        .filter(|n| format::segment_start(n).unwrap() > cur)
        .count();
    assert!(ahead <= 2, "{after:?}");
    drop(wal);
    // The holds survive a reopen through the control file.
    let (wal, _) = open(&dir, options);
    assert!(wal.holds().is_empty());
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn hold_calls_refuse_unknown_names_bad_names_and_the_65th_hold() {
    let dir = scratch("holderr");
    let (wal, _) = open(&dir, small());
    assert_eq!(
        wal.release_hold("nope").unwrap_err().code(),
        Code::WalHoldUnknown
    );
    assert_eq!(
        wal.move_hold("nope", 0).unwrap_err().code(),
        Code::WalHoldUnknown
    );
    assert_eq!(
        wal.set_hold("a b", 0).unwrap_err().code(),
        Code::InvalidArgument
    );
    assert_eq!(
        wal.set_hold("future", 1 << 40).unwrap_err().code(),
        Code::InvalidArgument
    );
    for i in 0..64 {
        wal.set_hold(&format!("h{i:02}"), 0).unwrap();
    }
    // Replacing an existing hold is not a new one.
    wal.set_hold("h00", 0).unwrap();
    let e = wal.set_hold("h64", 0).unwrap_err();
    assert_eq!(e.code(), Code::WalHoldLimitReached);
    assert_eq!(crossdb_diag::Error::from(e).sqlstate(), "54000");
    drop(wal);
    let (wal, _) = open(&dir, small());
    assert_eq!(wal.holds().len(), 64);
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_archive_hook_is_told_of_each_segment_once_it_is_complete() {
    let dir = scratch("archive");
    let seen: Arc<Mutex<Vec<ArchivedSegment>>> = Arc::default();
    let hook = Arc::clone(&seen);
    let options = WalOptions {
        archive: Some(Arc::new(move |s: &ArchivedSegment| {
            hook.lock().unwrap().push(s.clone())
        })),
        ..small()
    };
    let (wal, _) = open(&dir, options);
    let end = fill(&wal, 1, 8, &vec![2u8; 30_000]);
    let seen = seen.lock().unwrap().clone();
    let expected: Vec<u64> = (0..end / SEG).map(|k| k * SEG).collect();
    assert_eq!(seen.iter().map(|s| s.start).collect::<Vec<_>>(), expected);
    assert!(seen.iter().all(|s| s.end == s.start + SEG && s.end <= end));
    assert_eq!(seen[0].file, "crossdb.wal.0000000000000000");
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_wal_rule_flushes_the_log_before_a_page_is_written() {
    let dir = scratch("walrule");
    let (storage, _) = storage(&dir);
    let wal = Arc::new(Wal::open(storage.clone(), None, small()).unwrap());
    let log: Arc<dyn LogFlush> = wal.clone();
    let (pages, _) = PageStore::open(storage, None, Some(log)).unwrap();
    let id = PageId::new(16, 0).unwrap();
    let lsn = wal.append(1, 0, &insert(0, 0, b"logged")).unwrap().lsn;
    assert!(wal.flushed_lsn() <= lsn);
    let mut page = RowPage::init(vec![0u8; id.size()], id, lsn);
    page.insert(b"logged", 0).unwrap();
    page.seal();
    pages.write(&[page.bytes()]).unwrap();
    assert!(
        wal.flushed_lsn() > lsn,
        "the page write flushed the log first"
    );
    drop(pages);
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn segments_without_a_control_file_are_refused() {
    let dir = scratch("noctl");
    let (wal, _) = open(&dir, small());
    fill(&wal, 1, 1, b"x");
    drop(wal);
    std::fs::remove_file(dir.join(DIR).join(CONTROL_FILE)).unwrap();
    let (storage, _) = storage(&dir);
    let e = Wal::open(storage, None, small()).err().unwrap();
    assert!(matches!(e, WalError::ControlMissing { segments: 2 }), "{e}");
    assert_eq!(e.code(), Code::WalControlMissing);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_segment_from_another_log_is_refused() {
    let (a, b) = (scratch("foreign-a"), scratch("foreign-b"));
    for dir in [&a, &b] {
        let (wal, _) = open(dir, small());
        fill(&wal, 1, 1, b"x");
    }
    let name = format::segment_name(SEG);
    std::fs::copy(b.join(DIR).join(&name), a.join(DIR).join(&name)).unwrap();
    let (storage, _) = storage(&a);
    let e = Wal::open(storage, None, small()).err().unwrap();
    assert!(
        matches!(
            e,
            WalError::ForeignSegment {
                field: "log ID",
                ..
            }
        ),
        "{e}"
    );
    assert_eq!(e.code(), Code::WalForeignSegment);
    std::fs::remove_dir_all(&a).unwrap();
    std::fs::remove_dir_all(&b).unwrap();
}

#[test]
fn a_segment_renamed_but_not_rewritten_by_a_recycle_becomes_a_spare() {
    let dir = scratch("spare");
    let (wal, _) = open(&dir, small());
    fill(&wal, 1, 1, b"x");
    drop(wal);
    // A crash between a recycle's rename and its header rewrite: the next segment holds another start LSN.
    let wal_dir = dir.join(DIR);
    std::fs::rename(
        wal_dir.join(format::segment_name(SEG)),
        wal_dir.join(format::segment_name(2 * SEG)),
    )
    .unwrap();
    let (wal, _) = open(&dir, small());
    assert_eq!(wal.opened().spares, vec![format::segment_name(2 * SEG)]);
    // The next segment was created again before any commit needs it.
    assert!(wal.segments().contains(&format::segment_name(SEG)));
    drop(wal);
    let (wal, _) = open(&dir, small());
    assert!(wal.opened().spares.is_empty());
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn appends_refuse_transaction_zero_and_bad_tuples() {
    let dir = scratch("badappend");
    let (wal, _) = open(&dir, small());
    assert_eq!(
        wal.append(0, 0, &RecordBody::Commit).unwrap_err().code(),
        Code::InvalidArgument
    );
    let bad = RecordBody::Change(PageChange {
        page: PageId::new(16, 0).unwrap(),
        slot: 0,
        op: RowOp::Insert { new: vec![1; 3] }.into(),
    });
    assert_eq!(
        wal.append(1, 0, &bad).unwrap_err().code(),
        Code::InvalidArgument
    );
    assert_eq!(
        wal.flush_past(1 << 30).unwrap_err().code(),
        Code::InvalidArgument
    );
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}
