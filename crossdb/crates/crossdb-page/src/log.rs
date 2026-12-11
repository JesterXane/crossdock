//! [`LogFlush`]: what [`crate::PageStore`] needs from a write-ahead log to enforce the WAL rule (DB 16 decisions 11
//! and 12; wiki: CrossDB-Storage-Format, "Log sequence numbers").
//!
//! The WAL rule: a page whose page LSN is at or past the log's flushed LSN may not be written in place. Before such a
//! write, the store asks the log to flush past the page's LSN. `crossdb-wal`'s `Wal` implements this trait; it lives
//! here so `crossdb-page` does not depend on `crossdb-wal`.

/// A write-ahead log as seen by the page store.
pub trait LogFlush: Send + Sync {
    /// The position just past the last durable batch: every record before it survives a crash.
    fn flushed_lsn(&self) -> u64;

    /// Makes the log durable past `lsn`: when this returns `Ok`, [`LogFlush::flushed_lsn`] is greater than `lsn`.
    /// `lsn` is the LSN of a record already appended to the log.
    fn flush_past(&self, lsn: u64) -> Result<(), crossdb_diag::Error>;
}
