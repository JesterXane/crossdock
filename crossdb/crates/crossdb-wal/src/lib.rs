//! CrossDB storage: the write-ahead log with group commit (DB 16, JAM-743). Specified on the wiki page
//! CrossDB-Storage-Format, section "Write-ahead log (DB 16)" (rule 14).
//!
//! - [`format`]: `wal-segment/1` and `wal-control/1`: segment headers, batches, records, change bodies and the
//!   control file.
//! - [`wal`]: [`Wal`]: the open batch, leader/follower group commit, relaxed commits, segments, retention holds, the
//!   archive hook, the log reader and the open-time scan that cuts a torn tail.
//! - [`golden`]: the examples behind the golden files.
#![forbid(unsafe_code)]

mod error;
pub mod format;
pub mod golden;
pub mod wal;

pub use error::WalError;
pub use format::{
    AllocOp, AnchorOp, BtreeOp, Checkpoint, CheckpointTxn, CsrOp, DirtyPage, DocOp, Hold,
    LocatorOp, PageChange, PageOp, Record, RecordBody, RowOp,
};
pub use wal::{Appended, ArchivedSegment, Durability, LogReader, Opened, Wal, WalOptions};
