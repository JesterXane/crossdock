//! The `ROW` page methods of the transactions (DB 28a): formats, inserts, replaces and deletes by page and slot, and
//! reads of a snapshot's pages and rows. Since DB 18 (decision 86) rows live in tables (`crossdb-table`), so these
//! are compiled for this crate's own tests only.

use crossdb_buffer::PageRef;
use crossdb_page::PageId;
use crossdb_page::row::{RECORD_VERSION, RowPage, TUPLE_HEADER_LEN};
use crossdb_recovery::clear_version_flag;
use crossdb_wal::{PageChange, RowOp};

use super::{ReadTxn, WriteTxn};
use crate::error::TxnError;

/// A live tuple of a page: its slot and its bytes, header included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub slot: u32,
    pub tuple: Vec<u8>,
}

impl Row {
    /// The tuple's body: its bytes after the header.
    pub fn body(&self) -> &[u8] {
        &self.tuple[TUPLE_HEADER_LEN..]
    }
}

/// A whole tuple (header included, no flags) holding `body`, for [`WriteTxn::insert`] and [`WriteTxn::replace`]
/// (wiki: CrossDB-Storage-Format, `ROW` pages).
pub(crate) fn tuple(body: &[u8]) -> Vec<u8> {
    let mut t = vec![0u8; TUPLE_HEADER_LEN + body.len()];
    t[2] = RECORD_VERSION;
    t[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
    t[TUPLE_HEADER_LEN..].copy_from_slice(body);
    t
}

/// The live tuples of a page, with the has-older-versions flag cleared: it is the version store's hint, not data.
fn rows_of(bytes: Option<PageRef>) -> Vec<Row> {
    let Some(bytes) = bytes else {
        return Vec::new();
    };
    let p = RowPage::trusted(&bytes[..]);
    (0..p.slot_count())
        .filter_map(|n| {
            p.tuple_bytes(n).map(|t| Row {
                slot: n,
                tuple: clear_version_flag(t),
            })
        })
        .collect()
}

impl ReadTxn<'_> {
    /// Page `id` as of the snapshot (page LSN included, not sealed); `None` when it did not exist. Where newer
    /// commits changed rows of the page, it is rebuilt from the row versions (DB 28 decision 14), so prefer
    /// [`ReadTxn::rows`] and [`ReadTxn::row`].
    pub(crate) fn page(&self, id: PageId) -> Result<Option<PageRef>, TxnError> {
        self.check()?;
        Ok(self.engine.cache.page_at(self.seq, id)?)
    }

    /// The live tuples of page `id` as of the snapshot, in slot order; empty when it did not exist.
    pub(crate) fn rows(&self, id: PageId) -> Result<Vec<Row>, TxnError> {
        self.check()?;
        Ok(self
            .engine
            .cache
            .rows_at(self.seq, id)?
            .into_iter()
            .map(|(slot, tuple)| Row { slot, tuple })
            .collect())
    }

    /// The live tuple in slot `slot` of page `id` as of the snapshot (header included, flags clear); `None` when
    /// the slot held none or the page did not exist.
    pub(crate) fn row(&self, id: PageId, slot: u32) -> Result<Option<Vec<u8>>, TxnError> {
        self.check()?;
        Ok(self.engine.cache.row_at(self.seq, id, slot)?)
    }
}

impl WriteTxn<'_> {
    /// Page `id` as this transaction sees it: with its own changes.
    pub(crate) fn page(&self, id: PageId) -> Result<Option<PageRef>, TxnError> {
        Ok(self.engine.cache.page_for(self.txn, id)?)
    }

    /// The live tuples of page `id` as this transaction sees it, in slot order; empty when it does not exist.
    pub(crate) fn rows(&self, id: PageId) -> Result<Vec<Row>, TxnError> {
        Ok(rows_of(self.page(id)?))
    }

    fn existing(&self, id: PageId) -> Result<PageRef, TxnError> {
        self.page(id)?
            .ok_or_else(|| TxnError::invalid(format!("page {id} does not exist: format it first")))
    }

    fn change(&self, page: PageId, slot: u32, op: RowOp) -> Result<(), TxnError> {
        self.engine.cache.change(
            self.txn,
            PageChange {
                page,
                slot,
                op: op.into(),
            },
        )?;
        Ok(())
    }

    /// Formats page `id` as an empty `ROW` page. Refused when it already exists (decision 17), so a rollback is
    /// always exact.
    pub(crate) fn format(&mut self, id: PageId) -> Result<(), TxnError> {
        if self.page(id)?.is_some() {
            return Err(TxnError::invalid(format!("page {id} already exists")));
        }
        self.change(id, 0, RowOp::Format)
    }

    /// Inserts `tuple` (header included; see [`tuple`]) into page `id`: into its lowest dead slot, else a new one.
    /// Returns the slot.
    pub(crate) fn insert(&mut self, id: PageId, tuple: &[u8]) -> Result<u32, TxnError> {
        let bytes = self.existing(id)?;
        let p = RowPage::trusted(&bytes[..]);
        let count = p.slot_count();
        let slot = (0..count).find(|&n| p.get(n).is_none()).unwrap_or(count);
        self.change(
            id,
            slot,
            RowOp::Insert {
                new: clear_version_flag(tuple),
            },
        )?;
        Ok(slot)
    }

    fn live(&self, id: PageId, slot: u32) -> Result<Vec<u8>, TxnError> {
        let bytes = self.existing(id)?;
        RowPage::trusted(&bytes[..])
            .tuple_bytes(slot)
            .map(clear_version_flag)
            .ok_or_else(|| TxnError::invalid(format!("page {id} has no live tuple in slot {slot}")))
    }

    /// Replaces the live tuple in slot `slot` of page `id` with `tuple` (header included).
    pub(crate) fn replace(&mut self, id: PageId, slot: u32, tuple: &[u8]) -> Result<(), TxnError> {
        let old = self.live(id, slot)?;
        self.change(
            id,
            slot,
            RowOp::Replace {
                old,
                new: clear_version_flag(tuple),
            },
        )
    }

    /// Deletes the live tuple in slot `slot` of page `id`.
    pub(crate) fn delete(&mut self, id: PageId, slot: u32) -> Result<(), TxnError> {
        let old = self.live(id, slot)?;
        self.change(id, slot, RowOp::Delete { old })
    }
}
