//! CrossDB storage: crash recovery, checkpoints and rollback (DB 17, JAM-744). Specified on the wiki page
//! CrossDB-Storage-Format, "Checkpoint records (DB 17)" (rule 14).
//!
//! - [`recover()`]: ARIES analysis, redo and undo after the log and the page store open, then a checkpoint.
//! - [`rollback()`]: one transaction's undo, with a CLR per change and an abort record; recovery's undo and runtime
//!   rollback share it (decision 9).
//! - [`Checkpointer`]: fuzzy checkpoints by time or log size, and on request.
//! - [`PageCache`]: the page cache and transaction table over DB 14's buffer pool, with the committed page versions
//!   readers pin (DB 28a) and the row undo of a [`VersionStore`] (DB 28).
#![forbid(unsafe_code)]

mod apply;
mod btree_undo;
mod cache;
mod checkpoint;
mod error;
mod recover;
mod stats;
mod versions;

pub use apply::clear_version_flag;
pub use cache::PageCache;
pub use checkpoint::{CheckpointOptions, Checkpointer, Taken, Trigger};
pub use error::RecoveryError;
pub use recover::{RecoveryReport, Undone, recover, rollback};
pub use versions::{Name, VersionStore};
