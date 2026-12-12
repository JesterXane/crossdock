//! CrossDB storage: the buffer manager (DB 14, JAM-741).
//!
//! - [`pool`]: [`BufferPool`], the pages in memory under a byte budget, with clock-sweep eviction, write-back that
//!   keeps the WAL rule, a background writer, and spill files for private pages and old versions.
//! - [`spill`]: spill files, `spill/1` (wiki: CrossDB-Storage-Format, "Spill files (DB 14)").
//! - [`golden`]: the examples behind `spill/1`'s golden files.
#![forbid(unsafe_code)]

mod error;
pub mod golden;
pub mod pool;
pub mod prefetch;
pub mod spill;
mod stats;

pub use crossdb_rt::ReactorChoice;
pub use error::BufferError;
pub use pool::{BufferOptions, BufferPool, Key, PageRef, Slot};
pub use prefetch::PrefetchOptions;
pub use stats::PoolStats;
