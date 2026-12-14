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
//! **Row undo (DB 28 decisions 7, 11, 13 and 16).** With a [`VersionStore`] set ([`PageCache::set_versions`]), a
//! commit that replaces a version some pin can still need chooses per page: a page copy (as above) when the commit
//! formatted the page or when its row undo would pass the store's threshold, else row undo: the store keeps each
//! changed slot's before-image, the old version is dropped, and the new current version's changed live slots get the
//! has-older-versions flag. Each kept page copy remembers the commit that replaced it, so its versions cover
//! `[seq, until)`; a pin at `n` takes the oldest version with `until > n` as its base and, per slot, the store's
//! record of the smallest commit `S` with `n < S <= base`. Between two kept copies, row undo fills the gap.
//! A `BTREE` node keeps row undo by key while the commit leaves its shape unchanged (DB 18 decisions 91, 93 and 94):
//! its records are the keys whose entries changed, and [`PageCache::page_at`] rebuilds an old version by putting
//! their old entries back.
//!
//! Reads take the cache's lock only to name the version they need, then read it from the pool with the lock
//! released, so a read that misses does not hold up the others (DB 14 decision 9). The pool writes back only
//! committed current versions, through the page store, which keeps the WAL rule; it spills private pages and old
//! versions. A checkpoint lists the private pages too, with the batch LSN of the writer's first change to them (DB 28a
//! decision 15), so that redo replays the writer's records before undo removes them.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crossdb_buffer::{BufferPool, Key, PageRef};
use crossdb_page::{ActiveTxn, Capture, CheckpointSource, PageId, PageStore, PageType};
use crossdb_wal::{Appended, Durability, PageChange, RecordBody, Wal};

use crossdb_page::row::{HAS_OLDER_VERSIONS, RowPage};

use crate::apply::{apply, clear_version_flag, page_lsn, same_tuple, set_lsn};
use crate::btree_undo;
use crate::error::RecoveryError;
use crate::recover::Undone;
use crate::versions::{Name, VersionStore};

/// One committed version of a page: published by commit `seq`, replaced by commit `until` (`u64::MAX` for the
/// current version). A kept copy covers pins in `[seq, until)`, and earlier pins whose versions row undo rebuilds
/// from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Version {
    seq: u64,
    until: u64,
}

/// What a pinned read names under the cache's lock: the base version, the bound on the records to apply to it, and
/// the page LSN the pin's version had.
struct Named {
    key: Key,
    end: u64,
    lsn: Option<u64>,
}

/// The one transaction whose changes go to private copies: the pages it changed, each with the batch LSN of its
/// first change to it. The bytes are in the pool, as [`Key::private`].
struct Writer {
    txn: u64,
    pages: BTreeMap<PageId, u64>,
}

struct Inner {
    /// Each known page's committed versions in the pool, oldest first. Never empty; the last is the current version.
    versions: BTreeMap<PageId, Vec<Version>>,
    /// Per page, the commits whose replaced version went to row undo, each with the page LSN the page had before it
    /// (a rebuilt page takes it, DB 28 decision 16).
    row_commits: BTreeMap<PageId, BTreeMap<u64, u64>>,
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
            Entry::Occupied(e) => e.get().last().expect("a page has a version").seq,
            Entry::Vacant(e) => {
                e.insert(vec![Version {
                    seq: pool.declare(id),
                    until: u64::MAX,
                }])
                .last()
                .expect("one")
                .seq
            }
        };
        Key::committed(id, seq)
    }

    /// The base version a pin at sequence number `seq` reads page `id` from: the oldest version not replaced at or
    /// before `seq` (a page the cache first saw after the pin was taken has not changed since). Records of commits
    /// `S` with `seq < S < end` rebuild the pin's version from it.
    fn at(&mut self, pool: &BufferPool, id: PageId, seq: u64) -> Named {
        self.current(pool, id);
        let v = *self.versions[&id]
            .iter()
            .find(|v| v.until > seq)
            .expect("the current version is never replaced");
        let end = v.seq.saturating_add(1);
        // A base version at or before the pin needs no records: the range is empty (and inverted when the base is
        // older than the pin).
        let from = seq.saturating_add(1);
        let lsn = self
            .row_commits
            .get(&id)
            .filter(|_| from < end)
            .and_then(|m| m.range(from..end).next())
            .map(|(_, lsn)| *lsn);
        Named {
            key: Key::committed(id, v.seq),
            end,
            lsn,
        }
    }
}

/// The pages of one data directory, through the buffer pool, and the active transactions.
pub struct PageCache {
    pool: Arc<BufferPool>,
    wal: Arc<Wal>,
    inner: Mutex<Inner>,
    store: OnceLock<Arc<dyn VersionStore>>,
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
                row_commits: BTreeMap::new(),
                txns: BTreeMap::new(),
                seq: 0,
                pins: BTreeMap::new(),
                multi: BTreeSet::new(),
                writer: None,
            }),
            store: OnceLock::new(),
        }
    }

    /// Sets the version store that keeps row undo (DB 28 decision 15). Set once, before any reader or writer;
    /// refused when one is already set. Without one, every commit a pin can still see keeps a page copy (DB 28a).
    pub fn set_versions(&self, store: Arc<dyn VersionStore>) -> Result<(), RecoveryError> {
        self.store
            .set(store)
            .map_err(|_| RecoveryError::invalid("the page cache already has a version store"))
    }

    fn vstore(&self) -> Option<&Arc<dyn VersionStore>> {
        self.store.get()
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

    /// Starts background reads of pages `ids` as transaction `txn` would read them (DB 18 decision 30), and returns
    /// how many were queued. The writer's private pages are in memory already, so only committed versions are read.
    /// Nothing is queued while the pool's prefetcher is not running.
    pub fn prefetch_for(&self, txn: u64, ids: &[PageId]) -> usize {
        let keys: Vec<Key> = {
            let mut inner = lock(&self.inner);
            let shared: Vec<PageId> = ids
                .iter()
                .copied()
                .filter(|id| {
                    !inner
                        .writer
                        .as_ref()
                        .is_some_and(|w| w.txn == txn && w.pages.contains_key(id))
                })
                .collect();
            shared
                .into_iter()
                .map(|id| inner.current(&self.pool, id))
                .collect()
        };
        self.pool.prefetch(&keys)
    }

    /// Starts background reads of pages `ids` as a pin at `seq` would read them (DB 18 decision 30), and returns how
    /// many were queued: none when `seq` is not pinned, or while the pool's prefetcher is not running.
    pub fn prefetch_at(&self, seq: u64, ids: &[PageId]) -> usize {
        let keys: Vec<Key> = {
            let mut inner = lock(&self.inner);
            if !inner.pins.contains_key(&seq) {
                return 0;
            }
            ids.iter()
                .map(|&id| inner.at(&self.pool, id, seq).key)
                .collect()
        };
        self.pool.prefetch(&keys)
    }

    /// Pins the latest published commit and returns its sequence number: [`PageCache::page_at`] with it sees that
    /// commit and none after it until [`PageCache::unpin`].
    pub fn pin(&self) -> u64 {
        let mut inner = lock(&self.inner);
        let seq = inner.seq;
        *inner.pins.entry(seq).or_default() += 1;
        if let Some(st) = self.vstore() {
            let pins: Vec<u64> = inner.pins.keys().copied().collect();
            st.collect(&pins, seq);
        }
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

    /// Names and reads the base version a pin at `seq` reads page `id` from.
    fn read_at(&self, seq: u64, id: PageId) -> Result<(PageRef, u64, Option<u64>), RecoveryError> {
        loop {
            let named = {
                let mut inner = lock(&self.inner);
                if !inner.pins.contains_key(&seq) {
                    return Err(RecoveryError::invalid(format!(
                        "commit sequence number {seq} is not pinned"
                    )));
                }
                inner.at(&self.pool, id, seq)
            };
            if let Some(r) = self.pool.get(named.key)? {
                return Ok((r, named.end, named.lsn));
            }
        }
    }

    /// Page `id` as of pinned sequence number `seq`; `None` when it did not exist then. A version row undo rebuilds
    /// (DB 28 decision 16) is made on each call and holds the same live tuples in the same slots as the page had, with
    /// its page LSN then; its layout and slot count may differ. Tuple flags are hints and may be set.
    pub fn page_at(&self, seq: u64, id: PageId) -> Result<Option<PageRef>, RecoveryError> {
        let (base, end, lsn) = self.read_at(seq, id)?;
        let records = match self.vstore() {
            Some(st) if !base.is_empty() && st.has_page(id) => st.before_all(id, seq, end),
            _ => Vec::new(),
        };
        if records.is_empty() {
            return Ok(some(base));
        }
        if btree_undo::is_btree(&base) {
            let mut keyed = Vec::with_capacity(records.len());
            for (name, before) in records {
                let Name::Key(k) = name else {
                    return Err(RecoveryError::invalid(format!(
                        "page {id}: a BTREE node has a slot's version record"
                    )));
                };
                keyed.push((k, before));
            }
            let lsn = lsn.unwrap_or_else(|| page_lsn(&base));
            let bytes = btree_undo::rebuild(&base, id, lsn, &keyed).map_err(|e| {
                RecoveryError::invalid(format!(
                    "page {id}: its version as of {seq} does not fit: {e}"
                ))
            })?;
            return Ok(Some(PageRef::from(bytes)));
        }
        let mut bytes = base.to_vec();
        drop(base);
        let mut p = RowPage::trusted(&mut bytes[..]);
        for (name, before) in records {
            let Name::Slot(slot) = name else {
                return Err(RecoveryError::invalid(format!(
                    "page {id}: a ROW page has an entry's version record"
                )));
            };
            p.delete(slot);
            if let Some(t) = before {
                p.put(slot, &t).map_err(|e| {
                    RecoveryError::invalid(format!(
                        "page {id} slot {slot}: its version as of {seq} does not fit: {e:?}"
                    ))
                })?;
            }
        }
        if let Some(lsn) = lsn {
            set_lsn(&mut bytes, lsn);
        }
        Ok(Some(PageRef::from(bytes)))
    }

    /// The live tuples of page `id` as of pinned sequence number `seq`, in slot order, each with its flags clear
    /// (DB 28 decision 16): the base version's tuples, with the store's records applied only to the slots that have
    /// them. Empty when the page did not exist then.
    pub fn rows_at(&self, seq: u64, id: PageId) -> Result<Vec<(u32, Vec<u8>)>, RecoveryError> {
        let (base, end, _) = self.read_at(seq, id)?;
        if base.is_empty() {
            return Ok(Vec::new());
        }
        let mut rows: BTreeMap<u32, Vec<u8>> = {
            let p = RowPage::trusted(&base[..]);
            (0..p.slot_count())
                .filter_map(|n| p.tuple_bytes(n).map(|t| (n, clear_version_flag(t))))
                .collect()
        };
        if let Some(st) = self.vstore()
            && st.has_page(id)
        {
            for (name, before) in st.before_all(id, seq, end) {
                let Name::Slot(slot) = name else {
                    continue;
                };
                match before {
                    Some(t) => rows.insert(slot, t),
                    None => rows.remove(&slot),
                };
            }
        }
        Ok(rows.into_iter().collect())
    }

    /// The tuple in slot `slot` of page `id` as of pinned sequence number `seq`, its flags clear; `None` when the slot
    /// held no live tuple then. A live tuple without the has-older-versions flag needs no lookup (DB 28 decision 7).
    pub fn row_at(
        &self,
        seq: u64,
        id: PageId,
        slot: u32,
    ) -> Result<Option<Vec<u8>>, RecoveryError> {
        let (base, end, _) = self.read_at(seq, id)?;
        if base.is_empty() {
            return Ok(None);
        }
        let p = RowPage::trusted(&base[..]);
        let tuple = p.get(slot);
        let fast = tuple.is_some_and(|t| t.flags & HAS_OLDER_VERSIONS == 0);
        if !fast
            && let Some(st) = self.vstore()
            && let Some(before) = st.before(id, &Name::Slot(slot), seq, end)
        {
            return Ok(before);
        }
        Ok(p.tuple_bytes(slot).map(clear_version_flag))
    }

    /// The sequence number of the latest published commit.
    pub fn seq(&self) -> u64 {
        lock(&self.inner).seq
    }

    /// How many committed versions of page `id` the cache keeps (0 when it has not seen the page).
    pub fn versions(&self, id: PageId) -> usize {
        lock(&self.inner).versions.get(&id).map_or(0, Vec::len)
    }

    /// How many commits' row undo the cache tracks for page `id` (DB 28): those a pin may still need.
    pub fn row_undo_commits(&self, id: PageId) -> usize {
        lock(&self.inner)
            .row_commits
            .get(&id)
            .map_or(0, BTreeMap::len)
    }

    /// Drops every version that no pin can see: per page, the kept copies replaced at or before the oldest pin (or
    /// the current sequence number when nothing is pinned), and the row-undo commits at or before it; then lets the
    /// version store free its records (DB 28 decision 9).
    fn collect(&self, inner: &mut Inner) {
        let oldest = inner.pins.keys().next().copied().unwrap_or(inner.seq);
        let mut single = Vec::new();
        let mut copy_bytes = 0u64;
        for id in &inner.multi {
            let vs = inner
                .versions
                .get_mut(id)
                .expect("a page in multi is known");
            let keep = vs.iter().position(|v| v.until > oldest).unwrap_or(0);
            for v in vs.drain(..keep) {
                self.pool.remove(Key::committed(*id, v.seq));
            }
            if vs.len() == 1 {
                single.push(*id);
            }
            copy_bytes += (vs.len() as u64 - 1) * id.size() as u64;
        }
        for id in single {
            inner.multi.remove(&id);
        }
        inner.row_commits.retain(|_, m| {
            m.retain(|s, _| *s > oldest);
            !m.is_empty()
        });
        if let Some(st) = self.vstore() {
            let pins: Vec<u64> = inner.pins.keys().copied().collect();
            st.page_copies(copy_bytes);
            st.collect(&pins, inner.seq);
        }
    }

    /// Keeps `records` as commit `seq`'s row undo for page `id` when they fit the store's threshold (DB 28 decision
    /// 11); `old` is the version they replace. Returns whether it kept them.
    fn keep_undo(
        &self,
        inner: &mut Inner,
        st: &dyn VersionStore,
        seq: u64,
        id: PageId,
        old: &[u8],
        records: &[(Name, Option<Vec<u8>>)],
    ) -> bool {
        let undo: usize = records
            .iter()
            .map(|(n, b)| st.record_len(n, b.as_deref()))
            .sum();
        if undo > st.copy_threshold(id.size()) {
            return false;
        }
        let refs: Vec<(Name, Option<&[u8]>)> = records
            .iter()
            .map(|(n, b)| (n.clone(), b.as_deref()))
            .collect();
        st.keep(seq, id, &refs);
        inner
            .row_commits
            .entry(id)
            .or_default()
            .insert(seq, page_lsn(old));
        true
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
        let old_key = inner.current(&self.pool, id);
        // A pin needs the old current version unless an older kept copy serves it: pins at or after the newest
        // copy's `until` read from the old current version (DB 28).
        let vs = &inner.versions[&id];
        let covered = vs.len().checked_sub(2).map_or(0, |i| vs[i].until);
        let needed = inner.pins.range(covered..).next().is_some();
        let mut keep_old = needed;
        if let (true, Some(st)) = (needed, self.vstore()) {
            let old = self.get_locked(old_key)?;
            // Row undo is for `ROW` pages by slot and `BTREE` nodes by key (DB 18 decisions 91 and 93): every other
            // page type a commit changes keeps a page copy (DB 18 decision 24), as does a page whose type the commit
            // changed or a node whose shape it changed (decision 94).
            let rows = |b: &[u8]| !b.is_empty() && b[8..10] == (PageType::Row as u16).to_le_bytes();
            let new_is_row = rows(&self.get_locked(Key::private(id, txn))?);
            if rows(&old) && new_is_row {
                let new = self.get_locked(Key::private(id, txn))?;
                let records: Vec<(Name, Option<Vec<u8>>)> = changed_slots(&old, &new)
                    .into_iter()
                    .map(|(n, b)| (Name::Slot(n), b))
                    .collect();
                if self.keep_undo(inner, st.as_ref(), seq, id, &old, &records) {
                    keep_old = false;
                    let mut bytes = new.to_vec();
                    drop(new);
                    let mut p = RowPage::trusted(&mut bytes[..]);
                    for n in 0..p.slot_count() {
                        if let Some(t) = p.get(n)
                            && t.flags & HAS_OLDER_VERSIONS == 0
                            && st.chained(id, &Name::Slot(n))
                        {
                            let flags = t.flags | HAS_OLDER_VERSIONS;
                            p.set_flags(n, flags);
                        }
                    }
                    self.pool.set(Key::private(id, txn), bytes, None)?;
                }
            } else {
                // A BTREE node keeps row undo by key while its shape is unchanged (DB 18 decisions 93 and 94).
                let new = self.get_locked(Key::private(id, txn))?;
                if btree_undo::same_shape(&old, &new) {
                    let records: Vec<(Name, Option<Vec<u8>>)> =
                        btree_undo::changed_entries(&old, &new)
                            .into_iter()
                            .map(|(k, b)| (Name::Key(k), b))
                            .collect();
                    if self.keep_undo(inner, st.as_ref(), seq, id, &old, &records) {
                        keep_old = false;
                    }
                }
            }
            st.chose(keep_old);
        }
        self.pool.publish(id, txn, seq, rec_lsn, keep_old)?;
        let vs = inner.versions.get_mut(&id).expect("made known above");
        if keep_old {
            vs.last_mut().expect("a page has a version").until = seq;
        } else {
            vs.pop();
        }
        vs.push(Version {
            seq,
            until: u64::MAX,
        });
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
        if current.is_empty()
            && !matches!(
                change.op,
                crossdb_wal::PageOp::Row(crossdb_wal::RowOp::Format)
                    | crossdb_wal::PageOp::Btree(crossdb_wal::BtreeOp::Format { .. })
                    | crossdb_wal::PageOp::Alloc(crossdb_wal::AllocOp::Format)
                    | crossdb_wal::PageOp::Locator(crossdb_wal::LocatorOp::Format { .. })
                    | crossdb_wal::PageOp::Anchor(crossdb_wal::AnchorOp::Format)
                    | crossdb_wal::PageOp::Doc(crossdb_wal::DocOp::Format { .. })
                    | crossdb_wal::PageOp::Csr(crossdb_wal::CsrOp::Format { .. })
            )
        {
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

/// The slots whose live tuple differs between `old` and `new` (flags ignored), each with its tuple in `old` (flags
/// clear), or `None` when it had none there.
fn changed_slots(old: &[u8], new: &[u8]) -> Vec<(u32, Option<Vec<u8>>)> {
    let o = RowPage::trusted(old);
    let n = RowPage::trusted(new);
    let count = o.slot_count().max(n.slot_count());
    (0..count)
        .filter_map(|slot| {
            let a = if slot < o.slot_count() {
                o.tuple_bytes(slot)
            } else {
                None
            };
            let b = if slot < n.slot_count() {
                n.tuple_bytes(slot)
            } else {
                None
            };
            let same = match (a, b) {
                (None, None) => true,
                (Some(a), Some(b)) => same_tuple(a, b),
                _ => false,
            };
            (!same).then(|| (slot, a.map(clear_version_flag)))
        })
        .collect()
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
