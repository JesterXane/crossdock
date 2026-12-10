//! CrossDB transactions: the transaction manager.
//!
//! DB 28a (JAM-1004) builds single-writer transactions for the CrossDB MVP (CLAUDE.md rule 22): one write transaction at
//! a time, with read transactions alongside it. A read transaction sees one snapshot, the newest commit at the moment it
//! began. This crate so far holds the parts that do not depend on the storage layer (DB 13, DB 16, DB 17):
//!
//! | Module | What it does |
//! | -- | -- |
//! | [`writer`] | [`WriterQueue`]: admits one writer at a time, first in first out, each waiting up to a deadline |
//! | [`readers`] | [`ReaderRegistry`]: the live read transactions, their age limit and the oldest one storage must keep |
//! | [`error`] | [`TxnError`]: `Busy` and `SnapshotTooOld` |
//!
//! The deadlines and the age limit read `std::time::Instant`, the standard library's monotonic clock; no clock code of
//! our own (the user, 2026-12-09: rule 19 does not apply to them).
#![forbid(unsafe_code)]

pub mod error;
pub mod readers;
pub mod writer;

pub use error::TxnError;
pub use readers::{ReaderPin, ReaderRegistry};
pub use writer::{DEFAULT_WRITER_WAIT, WriterPermit, WriterQueue};
