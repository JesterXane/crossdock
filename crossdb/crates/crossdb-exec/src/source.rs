//! Where scans read rows and data changes write them (DB 41 decisions 5 and 23; DB 42 decisions 8 and 9): the
//! [`TableSource`] trait, its write side [`TableSink`], and [`MemTable`] and [`MemTables`], the in-memory
//! implementation the tests and the demo use. The storage tickets implement the trait over DB 13's pages,
//! DB 14's buffer pool and DB 18's indexes.
//!
//! A source hands out a table's rows in **morsels** of about [`MORSEL_ROWS`] rows, so the dispenser can share a scan
//! between cores, and serves the index seeks and ranges DB 46's planner chooses: an equality on a prefix of an index's
//! columns, and optionally a range on the next one. Every access's conjuncts are also applied again as a filter
//! above it, so a source may return a superset of the matching rows (never fewer).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Bound;
use std::sync::{Arc, Mutex, RwLock};

use crossdb_catalog::Ident;

use crossdb_ir::op::QName;
use crossdb_types::key::{self, KeyColumn};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Collation;

use crate::error::{At, ExecError, Result};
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
/// A read of a path or inverted index (DB 18 decisions 280 to 282) names the index and gives its [`Seek`]s over the
/// index's key columns instead; its rows come in row id order, each once.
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
    /// A path or inverted index, by name: then `seeks` is read instead of `columns`, `equal` and `range`.
    pub name: Option<String>,
    /// The seeks of a named read; a row any of them finds is read.
    pub seeks: Vec<Seek>,
}

/// One seek of a named index read: equality values on the index's leading key columns, then an optional range on
/// the next one. A NULL equality value finds nothing.
#[derive(Clone, Debug, PartialEq)]
pub struct Seek {
    pub equal: Vec<Option<Value>>,
    pub range: Option<(RangeEnd, RangeEnd)>,
}

/// A row's id: opaque to the executor, stable while the row lives (DB 42 decision 8). A scan returns it for the
/// table position [`ROWID`].
pub type RowId = i64;

/// The table position a scan or index read is asked for to get each row's [`RowId`], as an `INT64`.
pub const ROWID: usize = usize::MAX;

/// A row's values, one per table column in table order.
pub type Row = Vec<Option<Value>>;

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
    /// Morsel `m`'s rows, projected to the table positions `cols` ([`ROWID`] for the row id), as batches of at most
    /// [`VECTOR_SIZE`] rows.
    fn scan(&self, m: usize, cols: &[usize]) -> Result<Vec<Batch>>;
    /// The rows an index read matches (a superset is allowed), projected to `cols`, in the key order of
    /// `read.index` (or of `read.columns` when it is empty).
    fn read(&self, read: &IndexRead, cols: &[usize]) -> Result<Vec<Batch>>;
    /// The live rows with these ids, projected to `cols`, in the order asked; an id with no live row is skipped
    /// (DB 18 decision 244).
    fn rows(&self, ids: &[RowId], cols: &[usize]) -> Result<Vec<Batch>>;
    /// For an edge table of a property graph: the edges that leave (`Out`) or reach (`In`) the node row `node` of
    /// its source or destination table, as (the node at the other end, the edge), in that order (DB 18 decision
    /// 242). `None` when the table has no adjacency index, so the caller reads the endpoint columns instead.
    fn adjacency(&self, dir: AdjDir, node: RowId) -> Result<Option<Vec<(RowId, RowId)>>> {
        let _ = (dir, node);
        Ok(None)
    }
}

/// An adjacency direction: edges by their source (`Out`) or by their destination (`In`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AdjDir {
    Out,
    In,
}

/// The tables a query reads, by name.
pub trait Tables: Send + Sync {
    fn source(&self, name: &QName) -> Option<Arc<dyn TableSource>>;
    /// The write side, for data changes; `None` when the tables are read-only.
    fn sink(&self) -> Option<&dyn TableSink> {
        None
    }
}

/// One statement's changes to one table: rows deleted, rows updated (each with all its new values) and rows
/// inserted. They are applied together or not at all.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    pub delete: Vec<RowId>,
    pub update: Vec<(RowId, Row)>,
    pub insert: Vec<Row>,
}

/// The write side of the tables (DB 42 decisions 8 and 9). The executor gathers all of a statement's changes to a
/// table first and hands them over in one [`TableSink::write`], so a statement never sees its own writes. The sink
/// checks primary, unique and foreign keys (`CQ-DML-0003`, `CQ-DML-0004`) against the table as the changes would
/// leave it, before writing anything, so a failed statement changes nothing.
pub trait TableSink: Send + Sync {
    /// The table's catalog definition: its columns, defaults, checks and keys.
    fn definition(&self, table: &QName) -> Option<Arc<crossdb_catalog::Table>>;
    /// The registered JSON Schemas, which a column's `JSON SCHEMA` names and its `$ref`s reach (DB 18). A column
    /// naming a schema that isn't here fails the statement.
    fn json_schemas(&self) -> Vec<Arc<crossdb_catalog::JsonSchema>> {
        Vec::new()
    }
    /// The current rows with these ids, in the same order.
    fn rows(&self, table: &QName, ids: &[RowId]) -> Result<Vec<Row>>;
    /// The next value of the identity column at table position `col` (1, 2, 3, …).
    fn next_identity(&self, table: &QName, col: usize) -> Result<i64>;
    /// Checks and applies one statement's changes; returns the inserted rows' ids, in order.
    fn write(&self, table: &QName, changes: Changes) -> Result<Vec<RowId>>;

    /// Inserts rows; returns their ids.
    fn insert(&self, table: &QName, rows: Vec<Row>) -> Result<Vec<RowId>> {
        self.write(
            table,
            Changes {
                insert: rows,
                ..Changes::default()
            },
        )
    }

    /// Replaces each row with the values given (all of its columns).
    fn update(&self, table: &QName, ids: Vec<RowId>, rows: Vec<Row>) -> Result<()> {
        let update = ids.into_iter().zip(rows).collect();
        self.write(
            table,
            Changes {
                update,
                ..Changes::default()
            },
        )
        .map(|_| ())
    }

    /// Deletes rows.
    fn delete(&self, table: &QName, ids: Vec<RowId>) -> Result<()> {
        self.write(
            table,
            Changes {
                delete: ids,
                ..Changes::default()
            },
        )
        .map(|_| ())
    }
}

/// Tables in memory, by name.
#[derive(Default)]
pub struct MemTables {
    tables: RwLock<HashMap<QName, Arc<MemTable>>>,
    json_schemas: RwLock<Vec<Arc<crossdb_catalog::JsonSchema>>>,
}

impl MemTables {
    pub fn new() -> MemTables {
        MemTables::default()
    }

    /// Sets the registered JSON Schemas, as the catalog holds them.
    pub fn set_json_schemas(&self, schemas: Vec<Arc<crossdb_catalog::JsonSchema>>) {
        *self.json_schemas.write().unwrap_or_else(|p| p.into_inner()) = schemas;
    }

    pub fn insert(&self, name: QName, table: Arc<MemTable>) {
        self.tables
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(name, table);
    }

    /// Removes a table.
    pub fn remove(&self, name: &QName) -> Option<Arc<MemTable>> {
        self.tables
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(name)
    }

    /// The tables' names.
    pub fn names(&self) -> Vec<QName> {
        self.tables
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// Whether the table has a sorted index on exactly these table positions.
    pub fn has_index(&self, name: &QName, columns: &[usize]) -> bool {
        self.get(name).is_some_and(|t| {
            t.indexes
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .any(|i| i.is_on(columns))
        })
    }

    pub fn get(&self, name: &QName) -> Option<Arc<MemTable>> {
        self.tables
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(name)
            .cloned()
    }
}

impl MemTables {
    /// Makes every edge table of `graph` answer [`TableSource::adjacency`] (DB 18 decision 242), as `CREATE
    /// PROPERTY GRAPH` does over stored tables (decision 234).
    pub fn add_graph(&self, graph: &crossdb_catalog::PropertyGraph) -> Result<()> {
        let qname =
            |n: &crossdb_catalog::Name| QName(n.parts.iter().map(|p| p.text.clone()).collect());
        let table = |n: &crossdb_catalog::Name| {
            self.get(&qname(n)).ok_or_else(|| {
                ExecError::internal(format!(
                    "the graph's table {} has no source",
                    qname(n).0.join(".")
                ))
            })
        };
        for et in &graph.edges {
            let Some((src, dst)) = &et.endpoints else {
                continue;
            };
            let end = |e: &crossdb_catalog::Endpoint| -> Result<MemEndpoint> {
                let v = graph
                    .vertices
                    .iter()
                    .find(|v| v.alias.matches(&e.vertex))
                    .ok_or_else(|| ExecError::internal("an edge endpoint names no vertex table"))?;
                Ok(MemEndpoint {
                    node: table(&v.table)?,
                    columns: e.columns.clone(),
                    referenced: e.referenced.clone(),
                })
            };
            table(&et.table)?.set_adjacency(end(src)?, end(dst)?)?;
        }
        Ok(())
    }
}

impl Tables for MemTables {
    fn source(&self, name: &QName) -> Option<Arc<dyn TableSource>> {
        self.get(name).map(|t| t as Arc<dyn TableSource>)
    }

    fn sink(&self) -> Option<&dyn TableSink> {
        Some(self)
    }
}

/// One sorted index of a [`MemTable`]: `row-key/1` bytes of its key to the live rows that have it, in row id
/// order. A path or inverted index (DB 18) is named, and its document key part gives a row one key per distinct
/// tuple of values, as `crossdb-table`'s path indexes do (decisions 202 and 203).
struct MemIndex {
    /// Its column parts, in key order.
    columns: Vec<usize>,
    /// For a path or inverted index: its name and its document key part.
    named: Option<(String, DocPart)>,
    keys: Vec<KeyColumn>,
    map: BTreeMap<Vec<u8>, Vec<u32>>,
}

/// A path or inverted index's document key part: where its key columns go among the column parts, and how a row's
/// values for them are found.
pub(crate) struct DocPart {
    at: usize,
    values: DocValues,
}

enum DocValues {
    Path(crate::pathkey::PathValues),
    Inverted(crate::pathkey::InvertedValues),
}

fn filter_err(e: crate::filter::FilterError) -> ExecError {
    match e {
        crate::filter::FilterError::Exec(e) => e,
        other => ExecError::internal(other.to_string()),
    }
}

impl MemIndex {
    /// The distinct keys `row` has: one for a column index, one per distinct tuple of its document key part's
    /// values for a path or inverted index (none when it has no value).
    fn keys_of(&self, row: &[Option<Value>]) -> Result<Vec<Vec<u8>>> {
        let cols = pick(row, &self.columns);
        let Some((_, part)) = &self.named else {
            return Ok(vec![encode(&self.keys, &cols)?]);
        };
        let tuples: Vec<Vec<Option<Value>>> = match &part.values {
            DocValues::Path(p) => p
                .eval(row)
                .map_err(filter_err)?
                .into_iter()
                .map(|v| vec![Some(v)])
                .collect(),
            DocValues::Inverted(p) => p
                .eval(row)
                .map_err(filter_err)?
                .into_iter()
                .map(|(path, v)| vec![Some(Value::Text(path)), v])
                .collect(),
        };
        let mut out = Vec::with_capacity(tuples.len());
        for t in tuples {
            let mut vals = cols.clone();
            let at = part.at.min(vals.len());
            vals.splice(at..at, t);
            let k = encode(&self.keys, &vals)?;
            if !out.contains(&k) {
                out.push(k);
            }
        }
        Ok(out)
    }

    fn add(&mut self, row: &[Option<Value>], r: u32) -> Result<()> {
        for k in self.keys_of(row)? {
            let ids = self.map.entry(k).or_default();
            let at = ids.partition_point(|x| *x < r);
            ids.insert(at, r);
        }
        Ok(())
    }

    fn remove(&mut self, row: &[Option<Value>], r: u32) -> Result<()> {
        for k in self.keys_of(row)? {
            if let Some(ids) = self.map.get_mut(&k) {
                ids.retain(|x| *x != r);
                if ids.is_empty() {
                    self.map.remove(&k);
                }
            }
        }
        Ok(())
    }

    /// A column index on exactly `columns`.
    fn is_on(&self, columns: &[usize]) -> bool {
        self.named.is_none() && self.columns == columns
    }

    /// The rows one seek of a named read finds, added to `out`.
    fn seek(&self, seek: &Seek, out: &mut Vec<u32>) -> Result<()> {
        if seek.equal.iter().any(Option::is_none) {
            return Ok(());
        }
        let eq = seek.equal.len();
        if eq > self.keys.len() || (seek.range.is_some() && eq >= self.keys.len()) {
            return Err(ExecError::internal(
                "a seek has more values than its index has key columns",
            ));
        }
        let prefix = encode(&self.keys[..eq], &seek.equal)?;
        let after = |p: &[u8]| match prefix_successor(p) {
            Some(s) => Bound::Excluded(s),
            None => Bound::Unbounded,
        };
        let (lo, hi) = match &seek.range {
            None => (Bound::Included(prefix.clone()), after(&prefix)),
            Some((lo, hi)) => {
                // In a descending key column the larger value comes first.
                let (lo, hi) = if self.keys[eq].descending {
                    (hi, lo)
                } else {
                    (lo, hi)
                };
                let with = |v: &Value| -> Result<Vec<u8>> {
                    let mut vals = seek.equal.clone();
                    vals.push(Some(v.clone()));
                    encode(&self.keys[..=eq], &vals)
                };
                let lo = match lo {
                    RangeEnd::Unbounded => Bound::Included(prefix.clone()),
                    RangeEnd::Included(v) => Bound::Included(with(v)?),
                    RangeEnd::Excluded(v) => match after(&with(v)?) {
                        Bound::Excluded(s) => Bound::Included(s),
                        _ => return Ok(()),
                    },
                };
                let hi = match hi {
                    RangeEnd::Unbounded => after(&prefix),
                    RangeEnd::Included(v) => after(&with(v)?),
                    RangeEnd::Excluded(v) => Bound::Excluded(with(v)?),
                };
                (lo, hi)
            }
        };
        if let (Bound::Included(a), Bound::Excluded(b)) = (&lo, &hi)
            && a >= b
        {
            return Ok(());
        }
        for (_, rs) in self.map.range((lo, hi)) {
            out.extend_from_slice(rs);
        }
        Ok(())
    }
}

/// The values of the table positions `cols` of a row.
fn pick(row: &[Option<Value>], cols: &[usize]) -> Vec<Option<Value>> {
    cols.iter().map(|c| row[*c].clone()).collect()
}

/// A table in memory: rows of values, with sorted indexes on column lists.
pub struct MemTable {
    types: Vec<Type>,
    collations: Vec<Option<Collation>>,
    /// Rows by row id; a deleted row's slot is `None`, so ids stay stable.
    rows: RwLock<Vec<Option<Row>>>,
    /// The catalog definition, for a table made by [`MemTable::for_table`]: what data changes check.
    def: Option<Arc<crossdb_catalog::Table>>,
    /// The last value each identity column gave, by table position.
    identity: Mutex<HashMap<usize, i64>>,
    indexes: RwLock<Vec<MemIndex>>,
    /// For an edge table: its two endpoints, so it can answer [`TableSource::adjacency`].
    adjacency: RwLock<Option<Arc<(MemEndpoint, MemEndpoint)>>>,
}

/// One end of an in-memory edge table: the node table, the edge table's columns and the node table's columns
/// they match, in the same order.
#[derive(Clone)]
pub struct MemEndpoint {
    pub node: Arc<MemTable>,
    pub columns: Vec<usize>,
    pub referenced: Vec<usize>,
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
            def: None,
            identity: Mutex::new(HashMap::new()),
            indexes: RwLock::new(Vec::new()),
            adjacency: RwLock::new(None),
        })
    }

    /// A table shaped like a catalog table, with an index for its primary key, each unique key and `indexes`. It
    /// keeps the definition, so data changes through [`MemTables`] check its keys.
    pub fn for_table(
        t: &crossdb_catalog::Table,
        indexes: &[crossdb_catalog::Index],
    ) -> Result<MemTable> {
        let mut m = MemTable::new(
            t.columns.iter().map(|c| c.ty.clone()).collect(),
            t.columns.iter().map(|c| c.collation.clone()).collect(),
        )?;
        m.def = Some(Arc::new(t.clone()));
        for k in t.primary_key.iter().chain(t.unique.iter()) {
            m.add_index(k.columns.clone())?;
        }
        for i in indexes {
            m.add_catalog_index(i)?;
        }
        Ok(m)
    }

    /// Adds a sorted index for a catalog index: a column index, or a named path or inverted index (DB 18).
    pub fn add_catalog_index(&self, i: &crossdb_catalog::Index) -> Result<()> {
        let columns: Vec<usize> = i.columns.iter().map(|c| c.0).collect();
        let (at, values, keys) = match &i.kind {
            crossdb_catalog::IndexKind::Columns => return self.add_index(columns),
            crossdb_catalog::IndexKind::Path(p) => {
                let values = crate::pathkey::PathValues::new(
                    p.column,
                    &self.types[p.column],
                    &p.path,
                    p.steps.clone(),
                    p.ty.clone(),
                )
                .map_err(filter_err)?;
                let key = KeyColumn {
                    ty: p.ty.clone(),
                    descending: !p.asc,
                    nulls_last: false,
                    collation: None,
                };
                (p.at, DocValues::Path(values), vec![key])
            }
            crossdb_catalog::IndexKind::Inverted { column } => {
                let values = crate::pathkey::InvertedValues::new(*column, &self.types[*column])
                    .map_err(filter_err)?;
                let key = |ty: Type| KeyColumn {
                    ty,
                    descending: false,
                    nulls_last: false,
                    collation: None,
                };
                (
                    0,
                    DocValues::Inverted(values),
                    vec![key(Type::Text), key(Type::Any)],
                )
            }
        };
        let name = i
            .name
            .parts
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join(".");
        if self.has_named_index(&name) {
            return Ok(());
        }
        let mut all_keys = self.key_columns(&columns);
        let at = at.min(all_keys.len());
        all_keys.splice(at..at, keys);
        let mut index = MemIndex {
            columns,
            named: Some((name, DocPart { at, values })),
            keys: all_keys,
            map: BTreeMap::new(),
        };
        for (r, row) in self.read_rows().iter().enumerate() {
            if let Some(row) = row {
                index.add(row, r as u32)?;
            }
        }
        self.indexes
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .push(index);
        Ok(())
    }

    /// Whether the table has the path or inverted index `name`.
    pub fn has_named_index(&self, name: &str) -> bool {
        self.indexes
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|i| i.named.as_ref().is_some_and(|(n, _)| n == name))
    }

    /// The catalog definition, for a table made by [`MemTable::for_table`].
    pub fn definition(&self) -> Option<&Arc<crossdb_catalog::Table>> {
        self.def.as_ref()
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
        let mut index = MemIndex {
            columns,
            named: None,
            keys,
            map: BTreeMap::new(),
        };
        for (r, row) in self.read_rows().iter().enumerate() {
            if let Some(row) = row {
                index.add(row, r as u32)?;
            }
        }
        self.indexes
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .push(index);
        Ok(())
    }

    /// Makes this table an edge table from `source` to `destination` (DB 18 decision 242). Its adjacency is kept
    /// by sorted indexes on both endpoints' columns, here and on the node tables, which every write maintains, so
    /// it is current after every change.
    pub fn set_adjacency(&self, source: MemEndpoint, destination: MemEndpoint) -> Result<()> {
        for e in [&source, &destination] {
            if e.columns.len() != e.referenced.len() || e.columns.is_empty() {
                return Err(ExecError::internal(
                    "an edge endpoint's columns and the node columns they match differ in number",
                ));
            }
            self.ensure_index(&e.columns)?;
            e.node.ensure_index(&e.referenced)?;
        }
        *self.adjacency.write().unwrap_or_else(|p| p.into_inner()) =
            Some(Arc::new((source, destination)));
        Ok(())
    }

    fn ensure_index(&self, columns: &[usize]) -> Result<()> {
        let has = self
            .indexes
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|i| i.is_on(columns));
        if has {
            Ok(())
        } else {
            self.add_index(columns.to_vec())
        }
    }

    /// The live rows whose values on `columns` (an index's exact columns) are `vals`; none when one is NULL.
    fn ids_with(&self, columns: &[usize], vals: &[Option<Value>]) -> Result<Vec<usize>> {
        if vals.iter().any(Option::is_none) {
            return Ok(Vec::new());
        }
        let idx = self.indexes.read().unwrap_or_else(|p| p.into_inner());
        let index = idx
            .iter()
            .find(|i| i.is_on(columns))
            .ok_or_else(|| ExecError::internal("an adjacency index is missing"))?;
        let k = encode(&index.keys, vals)?;
        Ok(index
            .map
            .get(&k)
            .map(|rs| rs.iter().map(|r| *r as usize).collect())
            .unwrap_or_default())
    }

    /// Row `id`'s values, if it is live.
    fn row(&self, id: RowId) -> Option<Row> {
        let r = usize::try_from(id).ok()?;
        self.read_rows().get(r).cloned().flatten()
    }

    fn read_rows(&self) -> std::sync::RwLockReadGuard<'_, Vec<Option<Row>>> {
        self.rows.read().unwrap_or_else(|p| p.into_inner())
    }

    /// The live rows, in row id order.
    pub fn rows(&self) -> Vec<Row> {
        self.read_rows().iter().flatten().cloned().collect()
    }

    fn check_row(&self, row: &[Option<Value>]) -> Result<()> {
        if row.len() != self.types.len() {
            return Err(ExecError::internal("a row has the wrong number of columns"));
        }
        for (v, ty) in row.iter().zip(&self.types) {
            if let Some(v) = v {
                v.check(ty)?;
            }
        }
        Ok(())
    }

    /// Appends rows, checking each value against its column's type (and no keys: this loads data).
    pub fn insert(&self, new: Vec<Row>) -> Result<()> {
        let mut rows = self.rows.write().unwrap_or_else(|p| p.into_inner());
        let mut idx = self.indexes.write().unwrap_or_else(|p| p.into_inner());
        for row in new {
            self.check_row(&row)?;
            let r = rows.len() as u32;
            for i in idx.iter_mut() {
                i.add(&row, r)?;
            }
            rows.push(Some(row));
        }
        Ok(())
    }

    fn batches(&self, rows: impl Iterator<Item = usize>, cols: &[usize]) -> Result<Vec<Batch>> {
        let all = self.read_rows();
        let types: Vec<Type> = cols
            .iter()
            .map(|c| {
                if *c == ROWID {
                    Type::Int64
                } else {
                    self.types[*c].clone()
                }
            })
            .collect();
        let mut b = BatchBuilder::new(&types);
        let mut out = Vec::new();
        let mut empty_cols = 0usize;
        for r in rows {
            let Some(row) = &all[r] else { continue };
            if cols.is_empty() {
                empty_cols += 1;
                if empty_cols == VECTOR_SIZE {
                    out.push(Batch::rows_only(empty_cols));
                    empty_cols = 0;
                }
                continue;
            }
            for (i, c) in cols.iter().enumerate() {
                if *c == ROWID {
                    b.push_value(i, Some(&Value::Int64(r as i64)))?;
                } else {
                    b.push_value(i, row[*c].as_ref())?;
                }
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

    fn rows(&self, ids: &[RowId], cols: &[usize]) -> Result<Vec<Batch>> {
        let n = self.read_rows().len();
        self.batches(
            ids.iter()
                .filter_map(|id| usize::try_from(*id).ok())
                .filter(|r| *r < n),
            cols,
        )
    }

    fn adjacency(&self, dir: AdjDir, node: RowId) -> Result<Option<Vec<(RowId, RowId)>>> {
        let Some(adj) = self
            .adjacency
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        else {
            return Ok(None);
        };
        let (from, to) = match dir {
            AdjDir::Out => (&adj.0, &adj.1),
            AdjDir::In => (&adj.1, &adj.0),
        };
        let Some(n) = from.node.row(node) else {
            return Ok(Some(Vec::new()));
        };
        let mut out = Vec::new();
        for e in self.ids_with(&from.columns, &pick(&n, &from.referenced))? {
            let Some(edge) = self.row(e as RowId) else {
                continue;
            };
            for other in to
                .node
                .ids_with(&to.referenced, &pick(&edge, &to.columns))?
            {
                out.push((other as RowId, e as RowId));
            }
        }
        out.sort_unstable();
        Ok(Some(out))
    }

    fn row_count(&self) -> usize {
        self.read_rows().iter().filter(|r| r.is_some()).count()
    }

    fn morsels(&self) -> usize {
        self.read_rows().len().div_ceil(MORSEL_ROWS).max(1)
    }

    fn scan(&self, m: usize, cols: &[usize]) -> Result<Vec<Batch>> {
        let n = self.read_rows().len();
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
        if let Some(name) = &read.name {
            let index = idx
                .iter()
                .find(|i| i.named.as_ref().is_some_and(|(n, _)| n == name))
                .ok_or_else(|| ExecError::internal(format!("the table has no index {name}")))?;
            let mut found = Vec::new();
            for seek in &read.seeks {
                index.seek(seek, &mut found)?;
            }
            drop(idx);
            found.sort_unstable();
            found.dedup();
            return self.batches(found.into_iter().map(|r| r as usize), cols);
        }
        let found = if read.index.is_empty() {
            idx.iter().find(|i| {
                i.named.is_none()
                    && i.columns.len() >= read.columns.len()
                    && i.columns.starts_with(&read.columns)
            })
        } else {
            idx.iter().find(|i| i.is_on(&read.index))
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
                if let Some(row) = row {
                    keyed.push((encode(&keys, &pick(row, &order))?, r));
                }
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
                let Some(row) = &all[r] else { continue };
                if let Some((pos, (lo, hi))) = &range_col {
                    let col = index.columns[*pos];
                    let Some(v) = &row[col] else { continue };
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

/// Whether a live row other than those in `removed` has the key `e` on the table positions `cols`.
fn key_exists(
    idx: &[MemIndex],
    rows: &[Option<Row>],
    cols: &[usize],
    keys: &[KeyColumn],
    e: &[u8],
    removed: &HashSet<usize>,
) -> Result<bool> {
    if let Some(i) = idx.iter().find(|i| i.is_on(cols)) {
        return Ok(i
            .map
            .get(e)
            .is_some_and(|ids| ids.iter().any(|r| !removed.contains(&(*r as usize)))));
    }
    for (r, row) in rows.iter().enumerate() {
        if let Some(row) = row
            && !removed.contains(&r)
            && encode(keys, &pick(row, cols))? == e
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Each key's encoding, skipping keys with a NULL part (a key with a NULL is never equal to another).
fn encode_keys<'a>(
    rows: impl Iterator<Item = &'a Row>,
    cols: &[usize],
    keys: &[KeyColumn],
) -> Result<Vec<Vec<u8>>> {
    Ok(encode_keys_at(rows, cols, keys)?
        .into_iter()
        .map(|(_, k)| k)
        .collect())
}

/// [`encode_keys`], each key with the position of its row among `rows`.
fn encode_keys_at<'a>(
    rows: impl Iterator<Item = &'a Row>,
    cols: &[usize],
    keys: &[KeyColumn],
) -> Result<Vec<(usize, Vec<u8>)>> {
    let mut out = Vec::new();
    for (i, row) in rows.enumerate() {
        let vals = pick(row, cols);
        if vals.iter().all(Option::is_some) {
            out.push((i, encode(keys, &vals)?));
        }
    }
    Ok(out)
}

fn constraint_name(name: &Option<Ident>, table: &crossdb_catalog::Table, what: &str) -> String {
    match name {
        Some(n) => format!("{what} {n} of {}", table.name.last()),
        None => format!("a {what} of {}", table.name.last()),
    }
}

impl MemTables {
    fn all(&self) -> Vec<Arc<MemTable>> {
        self.tables
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect()
    }

    fn table(&self, name: &QName) -> Result<Arc<MemTable>> {
        self.get(name)
            .ok_or_else(|| ExecError::internal(format!("no table {}", name.0.join("."))))
    }

    /// The table a foreign key references and the referenced table positions; `None` when no such table exists
    /// (the binder checks a `REFERENCES` target only when the catalog has it, JAM-1057 decision 25cy).
    fn parent(
        all: &[Arc<MemTable>],
        fk: &crossdb_catalog::ForeignKey,
    ) -> Result<Option<(Arc<MemTable>, Vec<usize>)>> {
        let found = all.iter().find(|m| {
            m.def.as_ref().is_some_and(|d| {
                d.name.matches(&fk.table)
                    || (fk.table.parts.len() == 1 && d.name.last().matches(fk.table.last()))
            })
        });
        let Some(p) = found else {
            return Ok(None);
        };
        let def = p.def.as_ref().expect("found by its definition");
        let cols = if fk.referenced.is_empty() {
            def.primary_key
                .as_ref()
                .map(|k| k.columns.clone())
                .ok_or_else(|| ExecError::internal("the referenced table has no primary key"))?
        } else {
            fk.referenced
                .iter()
                .map(|id| {
                    def.columns
                        .iter()
                        .position(|c| c.name.matches(id))
                        .ok_or_else(|| ExecError::internal(format!("no referenced column {id}")))
                })
                .collect::<Result<_>>()?
        };
        Ok(Some((p.clone(), cols)))
    }

    fn apply(&self, t: &Arc<MemTable>, ch: Changes) -> Result<Vec<RowId>> {
        let all = self.all();
        let mut rows = t.rows.write().unwrap_or_else(|p| p.into_inner());
        let mut idx = t.indexes.write().unwrap_or_else(|p| p.into_inner());
        let slot = |id: RowId, rows: &[Option<Row>]| {
            usize::try_from(id)
                .ok()
                .filter(|r| rows.get(*r).is_some_and(Option::is_some))
                .ok_or_else(|| ExecError::internal(format!("no row with id {id}")))
        };
        // The rows the changes take away: deleted ones (once each) and the old versions of updated ones.
        let mut removed: HashSet<usize> = HashSet::new();
        let mut deletes = Vec::new();
        for id in &ch.delete {
            let r = slot(*id, &rows)?;
            if removed.insert(r) {
                deletes.push(r);
            }
        }
        let mut updates = Vec::new();
        for (id, row) in ch.update {
            let r = slot(id, &rows)?;
            if !removed.insert(r) {
                return Err(ExecError::changed_twice(
                    "one statement would change a row more than once",
                ));
            }
            t.check_row(&row)?;
            updates.push((r, row));
        }
        for row in &ch.insert {
            t.check_row(row)?;
        }
        // A wide-column table's MAX_VERSIONS (DB 18 decision 263): the cells beyond the newest n of each (row key,
        // qualifier) that an insert touches are deleted by the same statement, the new cells among them.
        let mut trimmed_new: HashSet<usize> = HashSet::new();
        if let Some(def) = &t.def
            && let crossdb_catalog::TableModel::WideColumn {
                max_versions: Some(max),
            } = def.model
            && !ch.insert.is_empty()
            && let Some(pk) = &def.primary_key
            && let Some((version, group)) = pk.columns.split_last()
        {
            enum Member {
                Old(usize),
                Updated(usize),
                New(usize),
            }
            let gkeys = t.key_columns(group);
            let vkeys = t.key_columns(std::slice::from_ref(version));
            let one = |row: &Row, cols: &[usize], keys: &[KeyColumn]| -> Result<Option<Vec<u8>>> {
                Ok(encode_keys(std::iter::once(row), cols, keys)?.pop())
            };
            let mut touched = HashSet::new();
            for row in &ch.insert {
                if let Some(g) = one(row, group, &gkeys)? {
                    touched.insert(g);
                }
            }
            let mut groups: std::collections::HashMap<Vec<u8>, Vec<(Vec<u8>, Member)>> =
                std::collections::HashMap::new();
            let mut member = |row: &Row, m: Member| -> Result<()> {
                if let Some(g) = one(row, group, &gkeys)?
                    && touched.contains(&g)
                {
                    let v = one(row, std::slice::from_ref(version), &vkeys)?.unwrap_or_default();
                    groups.entry(g).or_default().push((v, m));
                }
                Ok(())
            };
            for (r, row) in rows.iter().enumerate() {
                if let Some(row) = row
                    && !removed.contains(&r)
                {
                    member(row, Member::Old(r))?;
                }
            }
            for (i, (_, row)) in updates.iter().enumerate() {
                member(row, Member::Updated(i))?;
            }
            for (j, row) in ch.insert.iter().enumerate() {
                member(row, Member::New(j))?;
            }
            let mut dropped_updates = HashSet::new();
            for cells in groups.values_mut() {
                // Newest first: the version's ascending key bytes, reversed.
                cells.sort_by(|a, b| b.0.cmp(&a.0));
                for (_, m) in cells.iter().skip(max as usize) {
                    match m {
                        Member::Old(r) => {
                            removed.insert(*r);
                            deletes.push(*r);
                        }
                        Member::Updated(i) => {
                            dropped_updates.insert(*i);
                        }
                        Member::New(j) => {
                            trimmed_new.insert(*j);
                        }
                    }
                }
            }
            if !dropped_updates.is_empty() {
                let mut kept = Vec::new();
                for (i, (r, row)) in updates.into_iter().enumerate() {
                    if dropped_updates.contains(&i) {
                        deletes.push(r);
                    } else {
                        kept.push((r, row));
                    }
                }
                updates = kept;
            }
        }
        let new: Vec<&Row> = updates
            .iter()
            .map(|(_, r)| r)
            .chain(
                ch.insert
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| !trimmed_new.contains(j))
                    .map(|(_, r)| r),
            )
            .collect();

        if let Some(def) = &t.def {
            // Primary and unique keys, against the table as the changes leave it.
            for k in def.primary_key.iter().chain(&def.unique) {
                let keys = t.key_columns(&k.columns);
                let mut seen = HashSet::new();
                for (i, e) in encode_keys_at(new.iter().copied(), &k.columns, &keys)? {
                    if !seen.insert(e.clone())
                        || key_exists(&idx, &rows, &k.columns, &keys, &e, &removed)?
                    {
                        return Err(ExecError::unique_violation(format!(
                            "{} would be duplicated",
                            constraint_name(&k.name, def, "unique key")
                        ))
                        .at(At::Changed(i)));
                    }
                }
            }
            // This table's foreign keys: every new key must be in the parent as the changes leave it.
            for fk in &def.foreign_keys {
                let Some((p, pcols)) = MemTables::parent(&all, fk)? else {
                    // Decision 25cy: a key with no null in it references no row of a table that doesn't exist.
                    if let Some(i) = new
                        .iter()
                        .position(|r| fk.columns.iter().all(|c| r[*c].is_some()))
                    {
                        return Err(ExecError::foreign_key_violation(format!(
                            "{} would reference no row of {}, which doesn't exist",
                            constraint_name(&fk.name, def, "foreign key"),
                            fk.table.last()
                        ))
                        .at(At::Changed(i)));
                    }
                    continue;
                };
                let pkeys = p.key_columns(&pcols);
                let same = Arc::ptr_eq(&p, t);
                let own: HashSet<Vec<u8>> = if same {
                    encode_keys(new.iter().copied(), &pcols, &pkeys)?
                        .into_iter()
                        .collect()
                } else {
                    HashSet::new()
                };
                for (i, e) in encode_keys_at(new.iter().copied(), &fk.columns, &pkeys)? {
                    let found = if same {
                        own.contains(&e) || key_exists(&idx, &rows, &pcols, &pkeys, &e, &removed)?
                    } else {
                        let pidx = p.indexes.read().unwrap_or_else(|x| x.into_inner());
                        let prows = p.read_rows();
                        key_exists(&pidx, &prows, &pcols, &pkeys, &e, &HashSet::new())?
                    };
                    if !found {
                        return Err(ExecError::foreign_key_violation(format!(
                            "{} would reference no row of {}",
                            constraint_name(&fk.name, def, "foreign key"),
                            fk.table.last()
                        ))
                        .at(At::Changed(i)));
                    }
                }
            }
        }
        // Foreign keys that reference this table: no row may be left referencing a key the changes take away.
        if !removed.is_empty() {
            for c in &all {
                let Some(cdef) = &c.def else { continue };
                for fk in &cdef.foreign_keys {
                    let Some((p, pcols)) = MemTables::parent(&all, fk)? else {
                        continue;
                    };
                    if !Arc::ptr_eq(&p, t) {
                        continue;
                    }
                    let pkeys = t.key_columns(&pcols);
                    let kept: HashSet<Vec<u8>> = encode_keys(new.iter().copied(), &pcols, &pkeys)?
                        .into_iter()
                        .collect();
                    let mut gone = HashSet::new();
                    let old = removed.iter().filter_map(|r| rows[*r].as_ref());
                    for e in encode_keys(old, &pcols, &pkeys)? {
                        if !kept.contains(&e)
                            && !key_exists(&idx, &rows, &pcols, &pkeys, &e, &removed)?
                        {
                            gone.insert(e);
                        }
                    }
                    if gone.is_empty() {
                        continue;
                    }
                    let referenced = if Arc::ptr_eq(c, t) {
                        let live = rows
                            .iter()
                            .enumerate()
                            .filter(|(r, _)| !removed.contains(r))
                            .filter_map(|(_, row)| row.as_ref());
                        encode_keys(live, &fk.columns, &pkeys)?
                    } else {
                        let crows = c.read_rows();
                        encode_keys(crows.iter().flatten(), &fk.columns, &pkeys)?
                    };
                    if referenced.iter().any(|e| gone.contains(e)) {
                        return Err(ExecError::foreign_key_violation(format!(
                            "{} would reference no row of {}",
                            constraint_name(&fk.name, cdef, "foreign key"),
                            fk.table.last()
                        )));
                    }
                }
            }
        }

        // A path or inverted index's values for each new row (DB 18 decision 201): a value its type can't hold
        // fails the statement before anything changes.
        for i in idx.iter().filter(|i| i.named.is_some()) {
            for row in &new {
                i.keys_of(row)?;
            }
        }

        // Everything checks: apply.
        for r in deletes {
            if let Some(old) = rows[r].take() {
                for i in idx.iter_mut() {
                    i.remove(&old, r as u32)?;
                }
            }
        }
        for (r, row) in updates {
            if let Some(old) = rows[r].take() {
                for i in idx.iter_mut() {
                    i.remove(&old, r as u32)?;
                }
            }
            for i in idx.iter_mut() {
                i.add(&row, r as u32)?;
            }
            rows[r] = Some(row);
        }
        let mut ids = Vec::with_capacity(ch.insert.len());
        for (j, row) in ch.insert.into_iter().enumerate() {
            let r = rows.len();
            ids.push(r as RowId);
            if trimmed_new.contains(&j) {
                // Inserted and at once past MAX_VERSIONS: the slot stays empty, as for a deleted row.
                rows.push(None);
                continue;
            }
            for i in idx.iter_mut() {
                i.add(&row, r as u32)?;
            }
            rows.push(Some(row));
        }
        Ok(ids)
    }
}

impl TableSink for MemTables {
    fn definition(&self, table: &QName) -> Option<Arc<crossdb_catalog::Table>> {
        self.get(table)?.def.clone()
    }

    fn json_schemas(&self) -> Vec<Arc<crossdb_catalog::JsonSchema>> {
        self.json_schemas
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn rows(&self, table: &QName, ids: &[RowId]) -> Result<Vec<Row>> {
        let t = self.table(table)?;
        let rows = t.read_rows();
        ids.iter()
            .map(|id| {
                usize::try_from(*id)
                    .ok()
                    .and_then(|r| rows.get(r).cloned().flatten())
                    .ok_or_else(|| ExecError::internal(format!("no row with id {id}")))
            })
            .collect()
    }

    fn next_identity(&self, table: &QName, col: usize) -> Result<i64> {
        let t = self.table(table)?;
        let mut ids = t.identity.lock().unwrap_or_else(|p| p.into_inner());
        let n = ids.entry(col).or_insert(0);
        *n = n
            .checked_add(1)
            .ok_or_else(|| ExecError::out_of_range("the identity column has no values left"))?;
        Ok(*n)
    }

    fn write(&self, table: &QName, changes: Changes) -> Result<Vec<RowId>> {
        let t = self.table(table)?;
        self.apply(&t, changes)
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
            name: None,
            seeks: Vec::new(),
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
            name: None,
            seeks: Vec::new(),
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
            name: None,
            seeks: Vec::new(),
        };
        assert!(t.read(&null, &[0]).unwrap().is_empty());
    }

    /// parts(id PRIMARY KEY, name UNIQUE) and orders(id PRIMARY KEY, part REFERENCES parts, parent REFERENCES orders).
    fn shop() -> (MemTables, QName, QName) {
        use crossdb_catalog::{Column, ForeignKey, Key, Name, Table};
        let col = |n: &str, ty: Type, nullable: bool| Column {
            nullable,
            ..Column::new(Ident::new(n), ty)
        };
        let mut parts = Table::new(
            Name::simple("parts"),
            vec![
                col("id", Type::Int64, false),
                col("name", Type::Text, false),
            ],
        );
        parts.primary_key = Some(Key {
            name: None,
            columns: vec![0],
            descending: Vec::new(),
        });
        parts.unique = vec![Key {
            name: Some(Ident::new("parts_name")),
            columns: vec![1],
            descending: Vec::new(),
        }];
        let mut orders = Table::new(
            Name::simple("orders"),
            vec![
                col("id", Type::Int64, false),
                col("part", Type::Int64, true),
                col("parent", Type::Int64, true),
            ],
        );
        orders.primary_key = Some(Key {
            name: None,
            columns: vec![0],
            descending: Vec::new(),
        });
        orders.foreign_keys = vec![
            ForeignKey {
                name: Some(Ident::new("orders_part")),
                columns: vec![1],
                table: Name::simple("parts"),
                referenced: Vec::new(),
            },
            ForeignKey {
                name: None,
                columns: vec![2],
                table: Name::simple("orders"),
                referenced: vec![Ident::new("id")],
            },
        ];
        let ts = MemTables::new();
        let (p, o) = (QName(vec!["parts".into()]), QName(vec!["orders".into()]));
        ts.insert(
            p.clone(),
            Arc::new(MemTable::for_table(&parts, &[]).unwrap()),
        );
        ts.insert(
            o.clone(),
            Arc::new(MemTable::for_table(&orders, &[]).unwrap()),
        );
        (ts, p, o)
    }

    fn part(id: i64, name: &str) -> Row {
        vec![Some(Value::Int64(id)), Some(Value::Text(name.into()))]
    }

    fn order(id: i64, part: Option<i64>, parent: Option<i64>) -> Row {
        vec![
            Some(Value::Int64(id)),
            part.map(Value::Int64),
            parent.map(Value::Int64),
        ]
    }

    #[test]
    fn writes_check_keys_against_the_final_state_and_change_nothing_on_failure() {
        let (tables, p, o) = shop();
        let ts: &dyn TableSink = &tables;
        assert_eq!(
            ts.insert(&p, vec![part(1, "a"), part(2, "b")]).unwrap(),
            vec![0, 1]
        );
        let dup = ts.insert(&p, vec![part(3, "c"), part(3, "d")]).unwrap_err();
        assert_eq!(dup.code, "CQ-DML-0003");
        let dup = ts.insert(&p, vec![part(4, "a")]).unwrap_err();
        assert_eq!((dup.code, dup.sqlstate), ("CQ-DML-0003", "23505"));
        assert!(dup.message.contains("parts_name"), "{}", dup.message);
        // Swapping two keys in one statement is fine: keys are checked against the final state.
        ts.update(&p, vec![0, 1], vec![part(1, "b"), part(2, "a")])
            .unwrap();
        // A child must reference a live parent; a NULL reference is not checked.
        let fk = ts.insert(&o, vec![order(10, Some(9), None)]).unwrap_err();
        assert_eq!((fk.code, fk.sqlstate), ("CQ-DML-0004", "23503"));
        ts.insert(
            &o,
            vec![order(10, Some(1), None), order(11, None, Some(10))],
        )
        .unwrap();
        // A self reference to a row inserted by the same statement is fine.
        ts.insert(&o, vec![order(12, None, Some(13)), order(13, None, None)])
            .unwrap();
        // A parent still referenced can't go, unless the same statement gives its key back.
        assert_eq!(ts.delete(&p, vec![0]).unwrap_err().code, "CQ-DML-0004");
        assert_eq!(ts.delete(&o, vec![0]).unwrap_err().code, "CQ-DML-0004");
        ts.write(
            &p,
            Changes {
                delete: vec![0],
                insert: vec![part(1, "z")],
                ..Changes::default()
            },
        )
        .unwrap();
        // A failed statement changed nothing; deleted rows leave scans and reads.
        let parts = tables.get(&p).unwrap();
        assert_eq!(parts.rows(), vec![part(2, "a"), part(1, "z")]);
        assert_eq!(parts.row_count(), 2);
        let ids: Vec<_> = parts
            .scan(0, &[ROWID, 0])
            .unwrap()
            .iter()
            .flat_map(|b| b.rows().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec![
                vec![Some(Value::Int64(1)), Some(Value::Int64(2))],
                vec![Some(Value::Int64(2)), Some(Value::Int64(1))],
            ]
        );
        let seek = IndexRead {
            columns: vec![1],
            index: Vec::new(),
            equal: vec![Some(Value::Text("b".into()))],
            range: None,
            name: None,
            seeks: Vec::new(),
        };
        assert!(parts.read(&seek, &[0]).unwrap().is_empty());
        // Updating a row twice in one statement is refused.
        let twice = ts
            .update(&p, vec![1, 1], vec![part(2, "a"), part(2, "a")])
            .unwrap_err();
        assert_eq!((twice.code, twice.sqlstate), ("CQ-DML-0008", "21000"));
        assert_eq!(ts.next_identity(&p, 0).unwrap(), 1);
        assert_eq!(ts.next_identity(&p, 0).unwrap(), 2);
    }
}
