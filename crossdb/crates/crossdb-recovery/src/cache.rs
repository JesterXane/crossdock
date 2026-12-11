//! [`PageCache`]: a small page cache and transaction table, the stand-in for DB 14's buffer manager (DB 17 decision
//! 3). Every logged change goes through it: under one lock it appends the record, applies the change to the page in
//! memory, marks the page dirty with the record's batch LSN, and updates the transaction table. A checkpoint's
//! [`CheckpointSource::capture`] takes the same lock, so it sees each change either whole or not at all.
//!
//! **Committed page versions (DB 28a decisions 4 and 13).** Each page keeps its committed versions, oldest first,
//! each tagged with the commit sequence number that published it. One transaction at a time may be the **writer**
//! ([`PageCache::begin_private`]): its changes go to private copies of the pages (no-steal), which only it sees, and
//! its commit publishes them all at once as the versions of a new sequence number. A reader pins a sequence number
//! ([`PageCache::pin`]) and sees, for each page, the newest version at or below it, so it never sees a partial
//! write. A version is dropped once no pin can see it.
//!
//! Without a writer, a change is applied in place to the current version (DB 17's behaviour, which recovery uses
//! while nothing else runs). While a writer is registered, a change by any other transaction is refused.
//!
//! [`PageCache::flush`] writes only committed versions, through the page store, which keeps the WAL rule. A
//! checkpoint lists the private pages too, with the batch LSN of the writer's first change to them (decision 15), so
//! that redo replays the writer's records before undo removes them. The cache never evicts; DB 14 replaces it.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use crossdb_page::row::RowPage;
use crossdb_page::{ActiveTxn, Capture, CheckpointSource, PageError, PageId, PageStore};
use crossdb_wal::{Appended, Durability, PageChange, RecordBody, Wal};

use crate::apply::{apply, page_lsn, set_lsn};
use crate::error::RecoveryError;
use crate::recover::Undone;

struct Frame {
    /// The committed versions, oldest first: the commit sequence number that published each, and its bytes (empty
    /// for a page that does not exist). Never empty; the last is the current version. Not sealed: [`PageCache::flush`]
    /// seals a copy.
    versions: Vec<(u64, Arc<Vec<u8>>)>,
    /// The batch LSN of the first committed change since the page was last written; `None` when it is clean.
    rec_lsn: Option<u64>,
}

impl Frame {
    fn current(&self) -> &Arc<Vec<u8>> {
        &self.versions.last().expect("a frame has a version").1
    }

    /// The version a pin at commit sequence number `seq` sees: the newest at or below it.
    fn at(&self, seq: u64) -> &Arc<Vec<u8>> {
        &self
            .versions
            .iter()
            .rev()
            .find(|(s, _)| *s <= seq)
            .or(self.versions.first())
            .expect("a frame has a version")
            .1
    }
}

/// A private copy of a page that the writer changed.
struct Private {
    bytes: Vec<u8>,
    /// The batch LSN of the writer's first change to the page.
    rec_lsn: u64,
}

/// The one transaction whose changes go to private copies.
struct Writer {
    txn: u64,
    pages: BTreeMap<PageId, Private>,
}

struct Inner {
    pages: BTreeMap<PageId, Frame>,
    txns: BTreeMap<u64, ActiveTxn>,
    /// The commit sequence number of the latest published commit.
    seq: u64,
    /// The pinned sequence numbers, with how many pins each has.
    pins: BTreeMap<u64, usize>,
    /// The pages that hold more than one version.
    multi: BTreeSet<PageId>,
    writer: Option<Writer>,
}

impl Inner {
    /// Drops every version that no pin can see: per page, those older than the newest version at or below the oldest
    /// pin (or the current sequence number when nothing is pinned).
    fn collect(&mut self) {
        let oldest = self.pins.keys().next().copied().unwrap_or(self.seq);
        let mut single = Vec::new();
        for id in &self.multi {
            let f = self.pages.get_mut(id).expect("a page in multi is cached");
            let keep = f
                .versions
                .iter()
                .rposition(|(s, _)| *s <= oldest)
                .unwrap_or(0);
            f.versions.drain(..keep);
            if f.versions.len() == 1 {
                single.push(*id);
            }
        }
        for id in single {
            self.multi.remove(&id);
        }
    }

    fn publish(&mut self, seq: u64, id: PageId, p: Private) {
        let f = self.pages.get_mut(&id).expect("a private page is cached");
        f.versions.push((seq, Arc::new(p.bytes)));
        f.rec_lsn = Some(f.rec_lsn.map_or(p.rec_lsn, |r| r.min(p.rec_lsn)));
        self.multi.insert(id);
    }

    fn is_writer(&self, txn: u64) -> bool {
        self.writer.as_ref().is_some_and(|w| w.txn == txn)
    }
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
                seq: 0,
                pins: BTreeMap::new(),
                multi: BTreeSet::new(),
                writer: None,
            }),
        }
    }

    pub fn store(&self) -> &Arc<PageStore> {
        &self.store
    }

    pub fn wal(&self) -> &Arc<Wal> {
        &self.wal
    }

    /// Loads page `id` into the cache if it is not there: from the store, or empty when it was never written. A page
    /// is loaded only before its first change in this cache, so what the store holds is its current committed
    /// version, and what every pin sees.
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
                    versions: vec![(0, Arc::new(bytes))],
                    rec_lsn: None,
                }))
            }
        }
    }

    fn some(bytes: &[u8]) -> Option<Vec<u8>> {
        (!bytes.is_empty()).then(|| bytes.to_vec())
    }

    /// Page `id`'s current committed version (its page LSN included, not sealed); `None` when it does not exist.
    pub fn page(&self, id: PageId) -> Result<Option<Vec<u8>>, RecoveryError> {
        let mut inner = lock(&self.inner);
        let f = self.load(&mut inner, id)?;
        Ok(Self::some(f.current()))
    }

    /// Page `id` as transaction `txn` sees it: its private copy when `txn` is the writer and changed the page, else
    /// the current committed version.
    pub fn page_for(&self, txn: u64, id: PageId) -> Result<Option<Vec<u8>>, RecoveryError> {
        let mut inner = lock(&self.inner);
        if let Some(p) = inner
            .writer
            .as_ref()
            .filter(|w| w.txn == txn)
            .and_then(|w| w.pages.get(&id))
        {
            return Ok(Self::some(&p.bytes));
        }
        let f = self.load(&mut inner, id)?;
        Ok(Self::some(f.current()))
    }

    /// Pins the latest published commit and returns its sequence number: [`PageCache::page_at`] with it sees that
    /// commit and none after it until [`PageCache::unpin`].
    pub fn pin(&self) -> u64 {
        let mut inner = lock(&self.inner);
        let seq = inner.seq;
        *inner.pins.entry(seq).or_default() += 1;
        seq
    }

    /// Releases one pin of sequence number `seq` and drops the versions nothing can see any more.
    pub fn unpin(&self, seq: u64) {
        let mut inner = lock(&self.inner);
        if let Entry::Occupied(mut e) = inner.pins.entry(seq) {
            *e.get_mut() -= 1;
            if *e.get() == 0 {
                e.remove();
            }
        }
        inner.collect();
    }

    /// Page `id` as of pinned sequence number `seq`; `None` when it did not exist then.
    pub fn page_at(&self, seq: u64, id: PageId) -> Result<Option<Vec<u8>>, RecoveryError> {
        let mut inner = lock(&self.inner);
        if !inner.pins.contains_key(&seq) {
            return Err(RecoveryError::invalid(format!(
                "commit sequence number {seq} is not pinned"
            )));
        }
        let f = self.load(&mut inner, id)?;
        Ok(Self::some(f.at(seq)))
    }

    /// The sequence number of the latest published commit.
    pub fn seq(&self) -> u64 {
        lock(&self.inner).seq
    }

    /// How many versions page `id` holds in memory (0 when it is not cached).
    pub fn versions(&self, id: PageId) -> usize {
        lock(&self.inner)
            .pages
            .get(&id)
            .map_or(0, |f| f.versions.len())
    }

    /// Makes `txn` (at least 1) the writer: from now on its changes go to private copies until it commits or ends.
    /// Refused while another writer is registered.
    pub fn begin_private(&self, txn: u64) -> Result<(), RecoveryError> {
        if txn == 0 {
            return Err(RecoveryError::invalid(
                "transaction ID 0: transaction IDs start at 1",
            ));
        }
        let mut inner = lock(&self.inner);
        if let Some(w) = &inner.writer {
            return Err(RecoveryError::invalid(format!(
                "transaction {} is already the writer",
                w.txn
            )));
        }
        if inner.txns.contains_key(&txn) {
            return Err(RecoveryError::invalid(format!(
                "transaction {txn} is already active"
            )));
        }
        inner.writer = Some(Writer {
            txn,
            pages: BTreeMap::new(),
        });
        Ok(())
    }

    /// Ends writer `txn` that logged nothing: there is nothing to commit or roll back. Refused once it has logged a
    /// change.
    pub fn end_private(&self, txn: u64) -> Result<(), RecoveryError> {
        let mut inner = lock(&self.inner);
        if !inner.is_writer(txn) {
            return Err(RecoveryError::invalid(format!(
                "transaction {txn} is not the writer"
            )));
        }
        if inner.txns.contains_key(&txn) {
            return Err(RecoveryError::invalid(format!(
                "transaction {txn} has logged changes: commit or roll it back"
            )));
        }
        inner.writer = None;
        Ok(())
    }

    /// Whether transaction `txn` has logged a change and not yet ended.
    pub fn is_active(&self, txn: u64) -> bool {
        lock(&self.inner).txns.contains_key(&txn)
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

    /// Applies `change` to a copy of its page (the writer's private copy, or the current version), then appends
    /// `body` and keeps the copy with the record's LSN: privately for the writer, else in place, dirty from the
    /// record's batch.
    fn logged(
        &self,
        inner: &mut Inner,
        txn: u64,
        prev: u64,
        body: RecordBody,
        change: &PageChange,
    ) -> Result<Appended, RecoveryError> {
        let private = inner.is_writer(txn);
        if let (false, Some(w)) = (private, &inner.writer) {
            return Err(RecoveryError::invalid(format!(
                "transaction {txn} cannot change pages while transaction {} is the writer",
                w.txn
            )));
        }
        let current = Arc::clone(self.load(inner, change.page)?.current());
        let mut bytes = match inner
            .writer
            .as_ref()
            .and_then(|w| w.pages.get(&change.page))
        {
            Some(p) if private => p.bytes.clone(),
            _ => current.to_vec(),
        };
        apply(change.page, &mut bytes, change).map_err(|reason| {
            RecoveryError::invalid(format!(
                "the change does not apply to page {}: {reason}",
                change.page
            ))
        })?;
        let a = self.wal.append(txn, prev, &body)?;
        set_lsn(&mut bytes, a.lsn);
        if private {
            let w = inner.writer.as_mut().expect("checked above");
            match w.pages.entry(change.page) {
                Entry::Occupied(mut e) => e.get_mut().bytes = bytes,
                Entry::Vacant(e) => {
                    e.insert(Private {
                        bytes,
                        rec_lsn: a.batch,
                    });
                }
            }
        } else {
            let f = inner.pages.get_mut(&change.page).expect("loaded above");
            f.versions.last_mut().expect("a frame has a version").1 = Arc::new(bytes);
            f.rec_lsn.get_or_insert(a.batch);
        }
        Ok(a)
    }

    /// Commits transaction `txn`: appends its commit record and, for [`Durability::Durable`], waits until it is
    /// flushed. Returns the commit record's LSN. A transaction that changed nothing has nothing to commit.
    ///
    /// When `txn` is the writer, its private pages are published under the same lock as the commit record, as the
    /// versions of a new commit sequence number: a reader that pins after this call sees all of them, one that pinned
    /// before sees none (DB 28a decision 11: readers see the commit before a durable commit's flush returns).
    pub fn commit(&self, txn: u64, durability: Durability) -> Result<u64, RecoveryError> {
        self.commit_pages(txn, durability).map(|(lsn, _)| lsn)
    }

    /// [`PageCache::commit`], also returning how many private pages were published.
    pub fn commit_pages(
        &self,
        txn: u64,
        durability: Durability,
    ) -> Result<(u64, usize), RecoveryError> {
        let (lsn, pages) = {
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
            let mut pages = 0;
            if inner.is_writer(txn) {
                let w = inner.writer.take().expect("checked above");
                inner.seq += 1;
                let seq = inner.seq;
                pages = w.pages.len();
                for (id, p) in w.pages {
                    inner.publish(seq, id, p);
                }
                inner.collect();
            }
            (lsn, pages)
        };
        if durability == Durability::Durable {
            self.wal.flush_past(lsn)?;
        }
        Ok((lsn, pages))
    }

    /// Rolls back transaction `txn` from its undo-next LSN (decision 9): a CLR per change undone, then its abort
    /// record. For the writer, the CLRs go to its private copies, which are then dropped.
    pub fn rollback(&self, txn: u64) -> Result<Undone, RecoveryError> {
        let Some(t) = lock(&self.inner).txns.get(&txn).copied() else {
            return Err(RecoveryError::invalid(format!(
                "transaction {txn} is not active"
            )));
        };
        crate::rollback(&self.wal, self, txn, t.undo_next)
    }

    /// The active transactions, by ID.
    pub fn active(&self) -> Vec<ActiveTxn> {
        lock(&self.inner).txns.values().copied().collect()
    }

    /// Writes every dirty page's current committed version through the page store (sealed, the WAL rule kept) and
    /// marks them clean. The writer's private copies are never written (no-steal). Returns how many were written.
    pub fn flush(&self) -> Result<usize, RecoveryError> {
        let mut inner = lock(&self.inner);
        let mut sealed = Vec::new();
        for (id, f) in &inner.pages {
            if f.rec_lsn.is_some() && !f.current().is_empty() {
                let mut b = f.current().to_vec();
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
    /// does not exist has page LSN 0 and must start with its format record. Returns whether it was applied. Recovery
    /// runs before any writer or reader, so it changes the current version in place.
    pub(crate) fn redo(
        &self,
        lsn: u64,
        batch: u64,
        change: &PageChange,
    ) -> Result<bool, RecoveryError> {
        let mut inner = lock(&self.inner);
        let f = self.load(&mut inner, change.page)?;
        let current = f.current();
        if current.is_empty() && !matches!(change.op, crossdb_wal::RowOp::Format) {
            return Err(RecoveryError::LogGap {
                lsn,
                reason: format!(
                    "page {} does not exist and no format record for it is in the redo range",
                    change.page
                ),
            });
        }
        if page_lsn(current) >= lsn {
            return Ok(false);
        }
        let mut bytes = current.to_vec();
        apply(change.page, &mut bytes, change).map_err(|reason| RecoveryError::Apply {
            lsn,
            page: change.page,
            reason,
        })?;
        set_lsn(&mut bytes, lsn);
        f.versions.last_mut().expect("a frame has a version").1 = Arc::new(bytes);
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

    /// Appends transaction `txn`'s abort record and ends it. For the writer, its private copies are dropped, except
    /// the pages it formatted that did not exist before: undoing a format logs no CLR (decision 9), so recovery would
    /// leave them as empty pages, and they are published as such (DB 28a decision 17).
    pub(crate) fn abort(&self, txn: u64) -> Result<u64, RecoveryError> {
        let mut inner = lock(&self.inner);
        let Some(t) = inner.txns.get(&txn).copied() else {
            return Err(RecoveryError::invalid(format!(
                "transaction {txn} is not active"
            )));
        };
        let lsn = self.wal.append(txn, t.last_lsn, &RecordBody::Abort)?.lsn;
        inner.txns.remove(&txn);
        if inner.is_writer(txn) {
            let w = inner.writer.take().expect("checked above");
            let created: Vec<_> = w
                .pages
                .into_iter()
                .filter(|(id, _)| inner.pages[id].current().is_empty())
                .collect();
            if !created.is_empty() {
                inner.seq += 1;
                let seq = inner.seq;
                for (id, p) in created {
                    inner.publish(seq, id, p);
                }
                inner.collect();
            }
        }
        Ok(lsn)
    }
}

impl CheckpointSource for PageCache {
    /// The active transactions and the dirty pages: committed pages not yet written, and the writer's private pages,
    /// each with the lower of its recovery LSNs (DB 28a decision 15).
    fn capture(&self) -> Capture {
        let inner = lock(&self.inner);
        let mut pages: BTreeMap<PageId, u64> = inner
            .pages
            .iter()
            .filter_map(|(id, f)| f.rec_lsn.map(|r| (*id, r)))
            .collect();
        if let Some(w) = &inner.writer {
            for (id, p) in &w.pages {
                let r = pages.entry(*id).or_insert(p.rec_lsn);
                *r = (*r).min(p.rec_lsn);
            }
        }
        Capture {
            txns: inner.txns.values().copied().collect(),
            pages: pages.into_iter().collect(),
        }
    }
}
