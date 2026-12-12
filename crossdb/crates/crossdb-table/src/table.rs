//! A table: its primary tree and its secondary indexes, kept in step by every write (DB 18 decisions 56, 83 to 90).
//!
//! **Layout** (wiki: CrossDB-Storage-Format, "page-btree/1", leaf kinds 1 and 2). The primary tree maps the
//! primary key's `row-key/1` bytes to the row's UID (`u64`, little-endian) and then its `row-record/1` body. A unique
//! index maps its key's bytes to the UID, then the `INCLUDE` columns' `row-record/1` body when it has any; a
//! non-unique index appends the UID, 8 bytes big-endian, to each key so every key is distinct (decision 28).
//!
//! **Writes** run inside the writer's transaction. Each one checks the row, the primary key and every unique index
//! first, and every entry's size, then changes the primary tree and each index (decision 88), so a refused write
//! changes nothing. NULLs in a unique index count as values: two NULL keys collide (decision 89). An update may
//! change the primary key: the row moves and keeps its UID (decision 90).

use std::ops::Bound;

use crossdb_access::tree::entry_size;
use crossdb_access::{
    Btree, Direction, Locator, ObjectDirectory, ObjectKind, Pages, PagesMut, Scan,
};
use crossdb_txn::WriteTxn;
use crossdb_types::key;
use crossdb_types::record;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::def::{IndexDef, KeyPart, TableDef};
use crate::error::TableError;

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
type ByteRange = (Bound<Vec<u8>>, Bound<Vec<u8>>);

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
            key_columns: table.key_columns(&def.key),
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

    /// The index entry of a row: its key and value.
    fn entry(&self, uid: u64, row: &[Option<Value>]) -> Result<(Vec<u8>, Vec<u8>), TableError> {
        let mut k = key_of(&self.key_columns, &self.def.key, row)?;
        if !self.def.unique {
            k.extend_from_slice(&uid.to_be_bytes());
        }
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
        Ok((k, v))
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

    /// The index entry of a row when the index holds it (see `covers`).
    fn entry_if(
        &self,
        position: usize,
        uid: u64,
        row: &[Option<Value>],
    ) -> Result<Option<Pair>, TableError> {
        if self.covers(position, row)? {
            self.entry(uid, row).map(Some)
        } else {
            Ok(None)
        }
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
    tree: Btree,
    indexes: Vec<SecondaryIndex>,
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
        let mut p = w.pages();
        let (id, object) = ObjectDirectory::create(&mut p, ObjectKind::Primary, def.node_class)?;
        let mut made = Vec::with_capacity(indexes.len());
        for i in indexes {
            let (iid, o) = ObjectDirectory::create(&mut p, ObjectKind::Secondary, i.node_class)?;
            made.push(SecondaryIndex::new(&def, iid, i, o.tree()));
        }
        Ok(Table::with(id, def, object.tree(), made))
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
        Ok(Table::with(id, def, tree, made))
    }

    fn with(id: u64, def: TableDef, tree: Btree, indexes: Vec<SecondaryIndex>) -> Table {
        Table {
            id,
            types: def.types(),
            key_columns: def.key_columns(&def.primary_key),
            def,
            tree,
            indexes,
        }
    }

    /// Adds a secondary index and fills it from the table's rows, in the writer's transaction. Refused with
    /// `UniqueViolation` when a unique index would repeat a key. Returns the index's position.
    pub fn add_index(&mut self, w: &mut WriteTxn<'_>, def: IndexDef) -> Result<usize, TableError> {
        self.def.check_index(&def)?;
        let mut p = w.pages();
        let (iid, o) = ObjectDirectory::create(&mut p, ObjectKind::Secondary, def.node_class)?;
        let index = SecondaryIndex::new(&self.def, iid, def, o.tree());
        let position = self.indexes.len();
        let mut rows = Vec::new();
        for r in self.scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)? {
            rows.push(r?);
        }
        for r in rows {
            let Some((k, v)) = index.entry_if(position, r.uid, &r.values)? else {
                continue;
            };
            check_size(&index.tree, &k, &v)?;
            if index.def.unique && index.tree.get(&p, &k)?.is_some() {
                return Err(TableError::Unique {
                    index: Some(position),
                });
            }
            index.tree.insert(&mut p, &k, &v)?;
        }
        self.indexes.push(index);
        Ok(position)
    }

    /// The table's object ID (its primary tree's).
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn def(&self) -> &TableDef {
        &self.def
    }

    /// The primary tree.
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

    /// Checks a row against the definition: one value per column, and no NULL in a NOT NULL column. Types are
    /// checked when the row is encoded.
    fn check_row(&self, row: &[Option<Value>]) -> Result<(), TableError> {
        if row.len() != self.def.columns.len() {
            return Err(TableError::row(format!(
                "the table has {} columns and the row has {} values",
                self.def.columns.len(),
                row.len()
            )));
        }
        for (c, v) in self.def.columns.iter().zip(row) {
            if v.is_none() && !c.nullable {
                return Err(TableError::NotNull {
                    column: c.name.clone(),
                });
            }
        }
        Ok(())
    }

    /// The primary tree's entry of a row: its key and value.
    fn entry(&self, uid: u64, row: &[Option<Value>]) -> Result<(Vec<u8>, Vec<u8>), TableError> {
        let k = key_of(&self.key_columns, &self.def.primary_key, row)?;
        let mut v = uid.to_le_bytes().to_vec();
        v.extend(record::encode(&self.types, row, self.def.schema_version)?);
        Ok((k, v))
    }

    fn decode(&self, value: &[u8]) -> Result<Row, TableError> {
        let uid = uid_at(value)?;
        let (_, values) = record::decode(&self.types, &value[8..])?;
        if values.len() != self.types.len() {
            return Err(TableError::row(
                "a stored row has the wrong number of values",
            ));
        }
        Ok(Row { uid, values })
    }

    /// Every entry a row has: the primary tree's, then each index's (`None` where a filtered index leaves the
    /// row out).
    fn entries(&self, uid: u64, row: &[Option<Value>]) -> Result<Entries, TableError> {
        let (k, v) = self.entry(uid, row)?;
        check_size(&self.tree, &k, &v)?;
        let mut indexes = Vec::with_capacity(self.indexes.len());
        for (n, i) in self.indexes.iter().enumerate() {
            let e = i.entry_if(n, uid, row)?;
            if let Some((k, v)) = &e {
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

/// A row's entries: the primary tree's, then each secondary index's, `None` where a filtered index leaves the row
/// out.
struct Entries {
    primary: Pair,
    indexes: Vec<Option<Pair>>,
}

impl TableStore for Table {
    fn insert(&self, w: &mut WriteTxn<'_>, row: &[Option<Value>]) -> Result<u64, TableError> {
        self.check_row(row)?;
        // Encode with a placeholder UID first so a refused row takes no UID.
        let probe = self.entries(0, row)?;
        {
            let p = w.pages();
            if self.tree.get(&p, &probe.primary.0)?.is_some() {
                return Err(TableError::Unique { index: None });
            }
            for (n, (i, e)) in self.indexes.iter().zip(&probe.indexes).enumerate() {
                if let Some((k, _)) = e
                    && i.def.unique
                    && i.tree.get(&p, k)?.is_some()
                {
                    return Err(TableError::Unique { index: Some(n) });
                }
            }
        }
        let uid = w.new_uid()?;
        let entries = self.entries(uid, row)?;
        let mut p = w.pages();
        self.tree
            .insert(&mut p, &entries.primary.0, &entries.primary.1)?;
        for (i, e) in self.indexes.iter().zip(&entries.indexes) {
            if let Some((k, v)) = e {
                i.tree.insert(&mut p, k, v)?;
            }
        }
        Ok(uid)
    }

    fn update(
        &self,
        w: &mut WriteTxn<'_>,
        uid: u64,
        row: &[Option<Value>],
    ) -> Result<bool, TableError> {
        self.check_row(row)?;
        let mut p = w.pages();
        let Some((_, old_value)) = self.tree.get_by_uid(&p, uid)? else {
            return Ok(false);
        };
        let old = self.decode(&old_value)?;
        let before = self.entries(uid, &old.values)?;
        let after = self.entries(uid, row)?;
        if after.primary.0 != before.primary.0 && self.tree.get(&p, &after.primary.0)?.is_some() {
            return Err(TableError::Unique { index: None });
        }
        for (n, i) in self.indexes.iter().enumerate() {
            if let Some(a) = &after.indexes[n]
                && i.def.unique
                && before.indexes[n].as_ref().is_none_or(|b| b.0 != a.0)
                && i.tree.get(&p, &a.0)?.is_some()
            {
                return Err(TableError::Unique { index: Some(n) });
            }
        }
        put(&self.tree, &mut p, &before.primary, &after.primary)?;
        for (n, i) in self.indexes.iter().enumerate() {
            match (&before.indexes[n], &after.indexes[n]) {
                (Some(b), Some(a)) => put(&i.tree, &mut p, b, a)?,
                (Some(b), None) => {
                    i.tree.delete(&mut p, &b.0)?;
                }
                (None, Some(a)) => {
                    i.tree.insert(&mut p, &a.0, &a.1)?;
                }
                (None, None) => {}
            }
        }
        Ok(true)
    }

    fn delete(&self, w: &mut WriteTxn<'_>, uid: u64) -> Result<bool, TableError> {
        let mut p = w.pages();
        let Some((key, value)) = self.tree.get_by_uid(&p, uid)? else {
            return Ok(false);
        };
        let old = self.decode(&value)?;
        // Evaluate every filter before the first change, so a filter error changes nothing.
        let mut keys = Vec::with_capacity(self.indexes.len());
        for (n, i) in self.indexes.iter().enumerate() {
            keys.push(i.entry_if(n, uid, &old.values)?.map(|(k, _)| k));
        }
        self.tree.delete(&mut p, &key)?;
        for (i, k) in self.indexes.iter().zip(&keys) {
            if let Some(k) = k {
                i.tree.delete(&mut p, k)?;
            }
        }
        Locator::clear(&mut p, uid)?;
        Ok(true)
    }

    fn get<P: Pages>(&self, p: &P, uid: u64) -> Result<Option<Row>, TableError> {
        match self.tree.get_by_uid(p, uid)? {
            Some((_, v)) => Ok(Some(self.decode(&v)?)),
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
        match self.tree.get(p, &k)? {
            Some(v) => Ok(Some(self.decode(&v)?)),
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
        Ok(RowScan {
            table: self.clone(),
            inner: self.tree.scan(p, as_ref(&lo), as_ref(&hi), dir)?,
        })
    }
}

/// Rows in primary key order.
pub struct RowScan<'p, P: Pages> {
    table: Table,
    inner: Scan<'p, P>,
}

impl<P: Pages> Iterator for RowScan<'_, P> {
    type Item = Result<Row, TableError>;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.inner.next()?;
        Some(
            item.map_err(TableError::from)
                .and_then(|(_, v)| self.table.decode(&v)),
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

fn object<P: Pages>(p: &P, id: u64, kind: ObjectKind) -> Result<Btree, TableError> {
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
fn key_of(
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

fn check_size(tree: &Btree, key: &[u8], value: &[u8]) -> Result<(), TableError> {
    let len = entry_size(key, value);
    let max = tree.max_entry();
    if len > max {
        return Err(crossdb_access::AccessError::TooLarge { len, max }.into());
    }
    Ok(())
}

/// Moves an entry from `before` to `after`: a delete and an insert when the key changes, a value replacement when
/// only the value does, nothing when neither does.
fn put<W: PagesMut>(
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
fn byte_bounds(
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

fn as_ref(b: &Bound<Vec<u8>>) -> Bound<&[u8]> {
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
