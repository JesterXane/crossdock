//! Checkpoint records in the write-ahead log (DB 17): written, flushed and then named by the control file; read back
//! after a reopen; keeping the segments the checkpoint needs; refused while the log's end is in a `wal-segment/1`
//! segment; and a control file that names a record that is not a checkpoint (`CheckpointMissing`).
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_diag::{Code, Diagnostic};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::PageId;
use crossdb_sys::events::RecordingSink;
use crossdb_wal::format::{self, MIN_SEGMENT_SIZE};
use crossdb_wal::golden::{build_control, build_segments, segments_example};
use crossdb_wal::wal::{CONTROL_FILE, DIR};
use crossdb_wal::{
    Checkpoint, CheckpointTxn, DirtyPage, Durability, PageChange, RecordBody, RowOp, Wal, WalError,
    WalOptions,
};

const SEG: u64 = MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-wal-ckpt-{name}-{}-{}",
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

fn try_open(dir: &Path) -> Result<Wal, WalError> {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink).unwrap();
    Wal::open(storage, None, small())
}

fn open(dir: &Path) -> Wal {
    try_open(dir).unwrap()
}

fn page(index: u64) -> PageId {
    PageId::new(16, index).unwrap()
}

fn insert(index: u64, body: &[u8]) -> RecordBody {
    let mut t = vec![0u8; 8 + body.len()];
    t[2] = 1;
    t[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
    t[8..].copy_from_slice(body);
    RecordBody::Change(PageChange {
        page: page(index),
        slot: 0,
        op: RowOp::Insert { new: t }.into(),
    })
}

/// Commits `n` transactions from `first`, each with one insert of `body`.
fn fill(wal: &Wal, first: u64, n: u64, body: &[u8]) {
    for t in first..first + n {
        let a = wal.append(t, 0, &insert(t, body)).unwrap();
        wal.commit(t, a.lsn, Durability::Durable).unwrap();
    }
}

fn control_on_disk(dir: &Path) -> format::Control {
    format::decode_control(&std::fs::read(dir.join(DIR).join(CONTROL_FILE)).unwrap()).unwrap()
}

#[test]
fn a_checkpoint_is_flushed_then_named_by_the_control_file_and_read_back_after_a_reopen() {
    let dir = scratch("roundtrip");
    let wal = open(&dir);
    assert_eq!(wal.checkpoint_lsn(), 0);
    assert_eq!(wal.latest_checkpoint().unwrap(), None);
    // Transaction 1 commits; transaction 2 is still active when the checkpoint begins.
    fill(&wal, 1, 1, b"order 1001");
    let batch = wal.flushed_lsn();
    let a = wal.append(2, 0, &insert(7, b"order 1002")).unwrap();
    assert_eq!(a.batch, batch, "the record is in the open batch");
    let begin = wal.checkpoint_begin().unwrap();
    assert_eq!(begin, batch);
    let c = Checkpoint {
        begin_lsn: begin,
        txns: vec![CheckpointTxn {
            txn: 2,
            first_lsn: a.lsn,
            last_lsn: a.lsn,
            undo_next: a.lsn,
        }],
        pages: vec![
            DirtyPage {
                page: page(1),
                rec_lsn: 0,
            },
            DirtyPage {
                page: page(7),
                rec_lsn: a.batch,
            },
        ],
    };
    let lsn = wal.write_checkpoint(&c).unwrap();
    assert!(lsn > a.lsn);
    assert!(wal.flushed_lsn() > lsn, "the record is durable");
    assert_eq!(wal.checkpoint_lsn(), lsn);
    assert_eq!(control_on_disk(&dir).checkpoint, lsn);
    assert_eq!(wal.latest_checkpoint().unwrap(), Some((lsn, c.clone())));
    // A forward read returns it as a record of transaction 0.
    let r = wal
        .reader(0)
        .unwrap()
        .map(Result::unwrap)
        .find(|r| r.lsn == lsn)
        .unwrap();
    assert_eq!((r.txn, r.prev_lsn), (0, 0));
    drop(wal);

    let wal = open(&dir);
    assert_eq!(wal.opened().checkpoint, lsn);
    assert_eq!(wal.latest_checkpoint().unwrap(), Some((lsn, c)));
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn appending_a_checkpoint_body_and_bad_checkpoints_are_refused() {
    let dir = scratch("refused");
    let wal = open(&dir);
    fill(&wal, 1, 1, b"x");
    let refused =
        |r: Result<u64, WalError>| assert_eq!(r.unwrap_err().code(), Code::InvalidArgument);
    assert_eq!(
        wal.append(1, 0, &RecordBody::Checkpoint(Checkpoint::default()))
            .unwrap_err()
            .code(),
        Code::InvalidArgument
    );
    // A begin LSN that is not a batch's, or not before the record.
    refused(wal.write_checkpoint(&Checkpoint {
        begin_lsn: 8,
        ..Checkpoint::default()
    }));
    refused(wal.write_checkpoint(&Checkpoint {
        begin_lsn: wal.next_lsn() + 4096,
        ..Checkpoint::default()
    }));
    // A recovery LSN that is not a batch's; a transaction whose undo-next is past its last record.
    refused(wal.write_checkpoint(&Checkpoint {
        begin_lsn: 0,
        txns: Vec::new(),
        pages: vec![DirtyPage {
            page: page(1),
            rec_lsn: 40,
        }],
    }));
    refused(wal.write_checkpoint(&Checkpoint {
        begin_lsn: 0,
        txns: vec![CheckpointTxn {
            txn: 3,
            first_lsn: 40,
            last_lsn: 40,
            undo_next: 80,
        }],
        pages: Vec::new(),
    }));
    assert_eq!(wal.checkpoint_lsn(), 0, "nothing was written");
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_checkpoint_keeps_the_segments_its_oldest_active_transaction_needs() {
    let dir = scratch("keep");
    let wal = open(&dir);
    // Transaction 1 writes at the log's start and stays active through the checkpoint.
    let a = wal.append(1, 0, &insert(1, b"long-running")).unwrap();
    let begin = wal.checkpoint_begin().unwrap();
    let c = Checkpoint {
        begin_lsn: begin,
        txns: vec![CheckpointTxn {
            txn: 1,
            first_lsn: a.lsn,
            last_lsn: a.lsn,
            undo_next: a.lsn,
        }],
        pages: Vec::new(),
    };
    wal.write_checkpoint(&c).unwrap();
    let body = vec![1u8; 30_000];
    fill(&wal, 2, 12, &body);
    // About 6 segments written and the scan start moved on, but segment 0 is kept for transaction 1's undo.
    assert!(wal.scan_start() >= 4 * SEG);
    assert_eq!(wal.segments()[0], format::segment_name(0));
    assert!(wal.read_at(a.lsn).is_ok());
    // Transaction 1 ends; a checkpoint with no active transaction lets the old segments go.
    wal.commit(1, a.lsn, Durability::Durable).unwrap();
    let begin = wal.checkpoint_begin().unwrap();
    wal.write_checkpoint(&Checkpoint {
        begin_lsn: begin,
        ..Checkpoint::default()
    })
    .unwrap();
    let first = format::segment_start(&wal.segments()[0]).unwrap();
    assert!(first > 0, "{:?}", wal.segments());
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_control_file_naming_a_record_that_is_not_a_checkpoint_fails_to_open() {
    let dir = scratch("missing");
    let wal = open(&dir);
    let a = wal.append(1, 0, &insert(1, b"order")).unwrap();
    wal.commit(1, a.lsn, Durability::Durable).unwrap();
    let end = wal.flushed_lsn();
    drop(wal);
    for lsn in [a.lsn, end + 4096] {
        let mut c = control_on_disk(&dir);
        c.checkpoint = lsn;
        std::fs::write(dir.join(DIR).join(CONTROL_FILE), format::encode_control(&c)).unwrap();
        let e = try_open(&dir).err().unwrap();
        assert_eq!(e.code(), Code::CheckpointMissing, "{e}");
        assert!(matches!(e, WalError::CheckpointMissing { lsn: l, .. } if l == lsn));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_log_whose_end_is_in_a_version_1_segment_takes_no_checkpoint_until_its_end_reaches_version_2() {
    // A log written before DB 17: the wal-segment/1 golden example's two segments and a wal-control/1 file.
    let dir = scratch("v1");
    let e = segments_example();
    let wal_dir = dir.join(DIR);
    std::fs::create_dir_all(&wal_dir).unwrap();
    for (name, bytes) in build_segments(&e) {
        std::fs::write(wal_dir.join(name), bytes).unwrap();
    }
    let control = format::Control {
        log_id: e.log_id,
        segment_size: e.segment_size,
        scan_start: 0,
        checkpoint: 0,
        holds: Vec::new(),
    };
    std::fs::write(wal_dir.join(CONTROL_FILE), build_control(&control, 1)).unwrap();
    let wal = open(&dir);
    assert_eq!(wal.opened().end, e.end());
    assert!(
        e.end() > SEG && e.end() < 2 * SEG,
        "the end is in the second segment"
    );
    // The end is in a version 1 segment: no checkpoint.
    assert_eq!(wal.checkpoint_begin(), None);
    assert_eq!(
        wal.write_checkpoint(&Checkpoint::default())
            .unwrap_err()
            .code(),
        Code::InvalidArgument
    );
    // A change to a BTREE page (DB 18) needs a batch in a wal-segment/3 segment: refused here too.
    let btree = RecordBody::Change(format::PageChange {
        page: PageId::new(12, 1).unwrap(),
        slot: 0,
        op: format::BtreeOp::Insert {
            key: b"k".to_vec(),
            value: vec![0; 8],
        }
        .into(),
    });
    assert_eq!(
        wal.append(20, 0, &btree).unwrap_err().code(),
        Code::InvalidArgument
    );
    // Writing on into the third segment, created in the newest version (3 since DB 18), allows one.
    fill(&wal, 10, 3, &vec![2u8; 30_000]);
    assert!(wal.flushed_lsn() > 2 * SEG);
    let begin = wal.checkpoint_begin().unwrap();
    let lsn = wal
        .write_checkpoint(&Checkpoint {
            begin_lsn: begin,
            ..Checkpoint::default()
        })
        .unwrap();
    // The control file is now version 2 and names it. Nothing keeps the two version 1 segments any more: they were
    // recycled, rewritten in the newest version.
    assert_eq!(control_on_disk(&dir).checkpoint, lsn);
    let first = format::segment_start(&wal.segments()[0]).unwrap();
    assert!(first >= 2 * SEG, "{:?}", wal.segments());
    for name in wal.segments() {
        let bytes = std::fs::read(wal_dir.join(&name)).unwrap();
        assert_eq!(
            format::decode_segment_header(&bytes).unwrap().version,
            format::SEGMENT_VERSION,
            "{name}"
        );
    }
    assert_eq!(wal.reader(begin).unwrap().map(Result::unwrap).count(), 1);
    // The end is now in a version 3 segment: the BTREE change is accepted.
    wal.append(20, 0, &btree).unwrap();
    drop(wal);
    let wal = open(&dir);
    assert_eq!(wal.opened().checkpoint, lsn);
    drop(wal);
    std::fs::remove_dir_all(&dir).unwrap();
}
