//! Spike JAM-954 (rule 18): how CrossDB stores row versions and reclaims them. Never ships.
//!
//! Every design implements [`VersionStore`] over the same table of `rows` rows of `fields` fixed-size fields
//! (YCSB's default is 10 fields of 100 bytes). Each operation runs in a transaction under snapshot isolation:
//!
//! - a transaction reads the newest version committed at or before its start timestamp, plus its own writes;
//! - an update fails with [`TxnError::WriteConflict`] when another transaction holds an uncommitted write on the row,
//!   or committed one after this transaction started (first updater wins);
//! - a transaction older than the configured age limit fails with [`TxnError::SnapshotTooOld`] and must be aborted;
//!   garbage collection stops honouring it at the same moment (DB 28 design decision 1).
//!
//! The designs:
//!
//! | Module | Design | Role |
//! | -- | -- | -- |
//! | [`model`] | a plain sequential multi-version map | reference model for the differential tests |
//! | [`hyper`] | HyPer's in-place updates with before-image deltas in per-transaction undo buffers (Neumann, Mühlbauer and Kemper, SIGMOD 2015, §3) plus Steam's garbage collection (Böttcher, Leis, Neumann and Kemper, PVLDB 13(2), 2019, §4) | the proven design; with `epo = false` the no-pruning ablation |
//! | [`hyper`] with `pin_after` | the proven design plus copy-on-pin for long readers | candidate (conjecture) |
//! | [`inrow`] | the newest before-image kept in a slot inside the row | candidate |
//! | [`arrays`] | per-row contiguous version arrays searched with `crossdb-prims`' SIMD compare | candidate (conjecture) |
//! | [`single`] | rows updated in place with no versions; not snapshot isolation | the single-version ceiling (a limit) |
//!
//! The protocol pieces they share (timestamps, transaction status, published snapshots, row latches) are in
//! [`core`].

#![deny(unsafe_op_in_unsafe_fn)]
// Undo buffers hold `Box<Rec>` on purpose: chains point at records, so a record's address must not move when the
// buffer grows.
#![allow(clippy::vec_box)]

pub mod arrays;
mod chain;
pub mod core;
pub mod hyper;
pub mod inrow;
pub mod model;
pub mod single;

pub use crate::core::{Config, Schema, Stats, TxnError};

/// One multi-version table under snapshot isolation. `worker` identifies the thread (or, in single-threaded tests,
/// the logical worker) running the transaction; each worker has at most one transaction open at a time, which is
/// the scheduling assumption Steam's thread-local transaction lists rely on (PVLDB 13(2), §4.3.1, footnote 2).
pub trait VersionStore: Send + Sync {
    /// An open transaction.
    type Txn: Send;

    /// A short name for reports.
    fn name(&self) -> &'static str;

    /// The table's shape.
    fn schema(&self) -> &Schema;

    /// Starts a transaction on `worker`. Panics if the worker already has one open.
    fn begin(&self, worker: usize) -> Self::Txn;

    /// Copies the row as `txn` sees it into `out` (`schema().row_len()` bytes).
    fn read(&self, txn: &mut Self::Txn, row: u64, out: &mut [u8]) -> Result<(), TxnError>;

    /// Overwrites one field of the row (`value` is `schema().field_len` bytes).
    fn update(
        &self,
        txn: &mut Self::Txn,
        row: u64,
        field: usize,
        value: &[u8],
    ) -> Result<(), TxnError>;

    /// Commits. Returns the commit timestamp, or the start timestamp for a transaction that wrote nothing.
    fn commit(&self, txn: Self::Txn) -> u64;

    /// Rolls back every write of `txn`.
    fn abort(&self, txn: Self::Txn);

    /// Runs `worker`'s pending garbage collection now (normally interspersed after each commit).
    fn collect(&self, worker: usize);

    /// Current size counters.
    fn stats(&self) -> Stats;
}
