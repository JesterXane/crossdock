//! The page-access hook the access methods run on (DB 18 decision 61): [`Pages`] reads pages, [`PagesMut`] also logs
//! and applies changes. [`Snapshot`] reads through the page cache as of a pinned commit; [`Writer`] reads and
//! changes pages as one transaction sees them.

use crossdb_buffer::PageRef;
use crossdb_page::PageId;
use crossdb_recovery::PageCache;
use crossdb_wal::{PageChange, PageOp};

use crate::error::AccessError;
use crate::stats::BtreeStats;
use crate::trace::Trace;
use crate::writes::Writes;

/// Reads pages.
pub trait Pages {
    /// Page `id`'s bytes as this reader sees them; `None` when the page does not exist.
    fn page(&self, id: PageId) -> Result<Option<PageRef>, AccessError>;

    /// Starts background reads of pages `id` will soon be asked for (DB 18 decision 30). A hint: it never fails and
    /// may do nothing.
    fn prefetch(&self, ids: &[PageId]) {
        let _ = ids;
    }

    /// The B+tree counters this view counts on (DB 18 decision 128); `None` counts nothing.
    fn stats(&self) -> Option<&BtreeStats> {
        None
    }

    /// The read trace this view notes on when its transaction is sampled (DB 18 decision 153); `None` notes nothing.
    fn trace(&self) -> Option<&Trace> {
        None
    }

    /// The per-leaf write counts this view notes on (DB 18 decision 164); `None` notes nothing.
    fn writes(&self) -> Option<&Writes> {
        None
    }
}

/// Reads pages and logs changes to them.
pub trait PagesMut: Pages {
    /// Page `id` as last committed, without this writer's own changes; `None` when it does not exist. The allocator
    /// reads it so a transaction never gets back a page it freed itself (DB 18 decision 78).
    fn committed(&self, id: PageId) -> Result<Option<PageRef>, AccessError>;

    /// Logs and applies one change. Returns the record's LSN.
    fn change(&mut self, change: PageChange) -> Result<u64, AccessError>;

    /// Logs and applies `op` on slot `slot` of page `page`.
    fn apply(&mut self, page: PageId, slot: u32, op: impl Into<PageOp>) -> Result<u64, AccessError>
    where
        Self: Sized,
    {
        self.change(PageChange {
            page,
            slot,
            op: op.into(),
        })
    }
}

/// The pages as of a pinned commit sequence number (DB 28a): see [`PageCache::pin`]. The caller holds the pin for
/// as long as the snapshot is used.
#[derive(Clone, Copy)]
pub struct Snapshot<'c> {
    cache: &'c PageCache,
    seq: u64,
    stats: Option<&'c BtreeStats>,
    trace: Option<&'c Trace>,
}

impl<'c> Snapshot<'c> {
    pub fn new(cache: &'c PageCache, seq: u64) -> Snapshot<'c> {
        Snapshot {
            cache,
            seq,
            stats: None,
            trace: None,
        }
    }

    /// The same view, counting on `stats`.
    pub fn with_stats(self, stats: &'c BtreeStats) -> Snapshot<'c> {
        Snapshot {
            stats: Some(stats),
            ..self
        }
    }

    /// The same view, noting its reads on `trace` when there is one (decision 153).
    pub fn with_trace(self, trace: Option<&'c Trace>) -> Snapshot<'c> {
        Snapshot { trace, ..self }
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }
}

impl Pages for Snapshot<'_> {
    fn page(&self, id: PageId) -> Result<Option<PageRef>, AccessError> {
        Ok(self.cache.page_at(self.seq, id)?)
    }

    fn prefetch(&self, ids: &[PageId]) {
        self.cache.prefetch_at(self.seq, ids);
    }

    fn stats(&self) -> Option<&BtreeStats> {
        self.stats
    }

    fn trace(&self) -> Option<&Trace> {
        self.trace
    }
}

/// The pages as transaction `txn` sees them, and its changes. When `txn` is the cache's writer
/// ([`PageCache::begin_private`]), its changes stay private until it commits.
pub struct Writer<'c> {
    cache: &'c PageCache,
    txn: u64,
    stats: Option<&'c BtreeStats>,
    trace: Option<&'c Trace>,
    writes: Option<&'c Writes>,
}

impl<'c> Writer<'c> {
    pub fn new(cache: &'c PageCache, txn: u64) -> Writer<'c> {
        Writer {
            cache,
            txn,
            stats: None,
            trace: None,
            writes: None,
        }
    }

    /// The same view, counting on `stats`.
    pub fn with_stats(self, stats: &'c BtreeStats) -> Writer<'c> {
        Writer {
            stats: Some(stats),
            ..self
        }
    }

    /// The same view, noting its reads on `trace` when there is one (decision 153).
    pub fn with_trace(self, trace: Option<&'c Trace>) -> Writer<'c> {
        Writer { trace, ..self }
    }

    /// The same view, noting its writes per leaf on `writes` when there is one (decision 164).
    pub fn with_writes(self, writes: Option<&'c Writes>) -> Writer<'c> {
        Writer { writes, ..self }
    }

    pub fn txn(&self) -> u64 {
        self.txn
    }
}

impl Pages for Writer<'_> {
    fn page(&self, id: PageId) -> Result<Option<PageRef>, AccessError> {
        Ok(self.cache.page_for(self.txn, id)?)
    }

    fn prefetch(&self, ids: &[PageId]) {
        self.cache.prefetch_for(self.txn, ids);
    }

    fn stats(&self) -> Option<&BtreeStats> {
        self.stats
    }

    fn trace(&self) -> Option<&Trace> {
        self.trace
    }

    fn writes(&self) -> Option<&Writes> {
        self.writes
    }
}

impl PagesMut for Writer<'_> {
    /// The current committed version. For the cache's writer ([`PageCache::begin_private`]) it holds none of this
    /// transaction's changes; a transaction that is not the writer changes pages in place, so for it this is the
    /// same as [`Pages::page`].
    fn committed(&self, id: PageId) -> Result<Option<PageRef>, AccessError> {
        Ok(self.cache.page(id)?)
    }

    fn change(&mut self, change: PageChange) -> Result<u64, AccessError> {
        Ok(self.cache.change(self.txn, change)?.lsn)
    }
}

/// A view that reads as `P` does but notes nothing on its trace: for the engine's own reads (placement walks, gap
/// searches, relabels), which are not the transaction's reads (decision 153). Writes are still noted: they fill
/// leaves whoever makes them (decision 164).
pub struct Quiet<'a, P: ?Sized>(pub &'a P);

impl<P: Pages + ?Sized> Pages for Quiet<'_, P> {
    fn page(&self, id: PageId) -> Result<Option<PageRef>, AccessError> {
        self.0.page(id)
    }

    fn prefetch(&self, ids: &[PageId]) {
        self.0.prefetch(ids);
    }

    fn stats(&self) -> Option<&BtreeStats> {
        self.0.stats()
    }

    fn writes(&self) -> Option<&Writes> {
        self.0.writes()
    }
}

/// [`Quiet`] for a writer.
pub struct QuietMut<'a, W: ?Sized>(pub &'a mut W);

impl<W: PagesMut + ?Sized> Pages for QuietMut<'_, W> {
    fn page(&self, id: PageId) -> Result<Option<PageRef>, AccessError> {
        self.0.page(id)
    }

    fn prefetch(&self, ids: &[PageId]) {
        self.0.prefetch(ids);
    }

    fn stats(&self) -> Option<&BtreeStats> {
        self.0.stats()
    }

    fn writes(&self) -> Option<&Writes> {
        self.0.writes()
    }
}

impl<W: PagesMut + ?Sized> PagesMut for QuietMut<'_, W> {
    fn committed(&self, id: PageId) -> Result<Option<PageRef>, AccessError> {
        self.0.committed(id)
    }

    fn change(&mut self, change: PageChange) -> Result<u64, AccessError> {
        self.0.change(change)
    }
}
