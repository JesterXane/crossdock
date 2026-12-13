//! Where a database's CrossQL rows live (JAM-1057 decisions 12 to 14): the executor reads and writes them through
//! crossdb-exec's [`Tables`] (its `TableSource` and `TableSink`), and the store follows the catalog after each DDL
//! statement.
//!
//! The rows are durable once DB 18 (JAM-745) provides its table storage, and a store over it implements [`RowStore`].
//! Until then a database opens with [`NoRows`], which refuses to run queries and data changes. The `mem-rows`
//! feature, for tests and demos only, opens databases with [`MemRows`] instead: DB 42's in-memory tables, lost on
//! close.

use crossdb_bind::bound::Ddl;
use crossdb_catalog::MemoryCatalog;
use crossdb_exec::ExecError;
use crossdb_exec::source::Tables;

use crate::error::Failure;

/// A database's rows.
pub trait RowStore: Send + Sync {
    /// The tables the executor reads and writes, or why statements can't run.
    fn tables(&self) -> Result<&dyn Tables, Failure>;
    /// Makes the rows follow `catalog` after `ddl` changed it.
    fn follow(&self, catalog: &MemoryCatalog, ddl: &Ddl) -> Result<(), ExecError>;
}

/// No row storage yet: queries and data changes are refused, DDL only changes the catalog.
pub struct NoRows;

impl RowStore for NoRows {
    fn tables(&self) -> Result<&dyn Tables, Failure> {
        Err(Failure::unsupported(
            "CrossQL queries and data changes need DB 18's durable table storage (JAM-745); DDL, session settings \
             and EXPLAIN run now",
        ))
    }

    fn follow(&self, _: &MemoryCatalog, _: &Ddl) -> Result<(), ExecError> {
        Ok(())
    }
}

/// The store a database opens with.
pub fn open_store() -> Box<dyn RowStore> {
    #[cfg(feature = "mem-rows")]
    {
        Box::new(MemRows::default())
    }
    #[cfg(not(feature = "mem-rows"))]
    {
        Box::new(NoRows)
    }
}

#[cfg(feature = "mem-rows")]
pub use mem::MemRows;

#[cfg(feature = "mem-rows")]
mod mem {
    use std::sync::Arc;

    use crossdb_bind::bound::Ddl;
    use crossdb_catalog::{Catalog, MemoryCatalog, Name};
    use crossdb_exec::ExecError;
    use crossdb_exec::source::{MemTable, MemTables, Tables};
    use crossdb_ir::op::QName;
    use crossdb_types::value::Value;

    use super::RowStore;
    use crate::error::Failure;

    /// DB 42's in-memory tables, for tests and demos (the `mem-rows` feature).
    #[derive(Default)]
    pub struct MemRows {
        tables: MemTables,
    }

    fn qname(n: &Name) -> QName {
        QName(n.parts.iter().map(|p| p.text.clone()).collect())
    }

    impl MemRows {
        /// A fresh table for `t`, with its keys and indexes.
        fn build(
            &self,
            cat: &MemoryCatalog,
            t: &crossdb_catalog::Table,
        ) -> Result<MemTable, ExecError> {
            let indexes: Vec<crossdb_catalog::Index> = cat
                .indexes_on(&t.name)
                .iter()
                .map(|x| (**x).clone())
                .collect();
            MemTable::for_table(t, &indexes)
        }

        /// Rebuilds table `from` as `t` (renamed, altered or reindexed), keeping its rows: each column takes the
        /// old column of the same name, or NULL for a new column. A NOT NULL column without a value fails with
        /// 23502, as ISO SQL's `ADD COLUMN` does on a table with rows.
        fn rebuild(
            &self,
            cat: &MemoryCatalog,
            from: &QName,
            t: &crossdb_catalog::Table,
        ) -> Result<(), ExecError> {
            let fresh = self.build(cat, t)?;
            if let Some(old) = self.tables.remove(from) {
                let names: Vec<String> = old
                    .definition()
                    .map(|d| d.columns.iter().map(|c| c.name.text.clone()).collect())
                    .unwrap_or_default();
                let map: Vec<Option<usize>> = t
                    .columns
                    .iter()
                    .map(|c| names.iter().position(|n| *n == c.name.text))
                    .collect();
                let rows: Vec<Vec<Option<Value>>> = old
                    .rows()
                    .into_iter()
                    .map(|r| map.iter().map(|m| m.and_then(|i| r[i].clone())).collect())
                    .collect();
                for (i, c) in t.columns.iter().enumerate() {
                    if !c.nullable && rows.iter().any(|r| r[i].is_none()) {
                        self.tables.insert(from.clone(), old);
                        return Err(ExecError::not_null_violation(format!(
                            "column {} is NOT NULL and the table's rows have no value for it",
                            c.name.text
                        )));
                    }
                }
                fresh.insert(rows)?;
            }
            self.tables.insert(qname(&t.name), Arc::new(fresh));
            Ok(())
        }
    }

    impl RowStore for MemRows {
        fn tables(&self) -> Result<&dyn Tables, Failure> {
            Ok(&self.tables)
        }

        fn follow(&self, cat: &MemoryCatalog, ddl: &Ddl) -> Result<(), ExecError> {
            match ddl {
                Ddl::CreateTable { table, .. } => {
                    let name = qname(&table.name);
                    if let Some(t) = cat.table(&table.name) {
                        // CREATE OR REPLACE makes a new, empty table.
                        self.tables.insert(name, Arc::new(self.build(cat, &t)?));
                    }
                }
                Ddl::AlterTable { from, table, .. } => {
                    if let Some(t) = cat.table(&table.name) {
                        self.rebuild(cat, &qname(from), &t)?;
                    }
                }
                Ddl::DropTable { name, .. } => {
                    self.tables.remove(&qname(name));
                }
                _ => {}
            }
            // Tables a DROP ... CASCADE took with it, and indexes created or dropped.
            let names: Vec<QName> = cat.tables().map(|t| qname(&t.name)).collect();
            for n in self.tables.names() {
                if !names.contains(&n) {
                    self.tables.remove(&n);
                }
            }
            for t in cat.tables() {
                let q = qname(&t.name);
                let want: Vec<Vec<usize>> = cat
                    .indexes_on(&t.name)
                    .iter()
                    .map(|i| i.columns.iter().map(|c| c.0).collect())
                    .collect();
                match self.tables.get(&q) {
                    None => self.tables.insert(q, Arc::new(self.build(cat, t)?)),
                    Some(m) => {
                        // An index DROP INDEX removed stays in memory: it only serves lookups the planner no
                        // longer asks for.
                        let current = m.definition().is_some_and(|d| **d == **t);
                        let missing = want.iter().any(|c| !self.tables.has_index(&q, c));
                        if !current || missing {
                            self.rebuild(cat, &q, t)?;
                        }
                    }
                }
            }
            Ok(())
        }
    }
}
