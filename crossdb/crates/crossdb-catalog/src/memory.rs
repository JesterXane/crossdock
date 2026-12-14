//! [`MemoryCatalog`]: a catalog held in memory, built by API calls. The binder's tests, the conformance corpus run
//! and the binder demo fill it (`crossdb-bind`'s DDL helper applies bound `CREATE`, `ALTER` and `DROP` statements to
//! it). It checks only names: whether an object exists. DB 25's durable catalog adds transactional DDL and its
//! checks.

use std::fmt;
use std::sync::Arc;

use crate::Catalog;
use crate::name::Name;
use crate::object::{Index, PropertyGraph, Table};

/// Why a change to a [`MemoryCatalog`] was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    /// An object of this kind already has the name.
    Exists(Name),
    /// No object of this kind has the name.
    Missing(Name),
    /// Another object depends on the table: a table's foreign key or a property graph's mapping (`by`).
    Depended { table: Name, by: Name },
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CatalogError::Exists(n) => write!(f, "{n} already exists"),
            CatalogError::Missing(n) => write!(f, "{n} doesn't exist"),
            CatalogError::Depended { table, by } => write!(f, "{by} depends on {table}"),
        }
    }
}

impl std::error::Error for CatalogError {}

/// An in-memory catalog. Objects keep the order they were created in.
#[derive(Debug, Clone, Default)]
pub struct MemoryCatalog {
    tables: Vec<Arc<Table>>,
    temporary: Vec<Arc<Table>>,
    indexes: Vec<Arc<Index>>,
    graphs: Vec<Arc<PropertyGraph>>,
}

fn position<T>(items: &[Arc<T>], name: &Name, of: impl Fn(&T) -> &Name) -> Option<usize> {
    items.iter().position(|x| of(x).matches(name))
}

impl MemoryCatalog {
    pub fn new() -> MemoryCatalog {
        MemoryCatalog::default()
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
}
