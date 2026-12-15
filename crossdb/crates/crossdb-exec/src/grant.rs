//! Memory grants (DB 41 decision 8).
//!
//! Query memory comes from a [`MemoryBudget`]: the buffer pool's budget in the engine
//! ([`crossdb_buffer::BufferPool::reserve`]), so pages and query memory share one budget, or a [`FixedBudget`] in
//! tests and the demo. A [`QueryMemory`] is one query's broker: it caps the query's total and hands each operator
//! (on each worker) a [`Grant`]. A grant reserves from the budget in chunks as the operator grows (each [`CHUNK`] or an eighth of the
//! query's limit, whichever is smaller); when a reservation
//! fails, [`Grant::try_use`] says no and the operator spills instead. A grant returns what it holds when it is
//! dropped, so a cancelled or failed query frees its memory.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Where query memory comes from.
pub trait MemoryBudget: Send + Sync {
    /// Reserves `bytes`; false when the budget has no room.
    fn reserve(&self, bytes: u64) -> bool;
    /// Returns bytes [`MemoryBudget::reserve`] reserved.
    fn release(&self, bytes: u64);
}

impl MemoryBudget for crossdb_buffer::BufferPool {
    fn reserve(&self, bytes: u64) -> bool {
        crossdb_buffer::pool::PoolCore::reserve(self, bytes).is_ok()
    }

    fn release(&self, bytes: u64) {
        crossdb_buffer::pool::PoolCore::release(self, bytes);
    }
}

/// A budget of a fixed number of bytes.
#[derive(Debug)]
pub struct FixedBudget {
    limit: u64,
    used: AtomicU64,
}

impl FixedBudget {
    pub fn new(limit: u64) -> FixedBudget {
        FixedBudget {
            limit,
            used: AtomicU64::new(0),
        }
    }

    /// Bytes reserved now.
    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }
}

impl MemoryBudget for FixedBudget {
    fn reserve(&self, bytes: u64) -> bool {
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |u| {
                u.checked_add(bytes).filter(|n| *n <= self.limit)
            })
            .is_ok()
    }

    fn release(&self, bytes: u64) {
        let _ = self
            .used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |u| {
                Some(u.saturating_sub(bytes))
            });
    }
}

/// The most a grant reserves at a time (fewer calls into the shared budget). A chunk is also at most an eighth of
/// the query's limit, so under a small limit one operator's first chunk doesn't take the whole limit (decision 61).
pub const CHUNK: u64 = 256 * 1024;

/// One query's memory broker.
pub struct QueryMemory {
    budget: Arc<dyn MemoryBudget>,
    /// The most the query may hold at once.
    limit: u64,
    held: AtomicU64,
    peak: AtomicU64,
    /// Bytes the operators used at their peak, summed over grants (telemetry: used versus granted).
    used_peak_sum: AtomicU64,
}

impl std::fmt::Debug for QueryMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryMemory")
            .field("limit", &self.limit)
            .field("held", &self.held())
            .finish()
    }
}

impl QueryMemory {
    /// A broker over `budget`, holding at most `limit` bytes at once.
    pub fn new(budget: Arc<dyn MemoryBudget>, limit: u64) -> Arc<QueryMemory> {
        Arc::new(QueryMemory {
            budget,
            limit,
            held: AtomicU64::new(0),
            peak: AtomicU64::new(0),
            used_peak_sum: AtomicU64::new(0),
        })
    }

    /// A broker over a fixed budget of `limit` bytes.
    pub fn fixed(limit: u64) -> Arc<QueryMemory> {
        QueryMemory::new(Arc::new(FixedBudget::new(limit)), limit)
    }

    /// An operator's grant, starting empty.
    pub fn grant(self: &Arc<Self>) -> Grant {
        self.grant_capped(u64::MAX)
    }

    /// A grant that never uses more than `cap` bytes.
    pub fn grant_capped(self: &Arc<Self>, cap: u64) -> Grant {
        Grant {
            query: Arc::clone(self),
            held: 0,
            used: 0,
            peak: 0,
            cap,
        }
    }

    /// Bytes the query holds now.
    pub fn held(&self) -> u64 {
        self.held.load(Ordering::Relaxed)
    }

    /// The most the query held at once.
    pub fn peak(&self) -> u64 {
        self.peak.load(Ordering::Relaxed)
    }

    /// The operators' peak use, summed over their grants (filled in as grants are dropped).
    pub fn used_peak(&self) -> u64 {
        self.used_peak_sum.load(Ordering::Relaxed)
    }

    pub fn limit(&self) -> u64 {
        self.limit
    }

    fn take(&self, bytes: u64) -> bool {
        let ok = self
            .held
            .try_update(Ordering::AcqRel, Ordering::Acquire, |h| {
                h.checked_add(bytes).filter(|n| *n <= self.limit)
            })
            .is_ok();
        if !ok {
            return false;
        }
        if !self.budget.reserve(bytes) {
            self.held.fetch_sub(bytes, Ordering::AcqRel);
            return false;
        }
        self.peak
            .fetch_max(self.held.load(Ordering::Relaxed), Ordering::Relaxed);
        true
    }

    fn give(&self, bytes: u64) {
        if bytes > 0 {
            self.budget.release(bytes);
            self.held.fetch_sub(bytes, Ordering::AcqRel);
        }
    }
}

/// One operator's memory on one worker.
#[derive(Debug)]
pub struct Grant {
    query: Arc<QueryMemory>,
    held: u64,
    used: u64,
    peak: u64,
    /// The most the grant uses.
    cap: u64,
}

impl Grant {
    /// Counts `bytes` more as used, reserving more when needed; false (and nothing counted) when the budget or the
    /// query's limit has no room, so the operator spills.
    pub fn try_use(&mut self, bytes: u64) -> bool {
        let want = self.used + bytes;
        if want > self.cap {
            return false;
        }
        if want > self.held {
            let need = want - self.held;
            let ask = need
                .max(CHUNK.min(self.query.limit / 8))
                .min(self.cap - self.held);
            if self.query.take(ask) {
                self.held += ask;
            } else if ask > need && self.query.take(need) {
                self.held += need;
            } else {
                return false;
            }
        }
        self.used = want;
        self.peak = self.peak.max(self.used);
        true
    }

    /// Counts `bytes` as no longer used; the grant keeps them for later use.
    pub fn free(&mut self, bytes: u64) {
        self.used = self.used.saturating_sub(bytes);
    }

    /// Returns everything the grant holds to the budget.
    pub fn release(&mut self) {
        self.query.give(self.held);
        self.held = 0;
        self.used = 0;
    }

    pub fn used(&self) -> u64 {
        self.used
    }

    pub fn held(&self) -> u64 {
        self.held
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.query
            .used_peak_sum
            .fetch_add(self.peak, Ordering::Relaxed);
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_reserve_in_chunks_and_release_on_drop() {
        let budget = Arc::new(FixedBudget::new(2 * CHUNK + 10));
        let q = QueryMemory::new(budget.clone(), 16 * CHUNK);
        let mut a = q.grant();
        assert!(a.try_use(10));
        assert_eq!((a.used(), a.held(), budget.used()), (10, CHUNK, CHUNK));
        let mut b = q.grant();
        assert!(b.try_use(CHUNK));
        // The budget leaves 10 bytes: a full chunk fails, the exact need fits.
        assert!(a.try_use(CHUNK - 10 + 5));
        assert!(!a.try_use(CHUNK));
        a.free(CHUNK);
        assert!(a.try_use(CHUNK - 5));
        drop(a);
        drop(b);
        assert_eq!((q.held(), budget.used()), (0, 0));
        assert!(q.peak() > 2 * CHUNK);
    }

    #[test]
    fn under_a_small_limit_a_chunk_is_an_eighth_of_it() {
        let q = QueryMemory::fixed(256 * 1024);
        let mut a = q.grant();
        assert!(a.try_use(100));
        assert_eq!(a.held(), 32 * 1024);
        // The rest of the limit is left for the other operators.
        let mut b = q.grant();
        assert!(b.try_use(200 * 1024));
        assert_eq!(q.held(), 32 * 1024 + 200 * 1024);
    }
}
