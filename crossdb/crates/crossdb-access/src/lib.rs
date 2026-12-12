//! CrossDB storage: access methods (DB 18): the B+tree and the page allocator, over the page cache. ART and LSM are
//! planned (DB 19, DB 20). Layer: storage.
//!
//! - [`pages`]: the page-access hook: [`Pages`] reads, [`PagesMut`] also logs changes; [`Snapshot`] and [`Writer`]
//!   implement them over [`crossdb_recovery::PageCache`].
//! - [`alloc`]: allocating and freeing pages through `ALLOC` bitmap pages (decisions 69 and 70).
//! - [`tree`]: the B+tree: search, insert with splits, delete with merges, replacement and checks.
//! - [`scan`]: forward and backward range scans.
//! - [`bulk`]: sorted bulk load, bottom-up.
#![forbid(unsafe_code)]

pub mod alloc;
pub mod bulk;
mod error;
pub mod pages;
pub mod scan;
pub mod tree;

pub use error::AccessError;
pub use pages::{Pages, PagesMut, Snapshot, Writer};
pub use scan::{Direction, Scan, ScanOptions};
pub use tree::{Btree, Entry, Shape, max_entry};
