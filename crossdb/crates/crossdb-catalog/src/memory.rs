//! [`MemoryCatalog`]: a catalog held in memory, built by API calls. The binder's tests, the conformance corpus run
//! and the binder demo fill it (`crossdb-bind`'s DDL helper applies bound `CREATE`, `ALTER` and `DROP` statements to
//! it). It checks only names: whether an object exists. DB 25's durable catalog adds transactional DDL and its
//! checks.

use std::fmt;
use std::sync::Arc;

use crate::Catalog;
use crate::name::{Ident, Name};
use crate::object::{Index, JsonSchema, PropertyGraph, Table};

/// Why a change to a [`MemoryCatalog`] was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    /// An object of this kind already has the name.
    Exists(Name),
    /// No object of this kind has the name.
    Missing(Name),
    /// Another object depends on the table: a table's foreign key or a property graph's mapping (`by`).
    Depended { table: Name, by: Name },
    /// A JSON Schema with this `$id` is already registered (`CQ-DDL-0007`).
    JsonSchemaExists(String),
    /// No JSON Schema has this `$id` (`CQ-NAME-0006`).
    JsonSchemaMissing(String),
    /// A column declares the JSON Schema, so it can't be dropped (`CQ-DDL-0008`).
    JsonSchemaInUse {
        id: String,
        table: Name,
        column: Ident,
    },
    /// The schema text isn't a valid JSON Schema, or the catalog has no compiler to check it (`CQ-DDL-0006`).
    InvalidJsonSchema(String),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CatalogError::Exists(n) => write!(f, "{n} already exists"),
            CatalogError::Missing(n) => write!(f, "{n} doesn't exist"),
            CatalogError::Depended { table, by } => write!(f, "{by} depends on {table}"),
            CatalogError::JsonSchemaExists(id) => {
                write!(f, "a JSON Schema with $id '{id}' already exists")
            }
            CatalogError::JsonSchemaMissing(id) => write!(f, "no JSON Schema has $id '{id}'"),
            CatalogError::JsonSchemaInUse { id, table, column } => write!(
                f,
                "column {column} of {table} declares the JSON Schema '{id}'"
            ),
            CatalogError::InvalidJsonSchema(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for CatalogError {}

/// Checks a JSON Schema for `CREATE JSON SCHEMA` (DB 18 decision 229). The catalog sits below the query layer, so
/// it knows the validator only through this trait; `crossdb-exec`'s `jsonschema::CatalogCompiler` implements it.
pub trait JsonSchemaCompiler: Send + Sync {
    /// Parses `text`, checks it against its meta-schema with `$ref`s resolved against `registered`, and returns it
    /// named by its `$id`, which must be an absolute URI. The error is the reason, for `CQ-DDL-0006`.
    fn compile(&self, text: &str, registered: &[Arc<JsonSchema>]) -> Result<JsonSchema, String>;
}

/// An in-memory catalog. Objects keep the order they were created in.
#[derive(Clone, Default)]
pub struct MemoryCatalog {
    tables: Vec<Arc<Table>>,
    temporary: Vec<Arc<Table>>,
    indexes: Vec<Arc<Index>>,
    graphs: Vec<Arc<PropertyGraph>>,
    /// Each graph's ID, beside `graphs`: numbered from 1 in creation order and never reused.
    graph_ids: Vec<u64>,
    /// The last graph ID given.
    last_graph_id: u64,
    json_schemas: Vec<Arc<JsonSchema>>,
    compiler: Option<Arc<dyn JsonSchemaCompiler>>,
}

impl fmt::Debug for MemoryCatalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryCatalog")
            .field("tables", &self.tables)
            .field("temporary", &self.temporary)
            .field("indexes", &self.indexes)
            .field("graphs", &self.graphs)
            .field("json_schemas", &self.json_schemas)
            .field("compiler", &self.compiler.is_some())
            .finish()
    }
}

fn position<T>(items: &[Arc<T>], name: &Name, of: impl Fn(&T) -> &Name) -> Option<usize> {
    items.iter().position(|x| of(x).matches(name))
}

impl MemoryCatalog {
    pub fn new() -> MemoryCatalog {
        MemoryCatalog::default()
    }

    /// The catalog with `compiler` checking `CREATE JSON SCHEMA`. Without one, every JSON Schema is refused.
    pub fn with_json_schema_compiler(
        mut self,
        compiler: Arc<dyn JsonSchemaCompiler>,
    ) -> MemoryCatalog {
        self.compiler = Some(compiler);
        self
    }

    /// Registers the JSON Schema in `text` under its `$id`, after the compiler has checked it (decisions 217 and
    /// 226). It returns the `$id`.
    pub fn create_json_schema(&mut self, text: &str) -> Result<String, CatalogError> {
        let compiler = self.compiler.as_ref().ok_or_else(|| {
            CatalogError::InvalidJsonSchema(
                "this catalog has no JSON Schema compiler, so it can't check the schema".into(),
            )
        })?;
        let schema = compiler
            .compile(text, &self.json_schemas)
            .map_err(CatalogError::InvalidJsonSchema)?;
        if self.json_schema(&schema.id).is_some() {
            return Err(CatalogError::JsonSchemaExists(schema.id));
        }
        let id = schema.id.clone();
        self.json_schemas.push(Arc::new(schema));
        Ok(id)
    }

    /// Drops the JSON Schema with this `$id`, unless a column declares it (decision 217).
    pub fn drop_json_schema(&mut self, id: &str) -> Result<JsonSchema, CatalogError> {
        let i = self
            .json_schemas
            .iter()
            .position(|s| s.id == id)
            .ok_or_else(|| CatalogError::JsonSchemaMissing(id.to_owned()))?;
        for t in self.tables() {
            if let Some(c) = t
                .columns
                .iter()
                .find(|c| c.json_schema.as_deref() == Some(id))
            {
                return Err(CatalogError::JsonSchemaInUse {
                    id: id.to_owned(),
                    table: t.name.clone(),
                    column: c.name.clone(),
                });
            }
        }
        Ok(Arc::unwrap_or_clone(self.json_schemas.remove(i)))
    }

    /// Every registered JSON Schema, in creation order.
    pub fn json_schemas(&self) -> impl Iterator<Item = &Arc<JsonSchema>> {
        self.json_schemas.iter()
    }

    /// Adds a table: a temporary one when `table.temporary`. A permanent and a temporary table may share a name.
    pub fn create_table(&mut self, table: Table) -> Result<(), CatalogError> {
        let list = if table.temporary {
            &mut self.temporary
        } else {
            &mut self.tables
        };
        if position(list, &table.name, |t| &t.name).is_some() {
            return Err(CatalogError::Exists(table.name));
        }
        list.push(Arc::new(table));
        Ok(())
    }

    /// The first object that depends on the table `name`, if any: another table whose foreign key references
    /// it, then a property graph that maps it. `DROP TABLE ... RESTRICT` and `CREATE OR REPLACE TABLE` refuse
    /// a table with one (wiki CrossDB-CrossQL-Reference, "CREATE OR REPLACE").
    pub fn depended(&self, name: &Name) -> Result<(), CatalogError> {
        let by = self
            .referencing(name)
            .first()
            .map(|t| t.name.clone())
            .or_else(|| {
                self.graphs
                    .iter()
                    .find(|g| {
                        g.vertices
                            .iter()
                            .chain(&g.edges)
                            .any(|e| e.table.matches(name))
                    })
                    .map(|g| g.name.clone())
            });
        match by {
            Some(by) => Err(CatalogError::Depended {
                table: name.clone(),
                by,
            }),
            None => Ok(()),
        }
    }

    /// Removes what depends on the table `name`, for `DROP TABLE ... CASCADE` (JAM-1057 decision 25de, PostgreSQL's
    /// meaning): every other table's foreign keys that reference it (those tables and their rows stay), and every
    /// property graph that maps it. Returns the tables changed and the graphs dropped, in catalog order.
    pub fn drop_dependents(&mut self, name: &Name) -> (Vec<Name>, Vec<Name>) {
        let mut changed = Vec::new();
        for list in [&mut self.tables, &mut self.temporary] {
            for t in list.iter_mut() {
                if !t.name.matches(name) && t.foreign_keys.iter().any(|k| k.table.matches(name)) {
                    let mut table = Table::clone(t);
                    table.foreign_keys.retain(|k| !k.table.matches(name));
                    changed.push(table.name.clone());
                    *t = Arc::new(table);
                }
            }
        }
        let mut dropped = Vec::new();
        self.graphs.retain(|g| {
            let uses = g
                .vertices
                .iter()
                .chain(&g.edges)
                .any(|e| e.table.matches(name));
            if uses {
                dropped.push(g.name.clone());
            }
            !uses
        });
        (changed, dropped)
    }

    /// Replaces the table with the same name and kind (temporary or permanent), keeping its place; adds it when
    /// there is none. `ALTER TABLE` and `CREATE OR REPLACE TABLE` use it.
    pub fn replace_table(&mut self, table: Table) {
        let list = if table.temporary {
            &mut self.temporary
        } else {
            &mut self.tables
        };
        match position(list, &table.name, |t| &t.name) {
            Some(i) => list[i] = Arc::new(table),
            None => list.push(Arc::new(table)),
        }
    }

    /// Renames the table `from` (temporary first, as lookups do) to `to`, and every index on it.
    pub fn rename_table(&mut self, from: &Name, to: Name) -> Result<(), CatalogError> {
        let t = self
            .table(from)
            .ok_or_else(|| CatalogError::Missing(from.clone()))?;
        if self.table(&to).is_some_and(|x| x.temporary == t.temporary) {
            return Err(CatalogError::Exists(to));
        }
        let mut renamed = (*t).clone();
        renamed.name = to.clone();
        let list = if t.temporary {
            &mut self.temporary
        } else {
            &mut self.tables
        };
        let i = position(list, from, |x| &x.name).expect("the table was just found");
        list[i] = Arc::new(renamed);
        for ix in &mut self.indexes {
            if ix.table.matches(from) {
                let mut i = (**ix).clone();
                i.table = to.clone();
                *ix = Arc::new(i);
            }
        }
        Ok(())
    }

    /// Drops the table with this name (the temporary one if there is one) and its indexes.
    pub fn drop_table(&mut self, name: &Name) -> Result<Table, CatalogError> {
        let removed = if let Some(i) = position(&self.temporary, name, |t| &t.name) {
            self.temporary.remove(i)
        } else if let Some(i) = position(&self.tables, name, |t| &t.name) {
            self.tables.remove(i)
        } else {
            return Err(CatalogError::Missing(name.clone()));
        };
        if self.table(name).is_none() {
            self.indexes.retain(|ix| !ix.table.matches(name));
        }
        Ok(Arc::unwrap_or_clone(removed))
    }

    pub fn create_index(&mut self, index: Index) -> Result<(), CatalogError> {
        if position(&self.indexes, &index.name, |i| &i.name).is_some() {
            return Err(CatalogError::Exists(index.name));
        }
        self.indexes.push(Arc::new(index));
        Ok(())
    }

    pub fn drop_index(&mut self, name: &Name) -> Result<Index, CatalogError> {
        let i = position(&self.indexes, name, |i| &i.name)
            .ok_or_else(|| CatalogError::Missing(name.clone()))?;
        Ok(Arc::unwrap_or_clone(self.indexes.remove(i)))
    }

    pub fn create_graph(&mut self, graph: PropertyGraph) -> Result<(), CatalogError> {
        if position(&self.graphs, &graph.name, |g| &g.name).is_some() {
            return Err(CatalogError::Exists(graph.name));
        }
        self.graphs.push(Arc::new(graph));
        self.last_graph_id += 1;
        self.graph_ids.push(self.last_graph_id);
        Ok(())
    }

    /// Replaces the graph with the same name, keeping its place (`ALTER PROPERTY GRAPH`).
    pub fn replace_graph(&mut self, graph: PropertyGraph) -> Result<(), CatalogError> {
        let i = position(&self.graphs, &graph.name, |g| &g.name)
            .ok_or_else(|| CatalogError::Missing(graph.name.clone()))?;
        self.graphs[i] = Arc::new(graph);
        Ok(())
    }

    pub fn drop_graph(&mut self, name: &Name) -> Result<PropertyGraph, CatalogError> {
        let i = position(&self.graphs, name, |g| &g.name)
            .ok_or_else(|| CatalogError::Missing(name.clone()))?;
        self.graph_ids.remove(i);
        Ok(Arc::unwrap_or_clone(self.graphs.remove(i)))
    }

    /// Every table, permanent ones first, in creation order.
    pub fn tables(&self) -> impl Iterator<Item = &Arc<Table>> {
        self.tables.iter().chain(&self.temporary)
    }

    pub fn graphs(&self) -> impl Iterator<Item = &Arc<PropertyGraph>> {
        self.graphs.iter()
    }

    pub fn indexes(&self) -> impl Iterator<Item = &Arc<Index>> {
        self.indexes.iter()
    }
}

impl Catalog for MemoryCatalog {
    fn table(&self, name: &Name) -> Option<Arc<Table>> {
        position(&self.temporary, name, |t| &t.name)
            .map(|i| self.temporary[i].clone())
            .or_else(|| position(&self.tables, name, |t| &t.name).map(|i| self.tables[i].clone()))
    }

    fn index(&self, name: &Name) -> Option<Arc<Index>> {
        position(&self.indexes, name, |i| &i.name).map(|i| self.indexes[i].clone())
    }

    fn graph(&self, name: &Name) -> Option<Arc<PropertyGraph>> {
        position(&self.graphs, name, |g| &g.name).map(|i| self.graphs[i].clone())
    }

    fn graph_id(&self, name: &Name) -> Option<u64> {
        position(&self.graphs, name, |g| &g.name).map(|i| self.graph_ids[i])
    }

    fn indexes_on(&self, table: &Name) -> Vec<Arc<Index>> {
        self.indexes
            .iter()
            .filter(|i| i.table.matches(table))
            .cloned()
            .collect()
    }

    fn referencing(&self, table: &Name) -> Vec<Arc<Table>> {
        self.tables
            .iter()
            .chain(&self.temporary)
            .filter(|t| {
                !t.name.matches(table) && t.foreign_keys.iter().any(|k| k.table.matches(table))
            })
            .cloned()
            .collect()
    }

    fn json_schema(&self, id: &str) -> Option<Arc<JsonSchema>> {
        self.json_schemas.iter().find(|s| s.id == id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use crossdb_types::ty::Type;

    use super::*;
    use crate::name::Ident;
    use crate::object::{Column, ElementTable, ForeignKey};

    fn orders(temporary: bool) -> Table {
        let mut t = Table::new(
            Name::simple("orders"),
            vec![Column::new(Ident::new("id"), Type::Int64)],
        );
        t.temporary = temporary;
        t
    }

    #[test]
    fn names_are_unique_per_kind() {
        let mut c = MemoryCatalog::new();
        c.create_table(orders(false)).unwrap();
        assert_eq!(
            c.create_table(orders(false)),
            Err(CatalogError::Exists(Name::simple("orders")))
        );
        c.create_table(orders(true)).unwrap();
        assert!(c.table(&Name::simple("ORDERS")).unwrap().temporary);
        c.drop_table(&Name::simple("orders")).unwrap();
        assert!(!c.table(&Name::simple("orders")).unwrap().temporary);
    }

    #[test]
    fn indexes_follow_their_table() {
        let mut c = MemoryCatalog::new();
        c.create_table(orders(false)).unwrap();
        let ix = Index {
            name: Name::simple("orders_id"),
            table: Name::simple("orders"),
            unique: true,
            columns: vec![(0, true)],
            kind: crate::object::IndexKind::Columns,
        };
        c.create_index(ix.clone()).unwrap();
        assert_eq!(
            c.create_index(ix),
            Err(CatalogError::Exists(Name::simple("orders_id")))
        );
        c.rename_table(&Name::simple("orders"), Name::simple("sales"))
            .unwrap();
        assert_eq!(c.indexes_on(&Name::simple("sales")).len(), 1);
        c.drop_table(&Name::simple("sales")).unwrap();
        assert!(c.index(&Name::simple("orders_id")).is_none());
    }

    #[test]
    fn cascade_removes_foreign_keys_and_graphs_but_keeps_the_tables() {
        let mut c = MemoryCatalog::new();
        c.create_table(orders(false)).unwrap();
        let mut lines = Table::new(
            Name::simple("lines"),
            vec![Column::new(Ident::new("order_id"), Type::Int64)],
        );
        lines.foreign_keys.push(ForeignKey {
            name: None,
            columns: vec![0],
            table: Name::simple("orders"),
            referenced: Vec::new(),
        });
        c.create_table(lines).unwrap();
        let element = |table: &str| ElementTable {
            alias: Ident::new(table),
            table: Name::simple(table),
            key: vec![0],
            labels: Vec::new(),
            endpoints: None,
        };
        c.create_graph(PropertyGraph {
            name: Name::simple("sales"),
            vertices: vec![element("orders")],
            edges: Vec::new(),
        })
        .unwrap();
        c.create_graph(PropertyGraph {
            name: Name::simple("other"),
            vertices: vec![element("lines")],
            edges: Vec::new(),
        })
        .unwrap();
        let orders = Name::simple("orders");
        assert!(matches!(
            c.depended(&orders),
            Err(CatalogError::Depended { .. })
        ));
        assert_eq!(
            c.drop_dependents(&orders),
            (vec![Name::simple("lines")], vec![Name::simple("sales")])
        );
        assert_eq!(c.depended(&orders), Ok(()));
        let lines = c.table(&Name::simple("lines")).unwrap();
        assert!(lines.foreign_keys.is_empty());
        assert!(c.graph(&Name::simple("other")).is_some());
        assert!(c.graph(&Name::simple("sales")).is_none());
    }

    /// A stand-in compiler: the text is the `$id`, and an empty text is invalid.
    struct ById;

    impl JsonSchemaCompiler for ById {
        fn compile(&self, text: &str, _: &[Arc<JsonSchema>]) -> Result<JsonSchema, String> {
            if text.is_empty() {
                return Err("empty".into());
            }
            Ok(JsonSchema {
                id: text.into(),
                text: text.into(),
            })
        }
    }

    #[test]
    fn json_schemas_are_registered_by_id_and_kept_while_a_column_uses_them() {
        let mut c = MemoryCatalog::new();
        assert!(matches!(
            c.create_json_schema("urn:a"),
            Err(CatalogError::InvalidJsonSchema(_))
        ));
        let mut c = c.with_json_schema_compiler(Arc::new(ById));
        assert_eq!(c.create_json_schema("urn:a").unwrap(), "urn:a");
        assert_eq!(
            c.create_json_schema("urn:a"),
            Err(CatalogError::JsonSchemaExists("urn:a".into()))
        );
        assert_eq!(
            c.create_json_schema(""),
            Err(CatalogError::InvalidJsonSchema("empty".into()))
        );
        assert_eq!(c.json_schema("urn:a").unwrap().id, "urn:a");
        let mut t = orders(false);
        let mut doc = Column::new(Ident::new("doc"), Type::Document);
        doc.json_schema = Some("urn:a".into());
        t.columns.push(doc);
        c.create_table(t).unwrap();
        assert!(matches!(
            c.drop_json_schema("urn:a"),
            Err(CatalogError::JsonSchemaInUse { .. })
        ));
        assert_eq!(
            c.drop_json_schema("urn:b"),
            Err(CatalogError::JsonSchemaMissing("urn:b".into()))
        );
        c.drop_table(&Name::simple("orders")).unwrap();
        assert_eq!(c.drop_json_schema("urn:a").unwrap().id, "urn:a");
        assert_eq!(c.json_schemas().count(), 0);
    }
}
