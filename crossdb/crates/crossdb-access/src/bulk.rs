//! Sorted bulk load (DB 18 decisions 1 and 29): builds a tree bottom-up from entries in strictly increasing key
//! order. Leaves are filled to the fill factor (default 90%) and linked as they are written; each inner level is
//! built from the separators of the level below, its nodes filled until one more entry of the size of the last would
//! not fit. Every node is logged as a format and a rewrite in the caller's transaction (decision 68: bulk loads run
//! in a system transaction of their own).

use crossdb_page::btree::SLOTS_AT;
use crossdb_page::{LeafKind, NodeKind, NodeSpec, PageId};

use crate::alloc::allocate;
use crate::error::AccessError;
use crate::pages::PagesMut;
use crate::tree::{Btree, Entry, Located, entry_size, init_node, max_entry, shortest_separator};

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

/// One node of a level being built, waiting to be written: its separator from the node before it (`None` for the
/// first), its page and its entries.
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
        // A primary tree's rows get their Locator entries as their leaves are written (decision 84).
        let w = &mut Located::new(w, kind);
        let space = (1usize << class) - SLOTS_AT;
        let target = space * usize::from(options.fill_percent) / 100;
        let max = max_entry(class);
        let leaf_kind = NodeKind::Leaf(kind);

        // The leaf level: (separator before the leaf, leaf page).
        let mut level: Vec<(Option<Vec<u8>>, PageId)> = Vec::new();
        let mut cur = Pending {
            low: None,
            id: allocate(w, class)?,
            first_child: None,
            entries: Vec::new(),
        };
        let mut used = 0usize;
        let mut left: Option<PageId> = None;
        let mut last: Option<Vec<u8>> = None;
        for (key, value) in entries {
            let len = entry_size(&key, &value);
            if len > max {
                return Err(AccessError::TooLarge { len, max });
            }
            if last.as_ref().is_some_and(|l| l >= &key) {
                return Err(AccessError::Invalid {
                    what: "bulk-load entries are not in strictly increasing key order".into(),
                });
            }
            last = Some(key.clone());
            // The fences are bounded by the low separator and, for the high one, by this key.
            let fences = round8(cur.low.as_ref().map_or(0, Vec::len)) + round8(key.len());
            if !cur.entries.is_empty() && used + len + fences > target {
                let sep = shortest_separator(&cur.entries.last().expect("not empty").0, &key);
                let next = allocate(w, class)?;
                let spec = NodeSpec {
                    kind: leaf_kind,
                    low: cur.low.clone(),
                    high: Some(sep.clone()),
                    left,
                    right: Some(next),
                    first_child: None,
                };
                init_node(w, cur.id, &spec, &cur.entries)?;
                level.push((cur.low.take(), cur.id));
                left = Some(cur.id);
                cur = Pending {
                    low: Some(sep),
                    id: next,
                    first_child: None,
                    entries: Vec::new(),
                };
                used = 0;
            }
            used += len;
            cur.entries.push((key, value));
        }
        let spec = NodeSpec {
            kind: leaf_kind,
            low: cur.low.clone(),
            high: None,
            left,
            right: None,
            first_child: None,
        };
        init_node(w, cur.id, &spec, &cur.entries)?;
        level.push((cur.low.take(), cur.id));

        // Inner levels, until one node is left: the root.
        let mut height = 0u8;
        while level.len() > 1 {
            height += 1;
            let kind = NodeKind::Inner { level: height };
            let mut next_level = Vec::new();
            let mut items = level.into_iter();
            let (low, first) = items.next().expect("more than one");
            let mut cur = Pending {
                low,
                id: allocate(w, class)?,
                first_child: Some(first),
                entries: Vec::new(),
            };
            let mut used = 0usize;
            for (sep, child) in items {
                let sep = sep.expect("every node after the first has a separator");
                let len = entry_size(&sep, &[0u8; 8]);
                let fences = round8(cur.low.as_ref().map_or(0, Vec::len)) + round8(sep.len());
                // Keep room for one more entry of this size (decision 29: 100% minus one entry).
                if used + 2 * len + fences > space && !cur.entries.is_empty() {
                    let spec = NodeSpec {
                        kind,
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
                        id: allocate(w, class)?,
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
                kind,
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
