//! Sorted bulk load (DB 18 decisions 1 and 29): builds a tree bottom-up from entries in strictly increasing key
//! order. Leaves are filled to the fill factor (default 90%) of their space as stored, after prefix truncation
//! (decision 274), and linked as they are written; each inner level is
//! built from the separators of the level below, its nodes filled until one more entry of the size of the last would
//! not fit. Every node is logged as a format and a rewrite in the caller's transaction (decision 68: bulk loads run
//! in a system transaction of their own).

use crossdb_page::btree::{SLOT_LEN, SLOTS_AT, common_prefix, entry_len};
use crossdb_page::{BtreePage, LeafKind, NodeKind, NodeSpec, PageId};
use crossdb_wal::BtreeOp;

use crate::alloc::allocate;
use crate::error::AccessError;
use crate::pages::{Pages, PagesMut};
use crate::tree::{
    Btree, Entry, Located, build, entry_size, init_node, max_entry, shortest_separator,
};

/// How a bulk load fills its nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BulkOptions {
    /// How full each leaf is made, in percent of its capacity: 10 to 100 (`FILLFACTOR`, decision 29).
    pub fill_percent: u8,
}

impl Default for BulkOptions {
    fn default() -> BulkOptions {
        BulkOptions { fill_percent: 90 }
    }
}

fn round8(n: usize) -> usize {
    n.div_ceil(8) * 8
}

/// The bytes an entry takes in a leaf whose keys share a `prefix`-byte prefix, slot included.
pub(crate) fn stored_size(key: &[u8], value: &[u8], prefix: usize) -> usize {
    SLOT_LEN + entry_len(key.len().saturating_sub(prefix), value.len())
}

/// One node of a level being built, waiting to be written: its separator from the node before it (`None` for the
/// first), its page and its entries.
#[derive(Debug)]
struct Pending {
    low: Option<Vec<u8>>,
    id: PageId,
    first_child: Option<PageId>,
    entries: Vec<Entry>,
}

impl Btree {
    /// Builds a new tree of size class `class` and leaf kind `kind` from `entries`, which must be in strictly
    /// increasing key order. An empty input gives an empty root leaf.
    pub fn bulk_load<W: PagesMut, I: IntoIterator<Item = Entry>>(
        w: &mut W,
        class: u8,
        kind: LeafKind,
        entries: I,
        options: BulkOptions,
    ) -> Result<Btree, AccessError> {
        let mut loader = BulkLoader::new(w, class, kind, options)?;
        loader.push(w, entries)?;
        loader.finish(w)
    }
}

/// A bulk load in steps (decision 123): each [`BulkLoader::push`] writes its entries' leaves and may run in a
/// transaction of its own, and [`BulkLoader::finish`] builds the inner levels. After each step the leaves written so
/// far are a valid chain from [`BulkLoader::first_leaf`]: the last one has no right sibling and no high fence, so
/// [`Btree::pages`] finds them all should the load be abandoned.
#[derive(Debug)]
pub struct BulkLoader {
    class: u8,
    kind: LeafKind,
    space: usize,
    target: usize,
    max: usize,
    first: PageId,
    /// The leaves already full: (separator before the leaf, leaf page).
    level: Vec<(Option<Vec<u8>>, PageId)>,
    /// The leaf being filled, and whether its page has been written yet.
    cur: Pending,
    written: bool,
    /// The bytes the leaf's entries take, slots included, stored under [`BulkLoader::prefix`].
    used: usize,
    /// The prefix the leaf's keys are sized with: the longest its low fence shares with all of them so far (0 with no
    /// low fence). The leaf's prefix once written is at least this long, except for the last leaf, whose prefix is 0.
    prefix: usize,
    left: Option<PageId>,
    last: Option<Vec<u8>>,
}

impl BulkLoader {
    /// Starts a load of a tree of size class `class` and leaf kind `kind`: allocates its first leaf, which is not
    /// written until the first [`BulkLoader::push`] or [`BulkLoader::finish`].
    pub fn new<W: PagesMut>(
        w: &mut W,
        class: u8,
        kind: LeafKind,
        options: BulkOptions,
    ) -> Result<BulkLoader, AccessError> {
        if !(10..=100).contains(&options.fill_percent) {
            return Err(AccessError::Invalid {
                what: format!(
                    "a fill factor is 10 to 100 percent, not {}",
                    options.fill_percent
                ),
            });
        }
        if !(12..=16).contains(&class) {
            return Err(AccessError::Invalid {
                what: format!(
                    "a B+tree node is 4 KiB to 64 KiB: size class {class} is outside 12 to 16"
                ),
            });
        }
        let space = (1usize << class) - SLOTS_AT;
        let first = allocate(w, class)?;
        Ok(BulkLoader {
            class,
            kind,
            space,
            target: space * usize::from(options.fill_percent) / 100,
            max: max_entry(class),
            first,
            level: Vec::new(),
            cur: Pending {
                low: None,
                id: first,
                first_child: None,
                entries: Vec::new(),
            },
            written: false,
            used: 0,
            prefix: 0,
            left: None,
            last: None,
        })
    }

    /// The first leaf: the tree's root until [`BulkLoader::finish`].
    pub fn first_leaf(&self) -> PageId {
        self.first
    }

    /// Writes the leaf being filled with these fences' high side and right sibling.
    fn write_cur<W: PagesMut>(
        &mut self,
        w: &mut W,
        high: Option<Vec<u8>>,
        right: Option<PageId>,
    ) -> Result<(), AccessError> {
        let spec = NodeSpec {
            kind: NodeKind::Leaf(self.kind),
            low: self.cur.low.clone(),
            high,
            left: self.left,
            right,
            first_child: None,
        };
        let id = self.cur.id;
        if self.written {
            let new = build(id, &spec, &self.cur.entries)
                .ok_or_else(|| AccessError::corrupt(id, "a rebuilt node does not fit its page"))?;
            let bytes = w
                .page(id)?
                .ok_or_else(|| AccessError::corrupt(id, "a bulk-loaded leaf does not exist"))?;
            let old = BtreePage::trusted(&bytes[..]).body().to_vec();
            drop(bytes);
            if old != new {
                w.apply(id, 0, BtreeOp::Rewrite { old, new })?;
            }
        } else {
            init_node(w, id, &spec, &self.cur.entries)?;
            self.written = true;
        }
        Ok(())
    }

    /// Adds `entries`, which continue the strictly increasing key order, and writes their leaves.
    pub fn push<W: PagesMut, I: IntoIterator<Item = Entry>>(
        &mut self,
        w: &mut W,
        entries: I,
    ) -> Result<(), AccessError> {
        // A primary tree's rows get their Locator entries as their leaves are written (decision 84).
        let w = &mut Located::new(w, self.kind);
        let mut loaded = 0u64;
        for (key, value) in entries {
            let len = entry_size(&key, &value);
            if len > self.max {
                return Err(AccessError::TooLarge { len, max: self.max });
            }
            if self.last.as_ref().is_some_and(|l| l >= &key) {
                return Err(AccessError::Invalid {
                    what: "bulk-load entries are not in strictly increasing key order".into(),
                });
            }
            self.last = Some(key.clone());
            // Sized under the prefix the low fence shares with this key too: if the leaf ends before this key, its high
            // fence lies between its last key and this one, so its prefix is at least this long (decision 274).
            self.narrow(&key);
            // The fences are bounded by the low separator and, for the high one, by this key.
            let fences = round8(self.cur.low.as_ref().map_or(0, Vec::len)) + round8(key.len());
            let stored = stored_size(&key, &value, self.prefix);
            if !self.cur.entries.is_empty() && self.used + stored + fences > self.target {
                let sep = shortest_separator(&self.cur.entries.last().expect("not empty").0, &key);
                let next = allocate(w, self.class)?;
                self.write_cur(w, Some(sep.clone()), Some(next))?;
                self.start_next(sep, next, Vec::new());
                self.narrow(&key);
            }
            self.used += stored_size(&key, &value, self.prefix);
            self.cur.entries.push((key, value));
            loaded += 1;
        }
        if let Some(st) = w.stats() {
            st.bulk_loaded(loaded);
        }
        self.write_last(w)
    }

    /// Narrows the leaf's sizing prefix to what its low fence shares with `key`, and sizes its entries again when it
    /// shrinks.
    fn narrow(&mut self, key: &[u8]) {
        let p = self
            .cur
            .low
            .as_ref()
            .map_or(0, |low| self.prefix.min(common_prefix(low, key)));
        if p < self.prefix {
            self.prefix = p;
            self.used = self
                .cur
                .entries
                .iter()
                .map(|(k, v)| stored_size(k, v, p))
                .sum();
        }
    }

    /// Moves on to leaf `next`, after separator `sep`, holding `entries`.
    fn start_next(&mut self, sep: Vec<u8>, next: PageId, entries: Vec<Entry>) {
        self.level.push((self.cur.low.take(), self.cur.id));
        self.left = Some(self.cur.id);
        self.prefix = sep.len();
        self.cur = Pending {
            low: Some(sep),
            id: next,
            first_child: None,
            entries: Vec::new(),
        };
        self.written = false;
        self.used = 0;
        for (k, v) in entries {
            self.narrow(&k);
            self.used += stored_size(&k, &v, self.prefix);
            self.cur.entries.push((k, v));
        }
    }

    /// Writes the leaf being filled as the last one: no high fence, so no prefix. Its entries were sized under a
    /// prefix, so they may not fit without one; then the leaf ends after as many entries as fit with a high fence,
    /// and the rest go on to a new last leaf.
    fn write_last<W: PagesMut>(&mut self, w: &mut W) -> Result<(), AccessError> {
        loop {
            let last = NodeSpec {
                kind: NodeKind::Leaf(self.kind),
                low: self.cur.low.clone(),
                high: None,
                left: self.left,
                right: None,
                first_child: None,
            };
            if build(self.cur.id, &last, &self.cur.entries).is_some() {
                return self.write_cur(w, None, None);
            }
            let fits = |m: usize, entries: &[Entry]| {
                let sep = shortest_separator(&entries[m - 1].0, &entries[m].0);
                let spec = NodeSpec {
                    high: Some(sep.clone()),
                    ..last.clone()
                };
                build(self.cur.id, &spec, &entries[..m]).map(|_| sep)
            };
            let (m, sep) = (1..self.cur.entries.len())
                .rev()
                .find_map(|m| fits(m, &self.cur.entries).map(|sep| (m, sep)))
                .ok_or_else(|| {
                    AccessError::corrupt(self.cur.id, "a bulk-loaded entry fits no leaf")
                })?;
            let rest = self.cur.entries.split_off(m);
            let next = allocate(w, self.class)?;
            self.write_cur(w, Some(sep.clone()), Some(next))?;
            self.start_next(sep, next, rest);
        }
    }

    /// Writes the last leaf and builds the inner levels; returns the tree, whose root is a new page unless the tree is
    /// one leaf.
    pub fn finish<W: PagesMut>(mut self, w: &mut W) -> Result<Btree, AccessError> {
        let kind = self.kind;
        {
            let w = &mut Located::new(w, kind);
            self.write_last(w)?;
        }
        let mut level = std::mem::take(&mut self.level);
        level.push((self.cur.low.take(), self.cur.id));

        // Inner levels, until one node is left: the root.
        let mut height = 0u8;
        while level.len() > 1 {
            height += 1;
            let node_kind = NodeKind::Inner { level: height };
            let mut next_level = Vec::new();
            let mut items = level.into_iter();
            let (low, first) = items.next().expect("more than one");
            let mut cur = Pending {
                low,
                id: allocate(w, self.class)?,
                first_child: Some(first),
                entries: Vec::new(),
            };
            let mut used = 0usize;
            for (sep, child) in items {
                let sep = sep.expect("every node after the first has a separator");
                let len = entry_size(&sep, &[0u8; 8]);
                let fences = round8(cur.low.as_ref().map_or(0, Vec::len)) + round8(sep.len());
                // Keep room for one more entry of this size (decision 29: 100% minus one entry).
                if used + 2 * len + fences > self.space && !cur.entries.is_empty() {
                    let spec = NodeSpec {
                        kind: node_kind,
                        low: cur.low.clone(),
                        high: Some(sep.clone()),
                        left: None,
                        right: None,
                        first_child: cur.first_child,
                    };
                    init_node(w, cur.id, &spec, &cur.entries)?;
                    next_level.push((cur.low.take(), cur.id));
                    cur = Pending {
                        low: Some(sep),
                        id: allocate(w, self.class)?,
                        first_child: Some(child),
                        entries: Vec::new(),
                    };
                    used = 0;
                    continue;
                }
                used += len;
                cur.entries.push((sep, child.raw().to_le_bytes().to_vec()));
            }
            let spec = NodeSpec {
                kind: node_kind,
                low: cur.low.clone(),
                high: None,
                left: None,
                right: None,
                first_child: cur.first_child,
            };
            init_node(w, cur.id, &spec, &cur.entries)?;
            next_level.push((cur.low.take(), cur.id));
            level = next_level;
        }
        Ok(Btree::open(level[0].1, kind))
    }
}
