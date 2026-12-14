//! The CrossQL 1 binder (DB 36): semantic analysis of parsed statements.
//!
//! [`bind_statement`] takes one statement from `crossdb-crossql`'s parser and a [`Catalog`](crossdb_catalog::Catalog)
//! and returns a [`Statement`](bound::Statement): a tree of relations and expressions with every name resolved to a
//! catalog object or column, every expression typed with its nullability and collation, every function call
//! resolved to an overload, and the privileges the statement needs. Errors are the `bind` stage of the CrossQL 1
//! error catalogue ([`error::Code`]), each with the span of the text it is about.
//!
//! - [`bound`]: the bound tree;
//! - [`types`], [`collation`], [`functions`]: the type, collation and function rules;
//! - [`auth`]: privileges and the [`Authorizer`](auth::Authorizer);
//! - [`apply`], [`script`]: applying schema statements to a [`MemoryCatalog`](crossdb_catalog::MemoryCatalog) and
//!   binding whole scripts;
//! - [`metrics`]: the bind metrics;
//! - [`print`]: the bound tree as text.

#![forbid(unsafe_code)]

pub mod apply;
pub mod auth;
mod binder;
pub mod bound;
pub mod collation;
pub mod error;
pub mod functions;
mod functions_table;
pub mod metrics;
pub mod print;
pub mod script;
pub mod types;
pub mod unbuilt;

pub use binder::{ScanPolicy, Session, bind_statement};
