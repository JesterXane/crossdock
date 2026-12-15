//! The examples behind DB 16's golden files (rule 14), in `crates/crossdb-wal/golden/`. Each example says what the
//! files hold; the writer's encoders build the files' bytes from it, and every later reader must decode the committed
//! bytes back to the same example.
//!
//! - `wal-segment/1`: two segments of a log with the smallest segment size (64 KiB), holding batches with every
//!   record kind and `ROW` operation, a batch that spans from the first segment into the second, and padding.
//! - `wal-control/1`: a control file with no holds, and one with two holds.
//! - `wal-segment/2` (DB 17): the same two segments' records, with two checkpoint records: one with no transactions
//!   or pages, and one taken with two transactions active (one rolling back) and two dirty pages.
//! - `wal-control/2` (DB 17): a control file with no checkpoint and no holds, and one with a checkpoint LSN and two
//!   holds.
//! - `wal-segment/3` (DB 18): the records of version 2, plus a batch of changes to a `BTREE` page with every
//!   operation, in records and CLRs.

use std::collections::BTreeMap;

use crossdb_page::btree::Delta;
use crossdb_page::row::HAS_OLDER_VERSIONS;
use crossdb_page::{BtreePage, LeafKind, NodeSpec, PageId};
use crossdb_prims::format::{FormatError, Problem};

use crate::format::{
    AllocOp, AnchorOp, BATCH_HEADER_LEN, BtreeOp, Checkpoint, CheckpointTxn, Control, CsrOp,
    DirtyPage, DocOp, Hold, LocatorOp, MIN_SEGMENT_SIZE, PageChange, PageOp, Record, RecordBody,
    RowOp, SEGMENT_DATA_AT, SegmentHeader, check_batch, decode_control, decode_segment_header,
    encode_control_version, encode_record, encode_segment_header, padded, record_len, seal_batch,
    segment_name,
};

/// What a log's segment files hold: the log's ID, its segment size and its batches in order, each with its records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentsExample {
    /// The segment format version: 1, 2 from DB 17, or 3 from DB 18.
    pub version: u16,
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
                version: e.version,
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
        if h.version != f.version {
            return Err(header_error(
                i,
                28,
                "file version",
                Problem::NotAllowed {
                    value: h.version.into(),
                },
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
            version: 0,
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
        // Every segment of an example has one version: the first one's.
        let (h, records) = check_batch(&stream[at..], lsn, Some(prev), first.version)
            .map_err(|e| in_file(files, size, e))?;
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
        version: first.version,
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

    /// Adds a checkpoint record (transaction 0, previous LSN 0) to the open batch and returns its LSN.
    fn add_checkpoint(&mut self, c: Checkpoint) -> u64 {
        let lsn = self.lsn + BATCH_HEADER_LEN as u64 + self.open.iter().map(|r| r.len).sum::<u64>();
        let body = RecordBody::Checkpoint(c);
        self.open.push(Record {
            lsn,
            len: record_len(&body) as u64,
            txn: 0,
            prev_lsn: 0,
            body,
        });
        lsn
    }

    /// The LSN of the open batch.
    fn batch(&self) -> u64 {
        self.lsn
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
        op: op.into(),
    })
}

/// A change to page `index` of the 4 KiB class, a `BTREE` node.
fn btree_change(index: u64, slot: u32, op: BtreeOp) -> PageChange {
    PageChange {
        page: PageId::new(12, index).expect("a valid example ID"),
        slot,
        op: PageOp::Btree(op),
    }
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
    segments_example_in(1)
}

/// The `wal-segment/2` example (DB 17): the records of [`segments_example`], plus two checkpoint records.
///
/// - At the end of batch 1, a checkpoint with begin LSN 0 and no transactions or pages.
/// - In batch 2, after transaction 2's first CLR, a checkpoint with begin LSN 4096: transaction 2 rolling back
///   (undo-next: its replace) and transaction 4 active; pages 3 and 4 dirty, page 3 since batch 1 (LSN 0) and page 4
///   since batch 2 (LSN 4096).
pub fn segments_example_v2() -> SegmentsExample {
    segments_example_in(2)
}

fn segments_example_in(version: u16) -> SegmentsExample {
    let v2 = version >= 2;
    let page = |index| PageId::new(16, index).expect("a valid example ID");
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
    if v2 {
        l.add_checkpoint(Checkpoint::default());
    }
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
    let t4 = l.add(4, change(4, 1, RowOp::Insert { new: tuple(0, b"") }));
    let clr = l.add(
        2,
        RecordBody::Clr {
            undo_next: replaced,
            change: PageChange {
                page: PageId::new(16, 3).expect("a valid example ID"),
                slot: 1,
                op: RowOp::Insert { new: gone }.into(),
            },
        },
    );
    if v2 {
        let begin = l.batch();
        l.add_checkpoint(Checkpoint {
            begin_lsn: begin,
            txns: vec![
                CheckpointTxn {
                    txn: 2,
                    first_lsn: replaced,
                    last_lsn: clr,
                    undo_next: replaced,
                },
                CheckpointTxn {
                    txn: 4,
                    first_lsn: t4,
                    last_lsn: t4,
                    undo_next: t4,
                },
            ],
            pages: vec![
                DirtyPage {
                    page: page(3),
                    rec_lsn: 0,
                },
                DirtyPage {
                    page: page(4),
                    rec_lsn: begin,
                },
            ],
        });
    }
    l.add(
        2,
        RecordBody::Clr {
            undo_next: 0,
            change: PageChange {
                page: PageId::new(16, 3).expect("a valid example ID"),
                slot: 0,
                op: RowOp::Replace { old: new, new: old }.into(),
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
    if version >= 3 {
        btree_batch(&mut l);
    }
    SegmentsExample {
        version,
        log_id: 0x0123_4567_89ab_cdef,
        segment_size: MIN_SEGMENT_SIZE,
        batches: l.batches,
    }
}

/// The `wal-segment/3` example (DB 18): the records of [`segments_example_v2`], plus a fifth batch in which
/// transaction 6 allocates and changes `BTREE` page 1 of the 4 KiB class:
///
/// 1. formats `ALLOC` page 0 of the class, sets bits 1 and 2, and clears bit 2 again; formats the `ANCHOR` page and
///    sets its UID high-water mark and Locator root; formats a Locator root and an array page (64 KiB), sets an
///    entry and clears it again; formats `DOC` page 20 as a one-page chain and rewrites it to a longer chunk;
/// 2. formats the node as a leaf of a secondary index between fences `b` and `y`, with a right sibling;
/// 3. inserts `c` and then `m` at slots 0 and 1;
/// 4. replaces `c`'s value with one carrying `INCLUDE` bytes;
/// 5. deletes `m`;
/// 6. rewrites the whole body (a split's left half: the high fence lowered to `k`);
/// 7. rolls the rewrite back with a CLR (undo-next: the delete);
/// 8. appends a put delta and a delete delta to compressed leaf 3, rolls the delete back with a remove-delta CLR, and
///    commits.
pub fn segments_example_v3() -> SegmentsExample {
    segments_example_in(3)
}

fn btree_batch(l: &mut Layout) {
    let id = PageId::new(12, 1).expect("a valid example ID");
    let sibling = PageId::new(12, 2).expect("a valid example ID");
    let spec = |high: &[u8]| NodeSpec {
        right: Some(sibling),
        low: Some(b"b".to_vec()),
        high: Some(high.to_vec()),
        ..NodeSpec::root_leaf(LeafKind::Secondary)
    };
    let uid = |n: u64| n.to_le_bytes().to_vec();
    let mut with_include = uid(10);
    with_include.extend_from_slice(b"incl");
    // The body before and after the rewrite: the node holding `c` alone, with high fence `y` and then `k`.
    let mut before = BtreePage::init(vec![0u8; id.size()], id, 0, &spec(b"y"));
    before
        .insert(b"c", &with_include)
        .expect("the example fits");
    let mut after = BtreePage::init(vec![0u8; id.size()], id, 0, &spec(b"k"));
    after.insert(b"c", &with_include).expect("the example fits");
    let (old_body, new_body) = (before.body().to_vec(), after.body().to_vec());
    let add = |l: &mut Layout, slot, op| l.add(6, RecordBody::Change(btree_change(1, slot, op)));
    let alloc = PageId::new(12, 0).expect("a valid example ID");
    for (slot, op) in [
        (0, AllocOp::Format),
        (1, AllocOp::Set),
        (2, AllocOp::Set),
        (2, AllocOp::Clear),
    ] {
        l.add(
            6,
            RecordBody::Change(PageChange {
                page: alloc,
                slot,
                op: op.into(),
            }),
        );
    }
    // The anchor, then a Locator root and one array page under it.
    let anchor = crossdb_page::anchor::anchor_id();
    let root = PageId::new(16, 3).expect("a valid example ID");
    let array = PageId::new(16, 5).expect("a valid example ID");
    for (page, slot, op) in [
        (anchor, 0, PageOp::from(AnchorOp::Format)),
        (anchor, 0, AnchorOp::Set { old: 1, new: 4_097 }.into()),
        (
            anchor,
            1,
            AnchorOp::Set {
                old: 0,
                new: root.raw(),
            }
            .into(),
        ),
        (root, 0, LocatorOp::Format { level: 2, first: 0 }.into()),
        (array, 0, LocatorOp::Format { level: 0, first: 0 }.into()),
        (
            array,
            1,
            LocatorOp::Set {
                old: u64::MAX,
                new: 0x0102_0304_0506_0708,
            }
            .into(),
        ),
        (
            array,
            1,
            LocatorOp::Clear {
                old: 0x0102_0304_0506_0708,
            }
            .into(),
        ),
    ] {
        l.add(6, RecordBody::Change(PageChange { page, slot, op }));
    }
    // A one-page document chain, formatted and then rewritten to a longer chunk.
    let doc = PageId::new(12, 20).expect("a valid example ID");
    let fields = crossdb_page::doc::DocFields {
        next: None,
        first: doc,
        sequence: 0,
    };
    let short = crossdb_page::doc::encode_body(&fields, b"{\"a\": 1}");
    let long = crossdb_page::doc::encode_body(&fields, b"{\"a\": 1, \"b\": [true, null]}");
    for op in [
        DocOp::Format {
            body: short.clone(),
        },
        DocOp::Rewrite {
            old: short,
            new: long,
        },
    ] {
        l.add(
            6,
            RecordBody::Change(PageChange {
                page: doc,
                slot: 0,
                op: op.into(),
            }),
        );
    }
    // A CSR page of out-edges, formatted and then given one more neighbour.
    let csr_page = PageId::new(12, 21).expect("a valid example ID");
    let head = crossdb_page::csr::CsrHead {
        first_source: 40,
        first_index: 0,
        edge_table: 12,
        direction: crossdb_page::csr::Direction::Out,
        continues: false,
    };
    let nb = |target, edge| crossdb_page::csr::Neighbour { target, edge };
    let before = crossdb_page::csr::encode_body(&head, &[vec![nb(41, 900)], vec![]]);
    let after =
        crossdb_page::csr::encode_body(&head, &[vec![nb(41, 900), nb(41, 901)], vec![nb(40, 902)]]);
    for op in [
        CsrOp::Format {
            body: before.clone(),
        },
        CsrOp::ReplaceBody {
            old: before,
            new: after,
        },
    ] {
        l.add(
            6,
            RecordBody::Change(PageChange {
                page: csr_page,
                slot: 0,
                op: op.into(),
            }),
        );
    }
    add(l, 0, BtreeOp::Format { spec: spec(b"y") });
    add(
        l,
        0,
        BtreeOp::Insert {
            key: b"c".to_vec(),
            value: uid(10),
        },
    );
    add(
        l,
        1,
        BtreeOp::Insert {
            key: b"m".to_vec(),
            value: uid(11),
        },
    );
    add(
        l,
        0,
        BtreeOp::Replace {
            key: b"c".to_vec(),
            old: uid(10),
            new: with_include,
        },
    );
    let deleted = add(
        l,
        1,
        BtreeOp::Delete {
            key: b"m".to_vec(),
            value: uid(11),
        },
    );
    add(
        l,
        0,
        BtreeOp::Rewrite {
            old: old_body.clone(),
            new: new_body.clone(),
        },
    );
    l.add(
        6,
        RecordBody::Clr {
            undo_next: deleted,
            change: btree_change(
                1,
                0,
                BtreeOp::Rewrite {
                    old: new_body,
                    new: old_body,
                },
            ),
        },
    );
    // Deltas on compressed leaf 3 (decision 135): a put and a delete, the delete rolled back with a CLR.
    let put = Delta::Put {
        key: b"q".to_vec(),
        value: uid(12),
    };
    let delete = Delta::Delete { key: b"r".to_vec() };
    let put_lsn = l.add(
        6,
        RecordBody::Change(btree_change(3, 0, BtreeOp::AppendDelta { delta: put })),
    );
    l.add(
        6,
        RecordBody::Change(btree_change(
            3,
            0,
            BtreeOp::AppendDelta {
                delta: delete.clone(),
            },
        )),
    );
    l.add(
        6,
        RecordBody::Clr {
            undo_next: put_lsn,
            change: btree_change(3, 0, BtreeOp::RemoveDelta { delta: delete }),
        },
    );
    l.add(6, RecordBody::Commit);
    l.end_batch();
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
                checkpoint: 0,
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
                checkpoint: 0,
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

/// The `wal-control/2` examples (DB 17), by file name: no checkpoint and no holds; and the latest checkpoint at
/// LSN 4616 (the second checkpoint record of [`segments_example_v2`]) with two holds.
pub fn control_examples_v2() -> Vec<(&'static str, Control)> {
    let mut v1 = control_examples();
    let (_, mut two) = v1.pop().expect("two examples");
    let (_, none) = v1.pop().expect("two examples");
    two.checkpoint = 4616;
    vec![("no-checkpoint.walctl", none), ("checkpoint.walctl", two)]
}

/// Builds a control file's bytes in `version` (1 or 2).
pub fn build_control(c: &Control, version: u16) -> Vec<u8> {
    encode_control_version(c, version)
}

/// Decodes a control file.
pub fn summarize_control(bytes: &[u8]) -> Result<Control, FormatError> {
    decode_control(bytes)
}
