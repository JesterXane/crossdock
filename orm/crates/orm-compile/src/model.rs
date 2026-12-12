//! The compiled model (wiki ORM-Schema-Format, "Compilation", "The model"): what the code generators (ORM 5, ORM 6)
//! and the migration differ (ORM 7) read. It has no on-disk form (JAM-960 decision 13).
//!
//! Columns are named by their index in [`TableModel::columns`]; a foreign key's targets are indexes into the target
//! table's columns.

use orm_schema::Pos;
use orm_schema::ast::{Literal, Type};

#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    /// The schema's name (`pim`, `messaging`).
    pub schema: String,
    /// The tables, in file order.
    pub tables: Vec<TableModel>,
}

impl Model {
    pub fn table(&self, name: &str) -> Option<&TableModel> {
        self.tables.iter().find(|t| t.name == name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableModel {
    pub name: String,
    pub pos: Pos,
    /// The `///` doc text, lines joined by LF.
    pub doc: String,
    pub columns: Vec<ColumnModel>,
    /// The primary key's columns, in key order.
    pub primary_key: Vec<usize>,
    /// Each `unique` column or `unique (…)` member: a candidate key and a business key (decision 4), in key order.
    pub uniques: Vec<Vec<usize>>,
    /// The written functional dependencies. The primary key's implied one (key → every column) is not listed.
    pub fds: Vec<Dependency>,
    pub mvds: Vec<Dependency>,
    /// Each join dependency's components.
    pub jds: Vec<Vec<Vec<usize>>>,
    pub foreign_keys: Vec<ForeignKey>,
    /// The CHECK constraints, their CrossQL expressions verbatim (ORM 4 binds them, decision 26).
    pub checks: Vec<CheckModel>,
    pub paths: Vec<PathModel>,
    /// The explicit indexes, then the derived ones, in the order the compiler made them. Unique indexes are the
    /// primary key's and the uniques'.
    pub indexes: Vec<IndexModel>,
    /// The table this one is a subtype of: its primary key is also a foreign key to that table's primary key.
    pub subtype_of: Option<String>,
}

impl TableModel {
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }

    /// Every candidate key: the primary key, then the uniques.
    pub fn candidate_keys(&self) -> impl Iterator<Item = &Vec<usize>> {
        std::iter::once(&self.primary_key).chain(self.uniques.iter())
    }

    pub fn names(&self, cols: &[usize]) -> Vec<&str> {
        cols.iter()
            .map(|&c| self.columns[c].name.as_str())
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnModel {
    pub name: String,
    pub ty: Type,
    pub nullable: bool,
    pub collate: Option<String>,
    pub max: Option<i64>,
    pub fixed: Option<i64>,
    pub precision: Option<i64>,
    pub default: Option<Literal>,
    /// Why the column is nullable rather than in a subtype table (rule 5).
    pub nullable_reason: Option<String>,
    /// Why a `json`, `document` or list-like column holds one fact (rule 5).
    pub atomic_reason: Option<String>,
}

/// `from -> to` (functional) or `from ->> to` (multi-valued), as written.
#[derive(Debug, Clone, PartialEq)]
pub struct Dependency {
    pub from: Vec<usize>,
    pub to: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ForeignKey {
    /// The constraint's name, `fk_<table>_<columns>`.
    pub name: String,
    pub columns: Vec<usize>,
    pub table: String,
    pub targets: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CheckModel {
    pub name: String,
    pub expr: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathModel {
    pub name: String,
    pub columns: Vec<usize>,
    /// `allow scan "reason"`: the path is exempt from "forbid full scan" (ORM 4, JAM-961 decision 12).
    pub allow_scan: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexKind {
    /// An `index` member.
    Explicit,
    PrimaryKey,
    Unique,
    ForeignKey,
    Path,
}

impl IndexKind {
    /// The word in a derived index's name, and in the dump.
    pub fn word(self) -> &'static str {
        match self {
            IndexKind::Explicit => "explicit",
            IndexKind::PrimaryKey => "pk",
            IndexKind::Unique => "uq",
            IndexKind::ForeignKey => "fk",
            IndexKind::Path => "path",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexModel {
    pub name: String,
    pub columns: Vec<usize>,
    pub unique: bool,
    pub kind: IndexKind,
}
