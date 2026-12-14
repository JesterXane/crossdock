//! Key-value tables (DB 18 decisions 53, 236, 251 and 252): rows in one B+tree clustered by primary key, leaf kind 7,
//! with no UID and no Locator entry. A row's entry is its primary key's `row-key/1` bytes → the whole row's
//! `row-record/2` body, key columns included, so a collated key is returned as written. Large `DOCUMENT` and `JSON`
//! values overflow to `DOC` chains as in any table (decision 194).
//!
//! A key-value table has its primary key and its values only: no secondary index, no placement group and no graph
//! adjacency (decision 252), since all of those name rows by UID. CrossQL reaches it with the ordinary forms
//! (decision 236): a `WHERE` on the key is a get or a key-range scan through the planner's primary-key access path.

use crossdb_access::{Btree, Direction, ObjectDirectory, ObjectKind, Pages, QuietMut, Scan};
use crossdb_txn::WriteTxn;
use crossdb_types::key;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::def::TableDef;
use crate::error::TableError;
use crate::stored;
use crate::table::{KeyBound, as_ref, byte_bounds, check_row, check_size, key_of, object, put};

/// A key-value table handle: its definition and its tree.
#[derive(Debug, Clone)]
pub struct KvTable {
    id: u64,
    def: TableDef,
    types: Vec<Type>,
    key_columns: Vec<key::KeyColumn>,
    tree: Btree,
}

impl KvTable {
    /// Creates an empty key-value table in the writer's transaction. Its tree gets an object ID of object kind 7 in
    /// the object directory: [`KvTable::id`] names it to [`KvTable::open`].
    pub fn create(w: &mut WriteTxn<'_>, def: TableDef) -> Result<KvTable, TableError> {
        def.check()?;
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let (id, object) = ObjectDirectory::create(&mut p, ObjectKind::KeyValue, def.node_class)?;
        Ok(KvTable::with(id, def, object.tree()))
    }

    /// Opens key-value table `id` with its definition. Refused when the object directory has no key-value tree `id`.
    pub fn open<P: Pages>(p: &P, id: u64, def: TableDef) -> Result<KvTable, TableError> {
        def.check()?;
        let tree = object(p, id, ObjectKind::KeyValue)?;
        Ok(KvTable::with(id, def, tree))
    }

    fn with(id: u64, def: TableDef, tree: Btree) -> KvTable {
        KvTable {
            id,
            types: def.types(),
            key_columns: def.key_columns(&def.primary_key),
            def,
            tree,
        }
    }

    /// The table's object ID.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn def(&self) -> &TableDef {
        &self.def
    }

    pub fn tree(&self) -> Btree {
        self.tree
    }

    /// The row whose primary key is `key`, one value per key column.
    pub fn get<P: Pages>(
        &self,
        p: &P,
        key: &[Option<Value>],
    ) -> Result<Option<Vec<Option<Value>>>, TableError> {
        let k = self.key_bytes(key)?;
        match self.tree.get(p, &k)? {
            Some(v) => Ok(Some(self.decode(p, &v, None)?)),
            None => Ok(None),
        }
    }

    /// Inserts a row. Refused with `UniqueViolation` when the table already holds its key.
    pub fn insert(&self, w: &mut WriteTxn<'_>, row: &[Option<Value>]) -> Result<(), TableError> {
        if self.write(w, row, false)? {
            return Err(TableError::Unique { index: None });
        }
        Ok(())
    }

    /// Inserts a wide-column cell (DB 18 decisions 260 and 263): `row` is (row key columns, qualifier, version,
    /// value) as the primary key orders them, with the version sorted descending, so a (row key, qualifier)'s cells
    /// are contiguous and newest first. With `max_versions`, the oldest cells beyond that many for the row's (row key,
    /// qualifier) are deleted in the same transaction. Returns how many were deleted. Refused with `UniqueViolation`
    /// when the table already holds the cell's key.
    pub fn insert_cell(
        &self,
        w: &mut WriteTxn<'_>,
        row: &[Option<Value>],
        max_versions: Option<u32>,
    ) -> Result<usize, TableError> {
        self.insert(w, row)?;
        let Some(max) = max_versions else {
            return Ok(0);
        };
        let parts = &self.def.primary_key;
        if parts.len() < 2 {
            return Err(TableError::row(
                "a wide-column table's primary key has a version column after its row key and qualifier",
            ));
        }
        let group: Vec<Option<Value>> = parts[..parts.len() - 1]
            .iter()
            .map(|p| row[p.column].clone())
            .collect();
        let old: Vec<Vec<Option<Value>>> = {
            let pages = w.pages();
            self.scan(
                &pages,
                std::ops::Bound::Included(&group),
                std::ops::Bound::Included(&group),
                Direction::Forward,
            )?
            .skip(max as usize)
            .collect::<Result<_, _>>()?
        };
        for r in &old {
            let k: Vec<Option<Value>> = parts.iter().map(|p| r[p.column].clone()).collect();
            self.delete(w, &k)?;
        }
        Ok(old.len())
    }

    /// Inserts a row, or replaces the row with the same key (a put). Returns whether a row was replaced.
    pub fn put(&self, w: &mut WriteTxn<'_>, row: &[Option<Value>]) -> Result<bool, TableError> {
        self.write(w, row, true)
    }

    /// Writes `row`: returns `true` when its key was already present, after replacing the row if `replace`, else
    /// without changing anything.
    fn write(
        &self,
        w: &mut WriteTxn<'_>,
        row: &[Option<Value>],
        replace: bool,
    ) -> Result<bool, TableError> {
        check_row(&self.def, row)?;
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        // A probe first: the size check runs before any DOC chain is written, so a refused row writes nothing.
        let probe = self.entry::<crossdb_access::Writer<'_>>(row, None)?;
        check_size(&self.tree, &probe.0, &probe.1)?;
        let old = self.tree.get(&p, &probe.0)?;
        if old.is_some() && !replace {
            return Ok(true);
        }
        let after = self.entry(row, Some(&mut p))?;
        match old {
            None => {
                self.tree.insert(&mut p, &after.0, &after.1)?;
                Ok(false)
            }
            Some(old_value) => {
                let mut chains = Vec::new();
                self.decode(&p, &old_value, Some(&mut chains))?;
                stored::free(&mut p, &chains)?;
                put(&self.tree, &mut p, &(after.0.clone(), old_value), &after)?;
                Ok(true)
            }
        }
    }

    /// Deletes the row whose primary key is `key`. Returns whether there was one.
    pub fn delete(&self, w: &mut WriteTxn<'_>, key: &[Option<Value>]) -> Result<bool, TableError> {
        let k = self.key_bytes(key)?;
        let mut pages = w.pages();
        let mut p = QuietMut(&mut pages);
        let Some(value) = self.tree.get(&p, &k)? else {
            return Ok(false);
        };
        let mut chains = Vec::new();
        self.decode(&p, &value, Some(&mut chains))?;
        stored::free(&mut p, &chains)?;
        self.tree.delete(&mut p, &k)?;
        Ok(true)
    }

    /// The rows whose keys are between `low` and `high`, in key order or its reverse. A bound holds the values of the
    /// key's first one or more columns.
    pub fn scan<'p, P: Pages>(
        &self,
        p: &'p P,
        low: KeyBound<'_>,
        high: KeyBound<'_>,
        dir: Direction,
    ) -> Result<KvScan<'p, P>, TableError> {
        let (lo, hi) = byte_bounds(&self.key_columns, low, high)?;
        Ok(KvScan {
            table: self.clone(),
            pages: p,
            inner: self.tree.scan(p, as_ref(&lo), as_ref(&hi), dir)?,
        })
    }

    fn key_bytes(&self, key: &[Option<Value>]) -> Result<Vec<u8>, TableError> {
        if key.len() != self.key_columns.len() {
            return Err(TableError::row(format!(
                "the primary key has {} columns and the key has {} values",
                self.key_columns.len(),
                key.len()
            )));
        }
        Ok(key::encode(&self.key_columns, key)?)
    }

    /// A row's entry: its key bytes and its `row-record/2` record. With a writer, values too large to store inline
    /// are written to new `DOC` chains; without one, the entry is a probe.
    fn entry<W: crossdb_access::PagesMut>(
        &self,
        row: &[Option<Value>],
        w: Option<&mut W>,
    ) -> Result<(Vec<u8>, Vec<u8>), TableError> {
        let k = key_of(&self.key_columns, &self.def.primary_key, row)?;
        let max = stored::max_record(&self.tree, &k, 0);
        let v = stored::encode(
            &self.types,
            row,
            self.def.schema_version,
            self.def.node_class,
            max,
            w,
        )?;
        Ok((k, v))
    }

    fn decode<P: Pages>(
        &self,
        p: &P,
        value: &[u8],
        chains: Option<&mut Vec<crossdb_types::record::Overflowed>>,
    ) -> Result<Vec<Option<Value>>, TableError> {
        stored::decode(&self.types, value, self.def.node_class, p, chains)
    }
}

/// A key-value table's rows in key order or its reverse.
pub struct KvScan<'p, P: Pages> {
    table: KvTable,
    pages: &'p P,
    inner: Scan<'p, P>,
}

impl<P: Pages> Iterator for KvScan<'_, P> {
    type Item = Result<Vec<Option<Value>>, TableError>;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.inner.next()?;
        Some(
            item.map_err(TableError::from)
                .and_then(|(_, v)| self.table.decode(self.pages, &v, None)),
        )
    }
}
