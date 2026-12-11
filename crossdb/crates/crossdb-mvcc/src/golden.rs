//! The `version-record/1` golden examples (rule 14): each file in `golden/version-record/v1` holds one record, and
//! every later reader must decode it to the record here.

use crossdb_page::PageId;

use crate::record::VersionRecord;

fn tuple(body: &[u8]) -> Vec<u8> {
    let mut t = vec![0u8; 8 + body.len()];
    t[2] = 1;
    t[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
    t[8..].copy_from_slice(body);
    t
}

/// The examples: a before-image, an absent slot, and a before-image of an empty body on a large page class.
pub fn examples() -> Vec<(&'static str, VersionRecord)> {
    vec![
        (
            "before-image.vr",
            VersionRecord {
                seq: 42,
                page: PageId::new(12, 7).expect("a page"),
                slot: 3,
                before: Some(tuple(b"sku=A-100 qty=5")),
            },
        ),
        (
            "absent.vr",
            VersionRecord {
                seq: 43,
                page: PageId::new(12, 7).expect("a page"),
                slot: 4,
                before: None,
            },
        ),
        (
            "empty-body.vr",
            VersionRecord {
                seq: u64::MAX - 1,
                page: PageId::new(31, (1 << 59) - 1).expect("a page"),
                slot: u32::MAX,
                before: Some(tuple(b"")),
            },
        ),
    ]
}
