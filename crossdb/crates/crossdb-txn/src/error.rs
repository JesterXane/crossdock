//! The transaction errors.

use std::fmt;

/// Why a transaction call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxnError {
    /// Another write transaction held the writer slot until this call's deadline passed.
    Busy,
    /// The read transaction is older than the configured age limit; its snapshot is no longer kept.
    SnapshotTooOld,
}

impl fmt::Display for TxnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TxnError::Busy => {
                f.write_str("another write transaction is running and the wait deadline passed")
            }
            TxnError::SnapshotTooOld => f.write_str(
                "the read transaction is older than the age limit and its snapshot was released",
            ),
        }
    }
}

impl std::error::Error for TxnError {}
