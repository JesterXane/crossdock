//! Physical table and index definitions (DB 18 decision 83): the columns and their types, the primary key, the
//! secondary indexes and each tree's node size. The catalog (DB 25, DB 26) owns the logical schema; this is what the
//! storage layer needs of it.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use crossdb_types::key::KeyColumn;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Collation;

use crate::error::TableError;

/// One column: its name, its type, whether it takes NULL and an optional check on its values.
#[derive(Clone)]
pub struct ColumnDef {
    pub name: String,
    pub ty: Type,
    pub nullable: bool,
    /// Every non-NULL value written to the column must pass it (a JSON Schema on a document column, decision 210).
    pub check: Option<Arc<dyn ColumnCheck>>,
}

/// A constraint on one column's values (DB 18 decision 210), checked on every insert and update before anything
/// changes; NULL is never checked, as for a CHECK constraint. The table layer sits below the query layer, so it
/// knows the constraint only through this trait; `crossdb-exec`'s `jsonschema::SchemaCheck` implements it for a JSON
/// Schema on a `DOCUMENT` or `JSON` column. Like a filter, a check is deterministic, and its error (for a JSON
/// Schema, `JsonSchemaViolation`) fails the write.
pub trait ColumnCheck: Send + Sync {
    /// Checks one value.
    fn check(&self, value: &Value) -> Result<(), crossdb_diag::Error>;

    /// The constraint's canonical text, for messages and for comparing two definitions.
    fn describe(&self) -> String;
}

impl fmt::Debug for ColumnDef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColumnDef")
            .field("name", &self.name)
            .field("ty", &self.ty)
            .field("nullable", &self.nullable)
            .field("check", &self.check.as_ref().map(|c| c.describe()))
            .finish()
    }
}

/// Two columns are equal when their names, types and nullability are, and their checks are both absent or describe
/// the same constraint.
impl PartialEq for ColumnDef {
    fn eq(&self, other: &ColumnDef) -> bool {
        self.name == other.name
            && self.ty == other.ty
            && self.nullable == other.nullable
            && self.check.as_ref().map(|c| c.describe())
                == other.check.as_ref().map(|c| c.describe())
    }
}

impl ColumnDef {
    /// A NOT NULL column.
    pub fn new(name: impl Into<String>, ty: Type) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            ty,
            nullable: false,
            check: None,
        }
    }

    /// A column that takes NULL.
    pub fn nullable(name: impl Into<String>, ty: Type) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            ty,
            nullable: true,
            check: None,
        }
    }

    /// The column with `check` on its values.
    pub fn with_check(mut self, check: Arc<dyn ColumnCheck>) -> ColumnDef {
        self.check = Some(check);
        self
    }
}

/// One column of a key: its position in the table, its direction, where its NULLs sort and, for `TEXT`, its
/// collation (`row-key/1`).
#[derive(Debug, Clone, PartialEq)]
pub struct KeyPart {
    pub column: usize,
    pub descending: bool,
    pub nulls_last: bool,
    pub collation: Option<Collation>,
}

impl KeyPart {
    /// Column `column`, ascending, NULLs first, no collation.
    pub fn asc(column: usize) -> KeyPart {
        KeyPart {
            column,
            descending: false,
            nulls_last: false,
            collation: None,
        }
    }
}

/// A table: its columns, its primary key, the schema version its rows are written with and the size class of its
/// primary tree's nodes (12 to 16, 4 KiB to 64 KiB).
#[derive(Debug, Clone, PartialEq)]
pub struct TableDef {
    pub columns: Vec<ColumnDef>,
    pub primary_key: Vec<KeyPart>,
    pub schema_version: u32,
    pub node_class: u8,
}

/// A filtered index's predicate (DB 18 decisions 27 and 103): it decides, for a row's values in column order,
/// whether the row has an entry in the index. The table layer sits below the query layer, so it knows the filter
/// only through this trait; `crossdb-exec`'s `filter::IrFilter` implements it for a CrossQL predicate in the IR (decisions 103 and 196).
///
/// A filter is deterministic: the same row always gives the same answer, on every machine, or an index would differ
/// from a rebuild of it. An error fails the write that asked (decision 106).
pub trait RowFilter: Send + Sync {
    /// Whether `row` belongs in the index: `Ok(true)` only when the predicate is true (false and unknown leave the
    /// row out, as `WHERE` does).
    fn matches(&self, row: &[Option<Value>]) -> Result<bool, crossdb_diag::Error>;

    /// The predicate's canonical text, for messages and for comparing two definitions.
    fn describe(&self) -> String;
}

/// The values a path key part takes from a row (DB 18 decisions 45, 199 and 208): for a path index such as
/// `(doc PATH '$.lines[*].sku' AS TEXT)`, every item the path finds, converted to the part's type; for an inverted
/// index (decision 58), every leaf of the document as a `(path, value)` pair. The table layer sits below the query
/// layer, so it knows the path only through this trait; `crossdb-exec` implements it with its SQL/JSON path
/// evaluator.
///
/// A path key part spans one key column or more, one per entry of [`KeyValues::types`], and the trait gives a tuple
/// of values for them. Like a filter, it is deterministic. A path that finds nothing gives no tuples, and the row has
/// no entry in the index (decision 202). An item that can't be converted to the part's type is an error, which fails
/// the write (decision 201).
pub trait KeyValues: Send + Sync {
    /// The tuples for `row`, each with one value per entry of [`KeyValues::types`], in any order and possibly
    /// repeated.
    fn values(&self, row: &[Option<Value>])
    -> Result<Vec<Vec<Option<Value>>>, crossdb_diag::Error>;

    /// The type of each key column the part spans, at least one.
    fn types(&self) -> Vec<Type>;

    /// The path's canonical text, for messages and for comparing two definitions.
    fn describe(&self) -> String;
}

/// The order of one key column of a path key part.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PartOrder {
    pub descending: bool,
    pub nulls_last: bool,
    pub collation: Option<Collation>,
}

/// An index's path key part (decision 45): at most one per index (decision 200). Its key columns go at position
/// `at` of the key, among the column parts of [`IndexDef::key`], with one [`PartOrder`] each; a row gets one entry
/// per distinct tuple (decision 203).
#[derive(Clone)]
pub struct PathKey {
    pub at: usize,
    pub values: Arc<dyn KeyValues>,
    pub order: Vec<PartOrder>,
}

impl fmt::Debug for PathKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PathKey")
            .field("at", &self.at)
            .field("path", &self.values.describe())
            .field("types", &self.values.types())
            .field("order", &self.order)
            .finish()
    }
}

impl PartialEq for PathKey {
    fn eq(&self, other: &PathKey) -> bool {
        self.at == other.at
            && self.values.describe() == other.values.describe()
            && self.values.types() == other.values.types()
            && self.order == other.order
    }
}

/// A secondary index: its key, whether it is unique, the `INCLUDE` columns stored beside each entry, the size class
/// of its nodes, for a filtered index its predicate and, for a path index, its path key part.
#[derive(Clone)]
pub struct IndexDef {
    pub key: Vec<KeyPart>,
    pub unique: bool,
    pub include: Vec<usize>,
    pub node_class: u8,
    /// Only rows for which it is true have an entry (a filtered index); `None` indexes every row.
    pub filter: Option<Arc<dyn RowFilter>>,
    /// A path index's path key part, placed among the column parts of `key`; `None` for a column index.
    pub path: Option<PathKey>,
}

impl fmt::Debug for IndexDef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IndexDef")
            .field("key", &self.key)
            .field("unique", &self.unique)
            .field("include", &self.include)
            .field("node_class", &self.node_class)
            .field("filter", &self.filter.as_ref().map(|x| x.describe()))
            .field("path", &self.path)
            .finish()
    }
}

/// Two definitions are equal when their keys, uniqueness, `INCLUDE` columns, node sizes and path parts are, and
/// their filters are both absent or describe the same predicate.
impl PartialEq for IndexDef {
    fn eq(&self, other: &IndexDef) -> bool {
        self.key == other.key
            && self.unique == other.unique
            && self.include == other.include
            && self.node_class == other.node_class
            && self.filter.as_ref().map(|x| x.describe())
                == other.filter.as_ref().map(|x| x.describe())
            && self.path == other.path
    }
}

fn check_class(class: u8, what: &str) -> Result<(), TableError> {
    if !(12..=16).contains(&class) {
        return Err(TableError::definition(format!(
            "{what}'s node size class {class} is outside 12 to 16 (4 KiB to 64 KiB)"
        )));
    }
    Ok(())
}

impl TableDef {
    /// The column types, in column order.
    pub fn types(&self) -> Vec<Type> {
        self.columns.iter().map(|c| c.ty.clone()).collect()
    }

    /// Checks the definition: at least one column, unique non-empty names, a primary key (decision 85) of keyable,
    /// NOT NULL columns, and a node size class from 12 to 16.
    pub fn check(&self) -> Result<(), TableError> {
        if self.columns.is_empty() {
            return Err(TableError::definition("a table has at least one column"));
        }
        let mut names = HashSet::new();
        for c in &self.columns {
            if c.name.is_empty() {
                return Err(TableError::definition("a column name is empty"));
            }
            if !names.insert(c.name.as_str()) {
                return Err(TableError::definition(format!(
                    "column {:?} is named twice",
                    c.name
                )));
            }
        }
        if self.primary_key.is_empty() {
            return Err(TableError::definition(
                "a table without a primary key is refused (DB 18 decision 85)",
            ));
        }
        self.check_key(&self.primary_key, "the primary key")?;
        for p in &self.primary_key {
            let c = &self.columns[p.column];
            if c.nullable {
                return Err(TableError::definition(format!(
                    "primary key column {:?} must be NOT NULL",
                    c.name
                )));
            }
        }
        check_class(self.node_class, "the primary tree")
    }

    /// Checks an index definition against this table.
    pub fn check_index(&self, index: &IndexDef) -> Result<(), TableError> {
        if index.key.is_empty() && index.path.is_none() {
            return Err(TableError::definition(
                "an index has at least one key column",
            ));
        }
        self.check_key(&index.key, "the index key")?;
        if let Some(path) = &index.path {
            let types = path.values.types();
            if path.at > index.key.len() {
                return Err(TableError::definition(format!(
                    "the path key part's position {} is past the key's {} column parts",
                    path.at,
                    index.key.len()
                )));
            }
            if types.is_empty() || types.len() != path.order.len() {
                return Err(TableError::definition(format!(
                    "the path key part spans {} key columns but gives an order for {}",
                    types.len(),
                    path.order.len()
                )));
            }
            for (ty, order) in types.iter().zip(&path.order) {
                if !ty.is_keyable() {
                    return Err(TableError::definition(format!(
                        "the path key part's type {ty} has no key"
                    )));
                }
                if order.collation.is_some() && *ty != Type::Text {
                    return Err(TableError::definition(
                        "the path key part has a collation on a column that is not TEXT",
                    ));
                }
            }
        }
        let mut seen = HashSet::new();
        for &i in &index.include {
            if i >= self.columns.len() {
                return Err(TableError::definition(format!(
                    "INCLUDE column {i} is not a column of the table"
                )));
            }
            if !seen.insert(i) {
                return Err(TableError::definition(format!(
                    "INCLUDE column {:?} is named twice",
                    self.columns[i].name
                )));
            }
        }
        check_class(index.node_class, "the index")
    }

    fn check_key(&self, key: &[KeyPart], what: &str) -> Result<(), TableError> {
        let mut seen = HashSet::new();
        for p in key {
            let Some(c) = self.columns.get(p.column) else {
                return Err(TableError::definition(format!(
                    "{what} names column {}, which the table does not have",
                    p.column
                )));
            };
            if !seen.insert(p.column) {
                return Err(TableError::definition(format!(
                    "{what} names column {:?} twice",
                    c.name
                )));
            }
            if !c.ty.is_keyable() {
                return Err(TableError::definition(format!(
                    "{what} names column {:?}, whose type has no key",
                    c.name
                )));
            }
            if p.collation.is_some() && c.ty != Type::Text {
                return Err(TableError::definition(format!(
                    "{what} gives column {:?} a collation; only TEXT columns take one",
                    c.name
                )));
            }
        }
        Ok(())
    }

    /// The `row-key/1` columns of an index's key: its column parts, with its path part at its position.
    pub(crate) fn index_key_columns(&self, index: &IndexDef) -> Vec<KeyColumn> {
        let mut out = self.key_columns(&index.key);
        if let Some(path) = &index.path {
            let parts = path
                .values
                .types()
                .into_iter()
                .zip(&path.order)
                .map(|(ty, o)| KeyColumn {
                    ty,
                    descending: o.descending,
                    nulls_last: o.nulls_last,
                    collation: o.collation.clone(),
                });
            out.splice(path.at..path.at, parts);
        }
        out
    }

    /// The `row-key/1` columns of a key.
    pub(crate) fn key_columns(&self, key: &[KeyPart]) -> Vec<KeyColumn> {
        key.iter()
            .map(|p| KeyColumn {
                ty: self.columns[p.column].ty.clone(),
                descending: p.descending,
                nulls_last: p.nulls_last,
                collation: p.collation.clone(),
            })
            .collect()
    }
}
