//! CrossDB catalog: the objects the catalog describes, the read-only [`Catalog`] interface the binder reads (DB 36,
//! JAM-763), and [`MemoryCatalog`], an in-memory implementation built by API calls.
//!
//! DB 36 was built before the durable catalog (DB 25), so the binder depends only on this interface (user decisions
//! 5 and 6). DB 25 adds a durable implementation and transactional DDL; ORM 4 implements the interface from its
//! compiled schema. Layer: catalog.
//!
//! - [`name`]: names and how they match (unquoted names by default case folding, quoted names exactly).
//! - [`object`]: tables, columns, keys, rule 5's declarations, indexes and property graphs.
//! - [`memory`]: the in-memory catalog.
#![forbid(unsafe_code)]

pub mod memory;
pub mod name;
pub mod object;

use std::sync::Arc;

pub use memory::{CatalogError, JsonSchemaCompiler, MemoryCatalog};
pub use name::{Ident, Name};
pub use object::{
    Check, Column, ElementTable, Endpoint, ForeignKey, Generated, Index, IndexKind, IndexStep,
    JsonSchema, Key, Label, PathPart, Property, PropertyGraph, QueryPath, Rule5, Table, TableModel,
};

/// What the binder reads from a catalog. Every method is a lookup by name; nothing changes the catalog.
///
/// Table names have no default schema before DB 25 (user decision 24): a name matches a table created with the same
/// parts. A temporary table hides a permanent table with the same name.
pub trait Catalog {
    /// The table with this name: the temporary one if there is one, else the permanent one.
    fn table(&self, name: &Name) -> Option<Arc<Table>>;
    /// The index with this name.
    fn index(&self, name: &Name) -> Option<Arc<Index>>;
    /// The property graph with this name.
    fn graph(&self, name: &Name) -> Option<Arc<PropertyGraph>>;
    /// The graph ID of the property graph with this name: what its `NODE` and `EDGE` values carry (DB 18 decision
    /// 243). It is never 0 and never reused while the catalog lives.
    fn graph_id(&self, name: &Name) -> Option<u64>;
    /// The indexes on the table with this name, in the order they were created.
    fn indexes_on(&self, table: &Name) -> Vec<Arc<Index>>;
    /// The other tables with a foreign key that references the table with this name, in the order they were
    /// created (a table whose foreign key references itself is not listed).
    fn referencing(&self, table: &Name) -> Vec<Arc<Table>>;
    /// The JSON Schema registered with this `$id` (compared exactly, as a URI).
    fn json_schema(&self, id: &str) -> Option<Arc<JsonSchema>>;
}
