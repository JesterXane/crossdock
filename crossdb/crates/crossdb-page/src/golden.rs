//! The examples behind DB 13's golden files (rule 14), in `crates/crossdb-page/golden/`. Each example is a summary
//! of what a file holds; the writer builds the file's bytes from it, and every later reader must decode the
//! committed bytes back to the same summary.

use crate::alloc::{AllocPage, bits_per_page};
use crate::anchor::{AnchorField, AnchorPage};
use crate::btree::{BtreePage, Delta, LeafKind, NodeKind, NodeSpec, build_compressed};
use crate::csr::{CsrHead, CsrPage, Direction, Neighbour};
use crate::data_file;
use crate::doc::{DocFields, DocPage, encode_body};
use crate::doublewrite::{self, RING_AT};
use crate::header::PageId;
use crate::locator::{HOLE, K, LocatorPage, empty_entry};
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

/// What a `BTREE` page holds: its ID, its LSN, its header and its entries (whole keys and values) in key order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtreeSummary {
    pub id: PageId,
    pub lsn: u64,
    pub spec: NodeSpec,
    pub entries: Vec<(Vec<u8>, Vec<u8>)>,
}

/// Builds the page a summary describes: the node is formatted, then each entry is inserted in reverse order, so
/// inserts shift slots.
pub fn build_btree(s: &BtreeSummary) -> Vec<u8> {
    let mut p = BtreePage::init(vec![0u8; s.id.size()], s.id, s.lsn, &s.spec);
    for (k, v) in s.entries.iter().rev() {
        p.insert(k, v).expect("the example fits");
    }
    p.seal();
    p.into_inner()
}

/// The summary of a checked `BTREE` page.
pub fn summarize_btree<B: AsRef<[u8]>>(p: &BtreePage<B>) -> BtreeSummary {
    let h = p.header();
    BtreeSummary {
        id: h.id,
        lsn: h.lsn,
        spec: NodeSpec {
            kind: p.kind(),
            low: p.low_fence().map(<[u8]>::to_vec),
            high: p.high_fence().map(<[u8]>::to_vec),
            left: p.left(),
            right: p.right(),
            first_child: p.first_child(),
        },
        entries: p.entries().map(|(k, v)| (k, v.to_vec())).collect(),
    }
}

/// A `row-key/1` key of one non-NULL `TEXT` column: marker `01`, the bytes with `00` escaped, then `00 01`.
fn text_key(s: &str) -> Vec<u8> {
    let mut k = vec![1u8];
    for &b in s.as_bytes() {
        k.push(b);
        if b == 0 {
            k.push(0xff);
        }
    }
    k.extend_from_slice(&[0, 1]);
    k
}

/// A secondary index value: the UID (little-endian `u64`), then an optional `INCLUDE` body.
fn uid_value(uid: u64, include: &[u8]) -> Vec<u8> {
    let mut v = uid.to_le_bytes().to_vec();
    v.extend_from_slice(include);
    v
}

/// The `page-btree/1` examples, by file name.
pub fn btree_examples() -> Vec<(&'static str, BtreeSummary)> {
    let class = 14; // 16 KiB, the default node size (DB 18 decision 20)
    // A non-unique key: the TEXT key, then the UID, 8 bytes big-endian (decision 28).
    let nonunique = |s: &str, uid: u64| {
        let mut k = text_key(s);
        k.extend_from_slice(&uid.to_be_bytes());
        k
    };
    let mut coaccess = Vec::new();
    for (coordinate, table, uid, row) in [
        (1u64 << 40, 3u32, 10u64, body(40, 1)),
        ((1 << 40) + 1, 4, 11, body(17, 2)),
        (5 << 40, 3, 12, Vec::new()),
    ] {
        let mut v = table.to_le_bytes().to_vec();
        v.extend_from_slice(&[0; 4]);
        v.extend_from_slice(&uid.to_le_bytes());
        v.extend_from_slice(&row);
        coaccess.push((coordinate.to_be_bytes().to_vec(), v));
    }
    vec![
        (
            "empty-root-16k.page",
            BtreeSummary {
                id: id(class, 0),
                lsn: 0,
                spec: NodeSpec::root_leaf(LeafKind::Secondary),
                entries: vec![],
            },
        ),
        (
            // A leaf between two siblings, with fences sharing a prefix and a non-unique key repeated with two
            // UIDs, one with INCLUDE columns.
            "secondary-leaf-16k.page",
            BtreeSummary {
                id: id(class, 7),
                lsn: 5,
                spec: NodeSpec {
                    kind: NodeKind::Leaf(LeafKind::Secondary),
                    low: Some(nonunique("customer 0100", 0)),
                    high: Some(nonunique("customer 0200", 0)),
                    left: Some(id(class, 6)),
                    right: Some(id(class, 8)),
                    first_child: None,
                },
                entries: vec![
                    (nonunique("customer 0100", 0), uid_value(0, b"")),
                    (nonunique("customer 0150", 41), uid_value(41, b"")),
                    (nonunique("customer 0150", 42), uid_value(42, &body(13, 3))),
                    (nonunique("customer 0199\0z", 7), uid_value(7, b"")),
                ],
            },
        ),
        (
            "primary-leaf-4k.page",
            BtreeSummary {
                id: id(12, 3),
                lsn: 9,
                spec: NodeSpec {
                    kind: NodeKind::Leaf(LeafKind::Primary),
                    low: None,
                    high: Some(text_key("m")),
                    left: None,
                    right: Some(id(12, 4)),
                    first_child: None,
                },
                entries: vec![
                    (text_key("apple"), uid_value(1, &body(30, 4))),
                    (text_key("kiwi"), uid_value(2, &body(9, 5))),
                ],
            },
        ),
        (
            "coaccess-leaf-16k.page",
            BtreeSummary {
                id: id(class, 2),
                lsn: 77,
                spec: NodeSpec::root_leaf(LeafKind::CoAccess),
                entries: coaccess,
            },
        ),
        (
            // The object directory: a table, its secondary index and a co-access tree (decision 79).
            "directory-leaf-16k.page",
            BtreeSummary {
                id: id(class, 3),
                lsn: 0x0001_0000_0000_0c00,
                spec: NodeSpec::root_leaf(LeafKind::Directory),
                entries: [
                    (1u64, id(16, 40), 1u8),
                    (2, id(14, 41), 2),
                    (300, id(16, 42), 3),
                ]
                .into_iter()
                .map(|(object, root, kind)| {
                    let mut v = root.raw().to_le_bytes().to_vec();
                    v.extend_from_slice(&[kind, 0, 0, 0, 0, 0, 0, 0]);
                    (object.to_be_bytes().to_vec(), v)
                })
                .collect(),
            },
        ),
        (
            // An adjacency delta (decisions 49 and 233): two parallel edges inserted between the same nodes, and one
            // deletion.
            "adjacency-delta-leaf-16k.page",
            BtreeSummary {
                id: id(class, 20),
                lsn: 0x0001_0000_0000_4000,
                spec: NodeSpec::root_leaf(LeafKind::AdjacencyDelta),
                entries: [
                    (10u64, 20u64, 100u64, 1u8),
                    (10, 20, 101, 1),
                    (11, 5, 90, 2),
                ]
                .into_iter()
                .map(|(source, target, edge, change)| {
                    let mut k = source.to_be_bytes().to_vec();
                    k.extend_from_slice(&target.to_be_bytes());
                    k.extend_from_slice(&edge.to_be_bytes());
                    (k, vec![change, 0, 0, 0, 0, 0, 0, 0])
                })
                .collect(),
            },
        ),
        (
            // An adjacency directory (decisions 57 and 232): a page from source 1, a page from source 300, and the
            // page that continues source 300's list from its neighbour 249.
            "adjacency-directory-leaf-16k.page",
            BtreeSummary {
                id: id(class, 21),
                lsn: 0x0001_0000_0000_4000,
                spec: NodeSpec::root_leaf(LeafKind::AdjacencyDirectory),
                entries: [
                    (1u64, 0u64, id(12, 50)),
                    (300, 0, id(12, 51)),
                    (300, 249, id(12, 52)),
                ]
                .into_iter()
                .map(|(source, index, page)| {
                    let mut k = source.to_be_bytes().to_vec();
                    k.extend_from_slice(&index.to_be_bytes());
                    (k, page.raw().to_le_bytes().to_vec())
                })
                .collect(),
            },
        ),
        (
            // A key-value table's leaf (decisions 53 and 251): primary key → the whole row's body, with no UID.
            "key-value-leaf-4k.page",
            BtreeSummary {
                id: id(12, 30),
                lsn: 0x0001_0000_0000_5000,
                spec: NodeSpec::root_leaf(LeafKind::KeyValue),
                entries: vec![
                    (text_key("cart:17"), body(24, 6)),
                    (text_key("cart:9"), body(11, 7)),
                    (text_key("session:a"), body(2, 8)),
                ],
            },
        ),
        (
            // An inner node at level 2 with a truncated separator and children of its class.
            "inner-64k.page",
            BtreeSummary {
                id: id(16, 1),
                lsn: u64::MAX,
                spec: NodeSpec {
                    kind: NodeKind::Inner { level: 2 },
                    low: Some(text_key("b")),
                    high: None,
                    left: Some(id(16, 9)),
                    right: None,
                    first_child: Some(id(16, 20)),
                },
                entries: vec![
                    (text_key("d"), id(16, 21).raw().to_le_bytes().to_vec()),
                    (vec![1, b'q'], id(16, 22).raw().to_le_bytes().to_vec()),
                ],
            },
        ),
    ]
}

/// What a compressed `BTREE` leaf holds (codec 1): the virtual node's ID, LSN, header and entries before the deltas,
/// then the deltas in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressedSummary {
    pub leaf: BtreeSummary,
    pub deltas: Vec<Delta>,
}

/// Builds the compressed leaf a summary describes: compressed with 1/8 of the page kept free (decision 137), then
/// each delta appended.
pub fn build_compressed_btree(s: &CompressedSummary) -> Vec<u8> {
    let l = &s.leaf;
    let mut p = build_compressed(l.id, l.lsn, &l.spec, &l.entries, l.id.size() / 8)
        .expect("the example compresses to fit");
    for d in &s.deltas {
        p.append_delta(d).expect("the delta fits");
    }
    p.seal();
    p.into_inner()
}

/// The summary of a checked compressed `BTREE` leaf.
pub fn summarize_compressed_btree<B: AsRef<[u8]>>(p: &BtreePage<B>) -> CompressedSummary {
    CompressedSummary {
        leaf: BtreeSummary {
            lsn: p.header().lsn,
            ..summarize_btree(&p.image())
        },
        deltas: p.deltas(),
    }
}

/// The compressed `page-btree/1` examples, by file name.
pub fn btree_compressed_examples() -> Vec<(&'static str, CompressedSummary)> {
    let class = 14;
    let key = |n: u64| {
        let mut k = text_key(&format!("customer {n:05}"));
        k.extend_from_slice(&n.to_be_bytes());
        k
    };
    vec![(
        // A secondary-index leaf between siblings whose 600 entries need more than two 16 KiB pages uncompressed,
        // with a put of a new key, a replace and a delete applied after compression.
        "compressed-leaf-16k.page",
        CompressedSummary {
            leaf: BtreeSummary {
                id: id(class, 30),
                lsn: 0x0002_0000_0000_0040,
                spec: NodeSpec {
                    kind: NodeKind::Leaf(LeafKind::Secondary),
                    low: Some(key(1000)),
                    high: Some(key(2000)),
                    left: Some(id(class, 29)),
                    right: Some(id(class, 31)),
                    first_child: None,
                },
                entries: (1000..1600).map(|n| (key(n), uid_value(n, b""))).collect(),
            },
            deltas: vec![
                Delta::Put {
                    key: key(1700),
                    value: uid_value(1700, &body(5, 6)),
                },
                Delta::Put {
                    key: key(1001),
                    value: uid_value(1001, b"\x01"),
                },
                Delta::Delete { key: key(1002) },
            ],
        },
    )]
}

/// What an `ALLOC` page holds: its ID, its LSN and its set bits after bit 0, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllocSummary {
    pub id: PageId,
    pub lsn: u64,
    pub bits: Vec<u64>,
}

/// Builds the page a summary describes: formatted, then each bit set in order.
pub fn build_alloc(s: &AllocSummary) -> Vec<u8> {
    let mut p = AllocPage::init(vec![0u8; s.id.size()], s.id, s.lsn);
    for &bit in &s.bits {
        p.set(bit).expect("the example's bits are valid");
    }
    p.seal();
    p.into_inner()
}

/// The summary of a checked `ALLOC` page.
pub fn summarize_alloc<B: AsRef<[u8]>>(p: &AllocPage<B>) -> AllocSummary {
    AllocSummary {
        id: p.id(),
        lsn: p.header().lsn,
        bits: p.set_bits().skip(1).collect(),
    }
}

/// The `page-alloc/1` examples, by file name.
pub fn alloc_examples() -> Vec<(&'static str, AllocSummary)> {
    let b16 = bits_per_page(16);
    vec![
        (
            "empty-16k.page",
            AllocSummary {
                id: PageId::new(14, 0).expect("valid"),
                lsn: 0,
                bits: vec![],
            },
        ),
        (
            "scattered-64k.page",
            AllocSummary {
                id: PageId::new(16, b16).expect("valid"),
                lsn: 0x0001_0000_0000_2a40,
                bits: vec![1, 2, 3, 7, 8, 63, 64, 65, 1000, b16 - 1],
            },
        ),
    ]
}

/// What a `LOCATOR` page holds: its ID, LSN, level, first UID and live entries as `(slot, value)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatorSummary {
    pub id: PageId,
    pub lsn: u64,
    pub level: u8,
    pub first: u64,
    pub entries: Vec<(usize, u64)>,
}

/// Builds the page a summary describes: every entry is set from empty, in order.
pub fn build_locator(s: &LocatorSummary) -> Vec<u8> {
    let mut p = LocatorPage::init(vec![0u8; s.id.size()], s.id, s.lsn, s.level, s.first);
    let empty = empty_entry(s.level);
    for &(slot, value) in &s.entries {
        p.set(slot, empty, value)
            .expect("the example's entries are valid");
    }
    p.seal();
    p.into_inner()
}

/// The summary of a checked `LOCATOR` page.
pub fn summarize_locator<B: AsRef<[u8]>>(p: &LocatorPage<B>) -> LocatorSummary {
    LocatorSummary {
        id: p.id(),
        lsn: p.header().lsn,
        level: p.level(),
        first: p.first(),
        entries: p.live_entries().collect(),
    }
}

/// The `page-locator/1` examples, by file name: an array page with holes, a level-1 page and the root.
pub fn locator_examples() -> Vec<(&'static str, LocatorSummary)> {
    let child = |i| id(16, i).raw();
    vec![
        (
            "array.page",
            LocatorSummary {
                id: id(16, 5),
                lsn: 0x0001_0000_0000_3000,
                level: 0,
                first: 2 * K,
                entries: vec![
                    (0, 0),
                    (1, 0x0102_0304_0506_0708),
                    (2, HOLE - 1),
                    (4_095, 7),
                    (8_179, 0x8000_0000_0000_0000),
                ],
            },
        ),
        (
            "level-1.page",
            LocatorSummary {
                id: id(16, 4),
                lsn: 3,
                level: 1,
                first: 0,
                entries: vec![(0, child(6)), (2, child(5)), (8_179, child(9))],
            },
        ),
        (
            "root.page",
            LocatorSummary {
                id: id(16, 3),
                lsn: 2,
                level: 2,
                first: 0,
                entries: vec![(0, child(4)), (1, child(7))],
            },
        ),
    ]
}

/// The anchor's field values, in slot order, and its LSN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorSummary {
    pub lsn: u64,
    pub fields: [u64; 4],
}

/// Builds the anchor a summary describes: formatted, then each field changed from its formatted value.
pub fn build_anchor(s: &AnchorSummary) -> Vec<u8> {
    let mut p = AnchorPage::init(vec![0u8; 4096], s.lsn);
    for field in AnchorField::ALL {
        let old = p.get(field);
        let new = s.fields[field as usize];
        if new != old {
            p.set(field, old, new)
                .expect("the example's fields are valid");
        }
    }
    p.seal();
    p.into_inner()
}

/// The summary of a checked `ANCHOR` page.
pub fn summarize_anchor<B: AsRef<[u8]>>(p: &AnchorPage<B>) -> AnchorSummary {
    AnchorSummary {
        lsn: p.header().lsn,
        fields: p.fields(),
    }
}

/// The `page-anchor/1` examples, by file name: a fresh anchor and one in use.
pub fn anchor_examples() -> Vec<(&'static str, AnchorSummary)> {
    vec![
        (
            "formatted.page",
            AnchorSummary {
                lsn: 0,
                fields: [1, 0, 0, 1],
            },
        ),
        (
            "in-use.page",
            AnchorSummary {
                lsn: 0x0001_0000_0000_0b80,
                fields: [8_193, id(16, 3).raw(), id(14, 9).raw(), 12],
            },
        ),
    ]
}

/// A `DOC` page: its ID, LSN, fields and chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocSummary {
    pub id: PageId,
    pub lsn: u64,
    pub fields: DocFields,
    pub chunk: Vec<u8>,
}

/// Builds the `DOC` page a summary describes.
pub fn build_doc(s: &DocSummary) -> Vec<u8> {
    let body = encode_body(&s.fields, &s.chunk);
    let mut p = DocPage::init(vec![0u8; s.id.size()], s.id, s.lsn, &body);
    p.seal();
    p.into_inner()
}

/// The summary of a checked `DOC` page.
pub fn summarize_doc<B: AsRef<[u8]>>(p: &DocPage<B>) -> DocSummary {
    DocSummary {
        id: p.id(),
        lsn: p.header().lsn,
        fields: p.fields(),
        chunk: p.chunk().to_vec(),
    }
}

/// The `page-doc/1` examples, by file name: a two-page chain in a 4 KiB class (its full first page and its last
/// page) and a one-page chain in a 16 KiB class.
pub fn doc_examples() -> Vec<(&'static str, DocSummary)> {
    let pattern = |n: usize, seed: u8| -> Vec<u8> {
        (0..n)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    };
    vec![
        (
            "chain-first.page",
            DocSummary {
                id: id(12, 40),
                lsn: 0x0001_0000_0000_2000,
                fields: DocFields {
                    next: Some(id(12, 41)),
                    first: id(12, 40),
                    sequence: 0,
                },
                chunk: pattern(4000, 7),
            },
        ),
        (
            "chain-last.page",
            DocSummary {
                id: id(12, 41),
                lsn: 0x0001_0000_0000_2000,
                fields: DocFields {
                    next: None,
                    first: id(12, 40),
                    sequence: 1,
                },
                chunk: pattern(1234, 9),
            },
        ),
        (
            "single.page",
            DocSummary {
                id: id(14, 3),
                lsn: 0x0001_0000_0000_3100,
                fields: DocFields {
                    next: None,
                    first: id(14, 3),
                    sequence: 0,
                },
                chunk: b"{\"sku\": \"A-100\", \"tags\": [\"red\", \"large\"]}".to_vec(),
            },
        ),
    ]
}

/// A `CSR` page: its ID, LSN, fixed fields and each source's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsrSummary {
    pub id: PageId,
    pub lsn: u64,
    pub head: CsrHead,
    pub lists: Vec<Vec<Neighbour>>,
}

/// Builds the `CSR` page a summary describes.
pub fn build_csr(s: &CsrSummary) -> Vec<u8> {
    let body = crate::csr::encode_body(&s.head, &s.lists);
    let mut p = CsrPage::init(vec![0u8; s.id.size()], s.id, s.lsn, &body);
    p.seal();
    p.into_inner()
}

/// The summary of a checked `CSR` page.
pub fn summarize_csr<B: AsRef<[u8]>>(p: &CsrPage<B>) -> CsrSummary {
    CsrSummary {
        id: p.id(),
        lsn: p.header().lsn,
        head: p.head(),
        lists: p.lists(),
    }
}

/// The `page-csr/1` examples, by file name: a run of out-edges with an empty source and parallel edges, a full page
/// whose source continues, the page that continues it, and an in-direction page in a 16 KiB class.
pub fn csr_examples() -> Vec<(&'static str, CsrSummary)> {
    let nb = |target: u64, edge: u64| Neighbour { target, edge };
    let head = |first_source, first_index, direction, continues| CsrHead {
        first_source,
        first_index,
        edge_table: 12,
        direction,
        continues,
    };
    vec![
        (
            "run-out.page",
            CsrSummary {
                id: id(12, 50),
                lsn: 0x0001_0000_0000_4000,
                head: head(1, 0, Direction::Out, false),
                lists: vec![
                    vec![nb(7, 1000), nb(7, 1001), nb(9, 1002)],
                    vec![],
                    vec![nb(2, 1003)],
                ],
            },
        ),
        (
            "long-first.page",
            CsrSummary {
                id: id(12, 51),
                lsn: 0x0001_0000_0000_4000,
                head: head(300, 0, Direction::Out, true),
                lists: vec![(0..249).map(|k| nb(k + 1, 2000 + k)).collect()],
            },
        ),
        (
            "long-next.page",
            CsrSummary {
                id: id(12, 52),
                lsn: 0x0001_0000_0000_4000,
                head: head(300, 249, Direction::Out, false),
                lists: vec![
                    (249..260).map(|k| nb(k + 1, 2000 + k)).collect(),
                    vec![nb(1, 3000)],
                ],
            },
        ),
        (
            "in-16k.page",
            CsrSummary {
                id: id(14, 4),
                lsn: 0x0001_0000_0000_4100,
                head: head(7, 0, Direction::In, false),
                lists: vec![vec![nb(1, 1000), nb(1, 1001)], vec![], vec![nb(1, 1002)]],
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
        for (name, s) in locator_examples() {
            let bytes = build_locator(&s);
            let p = LocatorPage::open(&bytes[..], s.id, 0).unwrap();
            assert_eq!(summarize_locator(&p), s, "{name}");
        }
        for (name, s) in anchor_examples() {
            let bytes = build_anchor(&s);
            let p = AnchorPage::open(&bytes[..], crate::anchor::anchor_id(), 0).unwrap();
            assert_eq!(summarize_anchor(&p), s, "{name}");
        }
        for (name, s) in doc_examples() {
            let bytes = build_doc(&s);
            let p = DocPage::open(&bytes[..], s.id, 0).unwrap();
            assert_eq!(summarize_doc(&p), s, "{name}");
        }
        for (name, s) in csr_examples() {
            let bytes = build_csr(&s);
            let p = CsrPage::open(&bytes[..], s.id, 0).unwrap();
            assert_eq!(summarize_csr(&p), s, "{name}");
        }
        let (_, d) = data_file_example();
        assert_eq!(summarize_data_file(&build_data_file(&d), 16).unwrap(), d);
        let (_, w) = doublewrite_example();
        assert_eq!(summarize_doublewrite(&build_doublewrite(&w)).unwrap(), w);
    }
}
