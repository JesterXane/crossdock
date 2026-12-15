//! Applies a bound schema statement ([`Ddl`]) to a [`MemoryCatalog`], so later statements of a script bind against
//! its result. DB 25's catalog applies the same [`Ddl`] durably.

use crossdb_catalog::{Catalog, CatalogError, MemoryCatalog};

use crate::bound::Ddl;
use crate::error::Code;

/// The catalogue code for a catalog refusal: the JSON Schema ones have their own (DB 18 decision 230); every other
/// refusal is `CQ-DDL-0001`, as before.
pub fn code_of(e: &CatalogError) -> Code {
    match e {
        CatalogError::InvalidJsonSchema(_) => Code::Ddl0006,
        CatalogError::JsonSchemaExists(_) => Code::Ddl0007,
        CatalogError::JsonSchemaInUse { .. } => Code::Ddl0008,
        CatalogError::JsonSchemaMissing(_) => Code::Name0006,
        CatalogError::Exists(_) | CatalogError::Missing(_) | CatalogError::Depended { .. } => {
            Code::Ddl0001
        }
    }
}

/// Applies `ddl`. `IF NOT EXISTS` and `IF EXISTS` make an existing or missing object a no-op.
pub fn apply(cat: &mut MemoryCatalog, ddl: &Ddl) -> Result<(), CatalogError> {
    let quiet = |r: Result<(), CatalogError>, ok_exists: bool, ok_missing: bool| match r {
        Err(CatalogError::Exists(_) | CatalogError::JsonSchemaExists(_)) if ok_exists => Ok(()),
        Err(CatalogError::Missing(_) | CatalogError::JsonSchemaMissing(_)) if ok_missing => Ok(()),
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
        Ddl::CreateJsonSchema {
            text,
            if_not_exists,
        } => quiet(
            cat.create_json_schema(text).map(|_| ()),
            *if_not_exists,
            false,
        ),
        Ddl::DropJsonSchema { id, if_exists } => {
            quiet(cat.drop_json_schema(id).map(|_| ()), false, *if_exists)
        }
    }
}
