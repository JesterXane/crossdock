//! The examples behind DB 13's golden files (rule 14), in `crates/crossdb-page/golden/`. Each example is a summary
//! of what a file holds; the writer builds the file's bytes from it, and every later reader must decode the
//! committed bytes back to the same summary.

use crate::data_file;
use crate::doublewrite::{self, RING_AT};
use crate::header::PageId;
use crate::row::{HAS_OLDER_VERSIONS, RowPage};

/// What a `ROW` page holds: its ID, its LSN and its slots in order, `None` for a dead slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowSummary {
    pub id: PageId,
    pub lsn: u64,
    pub slots: Vec<Option<(u16, Vec<u8>)>>,
}

/// Builds the page a summary describes: every slot is inserted in order, then the dead ones are deleted.
pub fn build_row(s: &RowSummary) -> Vec<u8> {
    let mut p = RowPage::init(vec![0u8; s.id.size()], s.id, s.lsn);
    for slot in &s.slots {
        match slot {
            Some((flags, body)) => p.insert(body, *flags).expect("the example fits"),
            None => p.insert(b"dead", 0).expect("the example fits"),
        };
    }
    for (n, slot) in s.slots.iter().enumerate() {
        if slot.is_none() {
            p.delete(n as u32);
        }
    }
    p.seal();
    p.into_inner()
}

/// The summary of a checked `ROW` page.
pub fn summarize_row<B: AsRef<[u8]>>(p: &RowPage<B>) -> RowSummary {
    let h = p.header();
    RowSummary {
        id: h.id,
        lsn: h.lsn,
        slots: (0..p.slot_count())
            .map(|n| p.get(n).map(|t| (t.flags, t.body.to_vec())))
            .collect(),
    }
}

fn id(class: u8, index: u64) -> PageId {
    PageId::new(class, index).expect("a valid example ID")
}

fn body(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

/// The `page-row/1` examples, by file name.
pub fn row_examples() -> Vec<(&'static str, RowSummary)> {
    vec![
        (
            "empty-64k.page",
            RowSummary {
                id: id(16, 0),
                lsn: 0,
                slots: vec![],
            },
        ),
        (
            // Live tuples of several lengths (padding of 0 to 7 bytes), a dead slot and an MVCC-flagged tuple.
            "rows-64k.page",
            RowSummary {
                id: id(16, 7),
                lsn: 1,
                slots: vec![
                    Some((0, b"order 1001".to_vec())),
                    None,
                    Some((HAS_OLDER_VERSIONS, b"order 1002, updated".to_vec())),
                    Some((0, Vec::new())),
                    Some((0, body(1000, 5))),
                ],
            },
        ),
        (
            "small-4k.page",
            RowSummary {
                id: id(12, 3),
                lsn: 42,
                slots: vec![Some((0, b"leaf".to_vec()))],
            },
        ),
        (
            "large-1m.page",
            RowSummary {
                id: id(20, 2),
                lsn: u64::MAX,
                slots: vec![
                    Some((0, body(500_000, 9))),
                    Some((HAS_OLDER_VERSIONS, body(17, 1))),
                ],
            },
        ),
    ]
}

/// What a data file holds: its class and its pages, in index order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataFileSummary {
    pub class: u8,
    pub pages: Vec<RowSummary>,
}

/// The `data-file/1` example: a class-16 data file holding pages 0 and 1.
pub fn data_file_example() -> (&'static str, DataFileSummary) {
    (
        "class-16.data",
        DataFileSummary {
            class: 16,
            pages: vec![
                RowSummary {
                    id: id(16, 0),
                    lsn: 3,
                    slots: vec![Some((0, b"page zero".to_vec()))],
                },
                RowSummary {
                    id: id(16, 1),
                    lsn: 4,
                    slots: vec![Some((0, b"page one".to_vec())), None],
                },
            ],
        },
    )
}

/// Builds a data file's bytes.
pub fn build_data_file(s: &DataFileSummary) -> Vec<u8> {
    let mut out = data_file::encode_header(s.class);
    for p in &s.pages {
        out.extend_from_slice(&build_row(p));
    }
    out
}

/// What a doublewrite file holds: its ring size and its batches as (ring offset, sequence, pages).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoublewriteSummary {
    pub ring: u64,
    pub batches: Vec<(u64, u64, Vec<RowSummary>)>,
}

/// The `doublewrite/1` example: a 32 KiB ring holding batch 1 at 16 KiB and batch 2, which did not fit after it, at
/// the ring's start.
pub fn doublewrite_example() -> (&'static str, DoublewriteSummary) {
    let page = |index, lsn, text: &[u8]| RowSummary {
        id: id(12, index),
        lsn,
        slots: vec![Some((0, text.to_vec()))],
    };
    (
        "wrapped.dwb",
        DoublewriteSummary {
            ring: 32768,
            batches: vec![
                (
                    0,
                    2,
                    vec![page(1, 11, b"second write of 1"), page(2, 12, b"two")],
                ),
                (16384, 1, vec![page(1, 10, b"first write of 1")]),
            ],
        },
    )
}

/// Builds a doublewrite file's bytes.
pub fn build_doublewrite(s: &DoublewriteSummary) -> Vec<u8> {
    let mut out = doublewrite::encode_header(s.ring);
    out.resize((RING_AT + s.ring) as usize, 0);
    for (at, seq, pages) in &s.batches {
        let ids: Vec<PageId> = pages.iter().map(|p| p.id).collect();
        let built: Vec<Vec<u8>> = pages.iter().map(build_row).collect();
        let imgs: Vec<&[u8]> = built.iter().map(|b| &b[..]).collect();
        let mut batch = vec![0u8; doublewrite::batch_len(&imgs) as usize];
        doublewrite::encode_batch(&mut batch, *seq, &ids, &imgs);
        let from = (RING_AT + at) as usize;
        out[from..from + batch.len()].copy_from_slice(&batch);
    }
    out
}

/// Decodes a whole data file of class `class`: its header, then every page in it as a `ROW` page.
pub fn summarize_data_file(bytes: &[u8], class: u8) -> Result<DataFileSummary, crate::PageError> {
    data_file::decode_header(bytes, class).map_err(|e| crate::PageError::format(None, e))?;
    let size = 1usize << class;
    let body = &bytes[RING_AT as usize..];
    if !body.len().is_multiple_of(size) {
        return Err(crate::PageError::format(
            None,
            crate::header::fail(
                0,
                bytes.len(),
                "data file",
                crossdb_prims::format::Problem::NotMultipleOf8 {
                    value: body.len() as u64,
                },
            ),
        ));
    }
    let mut pages = Vec::new();
    for (i, chunk) in body.chunks(size).enumerate() {
        let pid = id(class, i as u64);
        let at = pid.offset().expect("a small index");
        pages.push(summarize_row(&RowPage::open(chunk, pid, at)?));
    }
    Ok(DataFileSummary { class, pages })
}

/// Decodes a whole doublewrite file: its header, then every batch the recovery scan accepts, with its pages.
pub fn summarize_doublewrite(bytes: &[u8]) -> Result<DoublewriteSummary, crate::PageError> {
    let ring = doublewrite::decode_header(bytes).map_err(|e| crate::PageError::format(None, e))?;
    let ring_bytes = &bytes[RING_AT as usize..];
    let scan = doublewrite::scan(ring, &mut |at, buf: &mut [u8]| {
        let from = at as usize;
        let have = ring_bytes.len().saturating_sub(from).min(buf.len());
        buf[..have].copy_from_slice(&ring_bytes[from..from + have]);
        buf[have..].fill(0);
        Ok(())
    })?;
    let mut batches = Vec::new();
    for (seq, at, len) in scan.batches {
        let raw = &ring_bytes[at as usize..(at + len) as usize];
        let batch = doublewrite::decode_batch(raw, RING_AT + at)
            .map_err(|e| crate::PageError::format(None, e))?;
        let mut pages = Vec::new();
        for (pid, range) in batch.pages {
            pages.push(summarize_row(&RowPage::open(&raw[range], pid, 0)?));
        }
        batches.push((at, seq, pages));
    }
    Ok(DoublewriteSummary { ring, batches })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_example_builds_and_decodes_to_itself() {
        for (name, s) in row_examples() {
            let bytes = build_row(&s);
            let p = RowPage::open(&bytes[..], s.id, 0).unwrap();
            assert_eq!(summarize_row(&p), s, "{name}");
        }
        let (_, d) = data_file_example();
        assert_eq!(summarize_data_file(&build_data_file(&d), 16).unwrap(), d);
        let (_, w) = doublewrite_example();
        assert_eq!(summarize_doublewrite(&build_doublewrite(&w)).unwrap(), w);
    }
}
