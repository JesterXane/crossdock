//! Physical table and index definitions (DB 18 decision 83): the columns and their types, the primary key, the
//! secondary indexes and each tree's node size. The catalog (DB 25, DB 26) owns the logical schema; this is what the
//! storage layer needs of it.

use std::collections::HashSet;

use crossdb_types::key::KeyColumn;
use crossdb_types::ty::Type;
use crossdb_unicode::collation::Collation;

use crate::error::TableError;

/// One column.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnDef {
    pub name: String,
    pub ty: Type,
    pub nullable: bool,
}

impl ColumnDef {
    /// A NOT NULL column.
    pub fn new(name: impl Into<String>, ty: Type) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            ty,
            nullable: false,
        }
    }

    /// A column that takes NULL.
    pub fn nullable(name: impl Into<String>, ty: Type) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            ty,
            nullable: true,
        }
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

/// A secondary index: its key, whether it is unique, the `INCLUDE` columns stored beside each entry and the size
/// class of its nodes.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexDef {
    pub key: Vec<KeyPart>,
    pub unique: bool,
    pub include: Vec<usize>,
    pub node_class: u8,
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
        if index.key.is_empty() {
            return Err(TableError::definition(
                "an index has at least one key column",
            ));
        }
        self.check_key(&index.key, "the index key")?;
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
