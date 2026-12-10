//! Flush failures and recovery, on real files: no acknowledged record is lost, no torn record is kept.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_io::{Mode, Storage, StorageOptions, is_poisoned};
use crossdb_probe::{
    Journal, MARKER_A, MARKER_B, RECORD_SIZE, RECORDS_START, RecoverError, payload,
};
use crossdb_sys::events::{RecordingSink, WriterSink};
use crossdb_sys::fault::{self, Op, Rule};
use crossdb_sys::{Create, DirectFile, FileIo, OpenOptions};

const JOURNAL: &str = "probe.journal";

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-probe-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn plain(path: &Path) -> DirectFile {
    DirectFile::open(path, &OpenOptions::read_write()).unwrap()
}

fn seqs(recovery: &crossdb_probe::Recovery) -> Vec<u64> {
    recovery.records.iter().map(|r| r.seq).collect()
}

fn assert_payloads(recovery: &crossdb_probe::Recovery) {
    for record in &recovery.records {
        assert_eq!(record.payload, payload(record.seq), "record {}", record.seq);
    }
}

#[test]
fn appended_records_survive_reopen() {
    let dir = scratch("round-trip");
    let path = dir.join(JOURNAL);
    let mut journal = Journal::create(plain(&path)).unwrap();
    assert_eq!(journal.append(&[payload(0), payload(1)]).unwrap(), 2);
    assert_eq!(journal.append(&[payload(2)]).unwrap(), 3);
    drop(journal);
    let (journal, recovery) = Journal::recover(plain(&path)).unwrap();
    assert_eq!(seqs(&recovery), vec![0, 1, 2]);
    assert_payloads(&recovery);
    assert_eq!(recovery.generation, 2);
    assert_eq!(recovery.truncated_bytes, 0);
    assert_eq!(journal.committed(), 3);
    drop(journal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_unacknowledged_or_torn_tail_is_cut_off() {
    let dir = scratch("torn-tail");
    let path = dir.join(JOURNAL);
    let mut journal = Journal::create(plain(&path)).unwrap();
    journal.append(&[payload(0), payload(1)]).unwrap();
    let file = journal.into_inner();
    // A whole valid record that was written but never committed, then half of another.
    let end = RECORDS_START + 2 * RECORD_SIZE;
    file.write_all_at(&crossdb_probe::encode_record(2, &payload(2)), end)
        .unwrap();
    file.write_all_at(&[0xAB; 32], end + RECORD_SIZE).unwrap();
    drop(file);

    let (_, recovery) = Journal::recover(plain(&path)).unwrap();
    assert_eq!(seqs(&recovery), vec![0, 1]);
    assert_eq!(recovery.truncated_bytes, RECORD_SIZE + 32);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), end);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_torn_newest_marker_falls_back_to_the_previous_one() {
    let dir = scratch("torn-marker");
    let path = dir.join(JOURNAL);
    let mut journal = Journal::create(plain(&path)).unwrap();
    journal.append(&[payload(0)]).unwrap(); // generation 1, slot B
    journal.append(&[payload(1)]).unwrap(); // generation 2, slot A
    let file = journal.into_inner();
    file.write_all_at(&[0u8; 20], MARKER_A + 10).unwrap(); // tear generation 2
    drop(file);
    let (_, recovery) = Journal::recover(plain(&path)).unwrap();
    assert_eq!(recovery.generation, 1);
    assert_eq!(seqs(&recovery), vec![0]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_damaged_committed_record_is_reported_not_hidden() {
    let dir = scratch("damaged");
    let path = dir.join(JOURNAL);
    let mut journal = Journal::create(plain(&path)).unwrap();
    journal.append(&[payload(0), payload(1)]).unwrap();
    let file = journal.into_inner();
    file.write_all_at(&[0xFF], RECORDS_START + RECORD_SIZE + 9)
        .unwrap();
    drop(file);
    let error = Journal::recover(plain(&path)).err().unwrap();
    assert!(
        matches!(error, RecoverError::CommittedRecordDamaged { seq: 1, .. }),
        "{error}"
    );
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[MARKER_B as usize] ^= 1; // generation 1 also unreadable now
    bytes[MARKER_A as usize] ^= 1;
    std::fs::write(&path, &bytes).unwrap();
    assert!(matches!(
        Journal::recover(plain(&path)).err().unwrap(),
        RecoverError::NoMarker
    ));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A marker that claims more records than any file could hold is reported as a missing record, not trusted for an
/// allocation (DB 6, JAM-733: the probe-journal fuzz target found that it panicked with "capacity overflow").
#[test]
fn a_marker_claiming_an_impossible_record_count_is_reported_not_allocated() {
    for committed in [0x0300_0000_0000_0000u64, u64::MAX, 1 << 40] {
        let dir = scratch("huge-count");
        let path = dir.join(JOURNAL);
        let mut bytes = crossdb_probe::encode_header().to_vec();
        bytes.extend_from_slice(&crossdb_probe::encode_marker(0, committed));
        std::fs::write(&path, &bytes).unwrap();
        match Journal::recover(plain(&path)) {
            Err(RecoverError::CommittedRecordDamaged { seq: 0, reason }) => {
                assert_eq!(reason, "missing")
            }
            other => panic!("committed {committed:#x}: {:?}", other.map(|(_, r)| r)),
        }
    }
}

/// A marker at the last generation recovers, but `append` refuses to write: there is no next generation (DB 6,
/// JAM-733: the probe-journal fuzz target found that it panicked on overflow; behavior approved 2026-12-09).
#[test]
fn a_journal_at_the_last_generation_recovers_and_refuses_to_append() {
    let dir = scratch("last-generation");
    let path = dir.join(JOURNAL);
    let mut bytes = crossdb_probe::encode_header().to_vec();
    bytes.extend_from_slice(&[0u8; 64]); // slot A: no valid marker
    bytes.extend_from_slice(&crossdb_probe::encode_marker(u64::MAX, 0)); // slot B: odd generations
    std::fs::write(&path, &bytes).unwrap();
    let (mut journal, recovery) = Journal::recover(plain(&path)).expect("it recovers");
    assert_eq!(recovery.generation, u64::MAX);
    let error = journal.append(&[payload(0)]).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(error.to_string(), "generation exhausted");
    drop(journal);
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "nothing was written");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A tiny deterministic generator (xorshift64), so the mutation test is reproducible.
fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn random_damage_never_yields_a_record_that_was_not_written() {
    let dir = scratch("mutation");
    let path = dir.join(JOURNAL);
    let mut journal = Journal::create(plain(&path)).unwrap();
    for batch in 0..4u64 {
        journal
            .append(&[payload(batch * 2), payload(batch * 2 + 1)])
            .unwrap();
    }
    drop(journal);
    let pristine = std::fs::read(&path).unwrap();
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..500 {
        let mut bytes = pristine.clone();
        for _ in 0..1 + next(&mut state) % 4 {
            let at = (next(&mut state) % bytes.len() as u64) as usize;
            bytes[at] ^= 1 + (next(&mut state) % 255) as u8;
        }
        std::fs::write(&path, &bytes).unwrap();
        match Journal::recover(plain(&path)) {
            Ok((_, recovery)) => {
                assert!(recovery.records.len() <= 8);
                for (i, record) in recovery.records.iter().enumerate() {
                    assert_eq!(record.seq, i as u64);
                    assert_eq!(record.payload, payload(record.seq));
                }
            }
            Err(RecoverError::Io(error)) => panic!("unexpected I/O error: {error}"),
            Err(_) => {}
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An embedded instance: the flush of a batch fails (first the record flush, then, in a second run, the marker
/// flush). The instance is poisoned, the caller sees an error, and reopening recovers every acknowledged record.
#[test]
fn an_embedded_flush_failure_poisons_then_recovery_keeps_every_acknowledged_record() {
    // `nth` counts the data flushes of the journal file: create = 1, batch 1 = 2 and 3, batch 2 = 4 and 5.
    for failing_flush in [4u32, 5] {
        let dir = scratch("embedded");
        let sink = Arc::new(RecordingSink::new());
        let storage =
            Storage::open(&dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
        let guard = fault::inject(Rule::nth(Op::SyncData, failing_flush).under(&dir));
        let file = storage
            .open_file(JOURNAL, &OpenOptions::read_write().create(Create::New))
            .unwrap();
        let mut journal = Journal::create(file).unwrap();
        journal.append(&[payload(0), payload(1)]).unwrap();
        let acknowledged = 2;

        let error = journal.append(&[payload(2), payload(3)]).unwrap_err();
        assert!(is_poisoned(&error), "{error}");
        assert!(storage.is_poisoned());
        assert!(is_poisoned(&journal.append(&[payload(4)]).unwrap_err()));
        drop(journal);
        drop(guard);
        assert!(sink.names().contains(&"flush.failed"));
        // The poisoned instance holds the directory's lock (DB 17a) until it is dropped.
        drop(storage);

        let storage =
            Storage::open(&dir, StorageOptions::new(Mode::Embedded), sink.clone()).unwrap();
        let file = storage
            .open_file(JOURNAL, &OpenOptions::read_write())
            .unwrap();
        let (mut journal, recovery) = Journal::recover(file).unwrap();
        let recovered = recovery.records.len();
        assert!(
            recovered == acknowledged || recovered == acknowledged + 2,
            "flush {failing_flush}: recovered {recovered}"
        );
        assert_payloads(&recovery);
        // The recovered journal accepts appends again.
        journal.append(&[payload(recovered as u64)]).unwrap();
        drop(journal);
        drop(storage);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

const CHILD_DIR: &str = "CROSSDB_PROBE_ABORT_CHILD_DIR";

/// Runs only as the child of `a_server_aborts_on_flush_failure_and_recovery_keeps_every_acknowledged_record`.
#[test]
fn server_child() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let storage = Storage::open(
        &dir,
        StorageOptions::new(Mode::Server),
        Arc::new(WriterSink::stderr()),
    )
    .unwrap();
    let file = storage
        .open_file(JOURNAL, &OpenOptions::read_write().create(Create::New))
        .unwrap();
    let mut journal = Journal::create(file).unwrap();
    for batch in 0..3u64 {
        let committed = journal
            .append(&[payload(batch * 2), payload(batch * 2 + 1)])
            .unwrap();
        eprintln!("acknowledged={committed}");
    }
    fault::inject(Rule::always(Op::SyncData).under(&dir)).forever();
    let _ = journal.append(&[payload(6), payload(7)]);
    eprintln!("UNREACHABLE: the server kept running after a failed flush");
}

#[test]
fn a_server_aborts_on_flush_failure_and_recovery_keeps_every_acknowledged_record() {
    let dir = scratch("server");
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "server_child", "--nocapture", "--test-threads=1"])
        .env(CHILD_DIR, &dir)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(!stderr.contains("UNREACHABLE"), "{stderr}");
    assert!(
        stderr
            .lines()
            .any(|l| l.starts_with("event=flush.failed") && l.ends_with("action=abort")),
        "{stderr}"
    );
    let acknowledged: usize = stderr
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("acknowledged="))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(acknowledged, 6);

    // The restart: open the directory again (the self-test runs) and recover.
    let storage = Storage::open(
        &dir,
        StorageOptions::new(Mode::Server),
        Arc::new(RecordingSink::new()),
    )
    .unwrap();
    let file = storage
        .open_file(JOURNAL, &OpenOptions::read_write())
        .unwrap();
    let (_, recovery) = Journal::recover(file).unwrap();
    assert!(recovery.records.len() >= acknowledged);
    assert!(recovery.records.len() == 6 || recovery.records.len() == 8);
    assert_payloads(&recovery);
    // On Windows the held lock file (DB 17a) cannot be deleted, so the instance is dropped first.
    drop(storage);
    std::fs::remove_dir_all(&dir).unwrap();
}
