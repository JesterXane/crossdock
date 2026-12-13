//! Query logic testing (DB 6, JAM-733): wrong-result bugs, found without knowing the right answer in advance.
//!
//! - [`ast`]: the SQL subset compared (decision 8), as a tree, printed per dialect.
//! - [`generate`]: schemas, rows and queries drawn from a [`crossdb_fuzz::Choices`] stream, so a failure shrinks.
//! - [`tiny`]: a small in-memory engine for the subset, with three planted bugs that are off by default.
//! - [`oracle`]: the SQLancer methods, reimplemented: TLP, NoREC and PQS, and the differential check.
//! - [`sqlite`] and [`postgres`]: SQLite (one long-running `sqlite3` process) and PostgreSQL (our own wire protocol v3
//!   client) as reference engines. Test-only; never shipped.
//! - [`oracles`]: fetches and builds SQLite from its pinned amalgamation (`crossdb-oracles sqlite`).
//! - [`crossdb`]: CrossDB itself, on in-memory tables, as the engine under test (DB 42).
//! - [`slt`]: a reader and runner for SQLite's sqllogictest scripts.
#![forbid(unsafe_code)]

pub mod ast;
pub mod crossdb;
pub mod engine;
pub mod generate;
pub mod oracle;
pub mod oracles;
pub mod postgres;
pub mod slt;
pub mod sqlite;
pub mod sqlite_printf;
pub mod tiny;
pub mod value;

pub use engine::{Engine, EngineError};
pub use value::{Row, Ty, Value};
