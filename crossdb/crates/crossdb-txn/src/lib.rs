//! CrossDB transactions: single-writer transactions (DB 28a, JAM-1004).
//!
//! - [`Engine`]: one data directory open for transactions, recovered at open (DB 17); [`Engine::close`] takes the
//!   shutdown checkpoint.
//! - [`ReadTxn`]: a snapshot of the latest commit when it began; it never waits for the writer (decision 1).
//! - [`WriteTxn`]: the one write transaction; the next waits first in, first out until its deadline, then fails with
//!   `WriterBusy` (decision 2). Its changes go to private copies of the pages, which commit publishes at once
//!   (decision 4); dropping it uncommitted rolls it back (decision 3).
//!
//! The committed page versions live in crossdb-recovery's `PageCache` (decision 13); this crate adds the writer
//! queue, the transactions and the snapshot age limit on top. DB 28 (MVCC) replaces it with many writers.
#![forbid(unsafe_code)]

mod engine;
mod error;
mod queue;
mod stats;

pub use engine::{Committed, Engine, EngineOptions, ReadTxn, RolledBack, Row, WriteTxn, tuple};
pub use error::TxnError;
