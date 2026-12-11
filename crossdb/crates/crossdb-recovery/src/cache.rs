//! [`PageCache`]: a small page cache and transaction table, the stand-in for DB 14's buffer manager (DB 17 decision
//! 3). Every logged change goes through it: under one lock it appends the record, applies the change to the page in
//! memory, marks the page dirty with the record's batch LSN, and updates the transaction table. A checkpoint's
//! [`CheckpointSource::capture`] takes the same lock, so it sees each change either whole or not at all.
//!
//! The cache keeps every page it has read or changed in memory until [`PageCache::flush`] writes the dirty ones
//! through the page store, which keeps the WAL rule. It never evicts; DB 14 replaces it.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::{Arc, Mutex, MutexGuard};

use crossdb_page::row::RowPage;
use crossdb_page::{ActiveTxn, Capture, CheckpointSource, PageError, PageId, PageStore};
use crossdb_wal::{Appended, Durability, PageChange, RecordBody, Wal};

use crate::apply::{apply, page_lsn, set_lsn};
use crate::error::RecoveryError;

struct Frame {
    /// The page's bytes, empty for a page that does not exist yet. Not sealed: [`PageCache::flush`] seals a copy.
    bytes: Vec<u8>,
    /// The batch LSN of the first change since the page was last written; `None` when it is clean.
    rec_lsn: Option<u64>,
}

struct Inner {
    pages: BTreeMap<PageId, Frame>,
    txns: BTreeMap<u64, ActiveTxn>,
}

/// The pages of one data directory in memory, and the active transactions.
pub struct PageCache {
    store: Arc<PageStore>,
    wal: Arc<Wal>,
    inner: Mutex<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl PageCache {
    /// A cache over `store`, logging to `wal`. `store` should be opened with `wal` as its log, so writes keep the WAL
    /// rule.
    pub fn new(store: Arc<PageStore>, wal: Arc<Wal>) -> PageCache {
        PageCache {
            store,
            wal,
            inner: Mutex::new(Inner {
                pages: BTreeMap::new(),
                txns: BTreeMap::new(),
            }),
        }
    }

    pub fn store(&self) -> &Arc<PageStore> {
        &self.store
    }

    pub fn wal(&self) -> &Arc<Wal> {
        &self.wal
    }

    /// Loads page `id` into the cache if it is not there: from the store, or empty when it was never written.
    fn load<'a>(&self, inner: &'a mut Inner, id: PageId) -> Result<&'a mut Frame, RecoveryError> {
        match inner.pages.entry(id) {
            Entry::Occupied(e) => Ok(e.into_mut()),
            Entry::Vacant(e) => {
                let bytes = match self.store.read(id) {
                    Ok(b) => {
                        RowPage::open(&b[..], id, 0)?;
                        b
                    }
                    Err(PageError::NeverWritten { .. }) => Vec::new(),
                    Err(err) => return Err(err.into()),
                };
                Ok(e.insert(Frame {
                    bytes,
                    rec_lsn: None,
                }))
            }
        }
    }

    /// Page `id` as in memory (its page LSN included, not sealed); `None` when it does not exist.
    pub fn page(&self, id: PageId) -> Result<Option<Vec<u8>>, RecoveryError> {
        let mut inner = lock(&self.inner);
        let f = self.load(&mut inner, id)?;
        Ok((!f.bytes.is_empty()).then(|| f.bytes.clone()))
    }

    /// Logs and applies change `change` for transaction `txn` (at least 1). The change is checked against the page
    /// first; if it does not apply, nothing is logged. Returns the record's LSN and batch LSN.
    pub fn change(&self, txn: u64, change: PageChange) -> Result<Appended, RecoveryError> {
        if txn == 0 {
            return Err(RecoveryError::invalid(
                "transaction ID 0: transaction IDs start at 1",
            ));
        }
        let mut inner = lock(&self.inner);
        let prev = inner.txns.get(&txn).map_or(0, |t| t.last_lsn);
        let a = self.logged(
            &mut inner,
            txn,
            prev,
            RecordBody::Change(change.clone()),
            &change,
        )?;
        let t = inner.txns.entry(txn).or_insert(ActiveTxn {
            txn,
            first_lsn: a.lsn,
            last_lsn: a.lsn,
            undo_next: a.lsn,
        });
        t.last_lsn = a.lsn;
        t.undo_next = a.lsn;
        Ok(a)
    }

    /// Applies `change` to a copy of its page, then appends `body` and keeps the copy, with the record's LSN, dirty
    /// from the record's batch.
    fn logged(
        &self,
        inner: &mut Inner,
        txn: u64,
        prev: u64,
        body: RecordBody,
        change: &PageChange,
    ) -> Result<Appended, RecoveryError> {
        let f = self.load(inner, change.page)?;
        let mut bytes = f.bytes.clone();
        apply(change.page, &mut bytes, change).map_err(|reason| {
            RecoveryError::invalid(format!(
                "the change does not apply to page {}: {reason}",
                change.page
            ))
        })?;
        let a = self.wal.append(txn, prev, &body)?;
        set_lsn(&mut bytes, a.lsn);
        f.bytes = bytes;
        f.rec_lsn.get_or_insert(a.batch);
        Ok(a)
    }

    /// Commits transaction `txn`: appends its commit record and, for [`Durability::Durable`], waits until it is
    /// flushed. Returns the commit record's LSN. A transaction that changed nothing has nothing to commit.
    pub fn commit(&self, txn: u64, durability: Durability) -> Result<u64, RecoveryError> {
        let lsn = {
            let mut inner = lock(&self.inner);
            let Some(t) = inner.txns.get(&txn).copied() else {
                return Err(RecoveryError::invalid(format!(
                    "transaction {txn} is not active"
                )));
            };
            // The commit record and the table change happen under the lock, so no checkpoint lists a transaction
            // whose commit record is before its begin LSN.
            let lsn = self.wal.append(txn, t.last_lsn, &RecordBody::Commit)?.lsn;
            inner.txns.remove(&txn);
            lsn
        };
        if durability == Durability::Durable {
            self.wal.flush_past(lsn)?;
        }
        Ok(lsn)
    }

    /// Rolls back transaction `txn` from its undo-next LSN (decision 9). Returns the abort record's LSN.
    pub fn rollback(&self, txn: u64) -> Result<u64, RecoveryError> {
        let Some(t) = lock(&self.inner).txns.get(&txn).copied() else {
            return Err(RecoveryError::invalid(format!(
                "transaction {txn} is not active"
            )));
        };
        Ok(crate::rollback(&self.wal, self, txn, t.undo_next)?.abort_lsn)
    }

    /// The active transactions, by ID.
    pub fn active(&self) -> Vec<ActiveTxn> {
        lock(&self.inner).txns.values().copied().collect()
    }

    /// Writes every dirty page through the page store (sealed, the WAL rule kept) and marks them clean. Returns how
    /// many were written.
    pub fn flush(&self) -> Result<usize, RecoveryError> {
        let mut inner = lock(&self.inner);
        let mut sealed = Vec::new();
        for (id, f) in &inner.pages {
            if f.rec_lsn.is_some() && !f.bytes.is_empty() {
                let mut b = f.bytes.clone();
                RowPage::trusted(&mut b[..]).seal();
                sealed.push((*id, b));
            }
        }
        let pages: Vec<&[u8]> = sealed.iter().map(|(_, b)| &b[..]).collect();
        self.store.write(&pages)?;
        for (id, _) in &sealed {
            if let Some(f) = inner.pages.get_mut(id) {
                f.rec_lsn = None;
            }
        }
        Ok(sealed.len())
    }

    // Recovery's entry points.

    /// Puts the transactions analysis found active into the table, so the undo pass and checkpoints see them.
    pub(crate) fn restore(&self, txns: impl IntoIterator<Item = ActiveTxn>) {
        let mut inner = lock(&self.inner);
        for t in txns {
            inner.txns.insert(t.txn, t);
        }
    }

    /// Redoes the change of the record at `lsn` (in batch `batch`) if the page is older (decision 8): a page that
    /// does not exist has page LSN 0 and must start with its format record. Returns whether it was applied.
    pub(crate) fn redo(
        &self,
        lsn: u64,
        batch: u64,
        change: &PageChange,
    ) -> Result<bool, RecoveryError> {
        let mut inner = lock(&self.inner);
        let f = self.load(&mut inner, change.page)?;
        if f.bytes.is_empty() && !matches!(change.op, crossdb_wal::RowOp::Format) {
            return Err(RecoveryError::LogGap {
                lsn,
                reason: format!(
                    "page {} does not exist and no format record for it is in the redo range",
                    change.page
                ),
            });
        }
        if page_lsn(&f.bytes) >= lsn {
            return Ok(false);
        }
        apply(change.page, &mut f.bytes, change).map_err(|reason| RecoveryError::Apply {
            lsn,
            page: change.page,
            reason,
        })?;
        set_lsn(&mut f.bytes, lsn);
        f.rec_lsn.get_or_insert(batch);
        Ok(true)
    }

    /// Logs a CLR for transaction `txn` that applies `change` (the inverse of the change being undone), with
    /// undo-next LSN `undo_next`.
    pub(crate) fn compensate(
        &self,
        txn: u64,
        change: PageChange,
        undo_next: u64,
    ) -> Result<u64, RecoveryError> {
        let mut inner = lock(&self.inner);
        let Some(t) = inner.txns.get(&txn).copied() else {
            return Err(RecoveryError::invalid(format!(
                "transaction {txn} is not active"
            )));
        };
        let body = RecordBody::Clr {
            undo_next,
            change: change.clone(),
        };
        let a = self
            .logged(&mut inner, txn, t.last_lsn, body, &change)
            .map_err(|e| match e {
                RecoveryError::InvalidArgument { what } => RecoveryError::Apply {
                    lsn: t.undo_next,
                    page: change.page,
                    reason: what,
                },
                e => e,
            })?;
        let t = inner.txns.get_mut(&txn).expect("checked above");
        t.last_lsn = a.lsn;
        t.undo_next = undo_next;
        Ok(a.lsn)
    }

    /// Notes that undo skipped a record with nothing to compensate (a format record): the undo-next LSN moves on.
    pub(crate) fn skip(&self, txn: u64, undo_next: u64) {
        if let Some(t) = lock(&self.inner).txns.get_mut(&txn) {
            t.undo_next = undo_next;
        }
    }

    /// Appends transaction `txn`'s abort record and ends it.
    pub(crate) fn abort(&self, txn: u64) -> Result<u64, RecoveryError> {
        let mut inner = lock(&self.inner);
        let Some(t) = inner.txns.get(&txn).copied() else {
            return Err(RecoveryError::invalid(format!(
                "transaction {txn} is not active"
            )));
        };
        let lsn = self.wal.append(txn, t.last_lsn, &RecordBody::Abort)?.lsn;
        inner.txns.remove(&txn);
        Ok(lsn)
    }
}

impl CheckpointSource for PageCache {
    fn capture(&self) -> Capture {
        let inner = lock(&self.inner);
        Capture {
            txns: inner.txns.values().copied().collect(),
            pages: inner
                .pages
                .iter()
                .filter_map(|(id, f)| f.rec_lsn.map(|r| (*id, r)))
                .collect(),
        }
    }
}
