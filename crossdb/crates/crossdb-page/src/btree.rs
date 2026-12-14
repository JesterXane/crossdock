//! The B+tree node page, `page-btree/1` (wiki: CrossDB-Storage-Format, "BTREE pages"; DB 18 decisions 19 to 21,
//! 26, 28, 35 and 65).
//!
//! | Bytes | Field |
//! | -- | -- |
//! | 0..72 | the common header ([`crate::header`]) |
//! | 72 | level (`u8`): 0 for a leaf |
//! | 73 | leaf kind (`u8`): 0 for an inner node, else [`LeafKind`] |
//! | 74 | codec (`u8`): 0 plain, 1 compressed leaf |
//! | 75 | node flags (`u8`): bit 0 low fence is −∞, bit 1 high fence is +∞ |
//! | 76..80 | entry count `c` (`u32`) |
//! | 80..88 | left sibling (`u64` page ID, or [`NO_PAGE`]) |
//! | 88..96 | right sibling (`u64` page ID, or [`NO_PAGE`]) |
//! | 96..104 | first child (`u64` page ID in an inner node; zero in a leaf) |
//! | 104..108 | low fence length `l` (`u32`) |
//! | 108..112 | high fence length `h` (`u32`) |
//! | 112..116 | prefix length `p` (`u32`): the fences' longest common prefix |
//! | 116..120 | heap start `t` (`u32`) |
//! | 120..124 | compressed length (`u32`) |
//! | 124..128 | delta count (`u32`) |
//! | 128..132 | image length `V` (`u32`): zero for codec 0 |
//! | 132..136 | reserved, zero |
//! | 136..136 + 8c | slots in key order: entry offset (`u32`), key head (`u32`) |
//! | 136 + 8c..t | free space, zero |
//! | t..page_len | entries, then the low fence, then the high fence at the page's end; each 8-byte aligned |
//!
//! An entry is suffix length `k` (`u32`), value length `v` (`u32`), the key's suffix (the bytes after the prefix),
//! zero padding to 8, the value, zero padding to 8.
//!
//! A compressed leaf (codec 1, [`compressed`]) holds the image of a virtual node of `V` bytes as one `lz4-block/1`
//! block, then its deltas (DB 18 decisions 41, 42 and 134 to 139).

use std::cmp::Ordering;

use crossdb_prims::format::{FormatError, Problem};

use crate::error::PageError;
use crate::header::{
    HEADER_LEN, PageHeader, PageId, PageType, fail, read_header, seal, set_lsn, u32_at, u64_at,
    write_header, zero,
};

/// Where the slot array starts.
pub const SLOTS_AT: usize = 136;
/// The length of one slot.
pub const SLOT_LEN: usize = 8;
/// The length of an entry's fixed part (suffix length and value length).
pub const ENTRY_HEADER_LEN: usize = 8;
/// A sibling field that names no page.
pub const NO_PAGE: u64 = u64::MAX;
/// Node flag bit 0: the low fence is −∞.
pub const LOW_INFINITE: u8 = 1;
/// Node flag bit 1: the high fence is +∞.
pub const HIGH_INFINITE: u8 = 2;
/// The codec of an uncompressed node.
pub const CODEC_NONE: u8 = 0;
/// The codec of a compressed leaf (`lz4-block/1` image plus deltas).
pub const CODEC_LZ4: u8 = 1;
/// The length of a UID, the value's first field in leaves of kinds 1 and 2.
pub const UID_LEN: usize = 8;
/// The length of a co-access tree's key: an 8-byte coordinate (DB 18 decision 35).
pub const COORDINATE_LEN: usize = 8;
/// The object directory's key: an object ID, big-endian (decision 79).
pub const DIRECTORY_KEY_LEN: usize = 8;
/// The object directory's value: root page ID, object kind, 7 reserved bytes (decision 79).
pub const DIRECTORY_VALUE_LEN: usize = 16;
/// Where the object kind is in an object directory value.
pub const DIRECTORY_KIND_AT: usize = 8;
/// The highest object kind an object directory value may name (1 to 7; decision 232 adds 5 and 6, decision 251 adds
/// 7).
pub const MAX_OBJECT_KIND: u8 = 7;
/// An adjacency delta key's length: source, target and edge UIDs.
pub const ADJACENCY_DELTA_KEY_LEN: usize = 24;
/// An adjacency directory key's length: source UID and first neighbour index.
pub const ADJACENCY_DIRECTORY_KEY_LEN: usize = 16;
/// The value length of both adjacency leaf kinds.
pub const ADJACENCY_VALUE_LEN: usize = 8;

const LEVEL_AT: usize = 72;
const KIND_AT: usize = 73;
const CODEC_AT: usize = 74;
const FLAGS_AT: usize = 75;
const COUNT_AT: usize = 76;
const LEFT_AT: usize = 80;
const RIGHT_AT: usize = 88;
const FIRST_CHILD_AT: usize = 96;
const LOW_LEN_AT: usize = 104;
const HIGH_LEN_AT: usize = 108;
const PREFIX_AT: usize = 112;
const HEAP_AT: usize = 116;
const COMPRESSED_AT: usize = 120;
const DELTAS_AT: usize = 124;
const IMAGE_AT: usize = 128;

mod compressed;
pub use compressed::{DELTA_HEADER_LEN, Delta, MAX_IMAGE_PAGES, build_compressed};

/// What a leaf holds (wiki: "Leaf kinds").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LeafKind {
    /// A secondary index: key → UID, then the `INCLUDE` columns' `row-record/1` body, if any (decisions 22, 26).
    Secondary = 1,
    /// A primary tree clustered by key: primary key → UID, then the row's `row-record/1` body (decision 55).
    Primary = 2,
    /// A co-access tree: 8-byte coordinate → table ID, 4 reserved bytes, UID, then the row's body (decision 35).
    CoAccess = 3,
    /// The object directory: 8-byte object ID, big-endian → root page ID, object kind, 7 reserved bytes (decisions 77,
    /// 79 and 80).
    Directory = 4,
    /// An adjacency delta: source, target and edge UIDs, each 8 bytes big-endian → the change (1 inserted, 2
    /// deleted), then 7 reserved bytes (decisions 49 and 233).
    AdjacencyDelta = 5,
    /// An adjacency directory: source UID and first neighbour index, each 8 bytes big-endian → the `CSR` page's ID
    /// (decisions 57 and 232).
    AdjacencyDirectory = 6,
    /// A key-value table: primary key → the whole row's `row-record/2` body, with no UID (decisions 53, 251 and
    /// 252).
    KeyValue = 7,
}

impl LeafKind {
    pub fn from_u8(v: u8) -> Option<LeafKind> {
        match v {
            1 => Some(LeafKind::Secondary),
            2 => Some(LeafKind::Primary),
            3 => Some(LeafKind::CoAccess),
            4 => Some(LeafKind::Directory),
            5 => Some(LeafKind::AdjacencyDelta),
            6 => Some(LeafKind::AdjacencyDirectory),
            7 => Some(LeafKind::KeyValue),
            _ => None,
        }
    }

    /// The length of a value's fixed part.
    pub fn value_fixed(self) -> usize {
        match self {
            LeafKind::Secondary | LeafKind::Primary => UID_LEN,
            LeafKind::CoAccess => 16,
            LeafKind::Directory => DIRECTORY_VALUE_LEN,
            LeafKind::AdjacencyDelta | LeafKind::AdjacencyDirectory => ADJACENCY_VALUE_LEN,
            LeafKind::KeyValue => 0,
        }
    }

    /// The key length every entry of this kind has, if it is fixed.
    pub fn key_len(self) -> Option<usize> {
        match self {
            LeafKind::CoAccess => Some(COORDINATE_LEN),
            LeafKind::Directory => Some(DIRECTORY_KEY_LEN),
            LeafKind::AdjacencyDelta => Some(ADJACENCY_DELTA_KEY_LEN),
            LeafKind::AdjacencyDirectory => Some(ADJACENCY_DIRECTORY_KEY_LEN),
            LeafKind::Secondary | LeafKind::Primary | LeafKind::KeyValue => None,
        }
    }
}

/// Whether `value` is a valid object directory value: exactly 16 bytes, an object kind from 1 to 7 at byte 8 and zero
/// bytes after it.
pub fn directory_value_ok(value: &[u8]) -> bool {
    value.len() == DIRECTORY_VALUE_LEN
        && (1..=MAX_OBJECT_KIND).contains(&value[DIRECTORY_KIND_AT])
        && value[DIRECTORY_KIND_AT + 1..] == [0; 7]
}

/// Whether `value` is a valid adjacency delta value: exactly 8 bytes, a change of 1 or 2, then zeros.
pub fn adjacency_delta_value_ok(value: &[u8]) -> bool {
    value.len() == ADJACENCY_VALUE_LEN && (1..=2).contains(&value[0]) && value[1..] == [0; 7]
}

/// Whether `value` is a valid adjacency directory value: exactly 8 bytes, the ID of a page of a `CSR` page's size
/// class (12 to 16).
pub fn adjacency_directory_value_ok(value: &[u8]) -> bool {
    value.len() == ADJACENCY_VALUE_LEN
        && PageId::from_raw(u64_at(value, 0)).is_some_and(|p| crate::csr::class_allowed(p.class()))
}

/// A node's kind: an inner node routes to children; a leaf holds entries of its [`LeafKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeKind {
    /// An inner node at `level` 1 and up.
    Inner {
        level: u8,
    },
    Leaf(LeafKind),
}

impl NodeKind {
    pub fn level(self) -> u8 {
        match self {
            NodeKind::Inner { level } => level,
            NodeKind::Leaf(_) => 0,
        }
    }
}

/// The header of a new node: its kind, fences, siblings and first child. A fence of `None` is infinite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSpec {
    pub kind: NodeKind,
    pub low: Option<Vec<u8>>,
    pub high: Option<Vec<u8>>,
    pub left: Option<PageId>,
    pub right: Option<PageId>,
    /// The child that holds keys below the first entry; `Some` exactly for an inner node.
    pub first_child: Option<PageId>,
}

impl NodeSpec {
    /// A leaf with infinite fences and no siblings: the root of a new tree.
    pub fn root_leaf(kind: LeafKind) -> NodeSpec {
        NodeSpec {
            kind: NodeKind::Leaf(kind),
            low: None,
            high: None,
            left: None,
            right: None,
            first_child: None,
        }
    }
}

/// Why a change to a node was refused. The node is unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeError {
    /// The node has no room for the entry, even after compaction.
    Full { needed: usize, available: usize },
    /// The slot does not exist (or, for an insert, is past the next new slot).
    Slot { slot: u32, count: u32 },
    /// The key would not be strictly between its neighbours, or lies outside the fences.
    Order { slot: u32 },
    /// The key's length is wrong for the node (a co-access key is 8 bytes).
    Key { len: usize },
    /// The value's length is wrong for the node (an inner value is 8 bytes, a leaf value has its kind's fixed part).
    Value { len: usize },
    /// An inner node's child is not a page of the node's size class.
    Child { raw: u64 },
    /// The node is compressed; it must be decompressed before it is changed entry by entry.
    Compressed,
    /// The node is not a compressed leaf, so it has no deltas.
    Plain,
    /// A delete delta names a key the leaf does not hold.
    Absent,
    /// The leaf's last delta is not the one to remove (or it has none).
    LastDelta,
}

/// A `BTREE` page in a buffer of exactly its size. Reading needs `B: AsRef<[u8]>`; changing it needs `AsMut` too.
/// A changed page must be [`BtreePage::seal`]ed before it is written.
#[derive(Debug, Clone)]
pub struct BtreePage<B> {
    buf: B,
}

fn round8(n: usize) -> usize {
    n.next_multiple_of(8)
}

/// The key head of a suffix: its first 4 bytes, big-endian, missing bytes taken as zero (decision 21).
pub fn key_head(suffix: &[u8]) -> u32 {
    let mut w = [0u8; 4];
    let n = suffix.len().min(4);
    w[..n].copy_from_slice(&suffix[..n]);
    u32::from_be_bytes(w)
}

/// The length of the longest common prefix of `a` and `b`.
pub fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

/// The bytes an entry takes in the heap.
pub fn entry_len(suffix: usize, value: usize) -> usize {
    ENTRY_HEADER_LEN + round8(suffix) + round8(value)
}

impl<B: AsRef<[u8]>> BtreePage<B> {
    /// Checks every rule of `page-btree/1` for page `expected`, read from byte `base` of its file.
    pub fn open(buf: B, expected: PageId, base: u64) -> Result<BtreePage<B>, PageError> {
        let header = read_header(buf.as_ref(), expected, base)?;
        if header.page_type != PageType::Btree {
            return Err(PageError::format(
                Some(expected),
                fail(
                    base,
                    8,
                    "page type",
                    Problem::NotAllowed {
                        value: header.page_type as u64,
                    },
                ),
            ));
        }
        check_body(&buf.as_ref()[..expected.size()], expected, base)
            .map_err(|e| PageError::format(Some(expected), e))?;
        Ok(BtreePage { buf })
    }

    /// Wraps bytes already known to be a valid `BTREE` page (for example one this process just built).
    pub fn trusted(buf: B) -> BtreePage<B> {
        BtreePage { buf }
    }

    pub fn bytes(&self) -> &[u8] {
        self.buf.as_ref()
    }

    pub fn into_inner(self) -> B {
        self.buf
    }

    pub fn header(&self) -> PageHeader {
        let b = self.bytes();
        PageHeader {
            page_type: PageType::Btree,
            lsn: u64_at(b, 16),
            id: self.id(),
        }
    }

    pub fn id(&self) -> PageId {
        PageId::from_raw(u64_at(self.bytes(), 24)).expect("a checked page's ID")
    }

    /// The node's body: bytes `72..page_len`, what the log's rewrite operation records (decision 67).
    pub fn body(&self) -> &[u8] {
        &self.bytes()[HEADER_LEN..]
    }

    pub fn level(&self) -> u8 {
        self.bytes()[LEVEL_AT]
    }

    pub fn is_leaf(&self) -> bool {
        self.level() == 0
    }

    pub fn kind(&self) -> NodeKind {
        match LeafKind::from_u8(self.bytes()[KIND_AT]) {
            Some(k) => NodeKind::Leaf(k),
            None => NodeKind::Inner {
                level: self.level(),
            },
        }
    }

    pub fn codec(&self) -> u8 {
        self.bytes()[CODEC_AT]
    }

    pub fn entry_count(&self) -> u32 {
        u32_at(self.bytes(), COUNT_AT)
    }

    fn sibling(&self, at: usize) -> Option<PageId> {
        match u64_at(self.bytes(), at) {
            NO_PAGE => None,
            raw => PageId::from_raw(raw),
        }
    }

    pub fn left(&self) -> Option<PageId> {
        self.sibling(LEFT_AT)
    }

    pub fn right(&self) -> Option<PageId> {
        self.sibling(RIGHT_AT)
    }

    /// The child that holds keys below the first entry (an inner node), or `None` in a leaf.
    pub fn first_child(&self) -> Option<PageId> {
        if self.is_leaf() {
            return None;
        }
        PageId::from_raw(u64_at(self.bytes(), FIRST_CHILD_AT))
    }

    fn flags(&self) -> u8 {
        self.bytes()[FLAGS_AT]
    }

    fn low_len(&self) -> usize {
        u32_at(self.bytes(), LOW_LEN_AT) as usize
    }

    fn high_len(&self) -> usize {
        u32_at(self.bytes(), HIGH_LEN_AT) as usize
    }

    fn fences_start(&self) -> usize {
        self.bytes().len() - round8(self.low_len()) - round8(self.high_len())
    }

    /// The low fence, or `None` when it is −∞.
    pub fn low_fence(&self) -> Option<&[u8]> {
        if self.flags() & LOW_INFINITE != 0 {
            return None;
        }
        let at = self.fences_start();
        Some(&self.bytes()[at..at + self.low_len()])
    }

    /// The high fence, or `None` when it is +∞.
    pub fn high_fence(&self) -> Option<&[u8]> {
        if self.flags() & HIGH_INFINITE != 0 {
            return None;
        }
        let at = self.bytes().len() - round8(self.high_len());
        Some(&self.bytes()[at..at + self.high_len()])
    }

    pub fn prefix_len(&self) -> usize {
        u32_at(self.bytes(), PREFIX_AT) as usize
    }

    /// The prefix every key in the node starts with: the low fence's first `p` bytes.
    pub fn prefix(&self) -> &[u8] {
        match self.low_fence() {
            Some(low) => &low[..self.prefix_len()],
            None => &[],
        }
    }

    fn heap_start(&self) -> usize {
        u32_at(self.bytes(), HEAP_AT) as usize
    }

    fn slot(&self, n: u32) -> (usize, u32) {
        let at = SLOTS_AT + n as usize * SLOT_LEN;
        (
            u32_at(self.bytes(), at) as usize,
            u32_at(self.bytes(), at + 4),
        )
    }

    /// Slot `n`'s key head.
    pub fn head(&self, n: u32) -> u32 {
        self.slot(n).1
    }

    fn entry_at(&self, off: usize) -> (&[u8], &[u8]) {
        let b = self.bytes();
        let k = u32_at(b, off) as usize;
        let v = u32_at(b, off + 4) as usize;
        let key = off + ENTRY_HEADER_LEN;
        let value = key + round8(k);
        (&b[key..key + k], &b[value..value + v])
    }

    /// Entry `n`'s key suffix (the bytes after the prefix).
    pub fn suffix(&self, n: u32) -> &[u8] {
        self.entry_at(self.slot(n).0).0
    }

    /// Entry `n`'s whole key, prefix included.
    pub fn key(&self, n: u32) -> Vec<u8> {
        let mut k = self.prefix().to_vec();
        k.extend_from_slice(self.suffix(n));
        k
    }

    pub fn value(&self, n: u32) -> &[u8] {
        self.entry_at(self.slot(n).0).1
    }

    /// Entry `n`'s whole key and value, as the log's insert and delete operations record them (decision 67).
    pub fn entry(&self, n: u32) -> (Vec<u8>, &[u8]) {
        (self.key(n), self.value(n))
    }

    /// Every entry's whole key and value, in key order.
    pub fn entries(&self) -> impl Iterator<Item = (Vec<u8>, &[u8])> {
        (0..self.entry_count()).map(|n| self.entry(n))
    }

    /// In an inner node, the child entry `n` routes to.
    pub fn child(&self, n: u32) -> PageId {
        PageId::from_raw(u64::from_le_bytes(
            self.value(n).try_into().expect("an inner value is 8 bytes"),
        ))
        .expect("a checked child")
    }

    /// Where `key` is: `Ok(slot)` when an entry has it, `Err(slot)` for the slot it would be inserted at. Compares
    /// key heads first and reads an entry's bytes only when two heads are equal (decision 21).
    pub fn search(&self, key: &[u8]) -> Result<u32, u32> {
        let count = self.entry_count();
        let prefix = self.prefix();
        if !key.starts_with(prefix) {
            return Err(if key < prefix { 0 } else { count });
        }
        let suffix = &key[prefix.len()..];
        let head = key_head(suffix);
        let (mut lo, mut hi) = (0u32, count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let ord = match self.head(mid).cmp(&head) {
                Ordering::Equal => self.suffix(mid).cmp(suffix),
                o => o,
            };
            match ord {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Ok(mid),
            }
        }
        Err(lo)
    }

    /// In an inner node, the child that holds `key`.
    pub fn child_for(&self, key: &[u8]) -> PageId {
        match self.search(key) {
            Ok(n) => self.child(n),
            Err(0) => self.first_child().expect("an inner node's first child"),
            Err(n) => self.child(n - 1),
        }
    }

    /// Whether `key` lies within the node's fences (`low ≤ key < high`).
    pub fn covers(&self, key: &[u8]) -> bool {
        self.low_fence().is_none_or(|low| low <= key) && self.high_fence().is_none_or(|h| key < h)
    }

    /// Bytes between the slot array and the heap.
    pub fn free_space(&self) -> usize {
        self.heap_start() - (SLOTS_AT + self.entry_count() as usize * SLOT_LEN)
    }

    /// Bytes the entries take in the heap, padding included.
    pub fn used(&self) -> usize {
        (0..self.entry_count())
            .map(|n| {
                let off = self.slot(n).0;
                let b = self.bytes();
                entry_len(u32_at(b, off) as usize, u32_at(b, off + 4) as usize)
            })
            .sum()
    }

    /// Bytes an insert can use after compaction: everything below the fences not taken by slots or entries.
    pub fn reclaimable(&self) -> usize {
        self.fences_start() - (SLOTS_AT + self.entry_count() as usize * SLOT_LEN) - self.used()
    }

    /// The bytes an entry with this whole key and value would take, slot included.
    pub fn needs(&self, key_len: usize, value_len: usize) -> usize {
        SLOT_LEN + entry_len(key_len.saturating_sub(self.prefix_len()), value_len)
    }

    /// Bytes available to entries in an empty node of this size with these fences.
    pub fn capacity(&self) -> usize {
        self.fences_start() - SLOTS_AT
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> BtreePage<B> {
    /// Formats `buf` (exactly `id.size()` bytes) as an empty node. Seal it before writing it.
    ///
    /// Panics if the spec breaks the format: an inner node without a first child or a leaf with one, a child or
    /// sibling of another size class, fences out of order, or fences that leave no room for an entry.
    pub fn init(buf: B, id: PageId, lsn: u64, spec: &NodeSpec) -> BtreePage<B> {
        assert_eq!(buf.as_ref().len(), id.size(), "page length");
        Self::init_len(buf, id, lsn, spec)
    }

    /// [`BtreePage::init`] for a buffer of at least `id.size()` bytes, a multiple of 8: a compressed leaf's virtual
    /// node (decision 134) is longer than its page.
    fn init_len(mut buf: B, id: PageId, lsn: u64, spec: &NodeSpec) -> BtreePage<B> {
        let class = id.class();
        let b = buf.as_mut();
        assert!(
            b.len() >= id.size() && b.len().is_multiple_of(8),
            "node length"
        );
        b.fill(0);
        write_header(&mut b[..id.size()], PageType::Btree, id, lsn);
        let (level, kind) = match spec.kind {
            NodeKind::Inner { level } => {
                assert!(level >= 1, "an inner node is level 1 or up");
                (level, 0)
            }
            NodeKind::Leaf(k) => (0, k as u8),
        };
        assert_eq!(
            spec.first_child.is_some(),
            level > 0,
            "first child exactly for inner nodes"
        );
        for p in [spec.left, spec.right, spec.first_child]
            .into_iter()
            .flatten()
        {
            assert_eq!(p.class(), class, "a linked page of another size class");
            assert_ne!(p, id, "a node linked to itself");
        }
        if let (Some(l), Some(h)) = (&spec.low, &spec.high) {
            assert!(l < h, "low fence below high fence");
        }
        let low = spec.low.as_deref().unwrap_or(&[]);
        let high = spec.high.as_deref().unwrap_or(&[]);
        let len = b.len();
        let fences = round8(low.len()) + round8(high.len());
        assert!(SLOTS_AT + fences <= len, "fences fit the node");
        let prefix = match (&spec.low, &spec.high) {
            (Some(l), Some(h)) => common_prefix(l, h),
            _ => 0,
        };
        b[LEVEL_AT] = level;
        b[KIND_AT] = kind;
        b[CODEC_AT] = CODEC_NONE;
        b[FLAGS_AT] = if spec.low.is_none() { LOW_INFINITE } else { 0 }
            | if spec.high.is_none() {
                HIGH_INFINITE
            } else {
                0
            };
        let raw = |p: Option<PageId>| p.map_or(NO_PAGE, PageId::raw);
        b[LEFT_AT..LEFT_AT + 8].copy_from_slice(&raw(spec.left).to_le_bytes());
        b[RIGHT_AT..RIGHT_AT + 8].copy_from_slice(&raw(spec.right).to_le_bytes());
        let first = spec.first_child.map_or(0, PageId::raw);
        b[FIRST_CHILD_AT..FIRST_CHILD_AT + 8].copy_from_slice(&first.to_le_bytes());
        b[LOW_LEN_AT..LOW_LEN_AT + 4].copy_from_slice(&(low.len() as u32).to_le_bytes());
        b[HIGH_LEN_AT..HIGH_LEN_AT + 4].copy_from_slice(&(high.len() as u32).to_le_bytes());
        b[PREFIX_AT..PREFIX_AT + 4].copy_from_slice(&(prefix as u32).to_le_bytes());
        let high_at = len - round8(high.len());
        let low_at = high_at - round8(low.len());
        b[high_at..high_at + high.len()].copy_from_slice(high);
        b[low_at..low_at + low.len()].copy_from_slice(low);
        b[HEAP_AT..HEAP_AT + 4].copy_from_slice(&(low_at as u32).to_le_bytes());
        BtreePage { buf }
    }

    fn b(&mut self) -> &mut [u8] {
        self.buf.as_mut()
    }

    fn set_u32(&mut self, at: usize, v: u32) {
        self.b()[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn set_u64(&mut self, at: usize, v: u64) {
        self.b()[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }

    /// Replaces the whole body (bytes `72..page_len`) with `body`, which comes from a page of the same ID: how the
    /// log redoes and undoes a rewrite (decision 67). Panics if the length differs.
    pub fn set_body(&mut self, body: &[u8]) {
        let b = self.b();
        assert_eq!(body.len(), b.len() - HEADER_LEN, "body length");
        b[HEADER_LEN..].copy_from_slice(body);
    }

    pub fn set_left(&mut self, left: Option<PageId>) {
        self.set_u64(LEFT_AT, left.map_or(NO_PAGE, PageId::raw));
    }

    pub fn set_right(&mut self, right: Option<PageId>) {
        self.set_u64(RIGHT_AT, right.map_or(NO_PAGE, PageId::raw));
    }

    /// Checks that `key` and `value` may go in this node, whatever their place.
    fn check_entry(&self, key: &[u8], value: &[u8]) -> Result<(), NodeError> {
        if self.codec() != CODEC_NONE {
            return Err(NodeError::Compressed);
        }
        self.check_kind_entry(key, value)
    }

    /// Checks that `key` and `value` fit the node's kind (lengths and fixed parts), whatever its codec.
    fn check_kind_entry(&self, key: &[u8], value: &[u8]) -> Result<(), NodeError> {
        match self.kind() {
            NodeKind::Inner { .. } => {
                let raw = u64::from_le_bytes(
                    value
                        .try_into()
                        .map_err(|_| NodeError::Value { len: value.len() })?,
                );
                match PageId::from_raw(raw) {
                    Some(p) if p.class() == self.id().class() && p != self.id() => {}
                    _ => return Err(NodeError::Child { raw }),
                }
            }
            NodeKind::Leaf(kind) => {
                if kind.key_len().is_some_and(|n| key.len() != n) {
                    return Err(NodeError::Key { len: key.len() });
                }
                if value.len() < kind.value_fixed()
                    || (kind == LeafKind::CoAccess && value[4..8] != [0; 4])
                    || (kind == LeafKind::Directory && !directory_value_ok(value))
                    || (kind == LeafKind::AdjacencyDelta && !adjacency_delta_value_ok(value))
                    || (kind == LeafKind::AdjacencyDirectory
                        && !adjacency_directory_value_ok(value))
                {
                    return Err(NodeError::Value { len: value.len() });
                }
            }
        }
        Ok(())
    }

    /// Makes `needed` bytes of free space, compacting the node if that is enough.
    fn make_room(&mut self, needed: usize) -> Result<(), NodeError> {
        if self.free_space() < needed {
            let available = self.reclaimable();
            if available < needed {
                return Err(NodeError::Full { needed, available });
            }
            self.compact();
        }
        Ok(())
    }

    /// Writes an entry at the heap's low end and returns its offset. The caller made room.
    fn place(&mut self, suffix: &[u8], value: &[u8]) -> usize {
        let len = entry_len(suffix.len(), value.len());
        let start = self.heap_start() - len;
        let b = self.b();
        b[start..start + len].fill(0);
        b[start..start + 4].copy_from_slice(&(suffix.len() as u32).to_le_bytes());
        b[start + 4..start + 8].copy_from_slice(&(value.len() as u32).to_le_bytes());
        let key_at = start + ENTRY_HEADER_LEN;
        b[key_at..key_at + suffix.len()].copy_from_slice(suffix);
        let value_at = key_at + round8(suffix.len());
        b[value_at..value_at + value.len()].copy_from_slice(value);
        self.set_u32(HEAP_AT, start as u32);
        start
    }

    /// Inserts an entry with whole key `key` at slot `n`, shifting the slots from `n` up. The key must lie within the
    /// fences and strictly between entries `n - 1` and `n`. How the log redoes an insert and undoes a delete.
    pub fn insert_at(&mut self, n: u32, key: &[u8], value: &[u8]) -> Result<(), NodeError> {
        let count = self.entry_count();
        if n > count {
            return Err(NodeError::Slot { slot: n, count });
        }
        self.check_entry(key, value)?;
        let inner = !self.is_leaf();
        let in_fences = self
            .low_fence()
            .is_none_or(|low| if inner { low < key } else { low <= key })
            && self.high_fence().is_none_or(|h| key < h);
        if !in_fences
            || (n > 0 && self.key(n - 1).as_slice() >= key)
            || (n < count && self.key(n).as_slice() <= key)
        {
            return Err(NodeError::Order { slot: n });
        }
        let suffix = &key[self.prefix_len()..];
        self.make_room(SLOT_LEN + entry_len(suffix.len(), value.len()))?;
        let off = self.place(suffix, value);
        let at = SLOTS_AT + n as usize * SLOT_LEN;
        let end = SLOTS_AT + count as usize * SLOT_LEN;
        self.b().copy_within(at..end, at + SLOT_LEN);
        self.set_u32(at, off as u32);
        self.set_u32(at + 4, key_head(suffix));
        self.set_u32(COUNT_AT, count + 1);
        Ok(())
    }

    /// Inserts an entry at its place in key order; `Err(Order)` if the key is already present.
    pub fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<u32, NodeError> {
        match self.search(key) {
            Ok(n) => Err(NodeError::Order { slot: n }),
            Err(n) => self.insert_at(n, key, value).map(|()| n),
        }
    }

    /// Removes entry `n`, shifting the slots after it down, and zeroes its bytes. How the log redoes a delete and
    /// undoes an insert.
    pub fn delete_at(&mut self, n: u32) -> Result<(), NodeError> {
        let count = self.entry_count();
        if n >= count {
            return Err(NodeError::Slot { slot: n, count });
        }
        if self.codec() != CODEC_NONE {
            return Err(NodeError::Compressed);
        }
        let off = self.slot(n).0;
        let b = self.bytes();
        let len = entry_len(u32_at(b, off) as usize, u32_at(b, off + 4) as usize);
        self.b()[off..off + len].fill(0);
        let at = SLOTS_AT + n as usize * SLOT_LEN;
        let end = SLOTS_AT + count as usize * SLOT_LEN;
        self.b().copy_within(at + SLOT_LEN..end, at);
        self.b()[end - SLOT_LEN..end].fill(0);
        self.set_u32(COUNT_AT, count - 1);
        if off == self.heap_start() {
            let next = (0..count - 1)
                .map(|m| self.slot(m).0)
                .min()
                .unwrap_or(self.fences_start());
            self.set_u32(HEAP_AT, next as u32);
        }
        Ok(())
    }

    /// Replaces entry `n`'s value, keeping its key. How the log redoes and undoes a replace.
    pub fn replace_value(&mut self, n: u32, value: &[u8]) -> Result<(), NodeError> {
        let count = self.entry_count();
        if n >= count {
            return Err(NodeError::Slot { slot: n, count });
        }
        let key = self.key(n);
        self.check_entry(&key, value)?;
        let suffix = self.suffix(n).to_vec();
        let old = entry_len(suffix.len(), self.value(n).len());
        let needed = entry_len(suffix.len(), value.len());
        let available = self.reclaimable() + old;
        if available < needed {
            return Err(NodeError::Full { needed, available });
        }
        let head = self.head(n);
        self.delete_at(n).expect("a live entry");
        // The slot was removed; put the entry back in exactly its place.
        self.make_room(SLOT_LEN + needed)
            .expect("room was checked above");
        let off = self.place(&suffix, value);
        let at = SLOTS_AT + n as usize * SLOT_LEN;
        let end = SLOTS_AT + (count - 1) as usize * SLOT_LEN;
        self.b().copy_within(at..end, at + SLOT_LEN);
        self.set_u32(at, off as u32);
        self.set_u32(at + 4, head);
        self.set_u32(COUNT_AT, count);
        Ok(())
    }

    /// Moves every entry to just below the fences, in slot order, so the free space is one run.
    pub fn compact(&mut self) {
        let count = self.entry_count();
        let entries: Vec<(Vec<u8>, Vec<u8>)> = (0..count)
            .map(|n| (self.suffix(n).to_vec(), self.value(n).to_vec()))
            .collect();
        let slots_end = SLOTS_AT + count as usize * SLOT_LEN;
        let fences = self.fences_start();
        self.b()[slots_end..fences].fill(0);
        self.set_u32(HEAP_AT, fences as u32);
        for (n, (suffix, value)) in entries.iter().enumerate() {
            let off = self.place(suffix, value);
            self.set_u32(SLOTS_AT + n * SLOT_LEN, off as u32);
        }
    }

    pub fn set_lsn(&mut self, lsn: u64) {
        set_lsn(self.b(), lsn);
    }

    /// Writes the page's checksum. Call it after the last change and before the page is written.
    pub fn seal(&mut self) {
        seal(self.b());
    }
}

/// Checks a whole key and value against a leaf kind's fixed parts, or as an inner entry of class `class`, read
/// from byte `base`. The log's decoder checks every logged entry with it.
pub fn check_value(
    kind: NodeKind,
    class: u8,
    key_len: usize,
    value: &[u8],
    base: u64,
) -> Result<(), FormatError> {
    match kind {
        NodeKind::Inner { .. } => {
            if value.len() != 8 {
                return Err(fail(
                    base,
                    0,
                    "child",
                    Problem::LengthMismatch {
                        stored: value.len() as u64,
                        computed: 8,
                    },
                ));
            }
            let raw = u64_at(value, 0);
            if PageId::from_raw(raw).is_none_or(|p| p.class() != class) {
                return Err(fail(base, 0, "child", Problem::NotAllowed { value: raw }));
            }
        }
        NodeKind::Leaf(k) => {
            if k == LeafKind::CoAccess && key_len != COORDINATE_LEN {
                return Err(fail(
                    base,
                    0,
                    "coordinate",
                    Problem::LengthMismatch {
                        stored: key_len as u64,
                        computed: COORDINATE_LEN as u64,
                    },
                ));
            }
            if value.len() < k.value_fixed() {
                return Err(fail(
                    base,
                    0,
                    "value length",
                    Problem::TooSmall {
                        value: value.len() as u64,
                        minimum: k.value_fixed() as u64,
                    },
                ));
            }
            if k == LeafKind::CoAccess {
                zero(value, 4, 8, base, "value reserved")?;
            }
            if k == LeafKind::Directory {
                if key_len != DIRECTORY_KEY_LEN {
                    return Err(fail(
                        base,
                        0,
                        "object ID",
                        Problem::LengthMismatch {
                            stored: key_len as u64,
                            computed: DIRECTORY_KEY_LEN as u64,
                        },
                    ));
                }
                if value.len() != DIRECTORY_VALUE_LEN {
                    return Err(fail(
                        base,
                        0,
                        "value length",
                        Problem::LengthMismatch {
                            stored: value.len() as u64,
                            computed: DIRECTORY_VALUE_LEN as u64,
                        },
                    ));
                }
                let kind = value[DIRECTORY_KIND_AT];
                if !(1..=MAX_OBJECT_KIND).contains(&kind) {
                    return Err(fail(
                        base,
                        DIRECTORY_KIND_AT,
                        "object kind",
                        Problem::NotAllowed { value: kind.into() },
                    ));
                }
                zero(
                    value,
                    DIRECTORY_KIND_AT + 1,
                    DIRECTORY_VALUE_LEN,
                    base,
                    "value reserved",
                )?;
            }
            if matches!(k, LeafKind::AdjacencyDelta | LeafKind::AdjacencyDirectory) {
                let want = k.key_len().expect("a fixed key length");
                if key_len != want {
                    return Err(fail(
                        base,
                        0,
                        "adjacency key",
                        Problem::LengthMismatch {
                            stored: key_len as u64,
                            computed: want as u64,
                        },
                    ));
                }
                if value.len() != ADJACENCY_VALUE_LEN {
                    return Err(fail(
                        base,
                        0,
                        "value length",
                        Problem::LengthMismatch {
                            stored: value.len() as u64,
                            computed: ADJACENCY_VALUE_LEN as u64,
                        },
                    ));
                }
                if k == LeafKind::AdjacencyDelta {
                    if !(1..=2).contains(&value[0]) {
                        return Err(fail(
                            base,
                            0,
                            "change",
                            Problem::NotAllowed {
                                value: value[0].into(),
                            },
                        ));
                    }
                    zero(value, 1, ADJACENCY_VALUE_LEN, base, "value reserved")?;
                } else if !adjacency_directory_value_ok(value) {
                    return Err(fail(
                        base,
                        0,
                        "CSR page",
                        Problem::NotAllowed {
                            value: u64_at(value, 0),
                        },
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Whether `a` and `b`, two bodies (bytes `72..page_len`) of `BTREE` page `id`, hold the same node: the same level,
/// kind, codec, flags, siblings, first child, fences and entries in the same order, whatever their byte layout. In-page
/// changes undone one by one give back a node's entries but not always its bytes (an insert may have compacted the
/// page), so undoing a rewrite compares nodes this way (wiki: "BTREE operations (DB 18)"). A body that is not a
/// valid node is the same as no other body.
pub fn same_node(id: PageId, a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    let len = id.size();
    if a.len() != len - HEADER_LEN || b.len() != len - HEADER_LEN {
        return false;
    }
    let page = |body: &[u8]| {
        let mut p = vec![0u8; len];
        p[HEADER_LEN..].copy_from_slice(body);
        check_body(&p, id, 0).ok().map(|()| p)
    };
    let (Some(a), Some(b)) = (page(a), page(b)) else {
        return false;
    };
    let (a, b) = (BtreePage::trusted(&a[..]), BtreePage::trusted(&b[..]));
    if a.codec() != b.codec() {
        return false;
    }
    if a.codec() == CODEC_LZ4 {
        // A compressed leaf: the same header, image length and entries after the deltas.
        return a.image_len() == b.image_len()
            && same_header(&a.decoded(), &b.decoded())
            && a.leaf_entries() == b.leaf_entries();
    }
    same_header(&a, &b) && a.entries().eq(b.entries())
}

/// Whether two uncompressed nodes have the same level, kind, flags, siblings, first child and fences.
fn same_header(a: &BtreePage<impl AsRef<[u8]>>, b: &BtreePage<impl AsRef<[u8]>>) -> bool {
    a.level() == b.level()
        && a.bytes()[KIND_AT] == b.bytes()[KIND_AT]
        && a.flags() == b.flags()
        && a.left() == b.left()
        && a.right() == b.right()
        && a.first_child() == b.first_child()
        && a.low_fence() == b.low_fence()
        && a.high_fence() == b.high_fence()
}

/// Checks the `BTREE` body of a page whose common header has passed. `page` is exactly the page.
fn check_body(page: &[u8], id: PageId, base: u64) -> Result<(), FormatError> {
    let len = page.len();
    let class = id.class();
    let level = page[LEVEL_AT];
    let kind_byte = page[KIND_AT];
    let kind = match (level, LeafKind::from_u8(kind_byte)) {
        (0, Some(k)) => NodeKind::Leaf(k),
        (1.., None) if kind_byte == 0 => NodeKind::Inner { level },
        _ => {
            return Err(fail(
                base,
                KIND_AT,
                "leaf kind",
                Problem::NotAllowed {
                    value: kind_byte.into(),
                },
            ));
        }
    };
    let codec = page[CODEC_AT];
    if codec == CODEC_LZ4 && level == 0 {
        return compressed::check(page, id, base);
    }
    if codec != CODEC_NONE {
        return Err(fail(
            base,
            CODEC_AT,
            "codec",
            Problem::NotAllowed {
                value: codec.into(),
            },
        ));
    }
    let flags = page[FLAGS_AT];
    if flags & !(LOW_INFINITE | HIGH_INFINITE) != 0 {
        return Err(fail(
            base,
            FLAGS_AT,
            "node flags",
            Problem::NonZeroReserved {
                value: (flags & !(LOW_INFINITE | HIGH_INFINITE)).into(),
            },
        ));
    }
    zero(page, IMAGE_AT, IMAGE_AT + 4, base, "image length")?;
    zero(page, IMAGE_AT + 4, SLOTS_AT, base, "reserved")?;
    for (at, field) in [(LEFT_AT, "left sibling"), (RIGHT_AT, "right sibling")] {
        let raw = u64_at(page, at);
        if raw != NO_PAGE && PageId::from_raw(raw).is_none_or(|p| p.class() != class || p == id) {
            return Err(fail(base, at, field, Problem::NotAllowed { value: raw }));
        }
    }
    let first = u64_at(page, FIRST_CHILD_AT);
    let first_ok = match kind {
        NodeKind::Leaf(_) => first == 0,
        NodeKind::Inner { .. } => {
            PageId::from_raw(first).is_some_and(|p| p.class() == class && p != id)
        }
    };
    if !first_ok {
        return Err(fail(
            base,
            FIRST_CHILD_AT,
            "first child",
            Problem::NotAllowed { value: first },
        ));
    }
    let l = u32_at(page, LOW_LEN_AT) as usize;
    let h = u32_at(page, HIGH_LEN_AT) as usize;
    for (bit, at, n, field) in [
        (LOW_INFINITE, LOW_LEN_AT, l, "low fence length"),
        (HIGH_INFINITE, HIGH_LEN_AT, h, "high fence length"),
    ] {
        if flags & bit != 0 && n != 0 {
            return Err(fail(
                base,
                at,
                field,
                Problem::NotAllowed { value: n as u64 },
            ));
        }
    }
    let fences = round8(l) as u64 + round8(h) as u64;
    if SLOTS_AT as u64 + fences > len as u64 {
        return Err(fail(
            base,
            LOW_LEN_AT,
            "low fence length",
            Problem::NotAllowed { value: l as u64 },
        ));
    }
    let high_at = len - round8(h);
    let low_at = high_at - round8(l);
    let low = (flags & LOW_INFINITE == 0).then(|| &page[low_at..low_at + l]);
    let high = (flags & HIGH_INFINITE == 0).then(|| &page[high_at..high_at + h]);
    zero(page, low_at + l, high_at, base, "padding")?;
    zero(page, high_at + h, len, base, "padding")?;
    let p = u32_at(page, PREFIX_AT) as usize;
    let expected_p = match (low, high) {
        (Some(lo), Some(hi)) => {
            if lo >= hi {
                return Err(fail(
                    base,
                    low_at,
                    "low fence",
                    Problem::NotAllowed { value: l as u64 },
                ));
            }
            common_prefix(lo, hi)
        }
        _ => 0,
    };
    if p != expected_p {
        return Err(fail(
            base,
            PREFIX_AT,
            "prefix length",
            Problem::LengthMismatch {
                stored: p as u64,
                computed: expected_p as u64,
            },
        ));
    }
    zero(
        page,
        COMPRESSED_AT,
        COMPRESSED_AT + 4,
        base,
        "compressed length",
    )?;
    zero(page, DELTAS_AT, DELTAS_AT + 4, base, "delta count")?;
    let c = u32_at(page, COUNT_AT) as usize;
    let t = u32_at(page, HEAP_AT) as usize;
    let slots_end = SLOTS_AT as u64 + c as u64 * SLOT_LEN as u64;
    if slots_end > low_at as u64 {
        return Err(fail(
            base,
            COUNT_AT,
            "entry count",
            Problem::NotAllowed { value: c as u64 },
        ));
    }
    let slots_end = slots_end as usize;
    if t < slots_end || t > low_at {
        return Err(fail(
            base,
            HEAP_AT,
            "heap start",
            Problem::NotAllowed { value: t as u64 },
        ));
    }
    let low_suffix = low.map(|lo| &lo[p..]);
    let high_suffix = high.map(|hi| &hi[p..]);
    // (start, end, slot) of every entry, and the previous entry's suffix for the order check.
    let mut spans = Vec::with_capacity(c);
    let mut prev: Option<&[u8]> = None;
    for n in 0..c {
        let at = SLOTS_AT + n * SLOT_LEN;
        let off = u32_at(page, at) as usize;
        if !off.is_multiple_of(8) {
            return Err(fail(
                base,
                at,
                "entry offset",
                Problem::NotMultipleOf8 { value: off as u64 },
            ));
        }
        if off < t || off + ENTRY_HEADER_LEN > low_at {
            return Err(fail(
                base,
                at,
                "entry offset",
                Problem::NotAllowed { value: off as u64 },
            ));
        }
        let k = u32_at(page, off) as usize;
        let v = u32_at(page, off + 4) as usize;
        let end = off as u64 + entry_len(k, v) as u64;
        if end > low_at as u64 {
            return Err(fail(
                base,
                off,
                "suffix length",
                Problem::NotAllowed { value: k as u64 },
            ));
        }
        let end = end as usize;
        let key_at = off + ENTRY_HEADER_LEN;
        let value_at = key_at + round8(k);
        let suffix = &page[key_at..key_at + k];
        zero(page, key_at + k, value_at, base, "padding")?;
        zero(page, value_at + v, end, base, "padding")?;
        if u32_at(page, at + 4) != key_head(suffix) {
            return Err(fail(
                base,
                at + 4,
                "key head",
                Problem::NotAllowed {
                    value: u32_at(page, at + 4).into(),
                },
            ));
        }
        let above_low = low_suffix.is_none_or(|lo| match kind {
            NodeKind::Leaf(_) => lo <= suffix,
            NodeKind::Inner { .. } => lo < suffix,
        });
        let below_high = high_suffix.is_none_or(|hi| suffix < hi);
        if !above_low || !below_high || prev.is_some_and(|pr| pr >= suffix) {
            return Err(fail(
                base,
                key_at,
                "key order",
                Problem::NotAllowed { value: n as u64 },
            ));
        }
        prev = Some(suffix);
        check_value(
            kind,
            class,
            p + k,
            &page[value_at..value_at + v],
            base + value_at as u64,
        )?;
        spans.push((off, end, n));
    }
    spans.sort_unstable();
    let mut covered = t;
    for &(off, end, n) in &spans {
        if off < covered {
            return Err(fail(
                base,
                SLOTS_AT + n * SLOT_LEN,
                "entry offset",
                Problem::NotAllowed { value: off as u64 },
            ));
        }
        zero(page, covered, off, base, "gap")?;
        covered = end;
    }
    zero(page, covered, low_at, base, "gap")?;
    zero(page, slots_end, t, base, "free space")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> PageId {
        PageId::new(12, 5).unwrap()
    }

    fn pid(i: u64) -> PageId {
        PageId::new(12, i).unwrap()
    }

    fn uid(n: u64) -> [u8; 8] {
        n.to_le_bytes()
    }

    fn leaf(low: Option<&[u8]>, high: Option<&[u8]>) -> BtreePage<Vec<u8>> {
        BtreePage::init(
            vec![0u8; 4096],
            id(),
            3,
            &NodeSpec {
                kind: NodeKind::Leaf(LeafKind::Secondary),
                low: low.map(<[u8]>::to_vec),
                high: high.map(<[u8]>::to_vec),
                left: Some(pid(4)),
                right: Some(pid(6)),
                first_child: None,
            },
        )
    }

    #[test]
    fn the_same_node_in_another_byte_layout_is_the_same_node() {
        let mut a = leaf(None, None);
        for n in 0..20u64 {
            a.insert(format!("key-{n:03}").as_bytes(), &uid(n)).unwrap();
        }
        a.delete_at(3).unwrap();
        let mut b = BtreePage::trusted(a.bytes().to_vec());
        b.compact();
        assert_ne!(a.body(), b.body());
        assert!(same_node(id(), a.body(), b.body()));
        b.delete_at(0).unwrap();
        assert!(!same_node(id(), a.body(), b.body()));
        let mut c = BtreePage::trusted(a.bytes().to_vec());
        c.set_right(None);
        assert!(!same_node(id(), a.body(), c.body()));
        assert!(!same_node(id(), a.body(), &vec![0xffu8; 4096 - HEADER_LEN]));
        assert!(!same_node(id(), a.body(), &[]));
    }

    fn reopen(mut p: BtreePage<Vec<u8>>) -> BtreePage<Vec<u8>> {
        p.seal();
        BtreePage::open(p.into_inner(), id(), 0).unwrap()
    }

    #[test]
    fn an_empty_root_leaf_reads_back() {
        let p = reopen(BtreePage::init(
            vec![0u8; 4096],
            id(),
            9,
            &NodeSpec::root_leaf(LeafKind::Primary),
        ));
        assert_eq!(p.header().lsn, 9);
        assert_eq!(p.kind(), NodeKind::Leaf(LeafKind::Primary));
        assert_eq!((p.entry_count(), p.left(), p.right()), (0, None, None));
        assert_eq!(
            (p.low_fence(), p.high_fence(), p.prefix()),
            (None, None, &[][..])
        );
        assert_eq!(p.free_space(), 4096 - SLOTS_AT);
        assert_eq!(p.search(b"anything"), Err(0));
    }

    #[test]
    fn fences_give_the_prefix_and_keys_store_only_their_suffix() {
        let mut p = leaf(Some(b"order:0100"), Some(b"order:0200"));
        assert_eq!(p.prefix(), b"order:0");
        for (k, u) in [
            (&b"order:0150"[..], 2),
            (b"order:0100", 1),
            (b"order:0199zz", 3),
        ] {
            p.insert(k, &uid(u)).unwrap();
        }
        let p = reopen(p);
        assert_eq!(p.suffix(0), b"100");
        assert_eq!(p.head(0), u32::from_be_bytes(*b"100\0"));
        let keys: Vec<_> = p.entries().map(|(k, v)| (k, v.to_vec())).collect();
        assert_eq!(
            keys,
            vec![
                (b"order:0100".to_vec(), uid(1).to_vec()),
                (b"order:0150".to_vec(), uid(2).to_vec()),
                (b"order:0199zz".to_vec(), uid(3).to_vec()),
            ]
        );
        assert_eq!(p.search(b"order:0150"), Ok(1));
        assert_eq!(p.search(b"order:0151"), Err(2));
        assert_eq!(p.search(b"order:00"), Err(0));
        assert_eq!(p.search(b"zzz"), Err(3));
        assert_eq!((p.left(), p.right()), (Some(pid(4)), Some(pid(6))));
        assert!(p.covers(b"order:0100") && !p.covers(b"order:0200"));
    }

    #[test]
    fn search_agrees_with_a_sorted_list_when_heads_tie() {
        let mut p = leaf(None, None);
        let mut keys: Vec<Vec<u8>> = vec![
            b"".to_vec(),
            b"ab".to_vec(),
            b"ab\0".to_vec(),
            b"ab\0\0".to_vec(),
            b"ab\0\0\0".to_vec(),
            b"abcd".to_vec(),
            b"abcda".to_vec(),
            b"abcdb".to_vec(),
            b"abce".to_vec(),
            vec![0xff; 9],
        ];
        for (i, k) in keys.iter().enumerate().rev() {
            p.insert(k, &uid(i as u64)).unwrap();
        }
        keys.sort();
        let p = reopen(p);
        for (i, k) in keys.iter().enumerate() {
            assert_eq!(p.search(k), Ok(i as u32), "{k:?}");
            assert_eq!(p.key(i as u32), *k);
        }
        assert_eq!(p.search(b"abcc"), Err(5));
        assert_eq!(p.search(b"abcda\0"), Err(7));
    }

    #[test]
    fn inserts_out_of_order_or_outside_the_fences_are_refused() {
        let mut p = leaf(Some(b"b"), Some(b"d"));
        p.insert(b"c", &uid(1)).unwrap();
        let before = p.bytes().to_vec();
        assert_eq!(p.insert(b"c", &uid(2)), Err(NodeError::Order { slot: 0 }));
        assert_eq!(p.insert(b"a", &uid(2)), Err(NodeError::Order { slot: 0 }));
        assert_eq!(p.insert(b"d", &uid(2)), Err(NodeError::Order { slot: 1 }));
        assert_eq!(
            p.insert_at(0, b"cc", &uid(2)),
            Err(NodeError::Order { slot: 0 })
        );
        assert_eq!(
            p.insert_at(3, b"bb", &uid(2)),
            Err(NodeError::Slot { slot: 3, count: 1 })
        );
        assert_eq!(p.insert(b"bb", &[1, 2]), Err(NodeError::Value { len: 2 }));
        assert_eq!(p.bytes(), &before[..]);
        p.insert(b"b", &uid(0)).unwrap();
        assert_eq!(p.entry_count(), 2);
    }

    #[test]
    fn deletes_and_replacements_keep_order_and_compaction_reuses_space() {
        let mut p = leaf(None, None);
        let value = [7u8; 100];
        let mut n = 0u32;
        while p.insert(format!("k{n:04}").as_bytes(), &value).is_ok() {
            n += 1;
        }
        // 8 + 8 (suffix) + 104 (value) + 8 (slot) = 128 bytes an entry.
        assert_eq!(n as usize, (4096 - SLOTS_AT) / 128);
        // Delete the odd keys, from the top so slot numbers below stay put.
        for s in (1..n).rev().filter(|s| s % 2 == 1) {
            p.delete_at(s).unwrap();
        }
        let big = [9u8; 300];
        p.insert(b"k0000x", &big).unwrap();
        let mut p = reopen(p);
        assert_eq!(p.value(p.search(b"k0000x").unwrap()), &big[..]);
        let s = p.search(b"k0001").unwrap_err();
        assert_eq!(p.key(s), b"k0002");
        p.replace_value(s, &[1u8; 200]).unwrap();
        let p = reopen(p);
        assert_eq!(p.value(s), &[1u8; 200][..]);
        assert_eq!(p.key(s), b"k0002");
        let mut p = p;
        assert!(matches!(
            p.insert(b"zz", &[0u8; 5000]),
            Err(NodeError::Full { .. })
        ));
    }

    #[test]
    fn inner_nodes_route_by_separator() {
        let spec = NodeSpec {
            kind: NodeKind::Inner { level: 1 },
            low: None,
            high: None,
            left: None,
            right: None,
            first_child: Some(pid(10)),
        };
        let mut p = BtreePage::init(vec![0u8; 4096], id(), 0, &spec);
        p.insert(b"m", &pid(11).raw().to_le_bytes()).unwrap();
        p.insert(b"t", &pid(12).raw().to_le_bytes()).unwrap();
        assert_eq!(
            p.insert(b"x", &PageId::new(13, 1).unwrap().raw().to_le_bytes()),
            Err(NodeError::Child {
                raw: PageId::new(13, 1).unwrap().raw()
            })
        );
        let p = reopen(p);
        assert_eq!(p.kind(), NodeKind::Inner { level: 1 });
        assert_eq!(p.child_for(b"a"), pid(10));
        assert_eq!(p.child_for(b"m"), pid(11));
        assert_eq!(p.child_for(b"s"), pid(11));
        assert_eq!(p.child_for(b"zz"), pid(12));
    }

    #[test]
    fn co_access_leaves_check_their_coordinate_and_value() {
        let mut p = BtreePage::init(
            vec![0u8; 4096],
            id(),
            0,
            &NodeSpec::root_leaf(LeafKind::CoAccess),
        );
        let mut value = vec![0u8; 24];
        value[..4].copy_from_slice(&7u32.to_le_bytes());
        value[8..16].copy_from_slice(&99u64.to_le_bytes());
        p.insert(&5u64.to_be_bytes(), &value).unwrap();
        assert_eq!(p.insert(b"short", &value), Err(NodeError::Key { len: 5 }));
        value[5] = 1;
        assert_eq!(
            p.insert(&6u64.to_be_bytes(), &value),
            Err(NodeError::Value { len: 24 })
        );
        reopen(p);
    }

    #[test]
    fn directory_leaves_check_their_object_id_and_value() {
        let mut p = BtreePage::init(
            vec![0u8; 4096],
            id(),
            0,
            &NodeSpec::root_leaf(LeafKind::Directory),
        );
        let mut value = vec![0u8; 16];
        value[..8].copy_from_slice(&pid(3).raw().to_le_bytes());
        value[8] = 2;
        p.insert(&5u64.to_be_bytes(), &value).unwrap();
        assert_eq!(p.insert(b"short", &value), Err(NodeError::Key { len: 5 }));
        for (at, v) in [(8, 0u8), (8, 8), (9, 1), (15, 1)] {
            let mut bad = value.clone();
            bad[at] = v;
            assert_eq!(
                p.insert(&6u64.to_be_bytes(), &bad),
                Err(NodeError::Value { len: 16 })
            );
        }
        let mut long = value.clone();
        long.push(0);
        assert_eq!(
            p.insert(&6u64.to_be_bytes(), &long),
            Err(NodeError::Value { len: 17 })
        );
        // Kind 4, a secondary index being built online (decision 124), passes the page check on read.
        let mut building = value.clone();
        building[8] = 4;
        p.insert(&7u64.to_be_bytes(), &building).unwrap();
        let p = reopen(p);
        assert_eq!(p.value(0), &value[..]);
        assert_eq!(p.value(1), &building[..]);
        let kind = NodeKind::Leaf(LeafKind::Directory);
        let err = |key_len, v: &[u8]| {
            let e = check_value(kind, 12, key_len, v, 100).unwrap_err();
            (e.offset, e.field)
        };
        assert_eq!(err(7, &value), (100, "object ID"));
        assert_eq!(err(8, &long), (100, "value length"));
        let mut bad = value.clone();
        bad[8] = 9;
        assert_eq!(err(8, &bad), (108, "object kind"));
        bad[8] = 1;
        bad[12] = 1;
        assert_eq!(err(8, &bad), (112, "value reserved"));
    }

    #[test]
    fn the_body_round_trips_through_set_body() {
        let mut a = leaf(Some(b"a"), Some(b"z"));
        a.insert(b"m", &uid(1)).unwrap();
        let mut b = leaf(Some(b"a"), Some(b"z"));
        b.set_body(a.body());
        assert_eq!(b.bytes(), a.bytes());
        let b = reopen(b);
        assert_eq!(b.key(0), b"m");
    }

    fn sealed(f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut p = leaf(Some(b"key:a"), Some(b"key:z"));
        p.insert(b"key:b", &uid(1)).unwrap();
        p.insert(b"key:c", &uid(2)).unwrap();
        let mut b = p.into_inner();
        f(&mut b);
        seal(&mut b);
        b
    }

    fn field(b: Vec<u8>) -> (u64, &'static str) {
        match BtreePage::open(b, id(), 0) {
            Err(PageError::Format { error, .. }) => (error.offset, error.field),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn adjacency_leaves_check_their_keys_and_values() {
        let mut p = BtreePage::init(
            vec![0u8; 4096],
            id(),
            0,
            &NodeSpec::root_leaf(LeafKind::AdjacencyDelta),
        );
        let key = [0u8; 24];
        p.insert(&key, &[1, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(
            p.insert(&[1u8; 16], &[1, 0, 0, 0, 0, 0, 0, 0]),
            Err(NodeError::Key { len: 16 })
        );
        for bad in [
            [0u8, 0, 0, 0, 0, 0, 0, 0],
            [3, 0, 0, 0, 0, 0, 0, 0],
            [2, 1, 0, 0, 0, 0, 0, 0],
        ] {
            assert_eq!(p.insert(&[2u8; 24], &bad), Err(NodeError::Value { len: 8 }));
        }
        assert!(
            check_value(
                NodeKind::Leaf(LeafKind::AdjacencyDelta),
                12,
                24,
                &[2, 0, 0, 0, 0, 0, 0, 0],
                0
            )
            .is_ok()
        );
        assert!(
            check_value(
                NodeKind::Leaf(LeafKind::AdjacencyDelta),
                12,
                24,
                &[9, 0, 0, 0, 0, 0, 0, 0],
                0
            )
            .is_err()
        );
        assert!(
            check_value(
                NodeKind::Leaf(LeafKind::AdjacencyDelta),
                12,
                23,
                &[1, 0, 0, 0, 0, 0, 0, 0],
                0
            )
            .is_err()
        );
        let mut d = BtreePage::init(
            vec![0u8; 4096],
            id(),
            0,
            &NodeSpec::root_leaf(LeafKind::AdjacencyDirectory),
        );
        d.insert(&[0u8; 16], &pid(3).raw().to_le_bytes()).unwrap();
        assert_eq!(
            d.insert(&[1u8; 16], &PageId::new(17, 1).unwrap().raw().to_le_bytes()),
            Err(NodeError::Value { len: 8 })
        );
        assert_eq!(
            d.insert(&[1u8; 16], &[0u8; 9]),
            Err(NodeError::Value { len: 9 })
        );
        assert!(
            check_value(
                NodeKind::Leaf(LeafKind::AdjacencyDirectory),
                12,
                16,
                &PageId::new(20, 1).unwrap().raw().to_le_bytes(),
                0
            )
            .is_err()
        );
    }

    #[test]
    fn every_btree_rule_is_checked_with_its_offset_and_field() {
        // Fences: high "key:z" at 4088, low "key:a" at 4080. Entries: "b" at 4056, "c" at 4032 (24 bytes each:
        // header 8, suffix "b" padded to 8, UID 8).
        assert!(BtreePage::open(sealed(|_| {}), id(), 0).is_ok());
        assert_eq!(field(sealed(|b| b[73] = 8)), (73, "leaf kind"));
        assert_eq!(field(sealed(|b| b[72] = 1)), (73, "leaf kind"));
        assert_eq!(field(sealed(|b| b[74] = 2)), (74, "codec"));
        assert_eq!(field(sealed(|b| b[75] = 4)), (75, "node flags"));
        assert_eq!(field(sealed(|b| b[130] = 1)), (130, "image length"));
        assert_eq!(field(sealed(|b| b[133] = 1)), (133, "reserved"));
        assert_eq!(
            field(sealed(
                |b| b[80..88].copy_from_slice(&id().raw().to_le_bytes())
            )),
            (80, "left sibling")
        );
        assert_eq!(
            field(sealed(
                |b| b[88..96].copy_from_slice(&(20u64 << 59).to_le_bytes())
            )),
            (88, "right sibling")
        );
        assert_eq!(field(sealed(|b| b[96] = 1)), (96, "first child"));
        assert_eq!(field(sealed(|b| b[75] = 1)), (104, "low fence length"));
        assert_eq!(field(sealed(|b| b[112] = 3)), (112, "prefix length"));
        assert_eq!(field(sealed(|b| b[4084] = b'z')), (4080, "low fence"));
        assert_eq!(field(sealed(|b| b[4094] = 1)), (4094, "padding"));
        assert_eq!(field(sealed(|b| b[120] = 1)), (120, "compressed length"));
        assert_eq!(field(sealed(|b| b[124] = 1)), (124, "delta count"));
        assert_eq!(field(sealed(|b| b[78] = 1)), (76, "entry count"));
        assert_eq!(
            field(sealed(
                |b| b[116..120].copy_from_slice(&100u32.to_le_bytes())
            )),
            (116, "heap start")
        );
        assert_eq!(
            field(sealed(
                |b| b[136..140].copy_from_slice(&4033u32.to_le_bytes())
            )),
            (136, "entry offset")
        );
        assert_eq!(field(sealed(|b| b[4032] = 200)), (4032, "suffix length"));
        assert_eq!(field(sealed(|b| b[140] ^= 1)), (140, "key head"));
        assert_eq!(field(sealed(|b| b[4041] = 1)), (4041, "padding"));
        // Swap the two slots: keys out of order.
        assert_eq!(
            field(sealed(|b| {
                let (s0, s1) = (b[136..144].to_vec(), b[144..152].to_vec());
                b[136..144].copy_from_slice(&s1);
                b[144..152].copy_from_slice(&s0);
            })),
            (4064, "key order")
        );
        // "c" becomes "{" (after "z"): outside the high fence.
        assert_eq!(
            field(sealed(|b| {
                b[4040] = b'{';
                b[148..152].copy_from_slice(&key_head(b"{").to_le_bytes());
            })),
            (4040, "key order")
        );
        assert_eq!(field(sealed(|b| b[2000] = 1)), (2000, "free space"));
        // Both slots name one entry: a duplicate key.
        assert_eq!(
            field(sealed(|b| {
                b[136..140].copy_from_slice(&4032u32.to_le_bytes());
                b[140..144].copy_from_slice(&key_head(b"c").to_le_bytes());
            })),
            (4040, "key order")
        );
    }

    #[test]
    fn overlapping_entries_and_dirty_gaps_are_refused() {
        // A leaf with infinite fences: entry "a" (24 bytes) at 4072 and entry "b" at 4048.
        let mut p = leaf(None, None);
        p.insert(b"a", &uid(1)).unwrap();
        p.insert(b"b", &uid(2)).unwrap();
        let mut b = p.into_inner();
        // Rewrite "b" as a 0-byte suffix with a 32-byte value starting at 4048: it runs into "a" at 4072.
        b[4048..4056].copy_from_slice(&[0, 0, 0, 0, 32, 0, 0, 0]);
        b[4056..4072].fill(0);
        b[144..152].copy_from_slice(&[0xd0, 0x0f, 0, 0, 0, 0, 0, 0]);
        // Slot 1 now holds the empty key, so slots must swap to stay in order.
        let (s0, s1) = (b[136..144].to_vec(), b[144..152].to_vec());
        b[136..144].copy_from_slice(&s1);
        b[144..152].copy_from_slice(&s0);
        let mut c = b.clone();
        seal(&mut c);
        assert_eq!(field(c), (144, "entry offset"));
        // A stray byte below the heap start but above the free space is a gap.
        let mut p = leaf(None, None);
        p.insert(b"a", &uid(1)).unwrap();
        p.insert(b"b", &uid(2)).unwrap();
        p.delete_at(0).unwrap();
        let mut b = p.into_inner();
        b[4080] = 1;
        seal(&mut b);
        assert_eq!(field(b), (4080, "gap"));
    }

    #[test]
    fn inner_values_are_checked() {
        let spec = NodeSpec {
            kind: NodeKind::Inner { level: 2 },
            low: None,
            high: None,
            left: None,
            right: None,
            first_child: Some(pid(1)),
        };
        let mut p = BtreePage::init(vec![0u8; 4096], id(), 0, &spec);
        p.insert(b"k", &pid(2).raw().to_le_bytes()).unwrap();
        let mut b = p.into_inner();
        // Entry at 4072: header 8, suffix "k" padded to 8, child at 4088.
        b[4095] = 0x80;
        seal(&mut b);
        assert_eq!(field(b), (4088, "child"));
        assert_eq!(
            check_value(NodeKind::Inner { level: 1 }, 12, 1, &[0; 4], 50)
                .unwrap_err()
                .offset,
            50
        );
    }
}
