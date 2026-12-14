//! Applies a bound schema statement ([`Ddl`]) to a [`MemoryCatalog`], so later statements of a script bind against
//! its result. DB 25's catalog applies the same [`Ddl`] durably.

use crossdb_catalog::{Catalog, CatalogError, MemoryCatalog};

use crate::bound::Ddl;

/// Applies `ddl`. `IF NOT EXISTS` and `IF EXISTS` make an existing or missing object a no-op.
pub fn apply(cat: &mut MemoryCatalog, ddl: &Ddl) -> Result<(), CatalogError> {
    let quiet = |r: Result<(), CatalogError>, ok_exists: bool, ok_missing: bool| match r {
        Err(CatalogError::Exists(_)) if ok_exists => Ok(()),
        Err(CatalogError::Missing(_)) if ok_missing => Ok(()),
        r => r,
    };
    match ddl {
        Ddl::CreateTable {
            table,
            or_replace: true,
            ..
        } => {
            if cat.table(&table.name).is_some() {
                cat.depended(&table.name)?;
            }
            cat.replace_table(table.clone());
            Ok(())
        }
        Ddl::CreateTable {
            table,
            if_not_exists,
            ..
        } => quiet(cat.create_table(table.clone()), *if_not_exists, false),
        Ddl::AlterTable { from, table, .. } => {
            if !from.matches(&table.name) {
                cat.rename_table(from, table.name.clone())?;
            }
            cat.replace_table(table.clone());
            Ok(())
        }
        Ddl::DropTable {
            name,
            if_exists,
            cascade,
        } => {
            if cat.table(name).is_some() {
                if *cascade {
                    cat.drop_dependents(name);
                } else {
                    cat.depended(name)?;
                }
            }
            quiet(cat.drop_table(name).map(|_| ()), false, *if_exists)
        }
        Ddl::CreateIndex {
            index,
            if_not_exists,
            ..
        } => quiet(cat.create_index(index.clone()), *if_not_exists, false),
        Ddl::DropIndex { name, if_exists } => {
            quiet(cat.drop_index(name).map(|_| ()), false, *if_exists)
        }
        Ddl::CreateGraph {
            graph,
            if_not_exists,
            ..
        } => quiet(cat.create_graph(graph.clone()), *if_not_exists, false),
        Ddl::AlterGraph { graph, .. } => cat.replace_graph(graph.clone()),
        Ddl::DropGraph {
            name, if_exists, ..
        } => quiet(cat.drop_graph(name).map(|_| ()), false, *if_exists),
        Ddl::CreateSchema { .. } | Ddl::DropSchema { .. } => Ok(()),
    }
}
