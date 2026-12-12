//! ORM 5 (JAM-962): what generated ORM Rust code uses (wiki ORM-Rust-Output). Generated code depends on this crate
//! only, never on the schema compiler or CrossDB's query front end (decision 2).
//!
//! - [`batch`]: [`BatchRef`], a borrowed columnar batch in DB 41's layout, checked once and then read without copying
//!   (decisions 1, 15, 17 and 20).
//! - [`kind`]: the column kinds, one per schema type.
//! - [`entity`]: dirty bits, exact equality and entity state for generated entities (decisions 7, 8 and 10).
//! - [`exec`]: the [`Execute`] trait generated query functions run on, parameters, and [`Rows`] (decisions 6, 9 and
//!   18).
//! - [`handle`]: typed table, column and foreign-key handles for the dynamic builder (decision 11).
//! - [`mem`]: an in-memory batch and executor, for tests and the demo.
//! - [`types`]: the value types generated code uses beside std's (decision 5).
//!
//! ORM 8 (JAM-965) adds sessions, the identity map and the unit of work here, and implements [`Execute`] on CrossDB.

#![forbid(unsafe_code)]

pub mod batch;
pub mod entity;
pub mod exec;
pub mod handle;
pub mod kind;
pub mod mem;

pub use batch::{BatchRef, ColumnData, ColumnRef, ShapeError, Views};
pub use entity::{Bits, Own, Same, State, own, track};
pub use exec::{
    Batch, Execute, Param, QueryError, ResultSet, RowKind, Rows, change, query_entities, query_rows,
};
pub use handle::{Column, ForeignKey, Table};
pub use kind::Kind;

/// The DB 23 value types generated code uses where std has no exact type (decision 5; wiki ORM-Rust-Output, "Type
/// mapping").
pub mod types {
    pub use crossdb_types::document::Document;
    pub use crossdb_types::hierarchy::Hierarchy;
    pub use crossdb_types::num::{Decimal, F16, F128, F256, I256, U256};
    pub use crossdb_types::time::{
        Date, IntervalDs, IntervalYm, Time, TimeTz, Timestamp, TimestampTz,
    };
    pub use crossdb_types::uuid::Uuid;
    pub use crossdb_types::value::{GraphElement, Value};
}
