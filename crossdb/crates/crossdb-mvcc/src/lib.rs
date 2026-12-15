//! CrossDB transactions: MVCC version storage and garbage collection (DB 28, JAM-755).
//!
//! - [`Mvcc`]: the version store. It implements crossdb-recovery's `VersionStore` hook (decision 15): the page cache
//!   hands it each changed slot's before-image when a commit replaces a version a reader still needs, and readers
//!   ask it for the version their snapshot sees (decision 16).
//! - Inline GC frees the versions no pin can need at each commit and when a reader ends; the background pruner also
//!   removes versions between two pins (decisions 9 and 12).
//! - The size alert: `txn.version_store_large` once per crossing of the byte limit (decision 10).
//! - [`record`]: `version-record/1`, one row version's bytes (decision 17; wiki: CrossDB-Storage-Format, "Version
//!   records (DB 28)").
#![forbid(unsafe_code)]

pub mod golden;
pub mod record;
mod stats;
mod store;

pub use record::{Name, VersionRecord};
pub use store::{Freed, Mvcc, MvccOptions, StoreStats};
