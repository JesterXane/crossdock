//! CrossDB storage: pages (DB 13, JAM-740). Specified on the wiki page CrossDB-Storage-Format, section
//! "Pages (DB 13)" (rule 14).
//!
//! - [`header`]: page IDs, size classes and the 72-byte header every page starts with.
//! - [`row`]: the slotted `ROW` page (`page-row/1`).
//! - [`btree`]: the B+tree node page (`page-btree/1`, DB 18).
//! - [`alloc`]: the page allocation bitmap (`page-alloc/1`, DB 18).
//! - [`locator`]: the UID-to-coordinate map's pages (`page-locator/1`, DB 18).
//! - [`anchor`]: the database's fixed starting page (`page-anchor/1`, DB 18).
//! - [`doc`]: the overflow pages of large documents (`page-doc/1`, DB 18).
//! - [`csr`]: a property graph's adjacency index (`page-csr/1`, DB 18).
//! - [`data_file`]: `crossdb.data.<n>`, the pages of one size class (`data-file/1`).
//! - [`doublewrite`]: `crossdb.dwb`, the ring of page images that repairs a torn page (`doublewrite/1`).
//! - [`store`]: [`PageStore`], which writes pages through the doublewrite file and repairs torn pages on open.
//! - [`log`]: [`LogFlush`], the write-ahead log as the page store sees it, to keep the WAL rule (DB 16).
//! - [`checkpoint`]: [`CheckpointSource`], the active transactions and dirty pages a checkpoint writes (DB 17).
//! - [`golden`]: the examples behind the golden files.
#![forbid(unsafe_code)]

pub mod alloc;
pub mod anchor;
pub mod btree;
pub mod checkpoint;
pub mod csr;
pub mod data_file;
pub mod doc;
pub mod doublewrite;
mod error;
pub mod golden;
pub mod header;
pub mod locator;
pub mod log;
pub mod row;
pub mod store;

/// Checks every rule of page `expected`'s format, whatever its type (`ROW`, `BTREE`, `LOCATOR`, `ALLOC` or `ANCHOR`), read from byte `base` of its
/// file (wiki: CrossDB-Storage-Format, "Reading a page"). Returns its header.
pub fn check_page(bytes: &[u8], expected: PageId, base: u64) -> Result<PageHeader, PageError> {
    let header = header::read_header(bytes, expected, base)?;
    match header.page_type {
        PageType::Row => RowPage::open(bytes, expected, base).map(|_| header),
        PageType::Btree => BtreePage::open(bytes, expected, base).map(|_| header),
        PageType::Alloc => AllocPage::open(bytes, expected, base).map(|_| header),
        PageType::Locator => LocatorPage::open(bytes, expected, base).map(|_| header),
        PageType::Anchor => AnchorPage::open(bytes, expected, base).map(|_| header),
        PageType::Doc => DocPage::open(bytes, expected, base).map(|_| header),
        PageType::Csr => CsrPage::open(bytes, expected, base).map(|_| header),
        // `read_header` refuses every type this binary cannot read.
        other => unreachable!("an unreadable page type {other:?}"),
    }
}

pub use alloc::{AllocError, AllocPage};
pub use anchor::{AnchorError, AnchorField, AnchorPage};
pub use btree::{BtreePage, LeafKind, NodeError, NodeKind, NodeSpec};
pub use checkpoint::{ActiveTxn, Capture, CheckpointSource};
pub use csr::{CsrHead, CsrPage, Direction, Neighbour};
pub use doc::{DocFields, DocPage};
pub use error::PageError;
pub use header::{PageHeader, PageId, PageType};
pub use locator::{LocatorError, LocatorPage};
pub use log::LogFlush;
pub use row::{PutError, RowPage};
pub use store::{PageStore, Recovery};
