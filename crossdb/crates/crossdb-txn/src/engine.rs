//! [`Engine`], [`ReadTxn`] and [`WriteTxn`] (DB 28a decisions 1 to 5 and 9 to 17).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crossdb_access::{Snapshot, UidBlocks, Writer};
use crossdb_buffer::{BufferOptions, BufferPool, PageRef};
use crossdb_diag::Telemetry;
use crossdb_io::Storage;
use crossdb_mvcc::{Mvcc, MvccOptions};
use crossdb_page::row::{RECORD_VERSION, RowPage, TUPLE_HEADER_LEN};
use crossdb_page::{LogFlush, PageId, PageStore};
use crossdb_recovery::{
    CheckpointOptions, Checkpointer, PageCache, RecoveryReport, Taken, Trigger, clear_version_flag,
    recover,
};
use crossdb_sys::events::Event;
use crossdb_wal::{Durability, PageChange, RowOp, Wal, WalOptions};

use crate::error::TxnError;
use crate::queue::WriterQueue;
use crate::stats::Stats;

/// How the engine opens and runs.
#[derive(Clone)]
pub struct EngineOptions {
    /// The write-ahead log's options (DB 16).
    pub wal: WalOptions,
    /// When checkpoints are taken in the background (DB 17).
    pub checkpoints: CheckpointOptions,
    /// How long a write transaction waits for the writer's turn before `WriterBusy`. Default 5 seconds (decision 2).
    pub writer_wait: Duration,
    /// How old a read transaction may get before `SnapshotTooOld`. Default 15 minutes (decision 5), the default of
    /// Oracle's `UNDO_RETENTION` (900 seconds).
    pub snapshot_age: Duration,
    /// The buffer pool: its byte budget (default 128 MiB) and its background writer's dirty ratios (DB 14 decisions
    /// 4 and 12).
    pub buffer: BufferOptions,
    /// The version store (DB 28): the page-copy threshold and the pruner. Its `alert_bytes` is ignored: the engine
    /// sets the size alert to 25% of [`BufferOptions::budget`] (DB 28 decision 10).
    pub mvcc: MvccOptions,
}

impl Default for EngineOptions {
    fn default() -> EngineOptions {
        EngineOptions {
            wal: WalOptions::default(),
            checkpoints: CheckpointOptions::default(),
            writer_wait: Duration::from_secs(5),
            snapshot_age: Duration::from_secs(15 * 60),
            buffer: BufferOptions::default(),
            mvcc: MvccOptions::default(),
        }
    }
}

/// A live tuple of a page: its slot and its bytes, header included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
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
pub fn tuple(body: &[u8]) -> Vec<u8> {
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

/// What a commit did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Committed {
    pub txn: u64,
    /// The commit record's LSN; `None` when the transaction changed nothing, so wrote no record.
    pub lsn: Option<u64>,
    /// How many pages the commit published.
    pub pages: usize,
}

/// What a rollback did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RolledBack {
    pub txn: u64,
    /// The compensation records written.
    pub clrs: u64,
    /// The abort record's LSN; `None` when the transaction changed nothing, so wrote no record.
    pub abort_lsn: Option<u64>,
}

struct Reader {
    seq: u64,
    began: Instant,
    expired: Arc<AtomicBool>,
}

struct Readers {
    next: u64,
    live: BTreeMap<u64, Reader>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// One data directory open for transactions: its log, page store, page cache and checkpointer, recovered at open.
/// One write transaction at a time; read transactions run alongside it, each on the snapshot of the latest commit
/// when it began.
pub struct Engine {
    wal: Arc<Wal>,
    cache: Arc<PageCache>,
    mvcc: Arc<Mvcc>,
    checkpointer: Checkpointer,
    queue: WriterQueue,
    readers: Mutex<Readers>,
    options: EngineOptions,
    stats: Option<Stats>,
    recovery: RecoveryReport,
    /// The block of record UIDs being handed out (DB 18 decisions 31 and 87).
    uids: Mutex<UidBlocks>,
}

impl Engine {
    /// Opens the data directory of `storage`: the log and the page store, then recovery (DB 17), then the background
    /// checkpointer. With `telemetry`, the log's, the pages', recovery's and the transactions' metrics go to its
    /// registry. Events go to the storage's event sink.
    pub fn open(
        storage: Storage,
        telemetry: Option<&Arc<Telemetry>>,
        options: EngineOptions,
    ) -> Result<Engine, TxnError> {
        if options.snapshot_age.is_zero() {
            return Err(TxnError::invalid(
                "the snapshot age limit must be above zero",
            ));
        }
        if options.mvcc.copy_percent > 100 {
            return Err(TxnError::invalid(
                "the version store's page-copy share must be at most 100%",
            ));
        }
        let wal = Arc::new(Wal::open(storage.clone(), telemetry, options.wal.clone())?);
        let log: Arc<dyn LogFlush> = wal.clone();
        let (store, _) = PageStore::open(storage.clone(), telemetry, Some(log))?;
        let pool = BufferPool::new(Arc::new(store), options.buffer.clone(), telemetry)?;
        let cache = Arc::new(PageCache::new(pool.clone(), wal.clone()));
        let mut mvcc_options = options.mvcc.clone();
        mvcc_options.alert_bytes = options.buffer.budget / 4;
        let mvcc = Arc::new(Mvcc::new(mvcc_options, Some(storage), telemetry));
        cache.set_versions(mvcc.clone())?;
        let recovery = recover(&wal, &cache, telemetry)?;
        pool.start_writer()?;
        mvcc.start_pruner().map_err(|e| {
            TxnError::invalid(format!("the version store's pruner did not start: {e}"))
        })?;
        let checkpointer = Checkpointer::start(
            wal.clone(),
            cache.clone(),
            options.checkpoints.clone(),
            telemetry,
        )?;
        let engine = Engine {
            wal,
            cache,
            mvcc,
            checkpointer,
            queue: WriterQueue::new(),
            readers: Mutex::new(Readers {
                next: 0,
                live: BTreeMap::new(),
            }),
            options,
            stats: telemetry.map(|t| Stats::new(t)),
            recovery,
            uids: Mutex::new(UidBlocks::new()),
        };
        engine.create_anchor()?;
        Ok(engine)
    }

    /// What recovery found and did when the engine opened.
    pub fn recovery(&self) -> &RecoveryReport {
        &self.recovery
    }

    pub fn wal(&self) -> &Arc<Wal> {
        &self.wal
    }

    pub fn cache(&self) -> &Arc<PageCache> {
        &self.cache
    }

    /// The version store: the row versions old snapshots read (DB 28).
    pub fn mvcc(&self) -> &Arc<Mvcc> {
        &self.mvcc
    }

    /// The buffer pool that holds the pages (DB 14).
    pub fn pool(&self) -> &Arc<BufferPool> {
        self.cache.pool()
    }

    pub fn options(&self) -> &EngineOptions {
        &self.options
    }

    /// Takes a checkpoint now (DB 17). `Ok(None)` while the log's end is in a `wal-segment/1` segment.
    pub fn checkpoint(&self) -> Result<Option<Taken>, TxnError> {
        Ok(self.checkpointer.take(Trigger::Request)?)
    }

    /// How many write transactions are waiting for the writer's turn.
    pub fn writers_waiting(&self) -> usize {
        self.queue.waiting()
    }

    /// Creates the anchor (DB 18 decision 76) in its own write transaction when the data directory has none: a new
    /// database. An existing one keeps its anchor.
    fn create_anchor(&self) -> Result<(), TxnError> {
        let mut w = self.begin_write()?;
        if crossdb_access::anchor::exists(&w.pages())? {
            return w.rollback().map(|_| ());
        }
        crossdb_access::anchor::create(&mut w.pages())?;
        w.commit().map(|_| ())
    }

    /// How many read transactions are open.
    pub fn readers(&self) -> usize {
        lock(&self.readers).live.len()
    }

    fn emit(&self, e: &Event) {
        self.wal.storage().events().emit(e);
    }

    /// Begins a read transaction on the latest commit: it sees that commit and nothing after it.
    pub fn begin_read(&self) -> ReadTxn<'_> {
        self.sweep();
        let mut r = lock(&self.readers);
        let seq = self.cache.pin();
        let id = r.next;
        r.next += 1;
        let expired = Arc::new(AtomicBool::new(false));
        let began = Instant::now();
        r.live.insert(
            id,
            Reader {
                seq,
                began,
                expired: Arc::clone(&expired),
            },
        );
        if let Some(s) = &self.stats {
            s.readers.add(1);
        }
        ReadTxn {
            engine: self,
            id,
            seq,
            began,
            expired,
        }
    }

    /// Ends reader `id`: releases its pin. With `too_old`, it passed the age limit at `age`: it is marked expired,
    /// counted and reported. Does nothing when it already ended.
    fn end_reader(&self, id: u64, too_old: Option<Duration>) {
        let Some(r) = lock(&self.readers).live.remove(&id) else {
            return;
        };
        self.cache.unpin(r.seq);
        if let Some(s) = &self.stats {
            s.readers.add(-1);
        }
        if let Some(age) = too_old {
            r.expired.store(true, Ordering::Release);
            if let Some(s) = &self.stats {
                s.too_old.add(0, 1);
            }
            self.emit(&Event::TxnSnapshotTooOld {
                age_ms: age.as_millis() as u64,
                limit_ms: self.options.snapshot_age.as_millis() as u64,
            });
        }
    }

    /// Releases the snapshots of the read transactions past the age limit, so an idle one does not hold old versions
    /// (decision 5). Runs at each begin and commit.
    fn sweep(&self) {
        let limit = self.options.snapshot_age;
        let old: Vec<(u64, Duration)> = lock(&self.readers)
            .live
            .iter()
            .filter_map(|(id, r)| {
                let age = r.began.elapsed();
                (age > limit).then_some((*id, age))
            })
            .collect();
        for (id, age) in old {
            self.end_reader(id, Some(age));
        }
    }

    /// Begins the write transaction, waiting first in, first out behind any other for at most
    /// [`EngineOptions::writer_wait`]; `WriterBusy` when that passes first. Its ID is the log's next LSN + 1 (decision
    /// 14), so IDs only grow, across restarts too.
    pub fn begin_write(&self) -> Result<WriteTxn<'_>, TxnError> {
        if let Err(waited) = self.queue.acquire(self.options.writer_wait) {
            if let Some(s) = &self.stats {
                s.busy.add(0, 1);
            }
            self.emit(&Event::TxnBusy {
                waited_ms: waited.as_millis() as u64,
            });
            return Err(TxnError::WriterBusy { waited });
        }
        let txn = self.wal.next_lsn() + 1;
        if let Err(e) = self.cache.begin_private(txn) {
            self.queue.release();
            return Err(e.into());
        }
        Ok(WriteTxn {
            engine: self,
            txn,
            done: false,
        })
    }

    /// Closes the engine cleanly: stops the background writer, writes the committed pages, then takes the shutdown
    /// checkpoint (DB 17), so the next open has nothing to redo, and empties `spill/` (DB 14 decision 11). Every
    /// transaction has ended: they borrow the engine.
    pub fn close(self) -> Result<Option<Taken>, TxnError> {
        self.mvcc.stop_pruner();
        self.pool().stop_writer();
        self.cache.flush()?;
        let taken = self.checkpointer.take(Trigger::Shutdown)?;
        self.pool().close()?;
        Ok(taken)
    }
}

impl Drop for Engine {
    /// Stops and joins the background writer and the version store's pruner, so an engine dropped without
    /// [`Engine::close`] (a crash) has let go of the pool, and with it the data directory, when the drop returns (DB 14
    /// decision 20).
    fn drop(&mut self) {
        self.mvcc.stop_pruner();
        self.cache.pool().stop_writer();
    }
}

/// A read transaction: a snapshot of the latest commit when it began (decision 1). It never waits for the writer
/// and never sees its uncommitted changes. Dropping it releases the snapshot.
pub struct ReadTxn<'e> {
    engine: &'e Engine,
    id: u64,
    seq: u64,
    began: Instant,
    expired: Arc<AtomicBool>,
}

impl ReadTxn<'_> {
    /// The commit sequence number of its snapshot.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The pages as of the snapshot, for the access methods (DB 18): `SnapshotTooOld` once it is past the age limit.
    pub fn pages(&self) -> Result<Snapshot<'_>, TxnError> {
        self.check()?;
        Ok(Snapshot::new(&self.engine.cache, self.seq))
    }

    /// `SnapshotTooOld` once the transaction is past the age limit; its snapshot is released then.
    fn check(&self) -> Result<(), TxnError> {
        let age = self.began.elapsed();
        let limit = self.engine.options.snapshot_age;
        if !self.expired.load(Ordering::Acquire) && age > limit {
            self.engine.end_reader(self.id, Some(age));
        }
        if self.expired.load(Ordering::Acquire) {
            return Err(TxnError::SnapshotTooOld { age, limit });
        }
        Ok(())
    }

    /// Page `id` as of the snapshot (page LSN included, not sealed); `None` when it did not exist. Where newer
    /// commits changed rows of the page, it is rebuilt from the row versions (DB 28 decision 14), so prefer
    /// [`ReadTxn::rows`] and [`ReadTxn::row`].
    pub fn page(&self, id: PageId) -> Result<Option<PageRef>, TxnError> {
        self.check()?;
        Ok(self.engine.cache.page_at(self.seq, id)?)
    }

    /// The live tuples of page `id` as of the snapshot, in slot order; empty when it did not exist.
    pub fn rows(&self, id: PageId) -> Result<Vec<Row>, TxnError> {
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
    pub fn row(&self, id: PageId, slot: u32) -> Result<Option<Vec<u8>>, TxnError> {
        self.check()?;
        Ok(self.engine.cache.row_at(self.seq, id, slot)?)
    }
}

impl Drop for ReadTxn<'_> {
    fn drop(&mut self) {
        self.engine.end_reader(self.id, None);
    }
}

/// The write transaction (decision 3). Its changes go to private copies of the pages, which only it sees; commit
/// publishes them all at once. Dropping it uncommitted rolls it back.
pub struct WriteTxn<'e> {
    engine: &'e Engine,
    txn: u64,
    done: bool,
}

impl WriteTxn<'_> {
    pub fn txn(&self) -> u64 {
        self.txn
    }

    /// The pages as this transaction sees them, and its changes, for the access methods (DB 18).
    pub fn pages(&mut self) -> Writer<'_> {
        Writer::new(&self.engine.cache, self.txn)
    }

    /// Hands out a new record UID (DB 18 decision 31): from the engine's block, taking a new block in this transaction
    /// when needed.
    pub fn new_uid(&mut self) -> Result<u64, TxnError> {
        let mut w = Writer::new(&self.engine.cache, self.txn);
        Ok(lock(&self.engine.uids).take(&mut w)?)
    }

    /// Page `id` as this transaction sees it: with its own changes.
    pub fn page(&self, id: PageId) -> Result<Option<PageRef>, TxnError> {
        Ok(self.engine.cache.page_for(self.txn, id)?)
    }

    /// The live tuples of page `id` as this transaction sees it, in slot order; empty when it does not exist.
    pub fn rows(&self, id: PageId) -> Result<Vec<Row>, TxnError> {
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
    pub fn format(&mut self, id: PageId) -> Result<(), TxnError> {
        if self.page(id)?.is_some() {
            return Err(TxnError::invalid(format!("page {id} already exists")));
        }
        self.change(id, 0, RowOp::Format)
    }

    /// Inserts `tuple` (header included; see [`tuple`]) into page `id`: into its lowest dead slot, else a new one.
    /// Returns the slot.
    pub fn insert(&mut self, id: PageId, tuple: &[u8]) -> Result<u32, TxnError> {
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
    pub fn replace(&mut self, id: PageId, slot: u32, tuple: &[u8]) -> Result<(), TxnError> {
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
    pub fn delete(&mut self, id: PageId, slot: u32) -> Result<(), TxnError> {
        let old = self.live(id, slot)?;
        self.change(id, slot, RowOp::Delete { old })
    }

    /// Commits durably: returns once the commit record is flushed (decision 11).
    pub fn commit(self) -> Result<Committed, TxnError> {
        self.commit_with(Durability::Durable)
    }

    /// Commits with `durability`. With [`Durability::Relaxed`] it returns at once, and a crash before the log's next
    /// flush (within the log's relaxed delay, 200 ms by default) loses it. Readers that begin after this call see the
    /// commit either way.
    pub fn commit_with(mut self, durability: Durability) -> Result<Committed, TxnError> {
        self.done = true;
        let e = self.engine;
        let label = match durability {
            Durability::Durable => "durable",
            Durability::Relaxed => "relaxed",
        };
        let done = if e.cache.is_active(self.txn) {
            match e.cache.commit_pages(self.txn, durability) {
                Ok((lsn, pages)) => Committed {
                    txn: self.txn,
                    lsn: Some(lsn),
                    pages,
                },
                Err(err) => {
                    // The commit record was not appended: undo what the transaction did.
                    if e.cache.is_active(self.txn) {
                        let _ = self.undo();
                    }
                    return Err(err.into());
                }
            }
        } else {
            e.cache.end_private(self.txn)?;
            Committed {
                txn: self.txn,
                lsn: None,
                pages: 0,
            }
        };
        if let Some(s) = &e.stats {
            s.commits.add(0, 1);
        }
        e.emit(&Event::TxnCommit {
            txn: self.txn,
            lsn: done.lsn.unwrap_or(0),
            pages: done.pages as u64,
            durability: label,
        });
        e.sweep();
        Ok(done)
    }

    /// Rolls back: undoes every change with a compensation record, writes the abort record, and drops the private
    /// copies (DB 17's rollback). Nothing the transaction did stays visible.
    pub fn rollback(mut self) -> Result<RolledBack, TxnError> {
        self.done = true;
        self.undo()
    }

    fn undo(&self) -> Result<RolledBack, TxnError> {
        let e = self.engine;
        let done = if e.cache.is_active(self.txn) {
            let u = e.cache.rollback(self.txn)?;
            RolledBack {
                txn: self.txn,
                clrs: u.clrs,
                abort_lsn: Some(u.abort_lsn),
            }
        } else {
            e.cache.end_private(self.txn)?;
            RolledBack {
                txn: self.txn,
                clrs: 0,
                abort_lsn: None,
            }
        };
        if let Some(s) = &e.stats {
            s.rollbacks.add(0, 1);
        }
        e.emit(&Event::TxnRollback {
            txn: self.txn,
            clrs: done.clrs,
            abort_lsn: done.abort_lsn.unwrap_or(0),
        });
        Ok(done)
    }
}

impl Drop for WriteTxn<'_> {
    /// Rolls back a transaction that was neither committed nor rolled back, then gives the writer's turn to the next
    /// in line.
    fn drop(&mut self) {
        if !self.done {
            let _ = self.undo();
        }
        self.engine.queue.release();
    }
}
