//! CrossDB storage: access methods (DB 18): the B+tree, the page allocator, the anchor, the Locator and the object
//! directory, over the page cache. ART and LSM are
//! planned (DB 19, DB 20). Layer: storage.
//!
//! - [`pages`]: the page-access hook: [`Pages`] reads, [`PagesMut`] also logs changes; [`Snapshot`] and [`Writer`]
//!   implement them over [`crossdb_recovery::PageCache`].
//! - [`alloc`]: allocating and freeing pages through `ALLOC` bitmap pages (decisions 69 and 70).
//! - [`tree`]: the B+tree: search, insert with splits, delete with merges, replacement and checks.
//! - [`scan`]: forward and backward range scans.
//! - [`bulk`]: sorted bulk load, bottom-up.
//! - [`coaccess`]: co-access trees, sorted by coordinate, with placement and relabeling (decisions 141 to 149).
//! - [`anchor`]: the anchor page `12:1`, created with the database, and object IDs (decisions 76 and 81).
//! - [`trace`]: read traces of sampled transactions, for the co-access tracker (decisions 36 and 153 to 157).
//! - [`locator`]: the Locator, each record's UID to its coordinate (decisions 31 to 34 and 75).
//! - [`uid`]: record UIDs, handed out from blocks of 4,096 (decision 31).
//! - [`directory`]: the object directory, each object ID to its tree (decisions 77 and 79 to 81).
//! - [`adjacency`]: adjacency indexes, `CSR` pages plus a delta B+tree per edge table and direction (decisions 49,
//!   56, 57 and 232 to 234).
//! - [`doc`]: chains of `DOC` pages holding values too large to store inline (decisions 44, 188, 189 and 193).
#![forbid(unsafe_code)]

pub mod adjacency;
pub mod alloc;
pub mod anchor;
pub mod bulk;
pub mod coaccess;
pub mod diff;
pub mod directory;
pub mod doc;
mod error;
pub mod locator;
pub mod pages;
pub mod scan;
pub mod stats;
pub mod trace;
pub mod tree;
pub mod uid;
pub mod usage;
pub mod writes;

pub use adjacency::{Adjacency, Rebuilt};
pub use bulk::{BulkLoader, BulkOptions};
pub use coaccess::{CoAccessTree, Placed, Record};
pub use diff::TreeDiff;
pub use directory::{Object, ObjectDirectory, ObjectKind};
pub use error::AccessError;
pub use locator::Locator;
pub use pages::{Pages, PagesMut, Quiet, QuietMut, Snapshot, Writer};
pub use scan::{Direction, Scan, ScanOptions};
pub use stats::{BtreeStats, IndexStats, Op, TreeOps, index_stats};
pub use trace::{Notes, Trace, TraceSink};
pub use tree::{Btree, Compression, Entry, LeafInfo, Shape, leaf_info, leaf_room, max_entry};
pub use uid::UidBlocks;
pub use usage::{Allocated, allocated, locator_bytes};
pub use writes::{LeafWrites, Write, WriteSink, Writes};
