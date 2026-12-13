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

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::ops::Bound;
use std::sync::{Arc, PoisonError, RwLock};

use crossdb_access::{
    Btree, CoAccessTree, Direction, Locator, ObjectDirectory, ObjectKind, Pages, Record,
};
use crossdb_txn::WriteTxn;
use crossdb_types::key::{self, KeyColumn};
use crossdb_types::record;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::error::TableError;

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
        let (_, values) = record::decode(&m.types, &r.body)?;
        let key: Vec<Option<Value>> = columns
            .iter()
            .map(|&c| values.get(c).cloned().flatten())
            .collect();
        self.uid_by_key(p, members, *parent, &key)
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
