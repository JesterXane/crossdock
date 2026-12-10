//! CrossDB platform: file I/O with a durability self-test (DB 2, JAM-729). Layer: platform.
//!
//! - [`selftest`]: proves, on every open, that a data directory's storage is local, persistent, supports direct I/O
//!   and preallocation, and returns what was flushed.
//! - [`Storage`]: opens a data directory under a [`DurabilityPolicy`] (refuse by default, or warn) and a [`Mode`]
//!   (server or embedded), and hands out [`DurableFile`]s.
//! - Flush failures are never retried. In [`Mode::Server`] the process aborts; in [`Mode::Embedded`] the instance is
//!   poisoned until the directory is reopened. Either way, recovery on the next open decides what survived.
//! - Only one open file at a time holds a data directory (DB 17a, JAM-953): [`Storage::open`] takes an OS lock on
//!   [`LOCK_FILE`] and refuses with [`OpenError::InUse`], naming the holder from its [`HolderRecord`] ([`holder`]).
#![forbid(unsafe_code)]

pub mod diag;
pub mod holder;
pub mod selftest;
mod storage;

pub use holder::HolderRecord;
pub use selftest::{Alignment, SelfTestReport};
pub use storage::{
    DurabilityPolicy, DurableFile, LOCK_FILE, Mode, OpenError, Poisoned, Storage, StorageOptions,
    is_poisoned,
};
