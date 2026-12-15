//! The `version-record/1` and `/2` golden examples (rule 14): each file in `golden/version-record/v<n>` holds one
//! record, and every later reader must decode it to the record here.

use crossdb_page::PageId;

use crate::record::{Name, VersionRecord};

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
                name: Name::Slot(3),
                before: Some(tuple(b"sku=A-100 qty=5")),
            },
        ),
        (
            "absent.vr",
            VersionRecord {
                seq: 43,
                page: PageId::new(12, 7).expect("a page"),
                name: Name::Slot(4),
                before: None,
            },
        ),
        (
            "empty-body.vr",
            VersionRecord {
                seq: u64::MAX - 1,
                page: PageId::new(31, (1 << 59) - 1).expect("a page"),
                name: Name::Slot(u32::MAX),
                before: Some(tuple(b"")),
            },
        ),
    ]
}

/// Version 2's examples: version 1's, byte for byte, then a node entry's before-image and an absent entry (DB 18
/// decision 95).
pub fn examples_v2() -> Vec<(&'static str, VersionRecord)> {
    let mut v = examples();
    v.push((
        "entry-before-image.vr",
        VersionRecord {
            seq: 44,
            page: PageId::new(14, 9).expect("a page"),
            name: Name::Key(b"\x01order-017".to_vec()),
            before: Some(b"uid+row qty=5 sku=A1".to_vec()),
        },
    ));
    v.push((
        "entry-absent.vr",
        VersionRecord {
            seq: 45,
            page: PageId::new(14, 9).expect("a page"),
            name: Name::Key(b"\x01order-018".to_vec()),
            before: None,
        },
    ));
    v
}

/// The examples of version `version` (1 or 2); empty for any other.
pub fn examples_for(version: u32) -> Vec<(&'static str, VersionRecord)> {
    match version {
        1 => examples(),
        2 => examples_v2(),
        _ => Vec::new(),
    }
}
