//! The examples behind DB 16's golden files (rule 14), in `crates/crossdb-wal/golden/`. Each example says what the
//! files hold; the writer's encoders build the files' bytes from it, and every later reader must decode the committed
//! bytes back to the same example.
//!
//! - `wal-segment/1`: two segments of a log with the smallest segment size (64 KiB), holding batches with every
//!   record kind and `ROW` operation, a batch that spans from the first segment into the second, and padding.
//! - `wal-control/1`: a control file with no holds, and one with two holds.

use std::collections::BTreeMap;

use crossdb_page::PageId;
use crossdb_page::row::HAS_OLDER_VERSIONS;
use crossdb_prims::format::{FormatError, Problem};

use crate::format::{
    BATCH_HEADER_LEN, Control, Hold, MIN_SEGMENT_SIZE, PageChange, Record, RecordBody, RowOp,
    SEGMENT_DATA_AT, SegmentHeader, check_batch, decode_control, decode_segment_header,
    encode_control, encode_record, encode_segment_header, padded, record_len, seal_batch,
    segment_name,
};

/// What a log's segment files hold: the log's ID, its segment size and its batches in order, each with its records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentsExample {
    pub log_id: u64,
    pub segment_size: u64,
    pub batches: Vec<Vec<Record>>,
}

impl SegmentsExample {
    /// The LSN where the log ends: just past the last batch's padding.
    pub fn end(&self) -> u64 {
        self.batches
            .last()
            .map(|b| {
                let start = b[0].lsn - BATCH_HEADER_LEN as u64;
                start + padded(batch_len(b))
            })
            .unwrap_or(0)
    }
}

fn batch_len(records: &[Record]) -> u64 {
    BATCH_HEADER_LEN as u64 + records.iter().map(|r| r.len).sum::<u64>()
}

/// A golden file that does not decode, with the file, the byte offset in it and the format error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoldenDecodeError {
    pub file: String,
    pub offset: u64,
    pub error: FormatError,
}

/// Builds the segment files an example describes, by name: each is the 4096-byte header and `segment_size` log
/// bytes. Every batch is sealed with the previous batch's checksum (0 for the first) and padded with zeros, and the
/// log bytes after the last batch are zero.
pub fn build_segments(e: &SegmentsExample) -> Vec<(String, Vec<u8>)> {
    let size = e.segment_size;
    let count = e.end().div_ceil(size).max(1);
    let mut stream = vec![0u8; (count * size) as usize];
    let mut prev = 0u64;
    for batch in &e.batches {
        let lsn = batch[0].lsn - BATCH_HEADER_LEN as u64;
        let mut b = vec![0u8; BATCH_HEADER_LEN];
        for r in batch {
            encode_record(&mut b, r.txn, r.prev_lsn, &r.body);
        }
        prev = seal_batch(&mut b, lsn, prev, batch.len() as u32);
        stream[lsn as usize..lsn as usize + b.len()].copy_from_slice(&b);
    }
    (0..count)
        .map(|i| {
            let start = i * size;
            let mut file = encode_segment_header(&SegmentHeader {
                start,
                size,
                log_id: e.log_id,
            });
            file.extend_from_slice(&stream[start as usize..(start + size) as usize]);
            (segment_name(start), file)
        })
        .collect()
}

fn in_file(files: &[(String, Vec<u8>)], size: u64, error: FormatError) -> GoldenDecodeError {
    // In batches and records the error's offset is the LSN: the file is the segment holding that byte.
    let i = ((error.offset / size) as usize).min(files.len().saturating_sub(1));
    GoldenDecodeError {
        file: files[i].0.clone(),
        offset: SEGMENT_DATA_AT + error.offset % size,
        error,
    }
}

/// Decodes a log's segment files, given by name in LSN order from LSN 0, back to the example they hold. Every file's
/// header, name, size and log ID must agree; the batches are read from LSN 0, each checked against the previous
/// batch's checksum, up to the first block of zeros, after which every byte must be zero.
pub fn summarize_segments(
    files: &[(String, Vec<u8>)],
) -> Result<SegmentsExample, GoldenDecodeError> {
    let header_error = |i: usize, offset: u64, field: &'static str, problem: Problem| {
        let file: &(String, Vec<u8>) = &files[i];
        GoldenDecodeError {
            file: file.0.clone(),
            offset,
            error: FormatError {
                offset,
                field,
                problem,
            },
        }
    };
    let mut first: Option<SegmentHeader> = None;
    let mut stream = Vec::new();
    for (i, (name, bytes)) in files.iter().enumerate() {
        let h = decode_segment_header(bytes).map_err(|error| GoldenDecodeError {
            file: name.clone(),
            offset: error.offset,
            error,
        })?;
        let f = *first.get_or_insert(h);
        if h.size != f.size {
            return Err(header_error(
                i,
                40,
                "segment size",
                Problem::NotAllowed { value: h.size },
            ));
        }
        if h.log_id != f.log_id {
            return Err(header_error(
                i,
                48,
                "log ID",
                Problem::NotAllowed { value: h.log_id },
            ));
        }
        if h.start != i as u64 * h.size || *name != segment_name(h.start) {
            return Err(header_error(
                i,
                32,
                "start LSN",
                Problem::NotAllowed { value: h.start },
            ));
        }
        let len = SEGMENT_DATA_AT + h.size;
        if bytes.len() as u64 != len {
            return Err(header_error(
                i,
                (bytes.len() as u64).min(len),
                "segment length",
                Problem::LengthMismatch {
                    stored: bytes.len() as u64,
                    computed: len,
                },
            ));
        }
        stream.extend_from_slice(&bytes[SEGMENT_DATA_AT as usize..]);
    }
    let Some(first) = first else {
        return Ok(SegmentsExample {
            log_id: 0,
            segment_size: MIN_SEGMENT_SIZE,
            batches: Vec::new(),
        });
    };
    let size = first.size;
    let mut batches = Vec::new();
    let mut lsn = 0u64;
    let mut prev = 0u64;
    while (lsn as usize) < stream.len() {
        let at = lsn as usize;
        if stream[at..at + BATCH_HEADER_LEN].iter().all(|&b| b == 0) {
            break;
        }
        let (h, records) =
            check_batch(&stream[at..], lsn, Some(prev)).map_err(|e| in_file(files, size, e))?;
        prev = h.checksum;
        batches.push(records);
        lsn += padded(h.len);
    }
    if let Some(i) = stream[lsn as usize..].iter().position(|&b| b != 0) {
        let at = lsn + i as u64;
        return Err(in_file(
            files,
            size,
            FormatError {
                offset: at,
                field: "end of log",
                problem: Problem::NonZeroReserved {
                    value: stream[at as usize].into(),
                },
            },
        ));
    }
    Ok(SegmentsExample {
        log_id: first.log_id,
        segment_size: size,
        batches,
    })
}

/// Lays out records in batches as a log writer would: each batch starts on a block, each record after the one
/// before, and each record's previous LSN is its transaction's record before it.
struct Layout {
    lsn: u64,
    open: Vec<Record>,
    batches: Vec<Vec<Record>>,
    last: BTreeMap<u64, u64>,
}

impl Layout {
    fn new() -> Self {
        Layout {
            lsn: 0,
            open: Vec::new(),
            batches: Vec::new(),
            last: BTreeMap::new(),
        }
    }

    /// Adds a record to the open batch and returns its LSN.
    fn add(&mut self, txn: u64, body: RecordBody) -> u64 {
        let lsn = self.lsn + BATCH_HEADER_LEN as u64 + self.open.iter().map(|r| r.len).sum::<u64>();
        let prev_lsn = self.last.insert(txn, lsn).unwrap_or(0);
        self.open.push(Record {
            lsn,
            len: record_len(&body) as u64,
            txn,
            prev_lsn,
            body,
        });
        lsn
    }

    fn end_batch(&mut self) {
        let records = std::mem::take(&mut self.open);
        self.lsn += padded(batch_len(&records));
        self.batches.push(records);
    }
}

/// A whole tuple (header included) with `flags` and `body`.
pub fn tuple(flags: u16, body: &[u8]) -> Vec<u8> {
    let mut t = vec![0u8; 8 + body.len()];
    t[0..2].copy_from_slice(&flags.to_le_bytes());
    t[2] = 1;
    t[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
    t[8..].copy_from_slice(body);
    t
}

fn change(index: u64, slot: u32, op: RowOp) -> RecordBody {
    RecordBody::Change(PageChange {
        page: PageId::new(16, index).expect("a valid example ID"),
        slot,
        op,
    })
}

fn body(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

/// The `wal-segment/1` example: four batches in two 64 KiB segments.
///
/// 1. Transaction 1 formats page 3, inserts into it and commits.
/// 2. A group of three transactions: 2 replaces a tuple and deletes one, then rolls both back with two CLRs (the
///    second with undo-next 0) and aborts; 3 inserts a tuple flagged as having older versions and commits; 4 inserts
///    an empty-bodied tuple and commits. The CLRs undo the delete, then the replace. Tuples of 8, 15, 18 and 27
///    bytes are padded by 0, 1, 6 and 5 bytes.
/// 3. Transaction 5 inserts a 60,000-byte tuple: the batch starts at LSN 8192 and ends in the second segment.
/// 4. Transaction 5 commits.
pub fn segments_example() -> SegmentsExample {
    let mut l = Layout::new();
    l.add(1, change(3, 0, RowOp::Format));
    l.add(
        1,
        change(
            3,
            0,
            RowOp::Insert {
                new: tuple(0, b"order 1001"),
            },
        ),
    );
    l.add(1, RecordBody::Commit);
    l.end_batch();

    let old = tuple(0, b"order 1001");
    let new = tuple(0, b"order 1001, shipped");
    let gone = tuple(0, b"1234567");
    let replaced = l.add(
        2,
        change(
            3,
            0,
            RowOp::Replace {
                old: old.clone(),
                new: new.clone(),
            },
        ),
    );
    l.add(
        3,
        change(
            4,
            0,
            RowOp::Insert {
                new: tuple(HAS_OLDER_VERSIONS, b"order 1002"),
            },
        ),
    );
    l.add(2, change(3, 1, RowOp::Delete { old: gone.clone() }));
    l.add(3, RecordBody::Commit);
    l.add(4, change(4, 1, RowOp::Insert { new: tuple(0, b"") }));
    l.add(
        2,
        RecordBody::Clr {
            undo_next: replaced,
            change: PageChange {
                page: PageId::new(16, 3).expect("a valid example ID"),
                slot: 1,
                op: RowOp::Insert { new: gone },
            },
        },
    );
    l.add(
        2,
        RecordBody::Clr {
            undo_next: 0,
            change: PageChange {
                page: PageId::new(16, 3).expect("a valid example ID"),
                slot: 0,
                op: RowOp::Replace { old: new, new: old },
            },
        },
    );
    l.add(2, RecordBody::Abort);
    l.add(4, RecordBody::Commit);
    l.end_batch();

    assert_eq!(l.lsn, 8192, "the third batch starts at 8192");
    l.add(
        5,
        change(
            5,
            0,
            RowOp::Insert {
                new: tuple(0, &body(60_000, 7)),
            },
        ),
    );
    l.end_batch();
    l.add(5, RecordBody::Commit);
    l.end_batch();
    SegmentsExample {
        log_id: 0x0123_4567_89ab_cdef,
        segment_size: MIN_SEGMENT_SIZE,
        batches: l.batches,
    }
}

/// The `wal-control/1` examples, by file name.
pub fn control_examples() -> Vec<(&'static str, Control)> {
    vec![
        (
            "no-holds.walctl",
            Control {
                log_id: 0x0123_4567_89ab_cdef,
                segment_size: MIN_SEGMENT_SIZE,
                scan_start: 0,
                holds: Vec::new(),
            },
        ),
        (
            // Sorted by name; the longest allowed name (64 bytes) uses every allowed character class.
            "two-holds.walctl",
            Control {
                log_id: 0x0123_4567_89ab_cdef,
                segment_size: MIN_SEGMENT_SIZE,
                scan_start: 69_632,
                holds: vec![
                    Hold {
                        name: "backup.nightly".to_string(),
                        lsn: 4096,
                    },
                    Hold {
                        name: format!("replica-A_{}", "z".repeat(54)),
                        lsn: 8192,
                    },
                ],
            },
        ),
    ]
}

/// Builds a control file's bytes.
pub fn build_control(c: &Control) -> Vec<u8> {
    encode_control(c)
}

/// Decodes a control file.
pub fn summarize_control(bytes: &[u8]) -> Result<Control, FormatError> {
    decode_control(bytes)
}
