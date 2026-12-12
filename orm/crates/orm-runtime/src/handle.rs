//! Typed handles to a schema's tables, columns and foreign keys (decision 11; wiki ORM-Rust-Output, "Handles").
//!
//! Generated code declares one per table, column and foreign key (`item::TABLE`, `item::SKU`,
//! `item::FK_ITEM_BRAND_ID`). Their type parameters are the generated entity types and the column's Rust type, so a
//! dynamic query built from them names only what the schema has, and rustc checks the types; ORM 4's builder
//! (`orm_query::Dynamic`) takes them by name.

use std::marker::PhantomData;

use crate::kind::Kind;

/// A table whose entity type is `E`.
pub struct Table<E> {
    pub name: &'static str,
    entity: PhantomData<fn() -> E>,
}

/// Column `name` of table `table`, at position `index`, whose Rust type is `T`.
pub struct Column<E, T> {
    pub table: &'static str,
    pub name: &'static str,
    pub index: usize,
    pub kind: Kind,
    pub nullable: bool,
    of: PhantomData<fn() -> (E, T)>,
}

/// A foreign key from table `From` to table `To`.
pub struct ForeignKey<From, To> {
    pub name: &'static str,
    pub from: &'static str,
    pub to: &'static str,
    of: PhantomData<fn() -> (From, To)>,
}

impl<E> Table<E> {
    pub const fn new(name: &'static str) -> Self {
        Table {
            name,
            entity: PhantomData,
        }
    }
}

impl<E, T> Column<E, T> {
    pub const fn new(
        table: &'static str,
        name: &'static str,
        index: usize,
        kind: Kind,
        nullable: bool,
    ) -> Self {
        Column {
            table,
            name,
            index,
            kind,
            nullable,
            of: PhantomData,
        }
    }

    /// `table.column`, as the dynamic builder names it.
    pub fn qualified(&self) -> String {
        format!("{}.{}", self.table, self.name)
    }
}

impl<From, To> ForeignKey<From, To> {
    pub const fn new(name: &'static str, from: &'static str, to: &'static str) -> Self {
        ForeignKey {
            name,
            from,
            to,
            of: PhantomData,
        }
    }
}

// Handles are plain names: copyable whatever their type parameters are.
impl<E> Clone for Table<E> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<E> Copy for Table<E> {}
impl<E, T> Clone for Column<E, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<E, T> Copy for Column<E, T> {}
impl<From, To> Clone for ForeignKey<From, To> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<From, To> Copy for ForeignKey<From, To> {}

impl<E> std::fmt::Debug for Table<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Table({})", self.name)
    }
}
impl<E, T> std::fmt::Debug for Column<E, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Column({}.{})", self.table, self.name)
    }
}
impl<From, To> std::fmt::Debug for ForeignKey<From, To> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ForeignKey({}: {} -> {})", self.name, self.from, self.to)
    }
}
