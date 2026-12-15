//! The B+tree (DB 18): search, insert with splits, delete with merges, value replacement and checks, over the
//! page-access hook ([`Pages`], [`PagesMut`]).
//!
//! **Shape.** Nodes are `page-btree/1` pages of one size class. A leaf holds `low ≤ key < high`; an inner node holds
//! separators `low < key < high`, each with the child that holds keys from it up to the next separator, plus a first
//! child for keys below its first separator. Each child's fences are its parent's separators around it. Leaves are
//! linked both ways through their sibling fields, so a scan walks the leaf level; inner nodes have no siblings.
//!
//! **The root never moves.** The root's page ID is the tree's identity. A root split moves the root's entries into two
//! new children and makes the root an inner node one level up; a root left with one child takes that child's body
//! and frees it, so the tree's height falls.
//!
//! **Logging (DB 18 decision 68).** Every change is a logged `BTREE` or `ALLOC` change in the caller's transaction:
//! an insert, delete or replace in place where the node has room, and for a split or merge, one rewrite per node
//! changed, a format and rewrite per node created, and an `ALLOC` set or clear per page allocated or freed.
//!
//! **Locator (decision 84).** In a primary tree (leaf kind 2) each value starts with the row's UID, and the UID's
//! Locator entry is the page ID of the leaf that holds the row. Every insert in place and every rewrite of a primary
//! leaf, through [`Located`], sets the entries of the rows the leaf now holds, so splits, merges and redistributions
//! keep the Locator right in the same transaction. Deleting a row does not clear its entry: the table layer does.
//!
//! **Sizes (decisions 71 and 72).** An entry (slot, header, whole key and value, padded) may take at most
//! `(page_len − 136) / 6` bytes, rounded down to a multiple of 8, so a node holds its two fences and at least four
//! entries, and either half of a split fits. A node whose entries take less than a quarter of its capacity after a
//! delete is merged with an adjacent sibling under the same parent, or entries are redistributed when both do not
//! fit in one node.

use crate::writes::Write;
use std::ops::Bound;

use crossdb_buffer::PageRef;
use crossdb_page::btree::{CODEC_LZ4, Delta, SLOT_LEN, SLOTS_AT, common_prefix, entry_len};
use crossdb_page::{BtreePage, LeafKind, NodeKind, NodeSpec, PageId};
use crossdb_wal::BtreeOp;

use crate::alloc::{allocate, free};
use crate::bulk::stored_size;
use crate::error::AccessError;
use crate::locator::Locator;
use crate::pages::{Pages, PagesMut};
use crate::scan::Direction;
use crossdb_wal::{PageChange, PageOp};

/// A writer that, when `on`, keeps the Locator entries of a primary tree's rows on the leaf that holds them
/// (decision 84).
pub(crate) struct Located<'w, W> {
    inner: &'w mut W,
    on: bool,
}

impl<'w, W: PagesMut> Located<'w, W> {
    pub(crate) fn new(inner: &'w mut W, kind: LeafKind) -> Located<'w, W> {
        Located {
            inner,
            on: kind == LeafKind::Primary,
        }
    }

    /// Sets the Locator entry of each row in primary leaf `id` that does not already name it.
    fn locate_all(&mut self, id: PageId) -> Result<(), AccessError> {
        let Some(bytes) = self.inner.page(id)? else {
            return Ok(());
        };
        let c = Contents::of(bytes);
        let n = node(&c);
        if n.kind() != NodeKind::Leaf(LeafKind::Primary) {
            return Ok(());
        }
        let uids: Vec<u64> = (0..n.entry_count()).map(|s| uid_of(n.value(s))).collect();
        drop(c);
        for uid in uids {
            Locator::set(self.inner, uid, id.raw())?;
        }
        Ok(())
    }
}

/// The UID a primary leaf's value starts with.
fn uid_of(value: &[u8]) -> u64 {
    u64::from_le_bytes(
        value[..8]
            .try_into()
            .expect("a primary value starts with its UID"),
    )
}

impl<W: PagesMut> Pages for Located<'_, W> {
    fn page(&self, id: PageId) -> Result<Option<PageRef>, AccessError> {
        self.inner.page(id)
    }

    fn prefetch(&self, ids: &[PageId]) {
        self.inner.prefetch(ids);
    }

    fn stats(&self) -> Option<&crate::stats::BtreeStats> {
        self.inner.stats()
    }

    fn trace(&self) -> Option<&crate::trace::Trace> {
        self.inner.trace()
    }

    fn writes(&self) -> Option<&crate::writes::Writes> {
        self.inner.writes()
    }
}

impl<W: PagesMut> PagesMut for Located<'_, W> {
    fn committed(&self, id: PageId) -> Result<Option<PageRef>, AccessError> {
        self.inner.committed(id)
    }

    fn change(&mut self, change: PageChange) -> Result<u64, AccessError> {
        let page = change.page;
        let follow = match (&change.op, self.on) {
            (PageOp::Btree(BtreeOp::Insert { value, .. }), true) => Some(Some(uid_of(value))),
            (
                PageOp::Btree(BtreeOp::AppendDelta {
                    delta: Delta::Put { value, .. },
                }),
                true,
            ) => Some(Some(uid_of(value))),
            (PageOp::Btree(BtreeOp::Rewrite { .. }), true) => Some(None),
            _ => None,
        };
        let lsn = self.inner.change(change)?;
        match follow {
            // An insert in place or a put delta: the page is a leaf of this tree when it takes a value that starts
            // with a UID; an inner node's insert is a separator, whose value is a child page ID.
            Some(Some(uid)) => {
                let leaf = self
                    .inner
                    .page(page)?
                    .is_some_and(|b| node(&b).kind() == NodeKind::Leaf(LeafKind::Primary));
                if leaf {
                    Locator::set(self.inner, uid, page.raw())?;
                }
            }
            Some(None) => self.locate_all(page)?,
            None => {}
        }
        Ok(lsn)
    }
}

/// Notes on the view's read trace, if it has one, that a read reached leaf `leaf` (decision 153).
pub(crate) fn note_leaf<P: Pages>(p: &P, leaf: PageId) {
    if let Some(t) = p.trace() {
        t.leaf(leaf);
    }
}

/// A writer that notes no writes: for entries the engine moves rather than the transaction writes.
struct Unnoted<'a, W: ?Sized>(&'a mut W);

impl<W: PagesMut + ?Sized> Pages for Unnoted<'_, W> {
    fn page(&self, id: PageId) -> Result<Option<PageRef>, AccessError> {
        self.0.page(id)
    }

    fn prefetch(&self, ids: &[PageId]) {
        self.0.prefetch(ids);
    }

    fn stats(&self) -> Option<&crate::stats::BtreeStats> {
        self.0.stats()
    }

    fn trace(&self) -> Option<&crate::trace::Trace> {
        self.0.trace()
    }
}

impl<W: PagesMut + ?Sized> PagesMut for Unnoted<'_, W> {
    fn committed(&self, id: PageId) -> Result<Option<PageRef>, AccessError> {
        self.0.committed(id)
    }

    fn change(&mut self, change: PageChange) -> Result<u64, AccessError> {
        self.0.change(change)
    }
}

/// Notes on the view's write counts, if it has any, a write in leaf `leaf` of the tree with root `tree` (decision
/// 164).
fn note_write<P: Pages>(p: &P, tree: PageId, leaf: PageId, write: Write) {
    if let Some(w) = p.writes() {
        w.note(tree, leaf, write);
    }
}

/// The bytes leaf `id` can still take before it must split, for the forecasts' time to full (decision 38): an
/// uncompressed leaf's reclaimable space, or a compressed leaf's free delta area. `None` when the page is absent or
/// not a B+tree leaf (a freed or reused page).
pub fn leaf_room<P: Pages>(p: &P, id: PageId) -> Result<Option<usize>, AccessError> {
    let Some(bytes) = p.page(id)? else {
        return Ok(None);
    };
    if bytes[8..10] != (crossdb_page::PageType::Btree as u16).to_le_bytes() {
        return Ok(None);
    }
    let n = node(&bytes);
    if !matches!(n.kind(), NodeKind::Leaf(_)) {
        return Ok(None);
    }
    Ok(Some(if compressed(&bytes) {
        n.delta_free()
    } else {
        n.reclaimable()
    }))
}

/// What the scheduler needs to know about a leaf (decisions 171 to 173).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeafInfo {
    pub id: PageId,
    pub kind: LeafKind,
    pub compressed: bool,
    pub entries: u32,
    /// [`leaf_room`]'s bytes.
    pub room: usize,
    /// Bytes its change buffer (delta area) holds; 0 for an uncompressed leaf.
    pub deltas: usize,
    /// The mean bytes an entry takes, slot included, in the leaf's uncompressed form; 0 for an empty leaf.
    pub mean_entry: usize,
    /// The leaf's first key; `None` for an empty leaf.
    pub first_key: Option<Vec<u8>>,
    /// The next leaf to the right.
    pub right: Option<PageId>,
}

/// Leaf `id`'s [`LeafInfo`]; `None` when the page is absent or not a B+tree leaf.
pub fn leaf_info<P: Pages>(p: &P, id: PageId) -> Result<Option<LeafInfo>, AccessError> {
    let Some(room) = leaf_room(p, id)? else {
        return Ok(None);
    };
    let bytes = p.page(id)?.expect("leaf_room found it");
    let is_compressed = compressed(&bytes);
    let deltas = BtreePage::trusted(&bytes[..]).delta_used();
    let c = Contents::of(bytes);
    let n = node(&c);
    let NodeKind::Leaf(kind) = n.kind() else {
        return Ok(None);
    };
    let entries = n.entry_count();
    let mean_entry = if entries == 0 {
        0
    } else {
        (n.used() + entries as usize * SLOT_LEN) / entries as usize
    };
    Ok(Some(LeafInfo {
        id,
        kind,
        compressed: is_compressed,
        entries,
        room,
        deltas,
        mean_entry,
        first_key: (entries > 0).then(|| n.key(0)),
        right: n.right(),
    }))
}

/// One entry: its whole key and its value.
pub type Entry = (Vec<u8>, Vec<u8>);

/// The largest an entry may be in a node of size class `class`: slot, entry header, key and value, padded
/// (decision 72).
pub fn max_entry(class: u8) -> usize {
    (((1usize << class) - SLOTS_AT) / 6) & !7
}

/// The bytes an entry with this whole key and value takes in a node, slot included, before prefix truncation.
pub fn entry_size(key: &[u8], value: &[u8]) -> usize {
    SLOT_LEN + entry_len(key.len(), value.len())
}

/// A B+tree, named by its root page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Btree {
    root: PageId,
    kind: LeafKind,
}

/// One node on the way down: its page and its position in its parent (0 for the first child, `n + 1` for entry
/// `n`'s child; 0 for the root).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Step {
    pub(crate) id: PageId,
    pub(crate) pos: u32,
}

/// What [`Btree::check`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Shape {
    /// The number of levels: 1 for a root leaf.
    pub height: u32,
    pub leaves: u64,
    pub inner: u64,
    pub entries: u64,
}

fn node(bytes: &[u8]) -> BtreePage<&[u8]> {
    BtreePage::trusted(bytes)
}

/// A node's contents: an uncompressed node's page as read, or a compressed leaf decoded (its virtual node with its
/// deltas applied, decision 134). Readers that look at a leaf's fences or entries go through it; a decoded leaf is
/// never written.
pub(crate) enum Contents {
    Page(PageRef),
    Decoded(Vec<u8>),
}

impl Contents {
    pub(crate) fn of(bytes: PageRef) -> Contents {
        let p = BtreePage::trusted(&bytes[..]);
        if p.codec() == CODEC_LZ4 {
            let d = p.decoded().into_inner();
            drop(bytes);
            Contents::Decoded(d)
        } else {
            Contents::Page(bytes)
        }
    }
}

impl std::ops::Deref for Contents {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Contents::Page(b) => b,
            Contents::Decoded(v) => v,
        }
    }
}

/// Whether page bytes hold a compressed leaf.
fn compressed(bytes: &[u8]) -> bool {
    BtreePage::trusted(bytes).codec() == CODEC_LZ4
}

fn spec_of<B: AsRef<[u8]>>(p: &BtreePage<B>) -> NodeSpec {
    NodeSpec {
        kind: p.kind(),
        low: p.low_fence().map(<[u8]>::to_vec),
        high: p.high_fence().map(<[u8]>::to_vec),
        left: p.left(),
        right: p.right(),
        first_child: p.first_child(),
    }
}

fn entries_of<B: AsRef<[u8]>>(p: &BtreePage<B>) -> Vec<Entry> {
    p.entries().map(|(k, v)| (k, v.to_vec())).collect()
}

fn child_value(id: PageId) -> Vec<u8> {
    id.raw().to_le_bytes().to_vec()
}

fn child_of(value: &[u8], at: PageId) -> Result<PageId, AccessError> {
    value
        .try_into()
        .ok()
        .and_then(|b| PageId::from_raw(u64::from_le_bytes(b)))
        .ok_or_else(|| AccessError::corrupt(at, "an inner entry's child is not a page ID"))
}

/// The child at position `pos` of inner node `p`.
pub(crate) fn child_at<B: AsRef<[u8]>>(p: &BtreePage<B>, pos: u32) -> PageId {
    if pos == 0 {
        p.first_child().expect("an inner node has a first child")
    } else {
        p.child(pos - 1)
    }
}

/// The position of the child of inner node `p` that holds `key`.
fn position<B: AsRef<[u8]>>(p: &BtreePage<B>, key: &[u8]) -> u32 {
    match p.search(key) {
        Ok(n) => n + 1,
        Err(n) => n,
    }
}

/// The shortest prefix of `b` that sorts after `a` (suffix truncation): `a < s ≤ b`. Needs `a < b`.
pub fn shortest_separator(a: &[u8], b: &[u8]) -> Vec<u8> {
    debug_assert!(a < b);
    (1..=b.len())
        .map(|n| &b[..n])
        .find(|p| *p > a)
        .unwrap_or(b)
        .to_vec()
}

/// Where to split `entries` (at least 2): the first index at which the bytes before it reach half the total, kept
/// within `1..len`.
fn split_point(entries: &[Entry]) -> usize {
    let sizes: Vec<usize> = entries.iter().map(|(k, v)| entry_size(k, v)).collect();
    let total: usize = sizes.iter().sum();
    let mut acc = 0;
    let mut m = 0;
    while m < sizes.len() && acc * 2 < total {
        acc += sizes[m];
        m += 1;
    }
    m.clamp(1, entries.len() - 1)
}

/// The body (bytes `72..page_len`) of node `id` with this header and entries, or `None` when they do not fit.
pub(crate) fn build(id: PageId, spec: &NodeSpec, entries: &[Entry]) -> Option<Vec<u8>> {
    let mut p = BtreePage::init(vec![0u8; id.size()], id, 0, spec);
    for (n, (k, v)) in entries.iter().enumerate() {
        p.insert_at(n as u32, k, v).ok()?;
    }
    Some(p.body().to_vec())
}

/// Splits a compressed leaf's entries into as few uncompressed leaves as hold them (decision 136): the smallest
/// count `k` for which sharing them evenly by bytes gives `k` parts that each fit a node of `id`'s size with their
/// fences.
fn plain_chunks(id: PageId, spec: &NodeSpec, entries: Vec<Entry>) -> Vec<Vec<Entry>> {
    if build(id, spec, &entries).is_some() {
        return vec![entries];
    }
    let total: usize = entries.iter().map(|(k, v)| entry_size(k, v)).sum();
    for k in 2..=entries.len() {
        let mut parts: Vec<Vec<Entry>> = Vec::with_capacity(k);
        let mut cur = Vec::new();
        let mut acc = 0;
        for (n, e) in entries.iter().enumerate() {
            let size = entry_size(&e.0, &e.1);
            let left = entries.len() - n;
            let open = k - parts.len();
            // Close a part once it reaches its share, while enough entries remain for the parts after it.
            if !cur.is_empty()
                && open > 1
                && (acc + size) * k > total * (parts.len() + 1)
                && left >= open - 1
            {
                parts.push(std::mem::take(&mut cur));
            }
            acc += size;
            cur.push(e.clone());
        }
        parts.push(cur);
        let seps: Vec<Vec<u8>> = parts
            .windows(2)
            .map(|p| shortest_separator(&p[0].last().expect("not empty").0, &p[1][0].0))
            .collect();
        let all_fit = parts.iter().enumerate().all(|(i, part)| {
            let s = NodeSpec {
                low: if i == 0 {
                    spec.low.clone()
                } else {
                    Some(seps[i - 1].clone())
                },
                high: if i + 1 == parts.len() {
                    spec.high.clone()
                } else {
                    Some(seps[i].clone())
                },
                ..spec.clone()
            };
            build(id, &s, part).is_some()
        });
        if all_fit {
            return parts;
        }
    }
    unreachable!("one entry per node always fits (decision 72)")
}

/// Splits any chunk that does not fit a node of `id`'s size with the fences it gets between its neighbours, until
/// every chunk fits (one entry always does, decision 72).
fn fit_chunks(id: PageId, spec: &NodeSpec, mut chunks: Vec<Vec<Entry>>) -> Vec<Vec<Entry>> {
    loop {
        let k = chunks.len();
        let sep = |i: usize, chunks: &[Vec<Entry>]| {
            shortest_separator(&chunks[i].last().expect("not empty").0, &chunks[i + 1][0].0)
        };
        let bad = (0..k).find(|&i| {
            let s = NodeSpec {
                low: if i == 0 {
                    spec.low.clone()
                } else {
                    Some(sep(i - 1, &chunks))
                },
                high: if i + 1 == k {
                    spec.high.clone()
                } else {
                    Some(sep(i, &chunks))
                },
                ..spec.clone()
            };
            build(id, &s, &chunks[i]).is_none()
        });
        let Some(i) = bad else {
            return chunks;
        };
        let m = split_point(&chunks[i]);
        let right = chunks[i].split_off(m);
        chunks.insert(i + 1, right);
    }
}

/// What [`Btree::compress_leaves`] did: the run's leaves before and after. Equal when it left the run as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Compression {
    pub before: u32,
    pub after: u32,
}

/// Whether a node is under a quarter full (decision 71).
fn underfull<B: AsRef<[u8]>>(p: &BtreePage<B>) -> bool {
    (p.used() + p.entry_count() as usize * SLOT_LEN) * 4 < p.capacity()
}

/// Makes newly allocated page `id` a node with `spec` holding `entries`: formats it, then rewrites it to hold the
/// entries. The allocator never hands a transaction a page it freed itself (decision 78), so the format loses nothing
/// a rollback needs, whatever the page held before.
pub(crate) fn init_node<W: PagesMut>(
    w: &mut W,
    id: PageId,
    spec: &NodeSpec,
    entries: &[Entry],
) -> Result<(), AccessError> {
    let new = build(id, spec, entries)
        .ok_or_else(|| AccessError::corrupt(id, "a new node does not fit its page"))?;
    w.apply(id, 0, BtreeOp::Format { spec: spec.clone() })?;
    let old = build(id, spec, &[]).expect("an empty node fits");
    if old != new {
        w.apply(id, 0, BtreeOp::Rewrite { old, new })?;
    }
    Ok(())
}

impl Btree {
    /// Creates an empty tree: allocates a page of size class `class` (12 to 16, 4 to 64 KiB, decision 20) and formats
    /// it as a root leaf of `kind`.
    pub fn create<W: PagesMut>(w: &mut W, class: u8, kind: LeafKind) -> Result<Btree, AccessError> {
        if !(12..=16).contains(&class) {
            return Err(AccessError::Invalid {
                what: format!(
                    "a B+tree node is 4 KiB to 64 KiB: size class {class} is outside 12 to 16"
                ),
            });
        }
        let root = allocate(w, class)?;
        init_node(w, root, &NodeSpec::root_leaf(kind), &[])?;
        Ok(Btree { root, kind })
    }

    /// The tree whose root is `root`.
    pub fn open(root: PageId, kind: LeafKind) -> Btree {
        Btree { root, kind }
    }

    pub fn root(&self) -> PageId {
        self.root
    }

    pub fn kind(&self) -> LeafKind {
        self.kind
    }

    pub fn class(&self) -> u8 {
        self.root.class()
    }

    /// The bytes of a node's entries, slots included, that fill a node to `fill_percent`.
    pub fn fill_limit(&self, fill_percent: u8) -> usize {
        (self.root.size() - SLOTS_AT) * usize::from(fill_percent.min(100)) / 100
    }

    /// The largest entry this tree takes ([`max_entry`]).
    pub fn max_entry(&self) -> usize {
        max_entry(self.class())
    }

    fn read<P: Pages>(&self, p: &P, id: PageId) -> Result<PageRef, AccessError> {
        let bytes = p
            .page(id)?
            .ok_or_else(|| AccessError::corrupt(id, "the tree names a page that does not exist"))?;
        if bytes[8..10] != (crossdb_page::PageType::Btree as u16).to_le_bytes() {
            return Err(AccessError::corrupt(
                id,
                "the tree names a page that is not a BTREE page",
            ));
        }
        Ok(bytes)
    }

    fn check_size(&self, key: &[u8], value: &[u8]) -> Result<(), AccessError> {
        let len = entry_size(key, value);
        let max = self.max_entry();
        if len > max {
            return Err(AccessError::TooLarge { len, max });
        }
        Ok(())
    }

    /// The path from the root to the leaf that holds `key`.
    pub(crate) fn descend<P: Pages>(&self, p: &P, key: &[u8]) -> Result<Vec<Step>, AccessError> {
        let mut path = vec![Step {
            id: self.root,
            pos: 0,
        }];
        loop {
            let id = path.last().expect("not empty").id;
            let bytes = self.read(p, id)?;
            let n = node(&bytes);
            if n.is_leaf() {
                return Ok(path);
            }
            if path.len() > 64 {
                return Err(AccessError::corrupt(
                    id,
                    "the tree is deeper than 64 levels",
                ));
            }
            let pos = position(&n, key);
            path.push(Step {
                id: child_at(&n, pos),
                pos,
            });
        }
    }

    /// The leaf that holds `key`.
    pub(crate) fn leaf_for<P: Pages>(&self, p: &P, key: &[u8]) -> Result<PageId, AccessError> {
        Ok(self.descend(p, key)?.last().expect("not empty").id)
    }

    /// The first (`last == false`) or last leaf.
    pub(crate) fn edge_leaf<P: Pages>(&self, p: &P, last: bool) -> Result<PageId, AccessError> {
        let mut id = self.root;
        for _ in 0..=64 {
            let bytes = self.read(p, id)?;
            let n = node(&bytes);
            if n.is_leaf() {
                return Ok(id);
            }
            id = child_at(&n, if last { n.entry_count() } else { 0 });
        }
        Err(AccessError::corrupt(
            self.root,
            "the tree is deeper than 64 levels",
        ))
    }

    /// Counts `op` on this tree in the view's B+tree counters, if it has any (decision 128).
    pub(crate) fn count<P: Pages>(&self, p: &P, op: crate::stats::Op) {
        if let Some(s) = p.stats() {
            s.count(self.root, op);
        }
    }

    pub(crate) fn page<P: Pages>(&self, p: &P, id: PageId) -> Result<PageRef, AccessError> {
        self.read(p, id)
    }

    /// The value stored under `key`.
    pub fn get<P: Pages>(&self, p: &P, key: &[u8]) -> Result<Option<Vec<u8>>, AccessError> {
        self.count(p, crate::stats::Op::Lookup);
        let leaf = self.leaf_for(p, key)?;
        note_leaf(p, leaf);
        let c = Contents::of(self.read(p, leaf)?);
        let n = node(&c);
        Ok(n.search(key).ok().map(|s| n.value(s).to_vec()))
    }

    /// The entry of the row whose UID is `uid` in this primary tree, found through its Locator entry (decision 84):
    /// `None` when the Locator has no entry for `uid`, or the row it leads to is not in this tree. The leaf's row is
    /// confirmed by descending from this tree's root with its key, so a UID of another table finds nothing.
    pub fn get_by_uid<P: Pages>(&self, p: &P, uid: u64) -> Result<Option<Entry>, AccessError> {
        if self.kind != LeafKind::Primary {
            return Err(AccessError::Invalid {
                what: "only a primary tree finds rows by UID".into(),
            });
        }
        self.count(p, crate::stats::Op::Lookup);
        let Some(raw) = crate::locator::Locator::get(p, uid)? else {
            return Ok(None);
        };
        let Some(leaf) = PageId::from_raw(raw) else {
            return Ok(None);
        };
        if leaf.class() != self.class() {
            return Ok(None);
        }
        let Some(bytes) = p.page(leaf)? else {
            return Ok(None);
        };
        if bytes[8..10] != (crossdb_page::PageType::Btree as u16).to_le_bytes() {
            return Ok(None);
        }
        let c = Contents::of(bytes);
        let n = node(&c);
        if n.kind() != NodeKind::Leaf(LeafKind::Primary) {
            return Ok(None);
        }
        let Some((key, value)) = n
            .entries()
            .find(|(_, v)| v.len() >= 8 && uid_of(v) == uid)
            .map(|(k, v)| (k, v.to_vec()))
        else {
            return Ok(None);
        };
        drop(c);
        if self.leaf_for(p, &key)? != leaf {
            return Ok(None);
        }
        note_leaf(p, leaf);
        Ok(Some((key, value)))
    }

    /// Inserts `key` with `value`; refused with [`AccessError::Duplicate`] when the key is present.
    pub fn insert<W: PagesMut>(
        &self,
        w: &mut W,
        key: &[u8],
        value: &[u8],
    ) -> Result<(), AccessError> {
        self.check_size(key, value)?;
        self.count(w, crate::stats::Op::Insert);
        let w = &mut Located::new(w, self.kind);
        let (path, bytes) = loop {
            let path = self.descend(w, key)?;
            let leaf = path.last().expect("not empty").id;
            let bytes = self.read(w, leaf)?;
            if !compressed(&bytes) {
                break (path, bytes);
            }
            // A compressed leaf takes a put delta when it has room, and is expanded otherwise (decision 136).
            if node(&Contents::of(bytes)).search(key).is_ok() {
                return Err(AccessError::Duplicate { key: key.to_vec() });
            }
            let delta = Delta::Put {
                key: key.to_vec(),
                value: value.to_vec(),
            };
            if self.append_delta(w, leaf, delta)? {
                note_write(
                    w,
                    self.root,
                    leaf,
                    Write::Insert(entry_size(key, value) as u64),
                );
                return Ok(());
            }
            self.expand(w, &path)?;
        };
        let leaf = path.last().expect("not empty").id;
        let n = node(&bytes);
        let slot = match n.search(key) {
            Ok(_) => return Err(AccessError::Duplicate { key: key.to_vec() }),
            Err(s) => s,
        };
        note_write(
            w,
            self.root,
            leaf,
            Write::Insert(entry_size(key, value) as u64),
        );
        if n.needs(key.len(), value.len()) <= n.reclaimable() {
            drop(bytes);
            w.apply(
                leaf,
                slot,
                BtreeOp::Insert {
                    key: key.to_vec(),
                    value: value.to_vec(),
                },
            )?;
            return Ok(());
        }
        let spec = spec_of(&n);
        let mut entries = entries_of(&n);
        drop(bytes);
        entries.insert(slot as usize, (key.to_vec(), value.to_vec()));
        self.split(w, &path, path.len() - 1, spec, entries)
    }

    /// Replaces the value under `key` and returns the old one; `None` (and no change) when the key is absent.
    pub fn update<W: PagesMut>(
        &self,
        w: &mut W,
        key: &[u8],
        value: &[u8],
    ) -> Result<Option<Vec<u8>>, AccessError> {
        self.check_size(key, value)?;
        self.count(w, crate::stats::Op::Update);
        let w = &mut Located::new(w, self.kind);
        let (path, bytes) = loop {
            let path = self.descend(w, key)?;
            let leaf = path.last().expect("not empty").id;
            let bytes = self.read(w, leaf)?;
            if !compressed(&bytes) {
                break (path, bytes);
            }
            let c = Contents::of(bytes);
            let n = node(&c);
            let Ok(slot) = n.search(key) else {
                return Ok(None);
            };
            let old = n.value(slot).to_vec();
            drop(c);
            let delta = Delta::Put {
                key: key.to_vec(),
                value: value.to_vec(),
            };
            if self.append_delta(w, leaf, delta)? {
                note_write(
                    w,
                    self.root,
                    leaf,
                    Write::Update(value.len() as i64 - old.len() as i64),
                );
                return Ok(Some(old));
            }
            self.expand(w, &path)?;
        };
        let leaf = path.last().expect("not empty").id;
        let n = node(&bytes);
        let Ok(slot) = n.search(key) else {
            return Ok(None);
        };
        let old = n.value(slot).to_vec();
        note_write(
            w,
            self.root,
            leaf,
            Write::Update(value.len() as i64 - old.len() as i64),
        );
        let suffix = key.len() - n.prefix_len();
        let fits = n.reclaimable() + entry_len(suffix, old.len()) >= entry_len(suffix, value.len());
        let spec = spec_of(&n);
        let mut entries = entries_of(&n);
        drop(bytes);
        if fits {
            w.apply(
                leaf,
                slot,
                BtreeOp::Replace {
                    key: key.to_vec(),
                    old: old.clone(),
                    new: value.to_vec(),
                },
            )?;
        } else {
            entries[slot as usize].1 = value.to_vec();
            self.split(w, &path, path.len() - 1, spec, entries)?;
        }
        Ok(Some(old))
    }

    /// Deletes `key` and returns its value; `None` when it is absent.
    pub fn delete<W: PagesMut>(
        &self,
        w: &mut W,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, AccessError> {
        self.count(w, crate::stats::Op::Delete);
        let w = &mut Located::new(w, self.kind);
        let (path, bytes) = loop {
            let path = self.descend(w, key)?;
            let leaf = path.last().expect("not empty").id;
            let bytes = self.read(w, leaf)?;
            if !compressed(&bytes) {
                break (path, bytes);
            }
            // A compressed leaf takes a delete delta, unless it would lose its last entry: then it is expanded and
            // the delete frees it like an empty uncompressed leaf (decision 139). It never triggers a merge.
            let c = Contents::of(bytes);
            let n = node(&c);
            let Ok(slot) = n.search(key) else {
                return Ok(None);
            };
            let value = n.value(slot).to_vec();
            let last = n.entry_count() == 1;
            drop(c);
            if !last && self.append_delta(w, leaf, Delta::Delete { key: key.to_vec() })? {
                note_write(
                    w,
                    self.root,
                    leaf,
                    Write::Delete(entry_size(key, &value) as u64),
                );
                return Ok(Some(value));
            }
            self.expand(w, &path)?;
        };
        let leaf = path.last().expect("not empty").id;
        let n = node(&bytes);
        let Ok(slot) = n.search(key) else {
            return Ok(None);
        };
        let value = n.value(slot).to_vec();
        drop(bytes);
        note_write(
            w,
            self.root,
            leaf,
            Write::Delete(entry_size(key, &value) as u64),
        );
        w.apply(
            leaf,
            slot,
            BtreeOp::Delete {
                key: key.to_vec(),
                value: value.clone(),
            },
        )?;
        self.rebalance(w, &path, path.len() - 1)?;
        Ok(Some(value))
    }

    // Node writes.

    /// Makes existing node `id` hold `spec` and `entries`: one rewrite, or nothing when it already does.
    fn put<W: PagesMut>(
        &self,
        w: &mut W,
        id: PageId,
        spec: &NodeSpec,
        entries: &[Entry],
    ) -> Result<(), AccessError> {
        let new = build(id, spec, entries)
            .ok_or_else(|| AccessError::corrupt(id, "a rebuilt node does not fit its page"))?;
        let old = self.read(w, id)?;
        let old = node(&old).body().to_vec();
        if old != new {
            w.apply(id, 0, BtreeOp::Rewrite { old, new })?;
        }
        Ok(())
    }

    /// Makes newly allocated page `id` a node with `spec` holding `entries` (see [`init_node`]).
    fn create_node<W: PagesMut>(
        &self,
        w: &mut W,
        id: PageId,
        spec: &NodeSpec,
        entries: &[Entry],
    ) -> Result<(), AccessError> {
        init_node(w, id, spec, entries)
    }

    /// Sets leaf `id`'s left sibling.
    fn set_left<W: PagesMut>(
        &self,
        w: &mut W,
        id: PageId,
        left: Option<PageId>,
    ) -> Result<(), AccessError> {
        let bytes = self.read(w, id)?;
        let mut copy = bytes.to_vec();
        drop(bytes);
        let old = BtreePage::trusted(&copy[..]).body().to_vec();
        let mut p = BtreePage::trusted(&mut copy[..]);
        p.set_left(left);
        let new = p.body().to_vec();
        if old != new {
            w.apply(id, 0, BtreeOp::Rewrite { old, new })?;
        }
        Ok(())
    }

    // Splits.

    /// Splits node `path[depth]`, whose contents would be `spec` and `entries` (too many for one node), and inserts
    /// the separator into its parent.
    fn split<W: PagesMut>(
        &self,
        w: &mut W,
        path: &[Step],
        depth: usize,
        spec: NodeSpec,
        entries: Vec<Entry>,
    ) -> Result<(), AccessError> {
        let id = path[depth].id;
        self.count(w, crate::stats::Op::Split);
        if depth == 0
            && let Some(st) = w.stats()
        {
            st.root_split(self.root);
        }
        let class = id.class();
        let leaf = matches!(spec.kind, NodeKind::Leaf(_));
        if leaf {
            // An ordinary split, for the fallback count (DB 18 decision 184).
            note_write(w, self.root, id, Write::Split);
        }
        if entries.len() < 2 {
            return Err(AccessError::corrupt(
                id,
                "a node to split holds fewer than two entries",
            ));
        }
        let m = split_point(&entries);
        let (sep, right_first, left_e, right_e) = if leaf {
            let sep = shortest_separator(&entries[m - 1].0, &entries[m].0);
            (sep, None, entries[..m].to_vec(), entries[m..].to_vec())
        } else {
            let up = entries[m].0.clone();
            let child = child_of(&entries[m].1, id)?;
            (
                up,
                Some(child),
                entries[..m].to_vec(),
                entries[m + 1..].to_vec(),
            )
        };
        if depth == 0 {
            // The root keeps its page: its halves move to two new children.
            let l = allocate(w, class)?;
            let r = allocate(w, class)?;
            let lspec = NodeSpec {
                kind: spec.kind,
                low: spec.low.clone(),
                high: Some(sep.clone()),
                left: None,
                right: leaf.then_some(r),
                first_child: spec.first_child,
            };
            let rspec = NodeSpec {
                kind: spec.kind,
                low: Some(sep.clone()),
                high: spec.high.clone(),
                left: leaf.then_some(l),
                right: None,
                first_child: right_first,
            };
            self.create_node(w, l, &lspec, &left_e)?;
            self.create_node(w, r, &rspec, &right_e)?;
            let root = NodeSpec {
                kind: NodeKind::Inner {
                    level: spec.kind.level() + 1,
                },
                low: spec.low,
                high: spec.high,
                left: None,
                right: None,
                first_child: Some(l),
            };
            return self.put(w, id, &root, &[(sep, child_value(r))]);
        }
        let r = allocate(w, class)?;
        let lspec = NodeSpec {
            high: Some(sep.clone()),
            right: if leaf { Some(r) } else { None },
            ..spec.clone()
        };
        let rspec = NodeSpec {
            kind: spec.kind,
            low: Some(sep.clone()),
            high: spec.high.clone(),
            left: leaf.then_some(id),
            right: if leaf { spec.right } else { None },
            first_child: right_first,
        };
        self.put(w, id, &lspec, &left_e)?;
        self.create_node(w, r, &rspec, &right_e)?;
        if leaf && let Some(next) = spec.right {
            self.set_left(w, next, Some(r))?;
        }
        self.insert_separator(w, path, depth - 1, sep, r)
    }

    /// Inserts separator `sep` with child `child` into inner node `path[depth]`, splitting it if it is full.
    fn insert_separator<W: PagesMut>(
        &self,
        w: &mut W,
        path: &[Step],
        depth: usize,
        sep: Vec<u8>,
        child: PageId,
    ) -> Result<(), AccessError> {
        let id = path[depth].id;
        let bytes = self.read(w, id)?;
        let n = node(&bytes);
        let slot = match n.search(&sep) {
            Ok(_) => {
                return Err(AccessError::corrupt(
                    id,
                    "a separator is already in its parent",
                ));
            }
            Err(s) => s,
        };
        let value = child_value(child);
        if n.needs(sep.len(), value.len()) <= n.reclaimable() {
            drop(bytes);
            w.apply(id, slot, BtreeOp::Insert { key: sep, value })?;
            return Ok(());
        }
        let spec = spec_of(&n);
        let mut entries = entries_of(&n);
        drop(bytes);
        entries.insert(slot as usize, (sep, value));
        self.split(w, path, depth, spec, entries)
    }

    // Merges.

    /// After a delete from node `path[depth]`: merges it with a sibling or takes entries from one when it is under a
    /// quarter full, and lowers the root when it is left with one child.
    fn rebalance<W: PagesMut>(
        &self,
        w: &mut W,
        path: &[Step],
        depth: usize,
    ) -> Result<(), AccessError> {
        if depth == 0 {
            return self.collapse_root(w);
        }
        let id = path[depth].id;
        let bytes = self.read(w, id)?;
        // A compressed leaf never triggers a merge (decision 139).
        if compressed(&bytes) || !underfull(&node(&bytes)) {
            return Ok(());
        }
        let empty = node(&bytes).entry_count() == 0;
        drop(bytes);
        let parent_id = path[depth - 1].id;
        let pbytes = self.read(w, parent_id)?;
        let parent = node(&pbytes);
        if parent.entry_count() == 0 {
            return Ok(());
        }
        let pos = path[depth].pos;
        // The left neighbour first, then the right; a compressed neighbour is skipped (decision 139).
        let left = (pos > 0).then(|| (pos - 1, pos, child_at(&parent, pos - 1)));
        let right =
            (pos < parent.entry_count()).then(|| (pos, pos + 1, child_at(&parent, pos + 1)));
        drop(pbytes);
        let mut chosen = None;
        for (apos, bpos, partner) in [left, right].into_iter().flatten() {
            if !compressed(&self.read(w, partner)?) {
                chosen = Some((apos, bpos));
                break;
            }
        }
        let Some((apos, bpos)) = chosen else {
            if !empty {
                return Ok(());
            }
            let (apos, bpos, _) = left
                .or(right)
                .expect("a parent with entries has two children");
            return self.drop_empty_leaf(w, path, depth, apos, bpos);
        };
        let pbytes = self.read(w, parent_id)?;
        let parent = node(&pbytes);
        let (a, b) = (child_at(&parent, apos), child_at(&parent, bpos));
        let sep = parent.key(bpos - 1);
        drop(pbytes);
        let (ab, bb) = (self.read(w, a)?, self.read(w, b)?);
        let (an, bn) = (node(&ab), node(&bb));
        let (aspec, bspec) = (spec_of(&an), spec_of(&bn));
        let (a_e, b_e) = (entries_of(&an), entries_of(&bn));
        drop((ab, bb));
        let leaf = matches!(aspec.kind, NodeKind::Leaf(_));
        let mut combined = a_e;
        if !leaf {
            let first = bspec
                .first_child
                .ok_or_else(|| AccessError::corrupt(b, "an inner node without a first child"))?;
            combined.push((sep.clone(), child_value(first)));
        }
        combined.extend(b_e);
        let merged = NodeSpec {
            kind: aspec.kind,
            low: aspec.low.clone(),
            high: bspec.high.clone(),
            left: aspec.left,
            right: bspec.right,
            first_child: aspec.first_child,
        };
        if build(a, &merged, &combined).is_some() {
            self.put(w, a, &merged, &combined)?;
            if leaf && let Some(next) = bspec.right {
                self.set_left(w, next, Some(a))?;
            }
            free(w, b)?;
            self.count(w, crate::stats::Op::Merge);
            w.apply(
                parent_id,
                bpos - 1,
                BtreeOp::Delete {
                    key: sep,
                    value: child_value(b),
                },
            )?;
            return self.rebalance(w, path, depth - 1);
        }
        // Both do not fit in one node: share the entries between them.
        let m = split_point(&combined);
        let (new_sep, b_first, a_e, b_e) = if leaf {
            let s = shortest_separator(&combined[m - 1].0, &combined[m].0);
            (s, None, combined[..m].to_vec(), combined[m..].to_vec())
        } else {
            let up = combined[m].0.clone();
            let child = child_of(&combined[m].1, b)?;
            (
                up,
                Some(child),
                combined[..m].to_vec(),
                combined[m + 1..].to_vec(),
            )
        };
        let aspec2 = NodeSpec {
            high: Some(new_sep.clone()),
            ..aspec
        };
        let bspec2 = NodeSpec {
            low: Some(new_sep.clone()),
            first_child: b_first,
            ..bspec
        };
        self.put(w, a, &aspec2, &a_e)?;
        self.put(w, b, &bspec2, &b_e)?;
        // The parent's separator for `b` changes: delete the old one and insert the new one, which may split it.
        w.apply(
            parent_id,
            bpos - 1,
            BtreeOp::Delete {
                key: sep,
                value: child_value(b),
            },
        )?;
        self.insert_separator(w, path, depth - 1, new_sep, b)
    }

    /// While the root is an inner node with one child, gives the root that child's body and frees the child.
    fn collapse_root<W: PagesMut>(&self, w: &mut W) -> Result<(), AccessError> {
        loop {
            let bytes = self.read(w, self.root)?;
            let n = node(&bytes);
            if n.is_leaf() || n.entry_count() > 0 {
                return Ok(());
            }
            let child = n.first_child().expect("an inner node has a first child");
            let old = n.body().to_vec();
            drop(bytes);
            let cb = self.read(w, child)?;
            let new = node(&cb).body().to_vec();
            drop(cb);
            w.apply(self.root, 0, BtreeOp::Rewrite { old, new })?;
            free(w, child)?;
        }
    }

    // Compressed leaves (decisions 134 to 140).

    /// Appends `delta` to compressed leaf `leaf` when it has room: `false`, and no change, when it does not.
    fn append_delta<W: PagesMut>(
        &self,
        w: &mut W,
        leaf: PageId,
        delta: Delta,
    ) -> Result<bool, AccessError> {
        let bytes = self.read(w, leaf)?;
        let fits = delta.encode().len() <= node(&bytes).delta_free();
        drop(bytes);
        if fits {
            w.apply(leaf, 0, BtreeOp::AppendDelta { delta })?;
        }
        Ok(fits)
    }

    /// Turns compressed leaf `path.last()` back into uncompressed leaves (decision 136): as few as its entries need,
    /// sharing the entries evenly by bytes. The first keeps the page and the others are new pages whose separators go
    /// into the parent; a root leaf keeps its page as an inner node over new leaves.
    fn expand<W: PagesMut>(&self, w: &mut W, path: &[Step]) -> Result<usize, AccessError> {
        let depth = path.len() - 1;
        let id = path[depth].id;
        let c = Contents::of(self.read(w, id)?);
        let (spec, entries) = (spec_of(&node(&c)), entries_of(&node(&c)));
        drop(c);
        let chunks = plain_chunks(id, &spec, entries);
        let n = chunks.len();
        self.replace_leaf(w, path, spec, chunks)?;
        Ok(n)
    }

    /// Makes leaf `path.last()`, whose header is `spec`, into one uncompressed leaf per chunk (each non-empty and
    /// fitting a node with its fences), in order: the first keeps the page, the others are new pages whose separators
    /// go into the parent; a root leaf keeps its page as an inner node over new leaves.
    fn replace_leaf<W: PagesMut>(
        &self,
        w: &mut W,
        path: &[Step],
        spec: NodeSpec,
        chunks: Vec<Vec<Entry>>,
    ) -> Result<(), AccessError> {
        let depth = path.len() - 1;
        let id = path[depth].id;
        if chunks.len() == 1 {
            return self.put(w, id, &spec, &chunks[0]);
        }
        let seps: Vec<Vec<u8>> = chunks
            .windows(2)
            .map(|p| shortest_separator(&p[0].last().expect("not empty").0, &p[1][0].0))
            .collect();
        let class = id.class();
        let k = chunks.len();
        let leaf_spec =
            |i: usize, ids: &[PageId], left: Option<PageId>, right: Option<PageId>| NodeSpec {
                kind: spec.kind,
                low: if i == 0 {
                    spec.low.clone()
                } else {
                    Some(seps[i - 1].clone())
                },
                high: if i + 1 == k {
                    spec.high.clone()
                } else {
                    Some(seps[i].clone())
                },
                left: if i == 0 { left } else { Some(ids[i - 1]) },
                right: if i + 1 == k { right } else { Some(ids[i + 1]) },
                first_child: None,
            };
        if depth == 0 {
            let ids = (0..k)
                .map(|_| allocate(w, class))
                .collect::<Result<Vec<_>, _>>()?;
            for (i, chunk) in chunks.iter().enumerate() {
                self.create_node(w, ids[i], &leaf_spec(i, &ids, None, None), chunk)?;
            }
            let root = NodeSpec {
                kind: NodeKind::Inner { level: 1 },
                low: None,
                high: None,
                left: None,
                right: None,
                first_child: Some(ids[0]),
            };
            // The root starts with its first child only; the separators go in one at a time, so a root that
            // cannot route every new leaf splits as on an insert.
            self.put(w, id, &root, &[])?;
            return self.insert_separators(w, seps.into_iter().zip(ids[1..].iter().copied()));
        }
        let mut ids = vec![id];
        for _ in 1..k {
            ids.push(allocate(w, class)?);
        }
        for (i, chunk) in chunks.iter().enumerate() {
            let s = leaf_spec(i, &ids, spec.left, spec.right);
            if i == 0 {
                self.put(w, id, &s, chunk)?;
            } else {
                self.create_node(w, ids[i], &s, chunk)?;
            }
        }
        if let Some(next) = spec.right {
            self.set_left(w, next, Some(ids[k - 1]))?;
        }
        self.insert_separators(w, seps.into_iter().zip(ids[1..].iter().copied()))
    }

    /// Inserts each separator and its child into the parent that routes the separator, finding that parent afresh
    /// each time, since an insert may split it.
    fn insert_separators<W: PagesMut>(
        &self,
        w: &mut W,
        seps: impl IntoIterator<Item = (Vec<u8>, PageId)>,
    ) -> Result<(), AccessError> {
        for (sep, child) in seps {
            let path = self.descend(w, &sep)?;
            self.insert_separator(w, &path, path.len() - 2, sep, child)?;
        }
        Ok(())
    }

    /// Frees empty leaf `path[depth]` whose only neighbours under its parent are compressed (decision 140): the pair
    /// at positions `apos` and `bpos` becomes one compressed leaf on `a`'s page, holding the compressed neighbour's
    /// entries (its deltas folded in) with the pair's outer fences. When that no longer fits, the neighbour is expanded
    /// and the empty leaf rebalanced again.
    fn drop_empty_leaf<W: PagesMut>(
        &self,
        w: &mut W,
        path: &[Step],
        depth: usize,
        apos: u32,
        bpos: u32,
    ) -> Result<(), AccessError> {
        let parent_id = path[depth - 1].id;
        let pbytes = self.read(w, parent_id)?;
        let parent = node(&pbytes);
        let (a, b) = (child_at(&parent, apos), child_at(&parent, bpos));
        let sep = parent.key(bpos - 1);
        drop(pbytes);
        let (ac, bc) = (
            Contents::of(self.read(w, a)?),
            Contents::of(self.read(w, b)?),
        );
        let (aspec, bspec) = (spec_of(&node(&ac)), spec_of(&node(&bc)));
        let mut combined = entries_of(&node(&ac));
        combined.extend(entries_of(&node(&bc)));
        drop((ac, bc));
        let merged = NodeSpec {
            low: aspec.low.clone(),
            high: bspec.high.clone(),
            left: aspec.left,
            right: bspec.right,
            ..aspec.clone()
        };
        let Some(page) =
            crossdb_page::btree::build_compressed(a, 0, &merged, &combined, a.size() / 8)
        else {
            let empty = &path[depth];
            let empty_low = if empty.id == a { aspec.low } else { bspec.low };
            let partner = self.descend(w, &combined[0].0)?;
            self.expand(w, &partner)?;
            let again = self.descend(w, &empty_low.unwrap_or_default())?;
            return self.rebalance(w, &again, again.len() - 1);
        };
        let old = node(&self.read(w, a)?).body().to_vec();
        w.apply(
            a,
            0,
            BtreeOp::Rewrite {
                old,
                new: page.body().to_vec(),
            },
        )?;
        if let Some(next) = bspec.right {
            self.set_left(w, next, Some(a))?;
        }
        free(w, b)?;
        self.count(w, crate::stats::Op::Merge);
        w.apply(
            parent_id,
            bpos - 1,
            BtreeOp::Delete {
                key: sep,
                value: child_value(b),
            },
        )?;
        self.rebalance(w, path, depth - 1)
    }

    /// Compresses the run of up to `max` adjacent uncompressed leaves under one parent that starts at the leaf
    /// holding `key` (decisions 137 and 138): their entries are packed greedily, left to right, into compressed leaves
    /// with 1/8 of each page kept free for deltas, and the run is replaced only when that takes fewer pages. The
    /// compressed leaves reuse the run's first pages; the rest are freed. Until the scheduler (decision 39) exists,
    /// callers choose the runs.
    pub fn compress_leaves<W: PagesMut>(
        &self,
        w: &mut W,
        key: &[u8],
        max: usize,
    ) -> Result<Compression, AccessError> {
        let w = &mut Located::new(w, self.kind);
        let path = self.descend(w, key)?;
        let unchanged = |leaves| Compression {
            before: leaves,
            after: leaves,
        };
        if path.len() < 2 {
            return Ok(unchanged(1));
        }
        let depth = path.len() - 1;
        let parent_id = path[depth - 1].id;
        let pos = path[depth].pos;
        let pbytes = self.read(w, parent_id)?;
        let parent = node(&pbytes);
        let last_pos = parent
            .entry_count()
            .min(pos.saturating_add(max.max(1) as u32 - 1));
        let candidates: Vec<PageId> = (pos..=last_pos).map(|q| child_at(&parent, q)).collect();
        drop(pbytes);
        // The run: the leaves from the first, while they are uncompressed.
        let mut run = Vec::new();
        let mut all: Vec<Entry> = Vec::new();
        let (mut low, mut high, mut left, mut right) = (None, None, None, None);
        for id in candidates {
            let bytes = self.read(w, id)?;
            if compressed(&bytes) {
                break;
            }
            let n = node(&bytes);
            if run.is_empty() {
                low = n.low_fence().map(<[u8]>::to_vec);
                left = n.left();
            }
            high = n.high_fence().map(<[u8]>::to_vec);
            right = n.right();
            all.extend(entries_of(&n));
            run.push(id);
        }
        let before = run.len() as u32;
        if run.len() < 2 {
            return Ok(unchanged(before));
        }
        let reserve = run[0].size() / 8;
        let kind = NodeKind::Leaf(self.kind);
        let sep_at = |i: usize| shortest_separator(&all[i - 1].0, &all[i].0);
        let spec_for = |i: usize, j: usize| NodeSpec {
            kind,
            low: if i == 0 { low.clone() } else { Some(sep_at(i)) },
            high: if j == all.len() {
                high.clone()
            } else {
                Some(sep_at(j))
            },
            left: None,
            right: None,
            first_child: None,
        };
        let fits = |i: usize, j: usize| {
            crossdb_page::btree::build_compressed(run[0], 0, &spec_for(i, j), &all[i..j], reserve)
                .is_some()
        };
        // Greedy packing: each compressed leaf takes as many entries as fit (the largest `j`, by doubling then
        // halving).
        let mut ranges = Vec::new();
        let mut i = 0;
        while i < all.len() {
            if !fits(i, i + 1) {
                return Ok(unchanged(before));
            }
            let (mut lo, mut hi, mut step) = (i + 1, all.len() + 1, 1);
            while lo + step < hi {
                let t = (lo + step).min(all.len());
                if fits(i, t) {
                    lo = t;
                    step *= 2;
                    if t == all.len() {
                        break;
                    }
                } else {
                    hi = t;
                    break;
                }
            }
            while hi - lo > 1 {
                let mid = lo + (hi - lo) / 2;
                if fits(i, mid) {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            ranges.push((i, lo));
            i = lo;
        }
        if ranges.len() >= run.len() {
            return Ok(unchanged(before));
        }
        let k = ranges.len();
        let ids = &run[..k];
        for (n, &(i, j)) in ranges.iter().enumerate() {
            let spec = NodeSpec {
                left: if n == 0 { left } else { Some(ids[n - 1]) },
                right: if n + 1 == k { right } else { Some(ids[n + 1]) },
                ..spec_for(i, j)
            };
            let page = crossdb_page::btree::build_compressed(ids[n], 0, &spec, &all[i..j], reserve)
                .expect("the packing checked it fits");
            let old = node(&self.read(w, ids[n])?).body().to_vec();
            w.apply(
                ids[n],
                0,
                BtreeOp::Rewrite {
                    old,
                    new: page.body().to_vec(),
                },
            )?;
        }
        if let Some(next) = right {
            self.set_left(w, next, Some(ids[k - 1]))?;
        }
        // The parent's separators for the run's second to last leaves go; the new leaves' come in.
        let pbytes = self.read(w, parent_id)?;
        let parent = node(&pbytes);
        let old_seps: Vec<(u32, Entry)> = (pos..pos + before - 1)
            .map(|s| (s, (parent.key(s), parent.value(s).to_vec())))
            .collect();
        drop(pbytes);
        for (slot, (key, value)) in old_seps.into_iter().rev() {
            w.apply(parent_id, slot, BtreeOp::Delete { key, value })?;
        }
        for id in &run[k..] {
            free(w, *id)?;
        }
        let new_seps: Vec<(Vec<u8>, PageId)> = ranges[1..]
            .iter()
            .zip(&ids[1..])
            .map(|(&(i, _), id)| (sep_at(i), *id))
            .collect();
        self.insert_separators(w, new_seps)?;
        let path = self.descend(w, key)?;
        self.rebalance(w, &path, path.len() - 2)?;
        Ok(Compression {
            before,
            after: k as u32,
        })
    }

    // Scheduler jobs (decisions 168 and 172).

    /// Up to `max` leaves from the one holding `key` (the first leaf for `None`), left to right, for the cold-leaf
    /// sweep (decision 173), and the first key of the leaf after them: where the next step resumes, `None` at the
    /// tree's end.
    pub fn leaves_from<P: Pages>(
        &self,
        p: &P,
        key: Option<&[u8]>,
        max: usize,
    ) -> Result<(Vec<LeafInfo>, Option<Vec<u8>>), AccessError> {
        let mut next = Some(match key {
            Some(k) => self.leaf_for(p, k)?,
            None => self.edge_leaf(p, false)?,
        });
        let mut out = Vec::new();
        while let Some(id) = next {
            let info = leaf_info(p, id)?.ok_or_else(|| {
                AccessError::corrupt(id, "a leaf's right link names a page that is not a leaf")
            })?;
            if out.len() >= max.max(1) {
                // The resume key: this leaf's first key, or, for an empty leaf, the next non-empty one's.
                if let Some(k) = info.first_key {
                    return Ok((out, Some(k)));
                }
                next = info.right;
                continue;
            }
            next = info.right;
            out.push(info);
        }
        Ok((out, None))
    }

    /// The path to leaf `leaf` of this tree, found by its first key; `None` when the page is no longer a non-empty
    /// leaf of this tree (freed, merged away or reused since it was forecast).
    fn path_to_leaf<P: Pages>(
        &self,
        p: &P,
        leaf: PageId,
    ) -> Result<Option<Vec<Step>>, AccessError> {
        let Some(bytes) = p.page(leaf)? else {
            return Ok(None);
        };
        if bytes[8..10] != (crossdb_page::PageType::Btree as u16).to_le_bytes() {
            return Ok(None);
        }
        let c = Contents::of(bytes);
        let n = node(&c);
        if n.kind() != NodeKind::Leaf(self.kind) || n.entry_count() == 0 {
            return Ok(None);
        }
        let first = n.key(0);
        drop(c);
        let path = self.descend(p, &first)?;
        Ok((path.last().map(|s| s.id) == Some(leaf)).then_some(path))
    }

    /// Splits uncompressed leaf `leaf` at its byte midpoint ahead of the inserts forecast to fill it (decision 172),
    /// as an insert's split would. `false` (and no change) when the leaf is no longer this tree's, is compressed, or
    /// holds fewer than two entries.
    pub fn presplit<W: PagesMut>(&self, w: &mut W, leaf: PageId) -> Result<bool, AccessError> {
        let w = &mut Located::new(w, self.kind);
        let Some(path) = self.path_to_leaf(w, leaf)? else {
            return Ok(false);
        };
        let bytes = self.read(w, leaf)?;
        if compressed(&bytes) {
            return Ok(false);
        }
        let n = node(&bytes);
        if n.entry_count() < 2 {
            return Ok(false);
        }
        let (spec, entries) = (spec_of(&n), entries_of(&n));
        drop(bytes);
        self.split(w, &path, path.len() - 1, spec, entries)?;
        Ok(true)
    }

    /// Merges compressed leaf `leaf`'s change buffer (decision 42): its entries with the deltas applied are compressed
    /// again into the same page, with 1/8 of it kept free for new deltas, or, when they no longer fit one compressed
    /// leaf, the leaf is expanded and the leaves that makes are compressed again as a run. `false` (and no change)
    /// when the leaf is no longer this tree's or is not compressed.
    pub fn merge_deltas<W: PagesMut>(&self, w: &mut W, leaf: PageId) -> Result<bool, AccessError> {
        let w = &mut Located::new(w, self.kind);
        let Some(path) = self.path_to_leaf(w, leaf)? else {
            return Ok(false);
        };
        let bytes = self.read(w, leaf)?;
        if !compressed(&bytes) {
            return Ok(false);
        }
        let old = node(&bytes).body().to_vec();
        let c = Contents::of(bytes);
        let (spec, entries) = (spec_of(&node(&c)), entries_of(&node(&c)));
        drop(c);
        match crossdb_page::btree::build_compressed(leaf, 0, &spec, &entries, leaf.size() / 8) {
            Some(page) => {
                w.apply(
                    leaf,
                    0,
                    BtreeOp::Rewrite {
                        old,
                        new: page.body().to_vec(),
                    },
                )?;
            }
            None => {
                let first = entries
                    .first()
                    .map(|e| e.0.clone())
                    .expect("a leaf of this tree is not empty");
                let n = self.expand(w, &path)?;
                self.compress_leaves(w, &first, n)?;
            }
        }
        Ok(true)
    }

    /// Merges uncompressed leaf `leaf` with its right sibling under the same parent into `leaf`, freeing the sibling:
    /// the inverse of [`Btree::presplit`] (decision 177). A parent left with one child collapses as a delete's merge
    /// would. `false` (and no change) when the leaf is no longer this tree's, it or its sibling is compressed, it has
    /// no right sibling under its parent, or the two no longer fit one node.
    pub fn merge_with_right<W: PagesMut>(
        &self,
        w: &mut W,
        leaf: PageId,
    ) -> Result<bool, AccessError> {
        let w = &mut Located::new(w, self.kind);
        let Some(path) = self.path_to_leaf(w, leaf)? else {
            return Ok(false);
        };
        let depth = path.len() - 1;
        if depth == 0 {
            return Ok(false);
        }
        let parent_id = path[depth - 1].id;
        let apos = path[depth].pos;
        let pbytes = self.read(w, parent_id)?;
        let parent = node(&pbytes);
        if apos >= parent.entry_count() {
            return Ok(false);
        }
        let bpos = apos + 1;
        let b = child_at(&parent, bpos);
        let sep = parent.key(bpos - 1);
        drop(pbytes);
        let (ab, bb) = (self.read(w, leaf)?, self.read(w, b)?);
        if compressed(&ab) || compressed(&bb) {
            return Ok(false);
        }
        let (an, bn) = (node(&ab), node(&bb));
        let (aspec, bspec) = (spec_of(&an), spec_of(&bn));
        let mut combined = entries_of(&an);
        combined.extend(entries_of(&bn));
        drop((ab, bb));
        let merged = NodeSpec {
            low: aspec.low.clone(),
            high: bspec.high.clone(),
            right: bspec.right,
            ..aspec
        };
        if build(leaf, &merged, &combined).is_none() {
            return Ok(false);
        }
        self.put(w, leaf, &merged, &combined)?;
        if let Some(next) = bspec.right {
            self.set_left(w, next, Some(leaf))?;
        }
        free(w, b)?;
        self.count(w, crate::stats::Op::Merge);
        w.apply(
            parent_id,
            bpos - 1,
            BtreeOp::Delete {
                key: sep,
                value: child_value(b),
            },
        )?;
        self.rebalance(w, &path, depth - 1)?;
        Ok(true)
    }

    /// Expands compressed leaf `leaf` into uncompressed leaves (decision 136): the inverse of a compression (decision
    /// 177). Returns how many leaves it became; 0 (and no change) when the leaf is no longer this tree's or is not
    /// compressed.
    pub fn expand_leaf<W: PagesMut>(&self, w: &mut W, leaf: PageId) -> Result<usize, AccessError> {
        let w = &mut Located::new(w, self.kind);
        let Some(path) = self.path_to_leaf(w, leaf)? else {
            return Ok(0);
        };
        if !compressed(&self.read(w, leaf)?) {
            return Ok(0);
        }
        self.expand(w, &path)
    }

    // Re-placement (decision 159).

    /// Replaces the entries in `[lo, hi)` (`hi` of `None` is the end of the key space) with `entries`, which are in
    /// strictly increasing key order inside the range: the old entries are deleted, then the new ones are loaded into
    /// fresh leaves at each leaf that now holds part of the range, packed in order to `fill_percent` of a node (10 to
    /// 100), with their separators inserted into the parent (decision 159). A new leaf starts at the range's first
    /// entry in each such leaf, after its last, and at each index in `breaks` (the bisection's parts), so a leaf's own
    /// entries outside the range keep leaves of their own and each part starts a leaf. Returns the old entries.
    pub fn replace_range<W: PagesMut>(
        &self,
        w: &mut W,
        lo: &[u8],
        hi: Option<&[u8]>,
        entries: &[Entry],
        breaks: &[usize],
        fill_percent: u8,
    ) -> Result<Vec<Entry>, AccessError> {
        if !(10..=100).contains(&fill_percent) {
            return Err(AccessError::Invalid {
                what: format!("a fill factor is 10 to 100 percent, not {fill_percent}"),
            });
        }
        let inside = |k: &[u8]| k >= lo && hi.is_none_or(|h| k < h);
        if entries.windows(2).any(|p| p[0].0 >= p[1].0) || entries.iter().any(|(k, _)| !inside(k)) {
            return Err(AccessError::Invalid {
                what: "replacement entries must be strictly increasing and inside their range"
                    .into(),
            });
        }
        if breaks.iter().any(|&b| b > entries.len()) {
            return Err(AccessError::Invalid {
                what: "a replacement's leaf break is past its entries".into(),
            });
        }
        for (k, v) in entries {
            self.check_size(k, v)?;
        }
        let w = &mut Located::new(w, self.kind);
        let old = self
            .scan(
                &*w,
                Bound::Included(lo),
                hi.map_or(Bound::Unbounded, Bound::Excluded),
                Direction::Forward,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        // The engine moves these entries; they are not writes the forecasts should count (decision 164).
        for (k, _) in &old {
            self.delete(&mut Unnoted(&mut *w), k)?;
        }
        if entries.is_empty() {
            return Ok(old);
        }
        // The leaves left in the range after the deletes each take the entries inside their fences: the leaf that
        // holds the range's start need not reach its end, when a leaf inside the range kept entries of its own.
        let mut at = 0;
        while at < entries.len() {
            let first = entries[at].0.as_slice();
            let path = loop {
                let path = self.descend(w, first)?;
                let leaf = path.last().expect("not empty").id;
                if !compressed(&self.read(w, leaf)?) {
                    break path;
                }
                self.expand(w, &path)?;
            };
            let id = path.last().expect("not empty").id;
            let bytes = self.read(w, id)?;
            let n = node(&bytes);
            let spec = spec_of(&n);
            let here = entries_of(&n);
            drop(bytes);
            let end = match &spec.high {
                Some(h) => at + entries[at..].partition_point(|(k, _)| k < h),
                None => entries.len(),
            };
            let group = &entries[at..end];
            let split = here.partition_point(|(k, _)| k.as_slice() < first);
            let mut all = here[..split].to_vec();
            all.extend(group.iter().cloned());
            all.extend(here[split..].iter().cloned());
            // A new leaf starts where the range's entries start and end in this leaf, and at each break.
            let mut starts: std::collections::BTreeSet<usize> = breaks
                .iter()
                .filter(|&&b| b >= at && b <= end)
                .map(|&b| split + b - at)
                .collect();
            starts.insert(split);
            starts.insert(split + group.len());
            // Leaves are filled to `fill_percent` of their space as stored (decision 274): each chunk's entries are
            // sized under the prefix its low fence shares with every key so far, as the bulk loader sizes them.
            let limit = self.fill_limit(fill_percent);
            let mut chunks: Vec<Vec<Entry>> = vec![Vec::new()];
            let mut used = 0;
            let mut low = spec.low.clone();
            let mut prefix = low.as_ref().map_or(0, Vec::len);
            for (i, e) in all.into_iter().enumerate() {
                let cur = chunks.last().expect("not empty");
                let p = low
                    .as_ref()
                    .map_or(0, |l| prefix.min(common_prefix(l, &e.0)));
                if p < prefix {
                    prefix = p;
                    used = cur.iter().map(|(k, v)| stored_size(k, v, p)).sum();
                }
                let size = stored_size(&e.0, &e.1, prefix);
                let forced = starts.contains(&i);
                if (forced || used + size > limit) && !cur.is_empty() {
                    let sep = shortest_separator(&cur.last().expect("not empty").0, &e.0);
                    prefix = common_prefix(&sep, &e.0);
                    low = Some(sep);
                    chunks.push(Vec::new());
                    used = 0;
                }
                used += stored_size(&e.0, &e.1, prefix);
                chunks.last_mut().expect("not empty").push(e);
            }
            let chunks = fit_chunks(id, &spec, chunks);
            self.replace_leaf(w, &path, spec, chunks)?;
            at = end;
        }
        Ok(old)
    }

    // Relabeling (decisions 32, 145, 146 and 149).

    /// Gives the keys in `[lo, hi)` new values, in place (decision 149): `keys` lists every key the tree holds in
    /// that range, in order, each with its new value; the new values are strictly increasing and inside the range too.
    /// `hi` of `None` is the end of the key space. One map is applied to every copy of a value: each node whose key
    /// range meets the range is rewritten with its keys, separators and fences mapped, top level first, so records
    /// keep their leaves. A separator or fence that still lies between its neighbouring keys' new values keeps its
    /// bytes; one that does not becomes the shortest separator between them. A node that no longer fits (a shorter
    /// common fence prefix lengthens every stored suffix) is split as on an insert. Compressed leaves in the range are
    /// expanded first (decision 136).
    pub fn rekey<W: PagesMut>(
        &self,
        w: &mut W,
        lo: &[u8],
        hi: Option<&[u8]>,
        keys: &[(Vec<u8>, Vec<u8>)],
    ) -> Result<(), AccessError> {
        let inside = |k: &[u8]| k >= lo && hi.is_none_or(|h| k < h);
        for pair in keys.windows(2) {
            if pair[0].0 >= pair[1].0 || pair[0].1 >= pair[1].1 {
                return Err(AccessError::Invalid {
                    what: "a rekey's old and new keys must both be strictly increasing".into(),
                });
            }
        }
        if keys.iter().any(|(o, n)| !inside(o) || !inside(n)) {
            return Err(AccessError::Invalid {
                what: "a rekey's old and new keys must lie in its range".into(),
            });
        }
        let w = &mut Located::new(w, self.kind);
        // The keys just outside the range bound the separators next to it.
        let below = self
            .scan(
                &*w,
                Bound::Unbounded,
                Bound::Excluded(lo),
                Direction::Backward,
            )?
            .next()
            .transpose()?
            .map(|(k, _)| k);
        let above = match hi {
            Some(h) => self
                .scan(
                    &*w,
                    Bound::Included(h),
                    Bound::Unbounded,
                    Direction::Forward,
                )?
                .next()
                .transpose()?
                .map(|(k, _)| k),
            None => None,
        };
        let held = self
            .scan(
                &*w,
                Bound::Included(lo),
                hi.map_or(Bound::Unbounded, Bound::Excluded),
                Direction::Forward,
            )?
            .map(|e| e.map(|(k, _)| k))
            .collect::<Result<Vec<_>, _>>()?;
        if held.len() != keys.len() || held.iter().zip(keys).any(|(h, (o, _))| h != o) {
            return Err(AccessError::Invalid {
                what: "a rekey must list exactly the keys the tree holds in its range".into(),
            });
        }
        let map = Rekey {
            lo,
            hi,
            keys,
            below,
            above,
        };
        // Compressed leaves are expanded while their keys are still the old ones.
        while let Some(path) = self.compressed_in(w, lo, hi)? {
            self.expand(w, &path)?;
        }
        let top = node(&self.read(w, self.root)?).level();
        for level in (0..=top).rev() {
            for id in self.nodes_at(w, level, lo, hi)? {
                self.rekey_node(w, id, &map)?;
            }
        }
        Ok(())
    }

    /// The path to the first compressed leaf whose range meets `[lo, hi)`.
    fn compressed_in<P: Pages>(
        &self,
        p: &P,
        lo: &[u8],
        hi: Option<&[u8]>,
    ) -> Result<Option<Vec<Step>>, AccessError> {
        for id in self.nodes_at(p, 0, lo, hi)? {
            let bytes = self.read(p, id)?;
            if compressed(&bytes) {
                let low = node(&bytes)
                    .low_fence()
                    .map(<[u8]>::to_vec)
                    .unwrap_or_default();
                drop(bytes);
                return Ok(Some(self.path_to(p, id, &low)?));
            }
        }
        Ok(None)
    }

    /// The nodes at `level` whose key ranges meet `[lo, hi)`, left to right.
    fn nodes_at<P: Pages>(
        &self,
        p: &P,
        level: u8,
        lo: &[u8],
        hi: Option<&[u8]>,
    ) -> Result<Vec<PageId>, AccessError> {
        let mut out = Vec::new();
        let mut todo = vec![self.root];
        while let Some(id) = todo.pop() {
            let bytes = self.read(p, id)?;
            let n = node(&bytes);
            if n.level() == level {
                out.push(id);
                continue;
            }
            if n.level() < level || n.is_leaf() {
                return Err(AccessError::corrupt(
                    id,
                    "a node below the level it should be at",
                ));
            }
            let count = n.entry_count();
            let mut children = Vec::new();
            for pos in 0..=count {
                let low = if pos == 0 {
                    n.low_fence().map(<[u8]>::to_vec)
                } else {
                    Some(n.key(pos - 1))
                };
                let high = if pos == count {
                    n.high_fence().map(<[u8]>::to_vec)
                } else {
                    Some(n.key(pos))
                };
                let starts_before_hi = match (&low, hi) {
                    (Some(l), Some(h)) => l.as_slice() < h,
                    _ => true,
                };
                let ends_after_lo = high.as_ref().is_none_or(|h| h.as_slice() > lo);
                if starts_before_hi && ends_after_lo {
                    children.push(child_at(&n, pos));
                }
            }
            // Popped from the end: push right to left so the walk goes left to right.
            todo.extend(children.into_iter().rev());
        }
        Ok(out)
    }

    /// The path from the root to node `id`, found by descending with `probe`, a key the node's range holds.
    fn path_to<P: Pages>(&self, p: &P, id: PageId, probe: &[u8]) -> Result<Vec<Step>, AccessError> {
        let mut path = self.descend(p, probe)?;
        let at = path.iter().position(|s| s.id == id).ok_or_else(|| {
            AccessError::corrupt(id, "a node is not on the path to a key it holds")
        })?;
        path.truncate(at + 1);
        Ok(path)
    }

    /// Rewrites node `id` with `map` applied to its fences and keys, splitting it when it no longer fits.
    fn rekey_node<W: PagesMut>(
        &self,
        w: &mut W,
        id: PageId,
        map: &Rekey<'_>,
    ) -> Result<(), AccessError> {
        let bytes = self.read(w, id)?;
        let n = node(&bytes);
        let spec = spec_of(&n);
        let entries = entries_of(&n);
        drop(bytes);
        let new_spec = NodeSpec {
            low: spec.low.as_deref().map(|k| map.apply(k)),
            high: spec.high.as_deref().map(|k| map.apply(k)),
            ..spec.clone()
        };
        let new_entries: Vec<Entry> = entries
            .iter()
            .map(|(k, v)| (map.apply(k), v.clone()))
            .collect();
        if new_spec == spec && new_entries == entries {
            return Ok(());
        }
        if build(id, &new_spec, &new_entries).is_some() {
            return self.put(w, id, &new_spec, &new_entries);
        }
        let probe = new_spec.low.clone().unwrap_or_default();
        let path = self.path_to(w, id, &probe)?;
        self.split(w, &path, path.len() - 1, new_spec, new_entries)
    }

    // Checks.

    /// Every page of the tree: each node reached from the root through its children, and each leaf reached through
    /// a leaf's right sibling, so a tree whose leaves are linked but whose inner levels are not built yet (an online
    /// build, decision 124) is covered too. In no particular order, each page once.
    pub fn pages<P: Pages>(&self, p: &P) -> Result<Vec<PageId>, AccessError> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        let mut todo = vec![self.root];
        while let Some(id) = todo.pop() {
            if !seen.insert(id) {
                continue;
            }
            out.push(id);
            let bytes = self.read(p, id)?;
            let n = node(&bytes);
            if n.is_leaf() {
                todo.extend(n.right());
            } else {
                todo.push(child_at(&n, 0));
                for e in 0..n.entry_count() {
                    todo.push(n.child(e));
                }
            }
        }
        Ok(out)
    }

    /// Frees every page of the tree ([`Btree::pages`]) in the writer's transaction and returns how many. The tree must
    /// not be used afterwards; its directory entry is the caller's to remove.
    pub fn free_pages<W: PagesMut>(&self, w: &mut W) -> Result<u64, AccessError> {
        let pages = self.pages(w)?;
        for id in &pages {
            free(w, *id)?;
        }
        if let Some(st) = w.stats() {
            st.forget(self.root);
        }
        Ok(pages.len() as u64)
    }

    /// Walks the whole tree and checks what it keeps (in a primary tree, also each row's Locator entry): levels fall by one per step down, each child's fences are its
    /// parent's separators around it, the leaves are linked in key order both ways, and no node other than the root is
    /// empty. Returns its shape.
    pub fn check<P: Pages>(&self, p: &P) -> Result<Shape, AccessError> {
        let mut shape = Shape::default();
        let mut leaves = Vec::new();
        let bytes = self.read(p, self.root)?;
        let root = node(&bytes);
        if root.low_fence().is_some() || root.high_fence().is_some() {
            return Err(AccessError::corrupt(
                self.root,
                "the root's fences are not infinite",
            ));
        }
        shape.height = u32::from(root.level()) + 1;
        drop(bytes);
        self.check_node(p, self.root, None, None, None, &mut shape, &mut leaves)?;
        for (i, id) in leaves.iter().enumerate() {
            let bytes = self.read(p, *id)?;
            let n = node(&bytes); // siblings are in a compressed leaf's own header too
            let want_left = i.checked_sub(1).map(|j| leaves[j]);
            let want_right = leaves.get(i + 1).copied();
            if n.left() != want_left || n.right() != want_right {
                return Err(AccessError::corrupt(
                    *id,
                    "a leaf's siblings are not its neighbours",
                ));
            }
        }
        Ok(shape)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_node<P: Pages>(
        &self,
        p: &P,
        id: PageId,
        level: Option<u8>,
        low: Option<&[u8]>,
        high: Option<&[u8]>,
        shape: &mut Shape,
        leaves: &mut Vec<PageId>,
    ) -> Result<(), AccessError> {
        let bytes = Contents::of(self.read(p, id)?);
        let n = node(&bytes);
        if level.is_some_and(|l| l != n.level()) {
            return Err(AccessError::corrupt(
                id,
                "a child's level is not one below its parent's",
            ));
        }
        if id != self.root && (n.low_fence() != low || n.high_fence() != high) {
            return Err(AccessError::corrupt(
                id,
                "a node's fences are not its parent's separators",
            ));
        }
        if id != self.root && n.entry_count() == 0 && n.is_leaf() {
            return Err(AccessError::corrupt(
                id,
                "a leaf other than the root is empty",
            ));
        }
        if n.is_leaf() {
            if n.kind() != NodeKind::Leaf(self.kind) {
                return Err(AccessError::corrupt(id, "a leaf of another kind"));
            }
            shape.leaves += 1;
            shape.entries += u64::from(n.entry_count());
            leaves.push(id);
            if self.kind == LeafKind::Primary {
                let uids: Vec<u64> = (0..n.entry_count()).map(|s| uid_of(n.value(s))).collect();
                drop(bytes);
                for uid in uids {
                    if Locator::get(p, uid)? != Some(id.raw()) {
                        return Err(AccessError::corrupt(
                            id,
                            format!(
                                "row UID {uid}'s Locator entry does not name the leaf that holds it"
                            ),
                        ));
                    }
                }
            }
            return Ok(());
        }
        shape.inner += 1;
        let below = Some(n.level() - 1);
        let count = n.entry_count();
        let keys: Vec<Vec<u8>> = (0..count).map(|i| n.key(i)).collect();
        let children: Vec<PageId> = (0..=count).map(|pos| child_at(&n, pos)).collect();
        let (low, high) = (
            n.low_fence().map(<[u8]>::to_vec),
            n.high_fence().map(<[u8]>::to_vec),
        );
        drop(bytes);
        for (pos, child) in children.iter().enumerate() {
            let lo = if pos == 0 {
                low.as_deref()
            } else {
                Some(&keys[pos - 1][..])
            };
            let hi = if pos == count as usize {
                high.as_deref()
            } else {
                Some(&keys[pos][..])
            };
            self.check_node(p, *child, below, lo, hi, shape, leaves)?;
        }
        Ok(())
    }
}

/// The map a rekey applies to every key, separator and fence (decision 149).
struct Rekey<'a> {
    lo: &'a [u8],
    hi: Option<&'a [u8]>,
    /// Every key in `[lo, hi)`, in order, with its new value.
    keys: &'a [(Vec<u8>, Vec<u8>)],
    /// The largest key below `lo` and the smallest at or above `hi`, which keep their values.
    below: Option<Vec<u8>>,
    above: Option<Vec<u8>>,
}

impl Rekey<'_> {
    fn apply(&self, x: &[u8]) -> Vec<u8> {
        if x < self.lo || self.hi.is_some_and(|h| x >= h) {
            return x.to_vec();
        }
        let at = self.keys.partition_point(|(o, _)| o.as_slice() < x);
        if let Some((o, n)) = self.keys.get(at)
            && o.as_slice() == x
        {
            return n.clone();
        }
        // A separator or fence: it must stay above its lower neighbour's new value and at most its upper one's.
        let a = if at == 0 {
            self.below.as_deref()
        } else {
            Some(self.keys[at - 1].1.as_slice())
        };
        let b = self
            .keys
            .get(at)
            .map(|(_, n)| n.as_slice())
            .or(self.above.as_deref());
        let ok = a.is_none_or(|a| a < x) && b.is_none_or(|b| x <= b);
        match (ok, a, b) {
            (true, _, _) => x.to_vec(),
            (false, Some(a), Some(b)) => shortest_separator(a, b),
            (false, None, Some(b)) => b.to_vec(),
            (false, Some(a), None) => {
                let mut s = a.to_vec();
                s.push(0);
                s
            }
            (false, None, None) => x.to_vec(),
        }
    }
}
