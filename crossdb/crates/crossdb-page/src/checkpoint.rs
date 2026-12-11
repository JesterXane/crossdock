//! [`CheckpointSource`]: what a fuzzy checkpoint needs from whoever holds the pages and the transactions (DB 17
//! decision 3; wiki: CrossDB-Storage-Format, "Checkpoint records (DB 17)").
//!
//! A checkpoint notes its begin LSN, then calls [`CheckpointSource::capture`] and writes what it returns. DB 14's
//! buffer manager implements the trait; until then `crossdb-recovery`'s page cache does. It lives here, like
//! [`crate::LogFlush`], so `crossdb-page` does not depend on `crossdb-wal`.

use crate::header::PageId;

/// One transaction that has written a record and not yet its commit or abort record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ActiveTxn {
    /// The transaction ID, at least 1.
    pub txn: u64,
    /// Its first record's LSN.
    pub first_lsn: u64,
    /// Its latest record's LSN.
    pub last_lsn: u64,
    /// The next of its records still to undo: the last LSN, or while it rolls back its latest CLR's undo-next LSN.
    pub undo_next: u64,
}

/// The tables a checkpoint writes, captured at one instant.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capture {
    /// The active transactions.
    pub txns: Vec<ActiveTxn>,
    /// The dirty pages, each with its recovery LSN: the LSN of the batch holding its first change since it was last
    /// written (decision 18).
    pub pages: Vec<(PageId, u64)>,
}

/// Gives a checkpoint the active transactions and the dirty page table.
pub trait CheckpointSource: Send + Sync {
    /// Captures both tables at one instant: no record is appended, and no page is written, while it runs. Every
    /// record appended before the call is reflected in it.
    fn capture(&self) -> Capture;
}
