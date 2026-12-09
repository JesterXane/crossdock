//! The protocol every design shares: the commit counter, per-worker transaction status, published snapshots, the
//! active-snapshot list garbage collection keys on, row latches and the table's row storage.
//!
//! # Timestamps (HyPer, SIGMOD 2015, §3.1)
//!
//! One counter hands out start and commit timestamps. A transaction starts at the counter's current value; a
//! committing transaction takes `fetch_add(1) + 1`, so it is greater than every start taken before it. A committed
//! change with commit timestamp `c` is visible to a snapshot started at `s` exactly when `c <= s`. While a change is
//! uncommitted, its version carries a transaction ID with bit 63 set, which is greater than every timestamp.
//!
//! # Commit status
//!
//! Each worker has one status slot. A version stamped with a transaction ID is resolved through the slot of the
//! worker in its low 16 bits. A commit moves the slot to `COMMITTING` before it takes its commit timestamp, then
//! publishes the timestamp, then stamps its versions, and only then may the worker start another transaction. A
//! reader that finds `COMMITTING` waits, so no reader whose snapshot includes the commit can miss half of it.
//!
//! # Published snapshots
//!
//! A worker publishes `BEGINNING` (0) before it reads the counter, then its start timestamp. Garbage collection reads
//! the counter *before* scanning the slots and never reclaims anything newer than that value or than any published
//! start, so a transaction that is starting can't lose a version it will need: either the scan sees its sentinel or
//! start, or it read the counter after the collector did.

use std::cell::UnsafeCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Bit 63 marks a transaction ID (an uncommitted version).
pub const UNCOMMITTED: u64 = 1 << 63;
/// The counter's first value: rows are loaded before it, and the first commit gets 2.
pub const FIRST_TS: u64 = 1;

const STATUS_ACTIVE: u64 = 0;
const STATUS_COMMITTING: u64 = 1;
const STATUS_ABORTED: u64 = u64::MAX;
/// A worker with no open transaction.
pub const IDLE: u64 = u64::MAX;
/// A worker that is starting a transaction and has not read the counter yet.
pub const BEGINNING: u64 = 0;

/// Why an operation failed. The caller must abort the transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxnError {
    /// Another transaction holds an uncommitted write on the row, or committed one after this transaction started.
    WriteConflict,
    /// The transaction is older than the age limit (DB 28 design decision 1).
    SnapshotTooOld,
}

impl std::fmt::Display for TxnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TxnError::WriteConflict => "write conflict: another transaction changed the row first",
            TxnError::SnapshotTooOld => "snapshot too old: the transaction passed the age limit",
        })
    }
}

impl std::error::Error for TxnError {}

/// The table's shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schema {
    pub rows: u64,
    pub fields: usize,
    pub field_len: usize,
}

impl Schema {
    /// YCSB's defaults: 10 fields of 100 bytes (`CoreWorkload.java`, `FIELD_COUNT_PROPERTY_DEFAULT` and
    /// `FIELD_LENGTH_PROPERTY_DEFAULT`).
    pub fn ycsb(rows: u64) -> Schema {
        Schema {
            rows,
            fields: 10,
            field_len: 100,
        }
    }

    pub fn row_len(&self) -> usize {
        self.fields * self.field_len
    }

    pub(crate) fn check(&self) {
        assert!(
            self.fields >= 1 && self.fields <= 64,
            "1 to 64 fields (one bit each in an attribute mask)"
        );
        assert!(self.field_len >= 1);
        assert!(self.rows >= 1);
    }
}

/// The value every row holds before any update: field `f` of row `r` is filled with one byte derived from both.
pub fn initial_byte(row: u64, field: usize) -> u8 {
    (row.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as u8 ^ (field as u8).wrapping_mul(37)
}

/// A clock in nanoseconds, monotonic across threads. Tests inject a manual one.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// The system's monotonic clock (`Instant`).
pub fn system_clock() -> Clock {
    let t0 = Instant::now();
    Arc::new(move || t0.elapsed().as_nanos() as u64)
}

/// Settings every design takes.
#[derive(Clone)]
pub struct Config {
    /// Snapshot age limit; `None` turns it off (the benchmark runs, decision 13).
    pub age_limit: Option<Duration>,
    /// How long a worker reuses its list of active snapshots before taking a new one (Steam, PVLDB 13(2) §4.3.1,
    /// reports 5 ms without measurable overhead). Zero takes a new list for every pruning.
    pub list_refresh: Duration,
    /// Copy-on-pin: a reader older than this is pinned (only the `hyper` store with pinning uses it).
    pub pin_after: Option<Duration>,
    pub clock: Clock,
}

impl Config {
    pub fn new() -> Config {
        Config {
            age_limit: None,
            list_refresh: Duration::from_millis(5),
            pin_after: None,
            clock: system_clock(),
        }
    }
}

impl Default for Config {
    fn default() -> Config {
        Config::new()
    }
}

/// Size counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Version records currently allocated.
    pub versions: u64,
    /// Bytes held by them (header plus data capacity).
    pub version_bytes: u64,
    /// Bytes allocated up front for versions (in-row slots), counted whether used or not.
    pub fixed_bytes: u64,
    /// Bytes held by copy-on-pin side maps.
    pub pinned_bytes: u64,
    /// The longest chain any read or update walked since the store was created.
    pub longest_chain: u64,
}

/// Pads to two cache lines so per-worker state never shares a line (adjacent-line prefetch pairs lines on x86).
#[repr(align(128))]
pub struct Padded<T>(pub T);

/// A reader-writer spin latch on one row: bit 31 is the writer, the low bits count readers.
pub struct Latch(AtomicU32);

const WRITER: u32 = 1 << 31;

impl Latch {
    pub const fn new() -> Latch {
        Latch(AtomicU32::new(0))
    }

    pub fn read(&self) -> ReadGuard<'_> {
        loop {
            let v = self.0.load(Ordering::Relaxed);
            if v & WRITER == 0
                && self
                    .0
                    .compare_exchange_weak(v, v + 1, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
            {
                return ReadGuard(self);
            }
            std::hint::spin_loop();
        }
    }

    pub fn write(&self) -> WriteGuard<'_> {
        loop {
            if self
                .0
                .compare_exchange_weak(0, WRITER, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return WriteGuard(self);
            }
            std::hint::spin_loop();
        }
    }
}

impl Default for Latch {
    fn default() -> Latch {
        Latch::new()
    }
}

pub struct ReadGuard<'a>(&'a Latch);
impl Drop for ReadGuard<'_> {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::Release);
    }
}

pub struct WriteGuard<'a>(&'a Latch);
impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        self.0.0.store(0, Ordering::Release);
    }
}

/// The table's current (newest, possibly uncommitted) row images, in one contiguous allocation.
///
/// Rows are accessed through raw pointers, never through a reference to the whole buffer, so threads holding
/// different rows' latches never alias.
pub struct Rows {
    data: Box<[UnsafeCell<u8>]>,
    row_len: usize,
}

// SAFETY: every access to a row's bytes goes through `row`/`row_mut`, whose callers hold that row's latch
// (shared for reads, exclusive for writes), so no two threads race on the same bytes.
unsafe impl Sync for Rows {}

impl Rows {
    pub fn new(schema: &Schema) -> Rows {
        let row_len = schema.row_len();
        let total = row_len
            .checked_mul(schema.rows as usize)
            .expect("table size overflows usize");
        let mut bytes = vec![0u8; total].into_boxed_slice();
        for (r, row) in bytes.chunks_exact_mut(row_len).enumerate() {
            for (f, field) in row.chunks_exact_mut(schema.field_len).enumerate() {
                field.fill(initial_byte(r as u64, f));
            }
        }
        let raw = Box::into_raw(bytes) as *mut [UnsafeCell<u8>];
        // SAFETY: `UnsafeCell<u8>` has the same in-memory representation as `u8` (std::cell::UnsafeCell docs), so the
        // allocation is a valid `[UnsafeCell<u8>]` of the same length; ownership passes from the box to this one.
        let data = unsafe { Box::from_raw(raw) };
        Rows { data, row_len }
    }

    fn ptr(&self, row: u64) -> *mut u8 {
        let start = row as usize * self.row_len;
        assert!(
            start + self.row_len <= self.data.len(),
            "row {row} out of range"
        );
        // `UnsafeCell<u8>` has the same layout as `u8`.
        UnsafeCell::raw_get(&self.data[start] as *const UnsafeCell<u8>)
    }

    /// The row's bytes.
    ///
    /// # Safety
    ///
    /// The caller holds the row's latch (shared or exclusive) for the lifetime of the slice.
    pub unsafe fn row(&self, row: u64) -> &[u8] {
        // SAFETY: `ptr` points at `row_len` initialised bytes inside `data`; the caller's latch keeps writers out.
        unsafe { std::slice::from_raw_parts(self.ptr(row), self.row_len) }
    }

    /// The row's bytes, writable.
    ///
    /// # Safety
    ///
    /// The caller holds the row's latch exclusively for the lifetime of the slice.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn row_mut(&self, row: u64) -> &mut [u8] {
        // SAFETY: as in `row`; the exclusive latch keeps every other reader and writer out.
        unsafe { std::slice::from_raw_parts_mut(self.ptr(row), self.row_len) }
    }
}

/// How a version's timestamp resolves for one transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vis {
    /// The reading transaction's own uncommitted write.
    Mine,
    /// Committed at this timestamp.
    Committed(u64),
    /// Another transaction's write that is not committed (active, or aborted and being rolled back).
    Uncommitted,
    /// The writer finished and has stamped (or is stamping) its versions: read the timestamp again.
    Retry,
}

/// One worker's transaction slot and published snapshot.
pub struct WorkerSlot {
    txn_id: AtomicU64,
    status: AtomicU64,
    seq: AtomicU64,
    start: AtomicU64,
    start_nanos: AtomicU64,
    pinned: AtomicBool,
}

/// The shared transaction state: the counter and every worker's slot.
pub struct Txns {
    clock_ts: Padded<AtomicU64>,
    slots: Box<[Padded<WorkerSlot>]>,
    pub config: Config,
}

/// A started transaction's identity, as every design records it.
#[derive(Debug, Clone, Copy)]
pub struct Begun {
    pub worker: usize,
    pub id: u64,
    pub start: u64,
    pub start_nanos: u64,
}

/// A worker's view of the active snapshots, for pruning and reclamation.
#[derive(Debug, Clone)]
pub struct ActiveList {
    /// When the list was taken (clock nanoseconds).
    pub taken: u64,
    /// The counter value read before the scan. Nothing committed after it may be merged or reclaimed on this list.
    pub list_clock: u64,
    /// Active snapshot starts, descending, without duplicates.
    pub starts: Vec<u64>,
    /// The reclamation watermark: the smallest of `list_clock` and every start. A change committed at `c <= min` is
    /// visible to every snapshot that is or will be active, so its before-image is garbage.
    pub min: u64,
}

impl ActiveList {
    /// How many listed snapshots apply (must undo) a change committed at `c`: those that started before it.
    pub fn applying(&self, c: u64) -> usize {
        // `starts` is descending: count the entries `< c` from the tail.
        self.starts.iter().rev().take_while(|&&s| s < c).count()
    }
}

impl Txns {
    pub fn new(workers: usize, config: Config) -> Txns {
        assert!((1..=0xFFFF).contains(&workers));
        let slots = (0..workers)
            .map(|_| {
                Padded(WorkerSlot {
                    txn_id: AtomicU64::new(0),
                    status: AtomicU64::new(STATUS_ABORTED),
                    seq: AtomicU64::new(0),
                    start: AtomicU64::new(IDLE),
                    start_nanos: AtomicU64::new(0),
                    pinned: AtomicBool::new(false),
                })
            })
            .collect();
        Txns {
            clock_ts: Padded(AtomicU64::new(FIRST_TS)),
            slots,
            config,
        }
    }

    pub fn workers(&self) -> usize {
        self.slots.len()
    }

    pub fn now(&self) -> u64 {
        (self.config.clock)()
    }

    /// The counter's current value.
    pub fn current(&self) -> u64 {
        self.clock_ts.0.load(Ordering::SeqCst)
    }

    /// Opens a transaction on `worker` and publishes its snapshot.
    pub fn begin(&self, worker: usize) -> Begun {
        let slot = &self.slots[worker].0;
        assert_eq!(
            slot.start.load(Ordering::Relaxed),
            IDLE,
            "worker {worker} already has a transaction open"
        );
        let seq = slot.seq.load(Ordering::Relaxed) + 1;
        slot.seq.store(seq, Ordering::Relaxed);
        let id = UNCOMMITTED | (seq << 16) | worker as u64;
        // The ID first, then the status: a reader holding the previous ID sees the ID change and re-reads the
        // version's timestamp, which the previous transaction stamped before this one could start.
        slot.txn_id.store(id, Ordering::SeqCst);
        slot.status.store(STATUS_ACTIVE, Ordering::SeqCst);
        slot.pinned.store(false, Ordering::SeqCst);
        slot.start.store(BEGINNING, Ordering::SeqCst);
        let start_nanos = self.now();
        slot.start_nanos.store(start_nanos, Ordering::SeqCst);
        let start = self.clock_ts.0.load(Ordering::SeqCst);
        slot.start.store(start, Ordering::SeqCst);
        Begun {
            worker,
            id,
            start,
            start_nanos,
        }
    }

    /// Unpublishes the snapshot of a transaction that is finished (after its versions are stamped or rolled back).
    pub fn end(&self, b: &Begun) {
        self.slots[b.worker].0.start.store(IDLE, Ordering::SeqCst);
    }

    /// Marks the start of a commit that wrote something; returns its commit timestamp.
    pub fn commit_ts(&self, b: &Begun) -> u64 {
        let slot = &self.slots[b.worker].0;
        slot.status.store(STATUS_COMMITTING, Ordering::SeqCst);
        let c = self.clock_ts.0.fetch_add(1, Ordering::SeqCst) + 1;
        slot.status.store(c, Ordering::SeqCst);
        c
    }

    /// Marks an aborted transaction (after its writes are rolled back and unlinked).
    pub fn aborted(&self, b: &Begun) {
        self.slots[b.worker]
            .0
            .status
            .store(STATUS_ABORTED, Ordering::SeqCst);
    }

    /// Excludes a pinned reader from the active lists (copy-on-pin).
    pub fn set_pinned(&self, b: &Begun) {
        self.slots[b.worker].0.pinned.store(true, Ordering::SeqCst);
    }

    /// Whether the transaction is past the age limit. Callers check after taking the row's latch, so a collector that
    /// already stopped honouring the snapshot (it read the clock earlier) is never contradicted.
    pub fn expired(&self, b: &Begun) -> bool {
        match self.config.age_limit {
            Some(limit) => self.now().saturating_sub(b.start_nanos) > limit.as_nanos() as u64,
            None => false,
        }
    }

    /// Resolves a version timestamp for the transaction with ID `me` (0 for none).
    #[inline]
    pub fn resolve(&self, ts: u64, me: u64) -> Vis {
        if ts & UNCOMMITTED == 0 {
            return Vis::Committed(ts);
        }
        if ts == me {
            return Vis::Mine;
        }
        let slot = &self.slots[(ts & 0xFFFF) as usize].0;
        loop {
            let id1 = slot.txn_id.load(Ordering::SeqCst);
            let st = slot.status.load(Ordering::SeqCst);
            let id2 = slot.txn_id.load(Ordering::SeqCst);
            if id1 != ts || id2 != ts {
                return Vis::Retry;
            }
            match st {
                STATUS_ACTIVE | STATUS_ABORTED => return Vis::Uncommitted,
                STATUS_COMMITTING => std::hint::spin_loop(),
                c => return Vis::Committed(c),
            }
        }
    }

    /// Resolves the timestamp held in `ts`, re-reading it until it settles.
    #[inline]
    pub fn resolve_atomic(&self, ts: &AtomicU64, me: u64) -> Vis {
        loop {
            match self.resolve(ts.load(Ordering::Acquire), me) {
                Vis::Retry => std::hint::spin_loop(),
                v => return v,
            }
        }
    }

    /// Takes a new list of active snapshots. Snapshots past the age limit and pinned readers are left out.
    pub fn active_list(&self) -> ActiveList {
        let taken = self.now();
        let list_clock = self.clock_ts.0.load(Ordering::SeqCst);
        let limit = self.config.age_limit.map(|l| l.as_nanos() as u64);
        let mut starts = Vec::with_capacity(self.slots.len());
        for p in self.slots.iter() {
            let slot = &p.0;
            let mut s = slot.start.load(Ordering::SeqCst);
            // A transaction between publishing `BEGINNING` and its start may read the counter before this list did,
            // so its start can be below `list_clock`. Treating it as 0 is safe for the watermark but not for pruning,
            // which must split groups at its real start: wait for it (`begin` publishes it a few instructions later).
            while s == BEGINNING {
                std::hint::spin_loop();
                s = slot.start.load(Ordering::SeqCst);
            }
            if s == IDLE {
                continue;
            }
            if slot.pinned.load(Ordering::SeqCst) {
                continue;
            }
            if let Some(limit) = limit
                && taken.saturating_sub(slot.start_nanos.load(Ordering::SeqCst)) > limit
            {
                continue;
            }
            starts.push(s);
        }
        starts.sort_unstable_by(|a, b| b.cmp(a));
        starts.dedup();
        let min = starts.last().copied().unwrap_or(u64::MAX).min(list_clock);
        ActiveList {
            taken,
            list_clock,
            starts,
            min,
        }
    }
}

/// Applies a delta (the fields set in `mask`, in ascending order, `field_len` bytes each) to a row image.
#[inline]
pub fn apply_delta(out: &mut [u8], mask: u64, data: &[u8], field_len: usize) {
    let mut m = mask;
    let mut at = 0;
    while m != 0 {
        let f = m.trailing_zeros() as usize;
        out[f * field_len..(f + 1) * field_len].copy_from_slice(&data[at..at + field_len]);
        at += field_len;
        m &= m - 1;
    }
}

/// The offset of field `f` inside a delta with attribute mask `mask`, if the delta holds it.
#[inline]
pub fn delta_offset(mask: u64, f: usize, field_len: usize) -> Option<usize> {
    if mask & (1 << f) == 0 {
        return None;
    }
    Some((mask & ((1u64 << f) - 1)).count_ones() as usize * field_len)
}

/// Merges `newer` into `older`: the result holds every field of either, taking `older`'s value where both have one
/// (applying deltas newest first means the oldest value of a field wins). Steam, PVLDB 13(2) §4.3, Algorithm 1.
pub fn merge_delta(
    older_mask: u64,
    older: &[u8],
    newer_mask: u64,
    newer: &[u8],
    field_len: usize,
) -> (u64, Vec<u8>) {
    let mask = older_mask | newer_mask;
    let mut out = Vec::with_capacity(mask.count_ones() as usize * field_len);
    let mut m = mask;
    while m != 0 {
        let f = m.trailing_zeros() as usize;
        let chunk = match delta_offset(older_mask, f, field_len) {
            Some(o) => &older[o..o + field_len],
            None => {
                let o = delta_offset(newer_mask, f, field_len).expect("field comes from one side");
                &newer[o..o + field_len]
            }
        };
        out.extend_from_slice(chunk);
        m &= m - 1;
    }
    (mask, out)
}

/// A running maximum shared by threads.
pub fn record_max(cell: &AtomicU64, v: u64) {
    if v > cell.load(Ordering::Relaxed) {
        cell.fetch_max(v, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_the_older_value() {
        // older: field 1 = [1], field 3 = [3]; newer: field 1 = [9], field 2 = [2].
        let (m, d) = merge_delta(0b1010, &[1, 3], 0b0110, &[9, 2], 1);
        assert_eq!(m, 0b1110);
        assert_eq!(d, vec![1, 2, 3]);
    }

    #[test]
    fn apply_writes_each_field_in_place() {
        let mut row = vec![0u8; 6];
        apply_delta(&mut row, 0b101, &[7, 7, 8, 8], 2);
        assert_eq!(row, vec![7, 7, 0, 0, 8, 8]);
        assert_eq!(delta_offset(0b101, 2, 2), Some(2));
        assert_eq!(delta_offset(0b101, 1, 2), None);
    }

    #[test]
    fn a_change_is_applied_by_snapshots_older_than_it() {
        let l = ActiveList {
            taken: 0,
            list_clock: 50,
            starts: vec![40, 20, 10],
            min: 10,
        };
        assert_eq!(l.applying(50), 3);
        assert_eq!(l.applying(25), 2);
        assert_eq!(l.applying(20), 1);
        assert_eq!(l.applying(10), 0);
    }
}
