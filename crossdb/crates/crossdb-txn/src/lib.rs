//! CrossDB transactions: single-writer transactions (DB 28a, JAM-1004) with multi-version reads (DB 28, JAM-755).
//!
//! - [`Engine`]: one data directory open for transactions, recovered at open (DB 17); [`Engine::close`] takes the
//!   shutdown checkpoint.
//! - [`ReadTxn`]: a snapshot of the latest commit when it began; it never waits for the writer (decision 1).
//! - [`WriteTxn`]: the one write transaction; the next waits first in, first out until its deadline, then fails with
//!   `WriterBusy` (decision 2). Its changes go to private copies of the pages, which commit publishes at once
//!   (decision 4); dropping it uncommitted rolls it back (decision 3).
//!
//! The committed page versions live in crossdb-recovery's `PageCache` (decision 13), and the row versions older
//! snapshots read live in crossdb-mvcc's `Mvcc`, which the engine gives the cache and whose pruner it runs (DB 28).
//! This crate adds the writer queue, the transactions and the snapshot age limit on top.
//!
//! Since DB 18 the transactions hand the access methods their pages (`ReadTxn::pages`, `WriteTxn::pages`) and new
//! record UIDs, and rows live in tables (crossdb-table). The `ROW` page methods by page and slot are compiled for
//! this crate's own tests only (decision 86). A poisoned instance refuses every read and write (decision 99).
#![forbid(unsafe_code)]

mod engine;
mod error;
mod queue;
mod stats;
#[cfg(all(test, not(miri)))]
mod tests;

/// The version store and its options (DB 28), re-exported so callers of the engine need no other crate.
pub use crossdb_mvcc::{Freed, Mvcc, MvccOptions, Name, StoreStats};
pub use engine::{Committed, Engine, EngineOptions, ReadTxn, RolledBack, WriteTxn};
#[cfg(test)]
pub(crate) use engine::{Row, tuple};
pub use error::TxnError;
