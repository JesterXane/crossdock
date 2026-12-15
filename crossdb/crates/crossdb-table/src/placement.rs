//! Placement groups (DB 18 decisions 55 and 141 to 152): related tables that share one co-access tree, so a record
//! is stored beside the record it belongs with, whatever table each is in.
//!
//! A group is an object of kind 3 in the object directory, a [`CoAccessTree`]. Each member table keeps a hidden
//! unique index on its primary key (decision 141), whose object ID is the table's ID, the `u32` its records carry in
//! the group's tree (decision 150). A member may declare a placement parent (decision 142): the columns that hold
//! the primary key of a row of another member. A new row goes after the last descendant of its parent (decisions 143
//! and 151): the walk from the parent's coordinate goes forward past every record whose own parent is the parent
//! or a record already walked past. A row with no parent, or whose parent is absent, is appended (decision 144).
//!
//! The group keeps its members' row layouts and parent links in a shared map behind a lock (decision 152), so a
//! member's insert can resolve the parents of other members' records during its walk.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::ops::Bound;
use std::sync::{Arc, PoisonError, RwLock};

use crossdb_access::{
    Btree, CoAccessTree, Direction, Locator, ObjectDirectory, ObjectKind, Pages, Quiet, Record,
};
use crossdb_txn::{Engine, WriteTxn};
use crossdb_types::key::{self, KeyColumn};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::bisect::{BisectOptions, bisect_parts};
use crate::error::TableError;
use crate::track::Tracker;

/// A table's placement parent (decision 142): the parent table's ID, and the columns of this table, in the parent's
/// primary key order, that hold the parent's primary key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementParent {
    pub table: u64,
    pub columns: Vec<usize>,
}

/// What the group knows of a member table.
#[derive(Debug, Clone)]
pub(crate) struct Member {
    /// The column types, to decode the member's records.
    pub(crate) types: Vec<Type>,
    /// The primary key's `row-key/1` columns and the hidden primary-key index, to find a row by its key.
    pub(crate) key_columns: Vec<KeyColumn>,
    pub(crate) pk: Btree,
    /// The parent table's ID and this table's columns that hold its key.
    pub(crate) parent: Option<(u32, Vec<usize>)>,
    /// The table's node size class: its `DOC` chains' class and its inline limit (decisions 188 and 189).
    pub(crate) node_class: u8,
}

/// The options of a re-placement (decisions 159 to 161), engine options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaceOptions {
    /// The most leaves one re-placement takes (decision 161). Default 256.
    pub max_leaves: usize,
    /// Fiduccia-Mattheyses passes per bisection level, at most (decisions 160 and 277). Default 20.
    pub iterations: u32,
    /// How full the fresh leaves are loaded, in percent. Default 90.
    pub fill_percent: u8,
    /// The seed of the bisection's coarsening order and start vertices (decisions 37 and 276). Default 0.
    pub seed: u64,
}

impl Default for PlaceOptions {
    fn default() -> PlaceOptions {
        PlaceOptions {
            max_leaves: 256,
            iterations: 20,
            fill_percent: 90,
            seed: 0,
        }
    }
}

/// What a re-placement did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Replaced {
    /// The leaves the region spanned before.
    pub leaves: usize,
    /// The records re-placed, in their new order, with their new coordinates.
    pub records: Vec<Record>,
    /// The same records as `(uid, coordinate)` before, in their old order: what an undo puts back (decision 177).
    pub before: Vec<(u64, u64)>,
    /// The edges the bisection saw: placement-parent links, then tracked leaf-pair edges.
    pub parent_edges: usize,
    pub pair_edges: usize,
    /// The coordinate after the region, where the next re-placement starts; `None` at the end of the tree.
    pub next: Option<u64>,
}

/// A placement group: its co-access tree and its members.
#[derive(Clone)]
pub struct PlacementGroup {
    id: u64,
    tree: CoAccessTree,
    members: Arc<RwLock<BTreeMap<u32, Member>>>,
}

impl fmt::Debug for PlacementGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlacementGroup")
            .field("id", &self.id)
            .field("tree", &self.tree)
            .finish_non_exhaustive()
    }
}

impl PlacementGroup {
    /// Creates a group with an empty co-access tree of nodes of size class `node_class` (12 to 16), registered in the
    /// object directory in the writer's transaction.
    pub fn create(w: &mut WriteTxn<'_>, node_class: u8) -> Result<PlacementGroup, TableError> {
        let mut p = w.pages();
        let (id, object) = ObjectDirectory::create(&mut p, ObjectKind::CoAccess, node_class)?;
        Ok(PlacementGroup::with(id, CoAccessTree::open(object.tree())?))
    }

    /// Opens group `id`; refused when the object directory has no co-access tree by that ID. Its members join again
    /// as their tables are opened, parents first.
    pub fn open<P: Pages>(p: &P, id: u64) -> Result<PlacementGroup, TableError> {
        match ObjectDirectory::get(p, id)? {
            Some(o) if o.kind == ObjectKind::CoAccess => {
                Ok(PlacementGroup::with(id, CoAccessTree::open(o.tree())?))
            }
            _ => Err(TableError::definition(format!(
                "the object directory has no co-access tree {id}"
            ))),
        }
    }

    fn with(id: u64, tree: CoAccessTree) -> PlacementGroup {
        PlacementGroup {
            id,
            tree,
            members: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    /// The group's object ID.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn tree(&self) -> CoAccessTree {
        self.tree
    }

    /// The IDs of the member tables.
    pub fn members(&self) -> Vec<u64> {
        self.read().keys().map(|&t| u64::from(t)).collect()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<u32, Member>> {
        self.members.read().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn member(&self, table: u64) -> Option<Member> {
        u32::try_from(table)
            .ok()
            .and_then(|t| self.read().get(&t).cloned())
    }

    /// Adds (or, when its table is opened again, replaces) a member.
    pub(crate) fn join(&self, table: u32, member: Member) {
        self.members
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(table, member);
    }

    /// Checks a declared parent against the group: the parent is a member, and the columns match its primary key's
    /// count and types. Returns the parent's ID as a `u32`.
    pub(crate) fn check_parent(
        &self,
        types: &[Type],
        parent: &PlacementParent,
    ) -> Result<u32, TableError> {
        let Some(m) = self.member(parent.table) else {
            return Err(TableError::definition(format!(
                "placement parent {} is not a table of placement group {}",
                parent.table, self.id
            )));
        };
        if parent.columns.len() != m.key_columns.len() {
            return Err(TableError::definition(format!(
                "placement parent {} has a primary key of {} columns; {} columns are named",
                parent.table,
                m.key_columns.len(),
                parent.columns.len()
            )));
        }
        for (&c, k) in parent.columns.iter().zip(&m.key_columns) {
            match types.get(c) {
                Some(t) if *t == k.ty => {}
                Some(t) => {
                    return Err(TableError::definition(format!(
                        "placement parent column {c} is {t:?}; the parent's key column is {:?}",
                        k.ty
                    )));
                }
                None => {
                    return Err(TableError::definition(format!(
                        "placement parent column {c} is not a column of the table"
                    )));
                }
            }
        }
        Ok(parent.table as u32)
    }

    /// The UID of the row of member `table` whose primary key is `values` (one per key column); `None` when any value
    /// is NULL or there is no such row.
    fn uid_by_key<P: Pages>(
        &self,
        p: &P,
        members: &BTreeMap<u32, Member>,
        table: u32,
        values: &[Option<Value>],
    ) -> Result<Option<u64>, TableError> {
        if values.iter().any(Option::is_none) {
            return Ok(None);
        }
        let Some(m) = members.get(&table) else {
            return Ok(None);
        };
        let k = key::encode(&m.key_columns, values)?;
        Ok(m.pk.get(p, &k)?.and_then(|v| {
            v.get(..8)
                .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")))
        }))
    }

    /// The UID of the parent row of a new row of member `table` with values `row`, by its declared parent; `None`
    /// when the member declares none, a parent column is NULL, or the parent row is absent.
    pub(crate) fn parent_of_row<P: Pages>(
        &self,
        p: &P,
        table: u32,
        row: &[Option<Value>],
    ) -> Result<Option<u64>, TableError> {
        let members = self.read();
        let Some((parent, columns)) = members.get(&table).and_then(|m| m.parent.clone()) else {
            return Ok(None);
        };
        let values: Vec<Option<Value>> = columns.iter().map(|&c| row[c].clone()).collect();
        self.uid_by_key(p, &members, parent, &values)
    }

    /// The UID of a stored record's parent row, by its table's declared parent.
    fn parent_of_record<P: Pages>(
        &self,
        p: &P,
        members: &BTreeMap<u32, Member>,
        r: &Record,
    ) -> Result<Option<u64>, TableError> {
        let Some(m) = members.get(&r.table) else {
            return Ok(None);
        };
        let Some((parent, columns)) = &m.parent else {
            return Ok(None);
        };
        let values = crate::stored::decode(&m.types, &r.body, m.node_class, p, None)?;
        let key: Vec<Option<Value>> = columns
            .iter()
            .map(|&c| values.get(c).cloned().flatten())
            .collect();
        self.uid_by_key(p, members, *parent, &key)
    }

    /// Re-places one region of the group's tree (decisions 158 to 161) in one system transaction: the run of up to
    /// `options.max_leaves` leaves that starts at the leaf holding coordinate `start`. Its records are ordered by
    /// recursive graph bisection over two kinds of edge: each placement-parent link between two records of the
    /// region (weight 1), and, for each leaf pair the tracker holds with count c, an edge of weight c between every
    /// drifting record of one leaf and every drifting record of the other (a record the tracker's record summary
    /// holds with reads that came with another leaf). A part stops splitting when its records fit one leaf at the
    /// fill factor, and each part starts a new leaf. The
    /// records then go back into fresh leaves in the new order, with new coordinates spread over the region's free
    /// range, and their Locator entries follow. Without a tracker only the parent links count.
    pub fn replace_region(
        &self,
        engine: &Engine,
        tracker: Option<&Tracker>,
        start: u64,
        options: PlaceOptions,
    ) -> Result<Replaced, TableError> {
        let mut w = engine.begin_write()?;
        let replaced = self.replace_region_in(&mut w, tracker, start, options)?;
        w.commit()?;
        Ok(replaced)
    }

    pub(crate) fn replace_region_in(
        &self,
        w: &mut WriteTxn<'_>,
        tracker: Option<&Tracker>,
        start: u64,
        options: PlaceOptions,
    ) -> Result<Replaced, TableError> {
        let mut pages = w.pages();
        let region = self
            .tree
            .region(&Quiet(&pages), start, options.max_leaves.max(1))?;
        let records: Vec<Record> = region
            .iter()
            .flat_map(|(_, rs)| rs.iter().cloned())
            .collect();
        let (Some(first), Some(last)) = (records.first(), records.last()) else {
            return Ok(Replaced {
                leaves: region.len(),
                ..Replaced::default()
            });
        };
        let (first, last) = (first.coordinate, last.coordinate);
        let index: HashMap<u64, u32> = records
            .iter()
            .enumerate()
            .map(|(i, r)| (r.uid, i as u32))
            .collect();
        let mut edges: Vec<(u32, u32, u64)> = Vec::new();
        {
            let p = Quiet(&pages);
            let members = self.read();
            for (i, r) in records.iter().enumerate() {
                if let Some(parent) = self.parent_of_record(&p, &members, r)?
                    && let Some(&j) = index.get(&parent)
                {
                    edges.push((i as u32, j, 1));
                }
            }
        }
        let parent_edges = edges.len();
        if let Some(t) = tracker {
            let drifting: HashSet<u64> = t
                .records()
                .into_iter()
                .filter(|c| c.with_other > 0)
                .map(|c| c.uid)
                .collect();
            let by_leaf: HashMap<_, Vec<u32>> = region
                .iter()
                .map(|(id, rs)| {
                    let d = rs
                        .iter()
                        .filter(|r| drifting.contains(&r.uid))
                        .map(|r| index[&r.uid])
                        .collect();
                    (*id, d)
                })
                .collect();
            for pair in t.pairs() {
                let (Some(a), Some(b)) = (by_leaf.get(&pair.leaves.0), by_leaf.get(&pair.leaves.1))
                else {
                    continue;
                };
                for &x in a {
                    for &y in b {
                        edges.push((x, y, pair.count));
                    }
                }
            }
        }
        let pair_edges = edges.len() - parent_edges;
        // A part is the records one leaf holds at the fill factor, by their mean size (decision 160).
        let bytes: usize = records.iter().map(|r| self.tree.entry_bytes(r)).sum();
        let limit = self.tree.tree().fill_limit(options.fill_percent);
        let part_size = (limit * records.len() / bytes.max(1)).max(1);
        let (order, starts) = bisect_parts(
            records.len(),
            &edges,
            BisectOptions {
                iterations: options.iterations,
                part_size,
                seed: options.seed,
            },
        );
        let ordered: Vec<Record> = order.iter().map(|&i| records[i as usize].clone()).collect();
        let placed = self.tree.rearrange(
            &mut pages,
            first,
            last,
            &ordered,
            &starts,
            options.fill_percent,
        )?;
        let next = self
            .tree
            .scan(
                &Quiet(&pages),
                Bound::Excluded(placed.last().map_or(last, |r| r.coordinate)),
                Bound::Unbounded,
                Direction::Forward,
            )?
            .next()
            .transpose()?
            .map(|r| r.coordinate);
        Ok(Replaced {
            leaves: region.len(),
            before: records.iter().map(|r| (r.uid, r.coordinate)).collect(),
            records: placed,
            parent_edges,
            pair_edges,
            next,
        })
    }

    /// Where a row goes after the record with UID `anchor` (decisions 143 and 151): the coordinate of the anchor's
    /// last descendant, or the anchor's own when it has none. `None` when the anchor is not in the group's tree.
    pub(crate) fn after<P: Pages>(&self, p: &P, anchor: u64) -> Result<Option<u64>, TableError> {
        let Some(c) = Locator::get(p, anchor)? else {
            return Ok(None);
        };
        if self.tree.at(p, c)?.is_none_or(|r| r.uid != anchor) {
            return Ok(None);
        }
        let members = self.read();
        let mut family = HashSet::from([anchor]);
        let mut last = c;
        for r in self
            .tree
            .scan(p, Bound::Excluded(c), Bound::Unbounded, Direction::Forward)?
        {
            let r = r?;
            match self.parent_of_record(p, &members, &r)? {
                Some(parent) if family.contains(&parent) => {
                    family.insert(r.uid);
                    last = r.coordinate;
                }
                _ => break,
            }
        }
        Ok(Some(last))
    }
}
