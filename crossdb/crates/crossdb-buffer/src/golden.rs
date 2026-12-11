//! The examples behind `spill/1`'s golden files (rule 14), in `crates/crossdb-buffer/golden/spill/v1/`. Each example
//! is a summary of what a spill file holds; the writer builds the file's bytes from it, and every later reader must
//! decode the committed bytes back to the same summary.
//!
//! A spill file has no index: which slot holds which page is kept in memory (wiki: CrossDB-Storage-Format, "Spill
//! files (DB 14)"). A summary therefore lists each used slot with the page ID it was written for, as the pool's
//! memory would, and decoding checks each listed slot for that ID.

use crossdb_page::golden::{RowSummary, build_row, summarize_row};
use crossdb_page::{PageError, PageId, RowPage};

use crate::spill::{self, Kind};

/// What a spill file holds: its header fields and its used slots, as (slot, page).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpillSummary {
    pub class: u8,
    pub kind: Kind,
    pub owner: u64,
    pub slots: Vec<(u64, RowSummary)>,
}

fn id(class: u8, index: u64) -> PageId {
    PageId::new(class, index).expect("a valid example ID")
}

fn page(index: u64, lsn: u64, text: &[u8]) -> RowSummary {
    RowSummary {
        id: id(16, index),
        lsn,
        slots: vec![Some((0, text.to_vec()))],
    }
}

/// The `spill/1` examples, by file name: a kind-1 file of class 16 (owner 4097) with two private pages, and a kind-2
/// file of class 16 with two old versions of the same page. Slot 1 of the second file was freed and reused, so the
/// versions sit in slots 0 and 2 and slot 1 reads as zeros.
pub fn spill_examples() -> Vec<(&'static str, SpillSummary)> {
    vec![
        (
            "txn-4097.16",
            SpillSummary {
                class: 16,
                kind: Kind::Private,
                owner: 4097,
                slots: vec![
                    (0, page(3, 21, b"private page 3")),
                    (1, page(8, 22, b"private page 8")),
                ],
            },
        ),
        (
            "versions.16",
            SpillSummary {
                class: 16,
                kind: Kind::Versions,
                owner: 0,
                slots: vec![
                    (0, page(5, 11, b"page 5, version 1")),
                    (2, page(5, 14, b"page 5, version 2")),
                ],
            },
        ),
    ]
}

/// Builds a spill file's bytes: the header, then every listed slot; slots not listed below the highest are zeros.
pub fn build_spill(s: &SpillSummary) -> Vec<u8> {
    let mut out = spill::encode_header(s.class, s.kind, s.owner);
    for (slot, p) in &s.slots {
        let at = spill::slot_offset(s.class, *slot) as usize;
        let bytes = build_row(p);
        if out.len() < at + bytes.len() {
            out.resize(at + bytes.len(), 0);
        }
        out[at..at + bytes.len()].copy_from_slice(&bytes);
    }
    out
}

/// Decodes a spill file: its header, then each slot in `slots` for the page ID it was written for.
pub fn summarize_spill(bytes: &[u8], slots: &[(u64, PageId)]) -> Result<SpillSummary, PageError> {
    let h = spill::decode_header(bytes).map_err(|error| PageError::Format { page: None, error })?;
    let size = 1usize << h.class;
    let mut out = Vec::new();
    for &(slot, pid) in slots {
        let at = spill::slot_offset(h.class, slot);
        let from = at as usize;
        let raw = bytes.get(from..from + size).unwrap_or(&[]);
        out.push((slot, summarize_row(&RowPage::open(raw, pid, at)?)));
    }
    Ok(SpillSummary {
        class: h.class,
        kind: h.kind,
        owner: h.owner,
        slots: out,
    })
}
