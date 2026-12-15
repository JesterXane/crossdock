//! The buffer pool's telemetry (DB 14 decision 14): six counters and five gauges, plus four prefetch counters (DB 18
//! decision 30), kept in relaxed atomics that the
//! pool updates and a metrics snapshot reads.

use std::sync::atomic::{AtomicU64, Ordering};

use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, MetricPoint, MetricValue};

/// A snapshot of the buffer pool's numbers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// Reads served from memory.
    pub hits: u64,
    /// Reads that loaded the page from a data file or a spill file.
    pub misses: u64,
    /// Frames evicted to make room: dropped, written back first, or spilled.
    pub evictions: u64,
    /// Dirty pages written to the data files (by eviction, the background writer or a flush).
    pub writebacks: u64,
    /// Pages written to spill files.
    pub spills: u64,
    /// Reads that waited for another thread's load of the same page.
    pub stalls: u64,
    /// Pages queued for prefetch (DB 18 decision 30).
    pub prefetch_issued: u64,
    /// Prefetched pages that a read then used.
    pub prefetch_used: u64,
    /// Prefetched pages evicted or dropped before any read used them.
    pub prefetch_unused: u64,
    /// Prefetches that loaded nothing: a short or failed read, a page that failed its checks, or a cancelled read.
    pub prefetch_failed: u64,
    /// Bytes of pages held in memory now.
    pub bytes_used: u64,
    /// The budget, in bytes.
    pub budget: u64,
    /// Bytes of dirty pages in memory now.
    pub dirty_bytes: u64,
    /// Bytes of pages in spill files now.
    pub spilled_bytes: u64,
    /// Bytes reserved for query memory grants now (DB 41 decision 8), outside `bytes_used`.
    pub reserved_bytes: u64,
}

#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) hits: AtomicU64,
    pub(crate) misses: AtomicU64,
    pub(crate) evictions: AtomicU64,
    pub(crate) writebacks: AtomicU64,
    pub(crate) spills: AtomicU64,
    pub(crate) stalls: AtomicU64,
    pub(crate) prefetch_issued: AtomicU64,
    pub(crate) prefetch_used: AtomicU64,
    pub(crate) prefetch_unused: AtomicU64,
    pub(crate) prefetch_failed: AtomicU64,
    pub(crate) bytes_used: AtomicU64,
    pub(crate) budget: AtomicU64,
    pub(crate) dirty_bytes: AtomicU64,
    pub(crate) spilled_bytes: AtomicU64,
    pub(crate) reserved_bytes: AtomicU64,
}

pub(crate) fn bump(c: &AtomicU64, n: u64) {
    c.fetch_add(n, Ordering::Relaxed);
}

impl Stats {
    pub(crate) fn snapshot(&self) -> PoolStats {
        let l = |c: &AtomicU64| c.load(Ordering::Relaxed);
        PoolStats {
            hits: l(&self.hits),
            misses: l(&self.misses),
            evictions: l(&self.evictions),
            writebacks: l(&self.writebacks),
            spills: l(&self.spills),
            stalls: l(&self.stalls),
            prefetch_issued: l(&self.prefetch_issued),
            prefetch_used: l(&self.prefetch_used),
            prefetch_unused: l(&self.prefetch_unused),
            prefetch_failed: l(&self.prefetch_failed),
            bytes_used: l(&self.bytes_used),
            budget: l(&self.budget),
            dirty_bytes: l(&self.dirty_bytes),
            spilled_bytes: l(&self.spilled_bytes),
            reserved_bytes: l(&self.reserved_bytes),
        }
    }

    pub(crate) fn points(&self, out: &mut Vec<MetricPoint>) {
        let s = self.snapshot();
        let counters: [(&'static str, &'static str, &'static str, u64); 10] = [
            (
                "crossdb.buffer.hits",
                "{page}",
                "Page reads served from the buffer pool's memory.",
                s.hits,
            ),
            (
                "crossdb.buffer.misses",
                "{page}",
                "Page reads that loaded the page from a data file or a spill file.",
                s.misses,
            ),
            (
                "crossdb.buffer.evictions",
                "{page}",
                "Frames evicted to make room in the budget.",
                s.evictions,
            ),
            (
                "crossdb.buffer.writebacks",
                "{page}",
                "Dirty pages written to the data files.",
                s.writebacks,
            ),
            (
                "crossdb.buffer.spills",
                "{page}",
                "Pages written to spill files: private pages and old versions.",
                s.spills,
            ),
            (
                "crossdb.buffer.stalls",
                "{page}",
                "Page reads that waited for another thread's load of the same page.",
                s.stalls,
            ),
            (
                "crossdb.buffer.prefetch.issued",
                "{page}",
                "Pages queued for prefetch ahead of a scan.",
                s.prefetch_issued,
            ),
            (
                "crossdb.buffer.prefetch.used",
                "{page}",
                "Prefetched pages that a read then used.",
                s.prefetch_used,
            ),
            (
                "crossdb.buffer.prefetch.unused",
                "{page}",
                "Prefetched pages evicted or dropped before any read used them.",
                s.prefetch_unused,
            ),
            (
                "crossdb.buffer.prefetch.failed",
                "{page}",
                "Prefetches that loaded nothing: a short, failed, damaged or cancelled read.",
                s.prefetch_failed,
            ),
        ];
        for (name, unit, description, v) in counters {
            out.push(MetricPoint {
                descriptor: Descriptor {
                    name,
                    unit,
                    description,
                },
                attributes: Vec::<Field>::new(),
                value: MetricValue::Counter(v),
            });
        }
        let gauges: [(&'static str, &'static str, u64); 5] = [
            (
                "crossdb.buffer.bytes_used",
                "Bytes of pages the buffer pool holds in memory.",
                s.bytes_used,
            ),
            (
                "crossdb.buffer.budget",
                "The buffer pool's memory budget.",
                s.budget,
            ),
            (
                "crossdb.buffer.dirty_bytes",
                "Bytes of dirty pages in memory, not yet written to the data files.",
                s.dirty_bytes,
            ),
            (
                "crossdb.buffer.spilled_bytes",
                "Bytes of pages in spill files.",
                s.spilled_bytes,
            ),
            (
                "crossdb.buffer.reserved_bytes",
                "Bytes of the budget reserved for query memory grants.",
                s.reserved_bytes,
            ),
        ];
        for (name, description, v) in gauges {
            out.push(MetricPoint {
                descriptor: Descriptor {
                    name,
                    unit: "By",
                    description,
                },
                attributes: Vec::new(),
                value: MetricValue::Gauge(v as i64),
            });
        }
    }
}
