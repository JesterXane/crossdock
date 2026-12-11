//! [`PageCache`]: the committed page versions, the one writer's private pages and the transaction table, over DB 14's
//! buffer pool (DB 14 decision 2). The pool holds every page's bytes under the byte budget; the cache holds what
//! names them. Every logged change goes through the cache: under one lock it appends the record, applies the change to
//! the page in the pool, marks the page dirty with the record's batch LSN, and updates the transaction table. A
//! checkpoint's [`CheckpointSource::capture`] takes the same lock, so it sees each change either whole or not at all.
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
//! Reads take the cache's lock only to name the version they need, then read it from the pool with the lock
//! released, so a read that misses does not hold up the others (DB 14 decision 9). The pool writes back only
//! committed current versions, through the page store, which keeps the WAL rule; it spills private pages and old
//! versions. A checkpoint lists the private pages too, with the batch LSN of the writer's first change to them (DB 28a
//! decision 15), so that redo replays the writer's records before undo removes them.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use crossdb_buffer::{BufferPool, Key, PageRef};
use crossdb_page::{ActiveTxn, Capture, CheckpointSource, PageId, PageStore};
use crossdb_wal::{Appended, Durability, PageChange, RecordBody, Wal};

use crate::apply::{apply, page_lsn, set_lsn};
use crate::error::RecoveryError;
use crate::recover::Undone;

/// The one transaction whose changes go to private copies: the pages it changed, each with the batch LSN of its
/// first change to it. The bytes are in the pool, as [`Key::private`].
struct Writer {
    txn: u64,
    pages: BTreeMap<PageId, u64>,
}

struct Inner {
    /// Each known page's committed versions in the pool, oldest first, by the sequence number that published them.
    /// Never empty; the last is the current version.
    versions: BTreeMap<PageId, Vec<u64>>,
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
    fn is_writer(&self, txn: u64) -> bool {
        self.writer.as_ref().is_some_and(|w| w.txn == txn)
    }

    /// The current version of page `id`, made known to the pool first if the cache has not seen it: then the data
    /// file holds its current version, which every pin sees.
    fn current(&mut self, pool: &BufferPool, id: PageId) -> Key {
        let seq = match self.versions.entry(id) {
            Entry::Occupied(e) => *e.get().last().expect("a page has a version"),
            Entry::Vacant(e) => *e.insert(vec![pool.declare(id)]).last().expect("one"),
        };
        Key::committed(id, seq)
    }

    /// The version of page `id` that a pin at sequence number `seq` sees: the newest at or below it, or the oldest
    /// kept (a page the cache first saw after the pin was taken has not changed since).
    fn at(&mut self, pool: &BufferPool, id: PageId, seq: u64) -> Key {
        self.current(pool, id);
        let vs = &self.versions[&id];
        let v = vs
            .iter()
            .rev()
            .find(|s| **s <= seq)
            .or(vs.first())
            .copied()
            .expect("a page has a version");
        Key::committed(id, v)
    }
}

/// The pages of one data directory, through the buffer pool, and the active transactions.
pub struct PageCache {
    pool: Arc<BufferPool>,
    wal: Arc<Wal>,
    inner: Mutex<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn some(r: PageRef) -> Option<PageRef> {
    (!r.is_empty()).then_some(r)
}

impl PageCache {
    /// A cache over `pool`, logging to `wal`. The pool's page store should be opened with `wal` as its log, so writes
    /// keep the WAL rule.
    pub fn new(pool: Arc<BufferPool>, wal: Arc<Wal>) -> PageCache {
        PageCache {
            pool,
            wal,
            inner: Mutex::new(Inner {
                versions: BTreeMap::new(),
                txns: BTreeMap::new(),
                seq: 0,
                pins: BTreeMap::new(),
                multi: BTreeSet::new(),
                writer: None,
            }),
        }
    }

    pub fn pool(&self) -> &Arc<BufferPool> {
        &self.pool
    }

    pub fn store(&self) -> &Arc<PageStore> {
        self.pool.store()
    }

    pub fn wal(&self) -> &Arc<Wal> {
        &self.wal
    }

    /// Reads the version `name` names, from the pool with the cache's lock released. A version can be dropped
    /// between naming and reading (a commit replaced the current version that no pin needed); then it is named again.
    fn read(
        &self,
        name: impl Fn(&mut Inner) -> Result<Key, RecoveryError>,
    ) -> Result<PageRef, RecoveryError> {
        loop {
            let key = name(&mut lock(&self.inner))?;
            if let Some(r) = self.pool.get(key)? {
                return Ok(r);
            }
        }
    }

    /// The bytes of version `key`, which the cache's lock (held by the caller) keeps from being dropped.
    fn get_locked(&self, key: Key) -> Result<PageRef, RecoveryError> {
        self.pool.get(key)?.ok_or_else(|| {
            RecoveryError::invalid(format!("page {} has no version {:?}", key.page, key.slot))
        })
    }

    /// Page `id`'s current committed version (its page LSN included, not sealed), pinned; `None` when it does not
    /// exist.
    pub fn page(&self, id: PageId) -> Result<Option<PageRef>, RecoveryError> {
        self.read(|inner| Ok(inner.current(&self.pool, id)))
            .map(some)
    }

    /// Page `id` as transaction `txn` sees it: its private copy when `txn` is the writer and changed the page, else
    /// the current committed version.
    pub fn page_for(&self, txn: u64, id: PageId) -> Result<Option<PageRef>, RecoveryError> {
        self.read(|inner| {
            if inner
                .writer
                .as_ref()
                .is_some_and(|w| w.txn == txn && w.pages.contains_key(&id))
            {
                return Ok(Key::private(id, txn));
            }
            Ok(inner.current(&self.pool, id))
        })
        .map(some)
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
        self.collect(&mut inner);
    }

    /// Page `id` as of pinned sequence number `seq`; `None` when it did not exist then.
    pub fn page_at(&self, seq: u64, id: PageId) -> Result<Option<PageRef>, RecoveryError> {
        self.read(|inner| {
            if !inner.pins.contains_key(&seq) {
                return Err(RecoveryError::invalid(format!(
                    "commit sequence number {seq} is not pinned"
                )));
            }
            Ok(inner.at(&self.pool, id, seq))
        })
        .map(some)
    }

    /// The sequence number of the latest published commit.
    pub fn seq(&self) -> u64 {
        lock(&self.inner).seq
    }

    /// How many committed versions of page `id` the cache keeps (0 when it has not seen the page).
    pub fn versions(&self, id: PageId) -> usize {
        lock(&self.inner).versions.get(&id).map_or(0, Vec::len)
    }

    /// Drops every version that no pin can see: per page, those older than the newest version at or below the oldest
    /// pin (or the current sequence number when nothing is pinned).
    fn collect(&self, inner: &mut Inner) {
        let oldest = inner.pins.keys().next().copied().unwrap_or(inner.seq);
        let mut single = Vec::new();
        for id in &inner.multi {
            let vs = inner
                .versions
                .get_mut(id)
                .expect("a page in multi is known");
            let keep = vs.iter().rposition(|s| *s <= oldest).unwrap_or(0);
            for s in vs.drain(..keep) {
                self.pool.remove(Key::committed(*id, s));
            }
            if vs.len() == 1 {
                single.push(*id);
            }
        }
        for id in single {
            inner.multi.remove(&id);
        }
    }

    /// Publishes the writer `txn`'s private copy of `id` as its version `seq`, dirty from `rec_lsn` (or earlier, if
    /// the old current version was dirty). The old current version is kept only if a pin can see it.
    fn publish(
        &self,
        inner: &mut Inner,
        txn: u64,
        seq: u64,
        id: PageId,
        rec_lsn: u64,
    ) -> Result<(), RecoveryError> {
        inner.current(&self.pool, id);
        let old = *inner.versions[&id].last().expect("a page has a version");
        let keep_old = inner.pins.range(old..).next().is_some();
        self.pool.publish(id, txn, seq, rec_lsn, keep_old)?;
        let vs = inner.versions.get_mut(&id).expect("made known above");
        if !keep_old {
            vs.pop();
        }
        vs.push(seq);
        if vs.len() > 1 {
            inner.multi.insert(id);
        }
        Ok(())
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
        let current = inner.current(&self.pool, change.page);
        let has_private = inner
            .writer
            .as_ref()
            .is_some_and(|w| w.pages.contains_key(&change.page));
        let from = if private && has_private {
            Key::private(change.page, txn)
        } else {
            current
        };
        let mut bytes = self.get_locked(from)?.to_vec();
        apply(change.page, &mut bytes, change).map_err(|reason| {
            RecoveryError::invalid(format!(
                "the change does not apply to page {}: {reason}",
                change.page
            ))
        })?;
        let a = self.wal.append(txn, prev, &body)?;
        set_lsn(&mut bytes, a.lsn);
        if private {
            self.pool.set(Key::private(change.page, txn), bytes, None)?;
            let w = inner.writer.as_mut().expect("checked above");
            w.pages.entry(change.page).or_insert(a.batch);
        } else {
            self.pool.set(current, bytes, Some(a.batch))?;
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
                for (id, rec_lsn) in &w.pages {
                    self.publish(&mut inner, txn, seq, *id, *rec_lsn)?;
                }
                self.pool.end_txn(txn, [])?;
                self.collect(&mut inner);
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
        Ok(self.pool.flush()?)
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
        let key = inner.current(&self.pool, change.page);
        let current = self.get_locked(key)?;
        if current.is_empty() && !matches!(change.op, crossdb_wal::RowOp::Format) {
            return Err(RecoveryError::LogGap {
                lsn,
                reason: format!(
                    "page {} does not exist and no format record for it is in the redo range",
                    change.page
                ),
            });
        }
        if page_lsn(&current) >= lsn {
            return Ok(false);
        }
        let mut bytes = current.to_vec();
        drop(current);
        apply(change.page, &mut bytes, change).map_err(|reason| RecoveryError::Apply {
            lsn,
            page: change.page,
            reason,
        })?;
        set_lsn(&mut bytes, lsn);
        self.pool.set(key, bytes, Some(batch))?;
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
    /// leave them as empty pages, and they are published as such (DB 28a decision 17). The current versions of the
    /// other pages it touched take the abort record's LSN and become dirty from its recovery LSN (DB 14 decision 19).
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
            let mut created = Vec::new();
            let mut dropped = Vec::new();
            for (id, rec_lsn) in w.pages {
                let key = inner.current(&self.pool, id);
                let current = self.get_locked(key)?;
                if current.is_empty() {
                    created.push((id, rec_lsn));
                } else {
                    // The current version never held the writer's changes (no-steal), and its CLRs undid them all,
                    // so it already is the page as of the abort record. Stamping that LSN and marking it dirty from
                    // the writer's recovery LSN keeps restart from redoing CLRs on a page that lacks their changes:
                    // until it is written, checkpoints start redo before the changes; once written, redo skips the
                    // aborted records for it (DB 14 decision 19).
                    let mut bytes = current.to_vec();
                    drop(current);
                    set_lsn(&mut bytes, lsn);
                    self.pool.set(key, bytes, Some(rec_lsn))?;
                    dropped.push(id);
                }
            }
            if !created.is_empty() {
                inner.seq += 1;
                let seq = inner.seq;
                for (id, rec_lsn) in created {
                    self.publish(&mut inner, txn, seq, id, rec_lsn)?;
                }
            }
            self.pool.end_txn(txn, dropped)?;
            self.collect(&mut inner);
        }
        Ok(lsn)
    }
}

impl CheckpointSource for PageCache {
    /// The active transactions and the dirty pages: committed pages not yet written, and the writer's private pages,
    /// each with the lower of its recovery LSNs (DB 28a decision 15).
    fn capture(&self) -> Capture {
        let inner = lock(&self.inner);
        let mut pages: BTreeMap<PageId, u64> = self.pool.dirty_pages().into_iter().collect();
        if let Some(w) = &inner.writer {
            for (id, rec_lsn) in &w.pages {
                let r = pages.entry(*id).or_insert(*rec_lsn);
                *r = (*r).min(*rec_lsn);
            }
        }
        Capture {
            txns: inner.txns.values().copied().collect(),
            pages: pages.into_iter().collect(),
        }
    }
}
