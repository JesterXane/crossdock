//! A table: its primary tree and its secondary indexes, kept in step by every write (DB 18 decisions 56, 83 to 90).
//!
//! **Layout** (wiki: CrossDB-Storage-Format, "page-btree/1", leaf kinds 1 and 2). The primary tree maps the
//! primary key's `row-key/1` bytes to the row's UID (`u64`, little-endian) and then its `row-record/1` body. A unique
//! index maps its key's bytes to the UID, then the `INCLUDE` columns' `row-record/1` body when it has any; a
//! non-unique index appends the UID, 8 bytes big-endian, to each key so every key is distinct (decision 28).
//!
//! **Writes** run inside the writer's transaction; their own reads are not noted on a read trace (decision 153). Each one checks the row, the primary key and every unique index
//! first, and every entry's size, then changes the primary tree and each index (decision 88), so a refused write
//! changes nothing. NULLs in a unique index count as values: two NULL keys collide (decision 89). An update may
//! change the primary key: the row moves and keeps its UID (decision 90).
//!
//! **Placed tables** (decisions 55 and 141 to 152). A table in a [`PlacementGroup`] keeps its rows in the group's
//! co-access tree instead of a primary tree of its own, and a hidden unique index on its primary key (key → UID)
//! whose object ID is the table's ID. A lookup by key goes key → UID → Locator → coordinate; an insert places the
//! row after its parent's last descendant ([`crate::placement`]). An update keeps the row's coordinate, even when its
//! parent columns change.

use std::collections::BTreeSet;
use std::ops::Bound;

use crossdb_access::tree::entry_size;
use crossdb_access::{
    Btree, Direction, Locator, ObjectDirectory, ObjectKind, Pages, PagesMut, Quiet, QuietMut,
    Record, Scan,
};
use crossdb_txn::WriteTxn;
use crossdb_types::key;
use crossdb_types::record::{self, Overflowed};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::def::{IndexDef, KeyPart, TableDef};
use crate::error::TableError;
use crate::placement::{Member, PlacementGroup, PlacementParent};
use crate::stored;

pub mod online;

/// A row: its UID and its values, in column order (NULL is `None`).
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub uid: u64,
    pub values: Vec<Option<Value>>,
}

/// One secondary index entry: the row's UID and its `INCLUDE` values, in the index's `INCLUDE` order.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexEntry {
    pub uid: u64,
    pub include: Vec<Option<Value>>,
}

/// A bound of a range over a key: the values of the key's first one or more columns. Every key that starts with
/// those values is at the bound: `Included` takes them all, `Excluded` none.
pub type KeyBound<'a> = Bound<&'a [Option<Value>]>;

/// A tree entry being written: its key and value.
type Pair = (Vec<u8>, Vec<u8>);

/// The byte bounds of a range.
pub(crate) type ByteRange = (Bound<Vec<u8>>, Bound<Vec<u8>>);

/// Rows by UID and by primary key, and their writes (DB 18 decision 56). Reads take any page view: a read
/// transaction's snapshot, or the writer's own pages to see its own writes.
pub trait TableStore {
    /// Inserts a row and returns its new UID.
    fn insert(&self, w: &mut WriteTxn<'_>, row: &[Option<Value>]) -> Result<u64, TableError>;

    /// Replaces row `uid`'s values; `false` (and no change) when there is no such row.
    fn update(
        &self,
        w: &mut WriteTxn<'_>,
        uid: u64,
        row: &[Option<Value>],
    ) -> Result<bool, TableError>;

    /// Deletes row `uid`; `false` when there is no such row.
    fn delete(&self, w: &mut WriteTxn<'_>, uid: u64) -> Result<bool, TableError>;

    /// Row `uid`.
    fn get<P: Pages>(&self, p: &P, uid: u64) -> Result<Option<Row>, TableError>;

    /// The row whose primary key is `key` (one value per primary key column).
    fn get_by_key<P: Pages>(&self, p: &P, key: &[Option<Value>])
    -> Result<Option<Row>, TableError>;

    /// The rows between two primary key bounds, in key order.
    fn scan<'p, P: Pages>(
        &self,
        p: &'p P,
        low: KeyBound<'_>,
        high: KeyBound<'_>,
        dir: Direction,
    ) -> Result<RowScan<'p, P>, TableError>;
}

/// Entries of a secondary index by key (DB 18 decision 56).
pub trait Index {
    /// The entries whose key starts with `key`'s values, in key order.
    fn get<P: Pages>(&self, p: &P, key: &[Option<Value>]) -> Result<Vec<IndexEntry>, TableError>;

    /// The entries between two key bounds, in key order.
    fn scan<'p, P: Pages>(
        &self,
        p: &'p P,
        low: KeyBound<'_>,
        high: KeyBound<'_>,
        dir: Direction,
    ) -> Result<IndexScan<'p, P>, TableError>;
}

/// A table's secondary index.
#[derive(Debug, Clone)]
pub struct SecondaryIndex {
    id: u64,
    def: IndexDef,
    tree: Btree,
    schema_version: u32,
    include_types: Vec<Type>,
    key_columns: Vec<key::KeyColumn>,
}

impl SecondaryIndex {
    fn new(table: &TableDef, id: u64, def: IndexDef, tree: Btree) -> SecondaryIndex {
        let include_types = def
            .include
            .iter()
            .map(|&i| table.columns[i].ty.clone())
            .collect();
        SecondaryIndex {
            id,
            key_columns: table.index_key_columns(&def),
            def,
            tree,
            schema_version: table.schema_version,
            include_types,
        }
    }

    /// The index's object ID.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn def(&self) -> &IndexDef {
        &self.def
    }

    pub fn tree(&self) -> Btree {
        self.tree
    }

    /// The index entry of a row: its key and value. For an index without a path part.
    fn entry(&self, uid: u64, row: &[Option<Value>]) -> Result<(Vec<u8>, Vec<u8>), TableError> {
        let mut k = key_of(&self.key_columns, &self.def.key, row)?;
        if !self.def.unique {
            k.extend_from_slice(&uid.to_be_bytes());
        }
        Ok((k, self.value(uid, row)?))
    }

    /// An entry's value: the UID, then the `INCLUDE` columns' `row-record/1` body.
    fn value(&self, uid: u64, row: &[Option<Value>]) -> Result<Vec<u8>, TableError> {
        let mut v = uid.to_le_bytes().to_vec();
        if !self.def.include.is_empty() {
            let values: Vec<Option<Value>> =
                self.def.include.iter().map(|&i| row[i].clone()).collect();
            v.extend(record::encode(
                &self.include_types,
                &values,
                self.schema_version,
            )?);
        }
        Ok(v)
    }

    /// Whether the index holds a row: always for an index without a filter, else when its filter matches. A
    /// filter error fails the write (decision 106).
    fn covers(&self, position: usize, row: &[Option<Value>]) -> Result<bool, TableError> {
        match &self.def.filter {
            None => Ok(true),
            Some(f) => f.matches(row).map_err(|error| TableError::Filter {
                index: position,
                error,
            }),
        }
    }

    /// The index entries of a row, sorted by key: none when a filter leaves the row out (see `covers`), one for a
    /// column index, and one per distinct tuple of a path index's path part (decisions 202 and 203). A path error fails
    /// the write (decision 201).
    fn entries_of(
        &self,
        position: usize,
        uid: u64,
        row: &[Option<Value>],
    ) -> Result<Vec<Pair>, TableError> {
        if !self.covers(position, row)? {
            return Ok(Vec::new());
        }
        let Some(path) = &self.def.path else {
            return Ok(vec![self.entry(uid, row)?]);
        };
        let found = path.values.values(row).map_err(|error| TableError::Path {
            index: position,
            error,
        })?;
        if found.is_empty() {
            return Ok(Vec::new());
        }
        let columns: Vec<Option<Value>> =
            self.def.key.iter().map(|p| row[p.column].clone()).collect();
        let mut keys = BTreeSet::new();
        for tuple in found {
            if tuple.len() != path.order.len() {
                return Err(TableError::definition(format!(
                    "path {} gave a tuple of {} values for {} key columns",
                    path.values.describe(),
                    tuple.len(),
                    path.order.len()
                )));
            }
            let mut values = columns.clone();
            values.splice(path.at..path.at, tuple);
            keys.insert(key::encode(&self.key_columns, &values)?);
        }
        let value = self.value(uid, row)?;
        Ok(keys
            .into_iter()
            .map(|mut k| {
                if !self.def.unique {
                    k.extend_from_slice(&uid.to_be_bytes());
                }
                (k, value.clone())
            })
            .collect())
    }

    /// Whether a unique index already holds a key of `after` that `before` (the row's old entries) does not.
    fn taken<P: Pages>(&self, p: &P, before: &[Pair], after: &[Pair]) -> Result<bool, TableError> {
        if !self.def.unique {
            return Ok(false);
        }
        for (k, _) in after {
            if !before.iter().any(|b| &b.0 == k) && self.tree.get(p, k)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Replaces a row's entries `before` with `after`: removed keys are deleted, new keys inserted, and a kept key
    /// whose value changed is updated.
    fn apply<W: PagesMut>(
        &self,
        w: &mut W,
        before: &[Pair],
        after: &[Pair],
    ) -> Result<(), TableError> {
        for (k, _) in before {
            if !after.iter().any(|a| &a.0 == k) {
                self.tree.delete(w, k)?;
            }
        }
        for (k, v) in after {
            match before.iter().find(|b| &b.0 == k) {
                Some(b) if &b.1 == v => {}
                Some(_) => {
                    self.tree.update(w, k, v)?;
                }
                None => {
                    self.tree.insert(w, k, v)?;
                }
            }
        }
        Ok(())
    }

    fn decode(&self, value: &[u8]) -> Result<IndexEntry, TableError> {
        let uid = uid_at(value)?;
        let include = if self.def.include.is_empty() {
            Vec::new()
        } else {
            record::decode(&self.include_types, &value[8..])?.1
        };
        Ok(IndexEntry { uid, include })
    }
}

impl Index for SecondaryIndex {
    fn get<P: Pages>(&self, p: &P, key: &[Option<Value>]) -> Result<Vec<IndexEntry>, TableError> {
        let mut out = Vec::new();
        for e in self.scan(
            p,
            Bound::Included(key),
            Bound::Included(key),
            Direction::Forward,
        )? {
            out.push(e?);
        }
        Ok(out)
    }

    fn scan<'p, P: Pages>(
        &self,
        p: &'p P,
        low: KeyBound<'_>,
        high: KeyBound<'_>,
        dir: Direction,
    ) -> Result<IndexScan<'p, P>, TableError> {
        let (lo, hi) = byte_bounds(&self.key_columns, low, high)?;
        Ok(IndexScan {
            index: self.clone(),
            inner: self.tree.scan(p, as_ref(&lo), as_ref(&hi), dir)?,
        })
    }
}

/// A table handle: its definition, its primary tree and its secondary indexes (decision 88).
#[derive(Debug, Clone)]
pub struct Table {
    id: u64,
    def: TableDef,
    types: Vec<Type>,
    key_columns: Vec<key::KeyColumn>,
    /// The tree that holds the rows: the primary tree, or for a placed table its group's co-access tree.
    tree: Btree,
    indexes: Vec<SecondaryIndex>,
    placement: Option<Placement>,
}

/// A placed table's group, hidden primary-key index and declared parent.
#[derive(Debug, Clone)]
struct Placement {
    group: PlacementGroup,
    pk: SecondaryIndex,
    parent: Option<PlacementParent>,
}

impl Table {
    /// Creates an empty table and its indexes in the writer's transaction. Each tree gets an object ID in the object
    /// directory: [`Table::id`] and [`SecondaryIndex::id`] name them to [`Table::open`].
    pub fn create(
        w: &mut WriteTxn<'_>,
        def: TableDef,
        indexes: Vec<IndexDef>,
    ) -> Result<Table, TableError> {
        def.check()?;
        for i in &indexes {
            def.check_index(i)?;
        }
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let (id, object) = ObjectDirectory::create(&mut p, ObjectKind::Primary, def.node_class)?;
        let mut made = Vec::with_capacity(indexes.len());
        for i in indexes {
            let (iid, o) = ObjectDirectory::create(&mut p, ObjectKind::Secondary, i.node_class)?;
            made.push(SecondaryIndex::new(&def, iid, i, o.tree()));
        }
        Ok(Table::with(id, def, object.tree(), made, None))
    }

    /// Opens table `id` with its definition and its indexes' object IDs and definitions. Refused when the object
    /// directory has no such primary tree or index.
    pub fn open<P: Pages>(
        p: &P,
        id: u64,
        def: TableDef,
        indexes: Vec<(u64, IndexDef)>,
    ) -> Result<Table, TableError> {
        def.check()?;
        let tree = object(p, id, ObjectKind::Primary)?;
        let mut made = Vec::with_capacity(indexes.len());
        for (iid, i) in indexes {
            def.check_index(&i)?;
            let t = object(p, iid, ObjectKind::Secondary)?;
            made.push(SecondaryIndex::new(&def, iid, i, t));
        }
        Ok(Table::with(id, def, tree, made, None))
    }

    /// Creates an empty table in placement group `group` (decisions 55, 141, 150 and 152), with its secondary
    /// indexes and, optionally, its placement parent (decision 142), in the writer's transaction. Its rows go in the
    /// group's co-access tree; a hidden unique index on the primary key is created, and its object ID is the table's
    /// ID. The parent must already be a member of the group, and the columns must match its primary key's types.
    pub fn create_placed(
        w: &mut WriteTxn<'_>,
        group: &PlacementGroup,
        def: TableDef,
        indexes: Vec<IndexDef>,
        parent: Option<PlacementParent>,
    ) -> Result<Table, TableError> {
        def.check()?;
        for i in &indexes {
            def.check_index(i)?;
        }
        let link = match &parent {
            Some(pp) => Some((group.check_parent(&def.types(), pp)?, pp.columns.clone())),
            None => None,
        };
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let pk_def = pk_index(&def);
        let (id, o) = ObjectDirectory::create(&mut p, ObjectKind::Secondary, pk_def.node_class)?;
        let pk = SecondaryIndex::new(&def, id, pk_def, o.tree());
        let mut made = Vec::with_capacity(indexes.len());
        for i in indexes {
            let (iid, o) = ObjectDirectory::create(&mut p, ObjectKind::Secondary, i.node_class)?;
            made.push(SecondaryIndex::new(&def, iid, i, o.tree()));
        }
        Ok(Table::placed(id, def, group, pk, made, parent, link))
    }

    /// Opens placed table `id` (its hidden primary-key index's object ID) in `group`, with its definition, its
    /// placement parent and its indexes' object IDs and definitions. A parent must be opened first.
    pub fn open_placed<P: Pages>(
        p: &P,
        group: &PlacementGroup,
        id: u64,
        def: TableDef,
        parent: Option<PlacementParent>,
        indexes: Vec<(u64, IndexDef)>,
    ) -> Result<Table, TableError> {
        def.check()?;
        let link = match &parent {
            Some(pp) => Some((group.check_parent(&def.types(), pp)?, pp.columns.clone())),
            None => None,
        };
        let pk = SecondaryIndex::new(
            &def,
            id,
            pk_index(&def),
            object(p, id, ObjectKind::Secondary)?,
        );
        let mut made = Vec::with_capacity(indexes.len());
        for (iid, i) in indexes {
            def.check_index(&i)?;
            let t = object(p, iid, ObjectKind::Secondary)?;
            made.push(SecondaryIndex::new(&def, iid, i, t));
        }
        Ok(Table::placed(id, def, group, pk, made, parent, link))
    }

    fn placed(
        id: u64,
        def: TableDef,
        group: &PlacementGroup,
        pk: SecondaryIndex,
        indexes: Vec<SecondaryIndex>,
        parent: Option<PlacementParent>,
        link: Option<(u32, Vec<usize>)>,
    ) -> Table {
        group.join(
            id as u32,
            Member {
                types: def.types(),
                key_columns: def.key_columns(&def.primary_key),
                pk: pk.tree,
                parent: link,
                node_class: def.node_class,
            },
        );
        let tree = group.tree().tree();
        Table::with(
            id,
            def,
            tree,
            indexes,
            Some(Placement {
                group: group.clone(),
                pk,
                parent,
            }),
        )
    }

    fn with(
        id: u64,
        def: TableDef,
        tree: Btree,
        indexes: Vec<SecondaryIndex>,
        placement: Option<Placement>,
    ) -> Table {
        Table {
            id,
            types: def.types(),
            key_columns: def.key_columns(&def.primary_key),
            def,
            tree,
            indexes,
            placement,
        }
    }

    /// Adds a secondary index and fills it from the table's rows, in the writer's transaction. Refused with
    /// `UniqueViolation` when a unique index would repeat a key. Returns the index's position.
    pub fn add_index(&mut self, w: &mut WriteTxn<'_>, def: IndexDef) -> Result<usize, TableError> {
        self.def.check_index(&def)?;
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let (iid, o) = ObjectDirectory::create(&mut p, ObjectKind::Secondary, def.node_class)?;
        let index = SecondaryIndex::new(&self.def, iid, def, o.tree());
        let position = self.indexes.len();
        let mut rows = Vec::new();
        for r in self.scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)? {
            rows.push(r?);
        }
        for r in rows {
            for (k, v) in index.entries_of(position, r.uid, &r.values)? {
                check_size(&index.tree, &k, &v)?;
                if index.def.unique && index.tree.get(&p, &k)?.is_some() {
                    return Err(TableError::Unique {
                        index: Some(position),
                    });
                }
                index.tree.insert(&mut p, &k, &v)?;
            }
        }
        self.indexes.push(index);
        Ok(position)
    }

    /// The table's object ID: its primary tree's, or for a placed table its hidden primary-key index's (decision
    /// 150).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The placement group of a placed table.
    pub fn group(&self) -> Option<&PlacementGroup> {
        self.placement.as_ref().map(|pl| &pl.group)
    }

    /// The declared placement parent of a placed table.
    pub fn parent(&self) -> Option<&PlacementParent> {
        self.placement.as_ref().and_then(|pl| pl.parent.as_ref())
    }

    /// A placed table's hidden primary-key index (decision 141).
    pub fn primary_index(&self) -> Option<&SecondaryIndex> {
        self.placement.as_ref().map(|pl| &pl.pk)
    }

    pub fn def(&self) -> &TableDef {
        &self.def
    }

    /// The tree that holds the rows: the primary tree, or for a placed table its group's co-access tree.
    pub fn tree(&self) -> Btree {
        self.tree
    }

    /// The secondary indexes, in the order they were given and added.
    pub fn indexes(&self) -> &[SecondaryIndex] {
        &self.indexes
    }

    /// Secondary index `i`.
    pub fn index(&self, i: usize) -> Option<&SecondaryIndex> {
        self.indexes.get(i)
    }

    /// Checks a row against the definition: one value per column, no NULL in a NOT NULL column, and every column
    /// check passed by its non-NULL value (decision 210). Types are checked when the row is encoded.
    fn check_row(&self, row: &[Option<Value>]) -> Result<(), TableError> {
        check_row(&self.def, row)
    }

    /// The primary tree's entry of a row: its key and value, a `row-record/2` record (decision 188). With a writer,
    /// values too large to store inline are written to new `DOC` chains; without one, the entry is a probe.
    fn entry<W: PagesMut>(
        &self,
        uid: u64,
        row: &[Option<Value>],
        w: Option<&mut W>,
    ) -> Result<(Vec<u8>, Vec<u8>), TableError> {
        let k = key_of(&self.key_columns, &self.def.primary_key, row)?;
        let mut v = uid.to_le_bytes().to_vec();
        let max = stored::max_record(&self.tree, &k, 8);
        v.extend(stored::encode(
            &self.types,
            row,
            self.def.schema_version,
            self.def.node_class,
            max,
            w,
        )?);
        Ok((k, v))
    }

    /// The row a primary tree value holds, reading its `DOC` chains through `p`; each chain is added to `chains`
    /// when given.
    fn decode<P: Pages>(
        &self,
        p: &P,
        value: &[u8],
        chains: Option<&mut Vec<Overflowed>>,
    ) -> Result<Row, TableError> {
        let uid = uid_at(value)?;
        let values = stored::decode(&self.types, &value[8..], self.def.node_class, p, chains)?;
        Ok(Row { uid, values })
    }

    /// Every entry a row has: the primary tree's, then each index's (`None` where a filtered index leaves the
    /// row out). With a writer, the primary entry's large values are written to new `DOC` chains.
    fn entries<W: PagesMut>(
        &self,
        uid: u64,
        row: &[Option<Value>],
        w: Option<&mut W>,
    ) -> Result<Entries, TableError> {
        let (k, v) = self.entry(uid, row, w)?;
        check_size(&self.tree, &k, &v)?;
        let mut indexes = Vec::with_capacity(self.indexes.len());
        for (n, i) in self.indexes.iter().enumerate() {
            let e = i.entries_of(n, uid, row)?;
            for (k, v) in &e {
                check_size(&i.tree, k, v)?;
            }
            indexes.push(e);
        }
        Ok(Entries {
            primary: (k, v),
            indexes,
        })
    }
}

// Placed tables (decisions 141 to 152).
impl Table {
    /// Inserts a row into placed table `self` after the last descendant of the record with UID `near` (decision 147),
    /// or with `None` of its declared parent (decision 142); appended when there is neither, or that record is absent
    /// (decision 144). Refused for a table that is not placed.
    pub fn insert_near(
        &self,
        w: &mut WriteTxn<'_>,
        row: &[Option<Value>],
        near: u64,
    ) -> Result<u64, TableError> {
        match &self.placement {
            Some(pl) => self.insert_placed(pl, w, row, Some(near)),
            None => Err(TableError::definition(
                "only a table in a placement group places a row near another",
            )),
        }
    }

    /// A placed row's body in the group's tree: its `row-record/2` encoding (decision 188). With a writer, values too
    /// large to store inline are written to new `DOC` chains; without one, the body is a probe.
    fn body<W: PagesMut>(
        &self,
        row: &[Option<Value>],
        w: Option<&mut W>,
    ) -> Result<Vec<u8>, TableError> {
        // A co-access entry: an 8-byte coordinate key, then the table ID, the UID and the body.
        let max = stored::max_record(&self.tree, &[0; 8], 16);
        stored::encode(
            &self.types,
            row,
            self.def.schema_version,
            self.def.node_class,
            max,
            w,
        )
    }

    /// Each secondary index's entries of a row (none where a filtered index leaves it out), sizes checked.
    fn index_entries(&self, uid: u64, row: &[Option<Value>]) -> Result<Vec<Vec<Pair>>, TableError> {
        let mut out = Vec::with_capacity(self.indexes.len());
        for (n, i) in self.indexes.iter().enumerate() {
            let e = i.entries_of(n, uid, row)?;
            for (k, v) in &e {
                check_size(&i.tree, k, v)?;
            }
            out.push(e);
        }
        Ok(out)
    }

    /// The co-access entry's size, with the table's 16 fixed bytes, against the group tree's limit.
    fn check_placed_size(&self, body: &[u8]) -> Result<(), TableError> {
        check_size(&self.tree, &[0; 8], &vec![0; 16 + body.len()])
    }

    fn insert_placed(
        &self,
        pl: &Placement,
        w: &mut WriteTxn<'_>,
        row: &[Option<Value>],
        near: Option<u64>,
    ) -> Result<u64, TableError> {
        self.check_row(row)?;
        let probe_body = self.body::<crossdb_access::Writer<'_>>(row, None)?;
        self.check_placed_size(&probe_body)?;
        let (pk_key, _) = pl.pk.entry(0, row)?;
        let probe = self.index_entries(0, row)?;
        let anchor = {
            let pages = w.pages();
            let p = Quiet(&pages);
            if pl.pk.tree.get(&p, &pk_key)?.is_some() {
                return Err(TableError::Unique { index: None });
            }
            for (n, (i, e)) in self.indexes.iter().zip(&probe).enumerate() {
                if i.taken(&p, &[], e)? {
                    return Err(TableError::Unique { index: Some(n) });
                }
            }
            let anchor = match near {
                Some(u) => Some(u),
                None => pl.group.parent_of_row(&p, self.id as u32, row)?,
            };
            match anchor {
                Some(a) => pl.group.after(&p, a)?,
                None => None,
            }
        };
        let uid = w.new_uid()?;
        let (pk_key, pk_value) = pl.pk.entry(uid, row)?;
        let indexes = self.index_entries(uid, row)?;
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let body = self.body(row, Some(&mut p))?;
        pl.group
            .tree()
            .insert_after(&mut p, anchor, self.id as u32, uid, &body)?;
        pl.pk.tree.insert(&mut p, &pk_key, &pk_value)?;
        for (i, e) in self.indexes.iter().zip(&indexes) {
            i.apply(&mut p, &[], e)?;
        }
        Ok(uid)
    }

    /// The stored record of row `uid`, when it is this table's.
    fn record<P: Pages>(
        &self,
        pl: &Placement,
        p: &P,
        uid: u64,
    ) -> Result<Option<Record>, TableError> {
        Ok(pl
            .group
            .tree()
            .get(p, uid)?
            .filter(|r| u64::from(r.table) == self.id))
    }

    /// The row a placed record holds, reading its `DOC` chains through `p`; each chain is added to `chains` when
    /// given.
    fn row_of<P: Pages>(
        &self,
        p: &P,
        r: &Record,
        chains: Option<&mut Vec<Overflowed>>,
    ) -> Result<Row, TableError> {
        let values = stored::decode(&self.types, &r.body, self.def.node_class, p, chains)?;
        Ok(Row { uid: r.uid, values })
    }

    fn get_placed<P: Pages>(
        &self,
        pl: &Placement,
        p: &P,
        uid: u64,
    ) -> Result<Option<Row>, TableError> {
        self.record(pl, p, uid)?
            .map(|r| self.row_of(p, &r, None))
            .transpose()
    }

    fn update_placed(
        &self,
        pl: &Placement,
        w: &mut WriteTxn<'_>,
        uid: u64,
        row: &[Option<Value>],
    ) -> Result<bool, TableError> {
        self.check_row(row)?;
        let probe_body = self.body::<crossdb_access::Writer<'_>>(row, None)?;
        self.check_placed_size(&probe_body)?;
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let Some(r) = self.record(pl, &p, uid)? else {
            return Ok(false);
        };
        let mut chains = Vec::new();
        let old = self.row_of(&p, &r, Some(&mut chains))?;
        let (pk_before, pk_after) = (pl.pk.entry(uid, &old.values)?, pl.pk.entry(uid, row)?);
        let before = self.index_entries(uid, &old.values)?;
        let after = self.index_entries(uid, row)?;
        if pk_after.0 != pk_before.0 && pl.pk.tree.get(&p, &pk_after.0)?.is_some() {
            return Err(TableError::Unique { index: None });
        }
        for (n, i) in self.indexes.iter().enumerate() {
            if i.taken(&p, &before[n], &after[n])? {
                return Err(TableError::Unique { index: Some(n) });
            }
        }
        // The new value's chains are written and the old ones freed only once every check has passed (decision
        // 44: a chain is written once).
        let body = self.body(row, Some(&mut p))?;
        stored::free(&mut p, &chains)?;
        pl.group.tree().update(&mut p, uid, &body)?;
        put(&pl.pk.tree, &mut p, &pk_before, &pk_after)?;
        for (n, i) in self.indexes.iter().enumerate() {
            i.apply(&mut p, &before[n], &after[n])?;
        }
        Ok(true)
    }

    fn delete_placed(
        &self,
        pl: &Placement,
        w: &mut WriteTxn<'_>,
        uid: u64,
    ) -> Result<bool, TableError> {
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let Some(r) = self.record(pl, &p, uid)? else {
            return Ok(false);
        };
        let mut chains = Vec::new();
        let old = self.row_of(&p, &r, Some(&mut chains))?;
        let (pk_key, _) = pl.pk.entry(uid, &old.values)?;
        let mut keys = Vec::with_capacity(self.indexes.len());
        for (n, i) in self.indexes.iter().enumerate() {
            keys.push(i.entries_of(n, uid, &old.values)?);
        }
        stored::free(&mut p, &chains)?;
        // Clears the Locator entry too.
        pl.group.tree().delete(&mut p, uid)?;
        pl.pk.tree.delete(&mut p, &pk_key)?;
        for (i, e) in self.indexes.iter().zip(&keys) {
            i.apply(&mut p, e, &[])?;
        }
        Ok(true)
    }

    /// The row an entry of the rows tree holds, as an online build's difference gives it: `None` for a record of
    /// another table in a placed table's group.
    pub(crate) fn decode_entry<P: Pages>(
        &self,
        p: &P,
        key: &[u8],
        value: &[u8],
    ) -> Result<Option<Row>, TableError> {
        match &self.placement {
            None => self.decode(p, value, None).map(Some),
            Some(_) => {
                if value.len() < 16 {
                    return Err(TableError::row(
                        "a co-access value is shorter than its fixed part",
                    ));
                }
                let table = u32::from_le_bytes(value[..4].try_into().expect("4 bytes"));
                if u64::from(table) != self.id {
                    return Ok(None);
                }
                let r = Record {
                    coordinate: u64::from_be_bytes(key.try_into().map_err(|_| {
                        TableError::row("a co-access key is not an 8-byte coordinate")
                    })?),
                    table,
                    uid: uid_at(&value[8..])?,
                    body: value[16..].to_vec(),
                };
                self.row_of(p, &r, None).map(Some)
            }
        }
    }
}

/// The hidden primary-key index of a placed table (decision 141): unique, on the primary key, with the table's node
/// size.
fn pk_index(def: &TableDef) -> IndexDef {
    IndexDef {
        key: def.primary_key.clone(),
        unique: true,
        include: Vec::new(),
        node_class: def.node_class,
        filter: None,
        path: None,
    }
}

/// A row's entries: the primary tree's, then each secondary index's (none where a filtered index leaves the row
/// out, one per distinct value for a path index).
struct Entries {
    primary: Pair,
    indexes: Vec<Vec<Pair>>,
}

impl TableStore for Table {
    fn insert(&self, w: &mut WriteTxn<'_>, row: &[Option<Value>]) -> Result<u64, TableError> {
        if let Some(pl) = &self.placement {
            return self.insert_placed(pl, w, row, None);
        }
        self.check_row(row)?;
        // Encode with a placeholder UID first so a refused row takes no UID.
        let probe = self.entries::<crossdb_access::Writer<'_>>(0, row, None)?;
        {
            let pages = w.pages();
            let p = Quiet(&pages);
            if self.tree.get(&p, &probe.primary.0)?.is_some() {
                return Err(TableError::Unique { index: None });
            }
            for (n, (i, e)) in self.indexes.iter().zip(&probe.indexes).enumerate() {
                if i.taken(&p, &[], e)? {
                    return Err(TableError::Unique { index: Some(n) });
                }
            }
        }
        let uid = w.new_uid()?;
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let entries = self.entries(uid, row, Some(&mut p))?;
        self.tree
            .insert(&mut p, &entries.primary.0, &entries.primary.1)?;
        for (i, e) in self.indexes.iter().zip(&entries.indexes) {
            i.apply(&mut p, &[], e)?;
        }
        Ok(uid)
    }

    fn update(
        &self,
        w: &mut WriteTxn<'_>,
        uid: u64,
        row: &[Option<Value>],
    ) -> Result<bool, TableError> {
        if let Some(pl) = &self.placement {
            return self.update_placed(pl, w, uid, row);
        }
        self.check_row(row)?;
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let Some((_, old_value)) = self.tree.get_by_uid(&p, uid)? else {
            return Ok(false);
        };
        let mut chains = Vec::new();
        let old = self.decode(&p, &old_value, Some(&mut chains))?;
        let mut before = self.entries::<crossdb_access::Writer<'_>>(uid, &old.values, None)?;
        // The stored value, not a probe's re-encoding: its chain pointers name real pages.
        before.primary.1 = old_value;
        let mut after = self.entries::<crossdb_access::Writer<'_>>(uid, row, None)?;
        if after.primary.0 != before.primary.0 && self.tree.get(&p, &after.primary.0)?.is_some() {
            return Err(TableError::Unique { index: None });
        }
        for (n, i) in self.indexes.iter().enumerate() {
            if i.taken(&p, &before.indexes[n], &after.indexes[n])? {
                return Err(TableError::Unique { index: Some(n) });
            }
        }
        // The new value's chains are written and the old ones freed only once every check has passed (decision
        // 44: a chain is written once).
        after.primary = self.entry(uid, row, Some(&mut p))?;
        stored::free(&mut p, &chains)?;
        put(&self.tree, &mut p, &before.primary, &after.primary)?;
        for (n, i) in self.indexes.iter().enumerate() {
            i.apply(&mut p, &before.indexes[n], &after.indexes[n])?;
        }
        Ok(true)
    }

    fn delete(&self, w: &mut WriteTxn<'_>, uid: u64) -> Result<bool, TableError> {
        if let Some(pl) = &self.placement {
            return self.delete_placed(pl, w, uid);
        }
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let Some((key, value)) = self.tree.get_by_uid(&p, uid)? else {
            return Ok(false);
        };
        let mut chains = Vec::new();
        let old = self.decode(&p, &value, Some(&mut chains))?;
        // Evaluate every filter before the first change, so a filter error changes nothing.
        let mut keys = Vec::with_capacity(self.indexes.len());
        for (n, i) in self.indexes.iter().enumerate() {
            keys.push(i.entries_of(n, uid, &old.values)?);
        }
        stored::free(&mut p, &chains)?;
        self.tree.delete(&mut p, &key)?;
        for (i, e) in self.indexes.iter().zip(&keys) {
            i.apply(&mut p, e, &[])?;
        }
        Locator::clear(&mut p, uid)?;
        Ok(true)
    }

    fn get<P: Pages>(&self, p: &P, uid: u64) -> Result<Option<Row>, TableError> {
        if let Some(pl) = &self.placement {
            return self.get_placed(pl, p, uid);
        }
        match self.tree.get_by_uid(p, uid)? {
            Some((_, v)) => Ok(Some(self.decode(p, &v, None)?)),
            None => Ok(None),
        }
    }

    fn get_by_key<P: Pages>(
        &self,
        p: &P,
        key: &[Option<Value>],
    ) -> Result<Option<Row>, TableError> {
        if key.len() != self.key_columns.len() {
            return Err(TableError::row(format!(
                "the primary key has {} columns and the key has {} values",
                self.key_columns.len(),
                key.len()
            )));
        }
        let k = key::encode(&self.key_columns, key)?;
        if let Some(pl) = &self.placement {
            return match pl.pk.tree.get(p, &k)? {
                Some(v) => self.get_placed(pl, p, uid_at(&v)?),
                None => Ok(None),
            };
        }
        match self.tree.get(p, &k)? {
            Some(v) => Ok(Some(self.decode(p, &v, None)?)),
            None => Ok(None),
        }
    }

    fn scan<'p, P: Pages>(
        &self,
        p: &'p P,
        low: KeyBound<'_>,
        high: KeyBound<'_>,
        dir: Direction,
    ) -> Result<RowScan<'p, P>, TableError> {
        let (lo, hi) = byte_bounds(&self.key_columns, low, high)?;
        // A placed table scans its primary-key index and reads each row by UID (decision 141).
        let tree = self.placement.as_ref().map_or(self.tree, |pl| pl.pk.tree);
        Ok(RowScan {
            table: self.clone(),
            pages: p,
            inner: tree.scan(p, as_ref(&lo), as_ref(&hi), dir)?,
        })
    }
}

/// Rows in primary key order.
pub struct RowScan<'p, P: Pages> {
    table: Table,
    pages: &'p P,
    inner: Scan<'p, P>,
}

impl<P: Pages> Iterator for RowScan<'_, P> {
    type Item = Result<Row, TableError>;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.inner.next()?;
        Some(
            item.map_err(TableError::from)
                .and_then(|(_, v)| match &self.table.placement {
                    None => self.table.decode(self.pages, &v, None),
                    Some(pl) => {
                        let uid = uid_at(&v)?;
                        self.table.get_placed(pl, self.pages, uid)?.ok_or_else(|| {
                            TableError::row(format!(
                                "the primary-key index names UID {uid}, whose row is missing"
                            ))
                        })
                    }
                }),
        )
    }
}

/// Index entries in key order.
pub struct IndexScan<'p, P: Pages> {
    index: SecondaryIndex,
    inner: Scan<'p, P>,
}

impl<P: Pages> Iterator for IndexScan<'_, P> {
    type Item = Result<IndexEntry, TableError>;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.inner.next()?;
        Some(
            item.map_err(TableError::from)
                .and_then(|(_, v)| self.index.decode(&v)),
        )
    }
}

/// Checks a row against a table definition: one value per column, no NULL in a NOT NULL column, and every column
/// check passed by its non-NULL value (decision 210). Types are checked when the row is encoded.
pub(crate) fn check_row(def: &TableDef, row: &[Option<Value>]) -> Result<(), TableError> {
    if row.len() != def.columns.len() {
        return Err(TableError::row(format!(
            "the table has {} columns and the row has {} values",
            def.columns.len(),
            row.len()
        )));
    }
    for (c, v) in def.columns.iter().zip(row) {
        if v.is_none() && !c.nullable {
            return Err(TableError::NotNull {
                column: c.name.clone(),
            });
        }
        if let (Some(check), Some(v)) = (&c.check, v) {
            check.check(v).map_err(|error| TableError::Check {
                column: c.name.clone(),
                error,
            })?;
        }
    }
    Ok(())
}

pub(crate) fn object<P: Pages>(p: &P, id: u64, kind: ObjectKind) -> Result<Btree, TableError> {
    match ObjectDirectory::get(p, id)? {
        Some(o) if o.kind == kind => Ok(o.tree()),
        Some(o) => Err(TableError::definition(format!(
            "object {id} is a {:?} tree, not a {kind:?} tree",
            o.kind
        ))),
        None => Err(TableError::definition(format!(
            "the object directory has no object {id}"
        ))),
    }
}

/// A row's key bytes for `parts`.
pub(crate) fn key_of(
    columns: &[key::KeyColumn],
    parts: &[KeyPart],
    row: &[Option<Value>],
) -> Result<Vec<u8>, TableError> {
    let values: Vec<Option<Value>> = parts.iter().map(|p| row[p.column].clone()).collect();
    Ok(key::encode(columns, &values)?)
}

fn uid_at(value: &[u8]) -> Result<u64, TableError> {
    let bytes: [u8; 8] = value
        .get(..8)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| TableError::row("a stored entry is shorter than its UID"))?;
    Ok(u64::from_le_bytes(bytes))
}

pub(crate) fn check_size(tree: &Btree, key: &[u8], value: &[u8]) -> Result<(), TableError> {
    let len = entry_size(key, value);
    let max = tree.max_entry();
    if len > max {
        return Err(crossdb_access::AccessError::TooLarge { len, max }.into());
    }
    Ok(())
}

/// Moves an entry from `before` to `after`: a delete and an insert when the key changes, a value replacement when
/// only the value does, nothing when neither does.
pub(crate) fn put<W: PagesMut>(
    tree: &Btree,
    w: &mut W,
    before: &(Vec<u8>, Vec<u8>),
    after: &(Vec<u8>, Vec<u8>),
) -> Result<(), TableError> {
    if before.0 != after.0 {
        tree.delete(w, &before.0)?;
        tree.insert(w, &after.0, &after.1)?;
    } else if before.1 != after.1 {
        tree.update(w, &after.0, &after.1)?;
    }
    Ok(())
}

/// The smallest byte string greater than every string that starts with `b`: `b` with its trailing `0xFF` bytes
/// dropped and its last byte raised by one. `None` when `b` is all `0xFF` (no such string).
pub fn prefix_successor(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = b.to_vec();
    while let Some(last) = out.pop() {
        if last != 0xFF {
            out.push(last + 1);
            return Some(out);
        }
    }
    None
}

/// The byte bounds of two key bounds. A bound's values are the first columns of the key; since each `row-key/1`
/// column is self-delimiting, their bytes are a prefix of every key that starts with those values.
pub(crate) fn byte_bounds(
    columns: &[key::KeyColumn],
    low: KeyBound<'_>,
    high: KeyBound<'_>,
) -> Result<ByteRange, TableError> {
    let prefix = |values: &[Option<Value>]| -> Result<Vec<u8>, TableError> {
        if values.is_empty() || values.len() > columns.len() {
            return Err(TableError::row(format!(
                "a key bound has {} values; the key has 1 to {} columns",
                values.len(),
                columns.len()
            )));
        }
        Ok(key::encode(&columns[..values.len()], values)?)
    };
    let lo = match low {
        Bound::Unbounded => Bound::Unbounded,
        Bound::Included(v) => Bound::Included(prefix(v)?),
        Bound::Excluded(v) => match prefix_successor(&prefix(v)?) {
            Some(s) => Bound::Included(s),
            // Nothing is above every key that starts with these bytes: an empty range.
            None => return Ok((Bound::Excluded(Vec::new()), Bound::Excluded(Vec::new()))),
        },
    };
    let hi = match high {
        Bound::Unbounded => Bound::Unbounded,
        Bound::Included(v) => match prefix_successor(&prefix(v)?) {
            Some(s) => Bound::Excluded(s),
            None => Bound::Unbounded,
        },
        Bound::Excluded(v) => Bound::Excluded(prefix(v)?),
    };
    Ok((lo, hi))
}

pub(crate) fn as_ref(b: &Bound<Vec<u8>>) -> Bound<&[u8]> {
    match b {
        Bound::Included(v) => Bound::Included(v.as_slice()),
        Bound::Excluded(v) => Bound::Excluded(v.as_slice()),
        Bound::Unbounded => Bound::Unbounded,
    }
}

#[cfg(test)]
mod tests {
    use super::prefix_successor;

    #[test]
    fn prefix_successor_raises_the_last_byte_below_ff() {
        assert_eq!(prefix_successor(&[1, 2, 3]), Some(vec![1, 2, 4]));
        assert_eq!(prefix_successor(&[1, 0xFF, 0xFF]), Some(vec![2]));
        assert_eq!(prefix_successor(&[0xFF, 0xFF]), None);
        assert_eq!(prefix_successor(&[]), None);
    }
}
