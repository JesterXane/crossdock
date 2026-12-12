//! Where scans read rows (DB 41 decisions 5 and 23): the read-only [`TableSource`] trait and [`MemTable`], the
//! in-memory implementation the tests and the demo use. The storage tickets implement the trait over DB 13's pages,
//! DB 14's buffer pool and DB 18's indexes.
//!
//! A source hands out a table's rows in **morsels** of about [`MORSEL_ROWS`] rows, so the dispenser can share a scan
//! between cores, and serves the index seeks and ranges DB 46's planner chooses: an equality on a prefix of an index's
//! columns, and optionally a range on the next one. Every access's conjuncts are also applied again as a filter
//! above it, so a source may return a superset of the matching rows (never fewer).

use std::collections::{BTreeMap, HashMap};
use std::ops::Bound;
use std::sync::{Arc, RwLock};

use crossdb_ir::op::QName;
use crossdb_types::key::{self, KeyColumn};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Collation;

use crate::error::{ExecError, Result};
use crate::vector::{Batch, BatchBuilder, VECTOR_SIZE};

/// The rows of one morsel (HyPer's paper uses morsels of about 100,000 tuples; DuckDB's row groups hold 122,880 rows).
/// A morsel is read as batches of [`VECTOR_SIZE`] rows.
pub const MORSEL_ROWS: usize = 16 * VECTOR_SIZE;

/// One end of an index range.
#[derive(Clone, Debug, PartialEq)]
pub enum RangeEnd {
    Unbounded,
    Included(Value),
    Excluded(Value),
}

/// An index read: equality values on the leading columns, then an optional range on the next column. With no
/// equality values and no range it reads every row: an index scan (DB 42 decision 17).
///
/// The rows come in the key order of the index read (`row-key/1`: ascending, NULLs first, each text column under its
/// collation), rows with equal keys in the order they were inserted, so a merge join or sorted aggregation can
/// rely on it.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexRead {
    /// The table positions of the index columns read, in index order (DB 46's `seek_columns`).
    pub columns: Vec<usize>,
    /// Every column of the index to read, in index order (its key order); empty: any index whose columns start
    /// with `columns`.
    pub index: Vec<usize>,
    /// The equality values, one per column of `columns`, or one fewer when `range` is set (the last column has the
    /// range). A NULL equality value matches no row.
    pub equal: Vec<Option<Value>>,
    pub range: Option<(RangeEnd, RangeEnd)>,
}

/// A table the executor can read.
pub trait TableSource: Send + Sync {
    /// The table's column types, in table order.
    fn types(&self) -> Vec<Type>;
    /// The rows now (for progress and morsel counts).
    fn row_count(&self) -> usize;
    /// The number of morsels a scan has.
    fn morsels(&self) -> usize {
        self.row_count().div_ceil(MORSEL_ROWS).max(1)
    }
    /// Morsel `m`'s rows, projected to the table positions `cols`, as batches of at most [`VECTOR_SIZE`] rows.
    fn scan(&self, m: usize, cols: &[usize]) -> Result<Vec<Batch>>;
    /// The rows an index read matches (a superset is allowed), projected to `cols`, in the key order of
    /// `read.index` (or of `read.columns` when it is empty).
    fn read(&self, read: &IndexRead, cols: &[usize]) -> Result<Vec<Batch>>;
}

/// The tables a query reads, by name.
pub trait Tables: Send + Sync {
    fn source(&self, name: &QName) -> Option<Arc<dyn TableSource>>;
}

/// Tables in memory, by name.
#[derive(Default)]
pub struct MemTables {
    tables: RwLock<HashMap<QName, Arc<MemTable>>>,
}

impl MemTables {
    pub fn new() -> MemTables {
        MemTables::default()
    }

    pub fn insert(&self, name: QName, table: Arc<MemTable>) {
        self.tables
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(name, table);
    }

    pub fn get(&self, name: &QName) -> Option<Arc<MemTable>> {
        self.tables
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(name)
            .cloned()
    }
}

impl Tables for MemTables {
    fn source(&self, name: &QName) -> Option<Arc<dyn TableSource>> {
        self.get(name).map(|t| t as Arc<dyn TableSource>)
    }
}

/// One sorted index of a [`MemTable`]: `row-key/1` bytes of its columns to the rows that have them.
struct MemIndex {
    columns: Vec<usize>,
    keys: Vec<KeyColumn>,
    map: BTreeMap<Vec<u8>, Vec<u32>>,
}

/// A table in memory: rows of values, with sorted indexes on column lists.
pub struct MemTable {
    types: Vec<Type>,
    collations: Vec<Option<Collation>>,
    rows: RwLock<Vec<Vec<Option<Value>>>>,
    indexes: RwLock<Vec<MemIndex>>,
}

impl MemTable {
    /// An empty table of these column types; `collations` gives each `TEXT` column's collation name (or `None`).
    pub fn new(types: Vec<Type>, collations: Vec<Option<String>>) -> Result<MemTable> {
        let mut cs = Vec::with_capacity(types.len());
        for (i, _) in types.iter().enumerate() {
            cs.push(match collations.get(i).cloned().flatten() {
                Some(n) => Some(
                    Collation::resolve(&n)
                        .map_err(|e| ExecError::internal(format!("collation {n}: {e}")))?,
                ),
                None => None,
            });
        }
        Ok(MemTable {
            types,
            collations: cs,
            rows: RwLock::new(Vec::new()),
            indexes: RwLock::new(Vec::new()),
        })
    }

    /// A table shaped like a catalog table, with an index for its primary key, each unique key and `indexes`.
    pub fn for_table(
        t: &crossdb_catalog::Table,
        indexes: &[crossdb_catalog::Index],
    ) -> Result<MemTable> {
        let m = MemTable::new(
            t.columns.iter().map(|c| c.ty.clone()).collect(),
            t.columns.iter().map(|c| c.collation.clone()).collect(),
        )?;
        for k in t.primary_key.iter().chain(t.unique.iter()) {
            m.add_index(k.columns.clone())?;
        }
        for i in indexes {
            m.add_index(i.columns.iter().map(|c| c.0).collect())?;
        }
        Ok(m)
    }

    fn key_columns(&self, columns: &[usize]) -> Vec<KeyColumn> {
        columns
            .iter()
            .map(|c| KeyColumn {
                ty: self.types[*c].clone(),
                descending: false,
                nulls_last: false,
                collation: self.collations[*c].clone(),
            })
            .collect()
    }

    /// Adds a sorted index on the table positions `columns`.
    pub fn add_index(&self, columns: Vec<usize>) -> Result<()> {
        let keys = self.key_columns(&columns);
        let mut map: BTreeMap<Vec<u8>, Vec<u32>> = BTreeMap::new();
        for (r, row) in self.read_rows().iter().enumerate() {
            let vals: Vec<Option<Value>> = columns.iter().map(|c| row[*c].clone()).collect();
            map.entry(encode(&keys, &vals)?).or_default().push(r as u32);
        }
        self.indexes
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .push(MemIndex { columns, keys, map });
        Ok(())
    }

    fn read_rows(&self) -> std::sync::RwLockReadGuard<'_, Vec<Vec<Option<Value>>>> {
        self.rows.read().unwrap_or_else(|p| p.into_inner())
    }

    /// Appends rows, checking each value against its column's type.
    pub fn insert(&self, new: Vec<Vec<Option<Value>>>) -> Result<()> {
        let mut rows = self.rows.write().unwrap_or_else(|p| p.into_inner());
        let mut idx = self.indexes.write().unwrap_or_else(|p| p.into_inner());
        for row in new {
            if row.len() != self.types.len() {
                return Err(ExecError::internal("a row has the wrong number of columns"));
            }
            for (v, ty) in row.iter().zip(&self.types) {
                if let Some(v) = v {
                    v.check(ty)?;
                }
            }
            let r = rows.len() as u32;
            for i in idx.iter_mut() {
                let vals: Vec<Option<Value>> = i.columns.iter().map(|c| row[*c].clone()).collect();
                i.map.entry(encode(&i.keys, &vals)?).or_default().push(r);
            }
            rows.push(row);
        }
        Ok(())
    }

    fn batches(&self, rows: impl Iterator<Item = usize>, cols: &[usize]) -> Result<Vec<Batch>> {
        let all = self.read_rows();
        let types: Vec<Type> = cols.iter().map(|c| self.types[*c].clone()).collect();
        let mut b = BatchBuilder::new(&types);
        let mut out = Vec::new();
        let mut empty_cols = 0usize;
        for r in rows {
            if cols.is_empty() {
                empty_cols += 1;
                if empty_cols == VECTOR_SIZE {
                    out.push(Batch::rows_only(empty_cols));
                    empty_cols = 0;
                }
                continue;
            }
            for (i, c) in cols.iter().enumerate() {
                b.push_value(i, all[r][*c].as_ref())?;
            }
            b.end_row();
            if b.is_full() {
                out.push(b.finish());
            }
        }
        if cols.is_empty() {
            if empty_cols > 0 {
                out.push(Batch::rows_only(empty_cols));
            }
        } else if let Some(last) = b.take() {
            out.push(last);
        }
        Ok(out)
    }
}

fn encode(keys: &[KeyColumn], vals: &[Option<Value>]) -> Result<Vec<u8>> {
    key::encode(keys, vals).map_err(|e| ExecError::internal(e.to_string()))
}

impl TableSource for MemTable {
    fn types(&self) -> Vec<Type> {
        self.types.clone()
    }

    fn row_count(&self) -> usize {
        self.read_rows().len()
    }

    fn scan(&self, m: usize, cols: &[usize]) -> Result<Vec<Batch>> {
        let n = self.row_count();
        let start = (m * MORSEL_ROWS).min(n);
        let end = ((m + 1) * MORSEL_ROWS).min(n);
        self.batches(start..end, cols)
    }

    fn read(&self, read: &IndexRead, cols: &[usize]) -> Result<Vec<Batch>> {
        // An equality on NULL matches nothing.
        if read.equal.iter().any(Option::is_none) {
            return Ok(Vec::new());
        }
        let idx = self.indexes.read().unwrap_or_else(|p| p.into_inner());
        let found = if read.index.is_empty() {
            idx.iter().find(|i| {
                i.columns.len() >= read.columns.len() && i.columns.starts_with(&read.columns)
            })
        } else {
            idx.iter().find(|i| i.columns == read.index)
        };
        let Some(index) = found else {
            // No such index: every row is a superset of the matches, put in the key order promised.
            let order = if read.index.is_empty() {
                read.columns.clone()
            } else {
                read.index.clone()
            };
            let keys = self.key_columns(&order);
            let all = self.read_rows();
            let mut keyed = Vec::with_capacity(all.len());
            for (r, row) in all.iter().enumerate() {
                let vals: Vec<Option<Value>> = order.iter().map(|c| row[*c].clone()).collect();
                keyed.push((encode(&keys, &vals)?, r));
            }
            drop(all);
            drop(idx);
            keyed.sort();
            return self.batches(keyed.into_iter().map(|(_, r)| r), cols);
        };
        let eq = read.equal.len();
        let prefix = encode(&index.keys[..eq], &read.equal)?;
        let mut rows: Vec<usize> = Vec::new();
        let upper: Bound<Vec<u8>> = match prefix_successor(&prefix) {
            Some(s) => Bound::Excluded(s),
            None => Bound::Unbounded,
        };
        let range_col = read.range.as_ref().map(|r| (eq, r));
        let all = self.read_rows();
        for (_, rs) in index.map.range((Bound::Included(prefix.clone()), upper)) {
            for r in rs {
                let r = *r as usize;
                if let Some((pos, (lo, hi))) = &range_col {
                    let col = index.columns[*pos];
                    let Some(v) = &all[r][col] else { continue };
                    let coll = self.collations[col].as_ref();
                    if !within(v, lo, hi, coll) {
                        continue;
                    }
                }
                rows.push(r);
            }
        }
        drop(all);
        drop(idx);
        self.batches(rows.into_iter(), cols)
    }
}

/// The smallest byte string greater than every string that starts with `p`, if any.
fn prefix_successor(p: &[u8]) -> Option<Vec<u8>> {
    let mut s = p.to_vec();
    while let Some(last) = s.pop() {
        if last < 0xFF {
            s.push(last + 1);
            return Some(s);
        }
    }
    None
}

fn cmp(a: &Value, b: &Value, coll: Option<&Collation>) -> Option<std::cmp::Ordering> {
    match coll {
        Some(c) => key::sql_cmp_collated(a, b, c),
        None => key::sql_cmp(a, b),
    }
}

fn within(v: &Value, lo: &RangeEnd, hi: &RangeEnd, coll: Option<&Collation>) -> bool {
    use std::cmp::Ordering::*;
    let lo_ok = match lo {
        RangeEnd::Unbounded => true,
        RangeEnd::Included(b) => matches!(cmp(v, b, coll), Some(Greater | Equal)),
        RangeEnd::Excluded(b) => matches!(cmp(v, b, coll), Some(Greater)),
    };
    let hi_ok = match hi {
        RangeEnd::Unbounded => true,
        RangeEnd::Included(b) => matches!(cmp(v, b, coll), Some(Less | Equal)),
        RangeEnd::Excluded(b) => matches!(cmp(v, b, coll), Some(Less)),
    };
    lo_ok && hi_ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> MemTable {
        let t = MemTable::new(vec![Type::Int64, Type::Text], vec![None, None]).unwrap();
        t.add_index(vec![1, 0]).unwrap();
        let rows = (0..100_000i64)
            .map(|i| {
                vec![
                    Some(Value::Int64(i)),
                    Some(Value::Text(format!("g{}", i % 10))),
                ]
            })
            .collect();
        t.insert(rows).unwrap();
        t
    }

    #[test]
    fn scans_cover_every_row_once_in_morsels() {
        let t = table();
        assert_eq!(t.morsels(), 100_000usize.div_ceil(MORSEL_ROWS));
        let mut seen = 0;
        for m in 0..t.morsels() {
            for b in t.scan(m, &[0]).unwrap() {
                assert!(b.len() <= VECTOR_SIZE);
                seen += b.len();
            }
        }
        assert_eq!(seen, 100_000);
    }

    #[test]
    fn seeks_and_ranges_use_the_index() {
        let t = table();
        let seek = IndexRead {
            columns: vec![1],
            index: Vec::new(),
            equal: vec![Some(Value::Text("g3".into()))],
            range: None,
        };
        let n: usize = t.read(&seek, &[0]).unwrap().iter().map(Batch::len).sum();
        assert_eq!(n, 10_000);
        let range = IndexRead {
            columns: vec![1, 0],
            index: Vec::new(),
            equal: vec![Some(Value::Text("g3".into()))],
            range: Some((
                RangeEnd::Included(Value::Int64(13)),
                RangeEnd::Excluded(Value::Int64(53)),
            )),
        };
        let rows: Vec<_> = t
            .read(&range, &[0])
            .unwrap()
            .iter()
            .flat_map(|b| b.rows().unwrap())
            .collect();
        assert_eq!(
            rows,
            vec![
                vec![Some(Value::Int64(13))],
                vec![Some(Value::Int64(23))],
                vec![Some(Value::Int64(33))],
                vec![Some(Value::Int64(43))]
            ]
        );
        let null = IndexRead {
            columns: vec![1],
            index: Vec::new(),
            equal: vec![None],
            range: None,
        };
        assert!(t.read(&null, &[0]).unwrap().is_empty());
    }
}
