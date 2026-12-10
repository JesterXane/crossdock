//! Candidate 3 (a conjecture): in-place completion. One array of 64-byte slots. The engine writes a statement's
//! result into the slot that carried the request, and flips the slot's state, so a no-op round trip moves one cache
//! line to the engine and the same line back, instead of touching separate submission and completion rings and
//! their four counters.
//!
//! # Layout (version 1)
//!
//! | Offset | Size | Content |
//! | -- | -- | -- |
//! | 0 | 128 | [`InPlaceConfig`] |
//! | 128 | 128 | `engine_sleeping` (`u32`) |
//! | 256 | 128 | `caller_waiting` (`u32`) |
//! | 384 | 128 | `done_count` (`u32`, written by the engine after each completed entry) |
//! | `slot_offset` | 64 × slots | [`Slot`] |
//! | `payload_offset` | [`MAX_PAYLOAD`] × slots | each slot's payload |
//!
//! # Protocol
//!
//! - **Submit (caller).** The caller allocates slots strictly in order, from its own cursor. An entry of `n`
//!   statements takes the next `n` slots (wrapping), and only if all are [`FREE`]. It writes the followers (slots 2
//!   to `n`: payload, length, [`FLAG_MORE`] on all but the last, state [`FOLLOWER`]) first, then the first slot (tag,
//!   `batch_len = n`, payload), and publishes it with a Release store of its state, [`REQUEST`]. Then the doorbell
//!   check, as in the rings.
//! - **Take (engine).** Its cursor follows the same order. If the slot at the cursor is [`REQUEST`] (Acquire), it
//!   reads the entry's `n` slots, marks the first slot [`TAKEN`] (so a cursor that laps the array while the entry is
//!   still held never takes it again), and advances by `n`.
//! - **Complete (engine).** It writes every statement's result into its slot, then Release-stores [`DONE`] into the
//!   first slot, then Release-stores `done_count + 1`, fences (SeqCst) and wakes a waiting caller.
//! - **Reap (caller).** For each outstanding entry, Acquire-load the first slot's state; on [`DONE`], read the
//!   results and set all its slots [`FREE`] (Release). Entries may finish in any order.
//! - **Wait.** The caller reads `done_count` (Acquire) **before** it looks at its slots, then, if nothing was done,
//!   calls `spike_inplace_wait(seen)`, which parks until `done_count` differs from `seen`. A completion between the
//!   read and the look is found by the look; one after the look changes `done_count`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering, fence};
use std::time::{Duration, Instant};

use crate::engine::{EngineSide, EntryRef, SpinBudget, Taken};
use crate::mem::{Cqe, FLAG_MORE, LINE, Line, Shared, round_up};
use crate::wake::Wake;
use crate::work::{MAX_PAYLOAD, checksum};

/// "INPL" in ASCII, little-endian.
pub const INPLACE_MAGIC: u32 = u32::from_le_bytes(*b"INPL");
pub const INPLACE_VERSION: u32 = 1;

pub const FREE: u32 = 0;
pub const REQUEST: u32 = 1;
pub const DONE: u32 = 2;
/// A follower slot of an entry (statements 2 to `n`): in use, but not where an entry starts.
pub const FOLLOWER: u32 = 3;
/// An entry the engine has taken and not yet completed.
pub const TAKEN: u32 = 4;

#[repr(C, align(128))]
#[derive(Debug, Clone, Copy)]
pub struct InPlaceConfig {
    pub magic: u32,
    pub version: u32,
    pub slots: u32,
    pub max_payload: u32,
    pub slot_offset: u32,
    pub payload_offset: u32,
    pub total_size: u32,
    pub reserved: u32,
}

/// One statement's slot. `#[repr(C)]`, 64 bytes, aligned to 64.
#[repr(C, align(64))]
pub struct Slot {
    pub state: AtomicU32,
    pub flags: u32,
    pub tag: u64,
    pub result: u64,
    pub payload_len: u32,
    /// In an entry's first slot: the number of statements in the entry.
    pub batch_len: u32,
    pub reserved: [u64; 4],
}

const OFF_ENGINE_SLEEPING: usize = LINE;
const OFF_CALLER_WAITING: usize = 2 * LINE;
const OFF_DONE_COUNT: usize = 3 * LINE;
const HEADER: usize = 4 * LINE;

pub struct InPlaceShared {
    mem: Shared,
    config: InPlaceConfig,
    pub wake: Wake,
}

impl InPlaceShared {
    pub fn new(slots: u32) -> Arc<InPlaceShared> {
        assert!(slots.is_power_of_two() && (2..=65_536).contains(&slots));
        let n = slots as usize;
        let slot_offset = HEADER;
        let payload_offset = round_up(slot_offset + n * std::mem::size_of::<Slot>());
        let total = round_up(payload_offset + n * MAX_PAYLOAD);
        let config = InPlaceConfig {
            magic: INPLACE_MAGIC,
            version: INPLACE_VERSION,
            slots,
            max_payload: MAX_PAYLOAD as u32,
            slot_offset: slot_offset as u32,
            payload_offset: payload_offset as u32,
            total_size: total as u32,
            reserved: 0,
        };
        let mem = Shared::new(total);
        // SAFETY: offset 0 is aligned and in bounds; nothing else sees the block yet.
        unsafe { mem.base().cast::<InPlaceConfig>().write(config) };
        Arc::new(InPlaceShared {
            mem,
            config,
            wake: Wake::default(),
        })
    }

    pub fn config(&self) -> InPlaceConfig {
        self.config
    }

    pub fn base(&self) -> *mut u8 {
        self.mem.base()
    }

    fn line(&self, offset: usize) -> &AtomicU32 {
        // SAFETY: the OFF_* constants are multiples of 128 inside the header; zeroed memory is a valid `Line`.
        unsafe { &self.mem.at::<Line>(offset).v }
    }

    pub fn engine_sleeping(&self) -> &AtomicU32 {
        self.line(OFF_ENGINE_SLEEPING)
    }
    pub fn caller_waiting(&self) -> &AtomicU32 {
        self.line(OFF_CALLER_WAITING)
    }
    pub fn done_count(&self) -> &AtomicU32 {
        self.line(OFF_DONE_COUNT)
    }

    fn index(&self, i: u32) -> usize {
        (i & (self.config.slots - 1)) as usize
    }

    /// The slot at position `i` (taken modulo the slot count).
    pub fn slot(&self, i: u32) -> *mut Slot {
        self.mem
            .ptr(self.config.slot_offset as usize + self.index(i) * std::mem::size_of::<Slot>())
            .cast()
    }

    /// The state of slot `i`.
    pub fn state(&self, i: u32) -> &AtomicU32 {
        // SAFETY: the slot pointer is aligned (64) and in bounds; its first field is an `AtomicU32`, accessed only
        // atomically by both sides.
        unsafe { &(*self.slot(i)).state }
    }

    fn payload(&self, i: u32) -> *mut u8 {
        self.mem
            .ptr(self.config.payload_offset as usize + self.index(i) * MAX_PAYLOAD)
    }

    /// The blocking half of the caller's wait (`spike_inplace_wait`).
    pub fn wait_for_done(&self, seen: u32) {
        self.wake.set_caller_current();
        self.caller_waiting().store(1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        while self.done_count().load(Ordering::Acquire) == seen {
            std::thread::park();
        }
        self.caller_waiting().store(0, Ordering::Relaxed);
    }
}

/// The engine's side. `EntryRef::tag` holds the entry's first slot position, not the caller's tag (which stays in
/// the slot).
pub struct InPlaceEngine {
    sh: Arc<InPlaceShared>,
    cursor: u32,
    done: u32,
}

impl InPlaceEngine {
    pub fn new(sh: Arc<InPlaceShared>) -> InPlaceEngine {
        InPlaceEngine {
            sh,
            cursor: 0,
            done: 0,
        }
    }
}

impl EngineSide for InPlaceEngine {
    fn take(&mut self, into: &mut Taken) -> bool {
        let mut any = false;
        while self.sh.state(self.cursor).load(Ordering::Acquire) == REQUEST {
            let first = self.cursor;
            // SAFETY: the caller wrote the whole entry (followers first) before its Release store of the first
            // slot's state, which our Acquire load saw; it does not touch these slots until we mark the entry DONE.
            let n = unsafe { (*self.sh.slot(first)).batch_len }.clamp(1, self.sh.config.slots);
            into.entries.push(EntryRef {
                tag: u64::from(first),
                start: into.results.len() as u32,
                count: n,
            });
            for k in 0..n {
                let i = first.wrapping_add(k);
                // SAFETY: as above, for every slot of the entry and its payload; the length is clamped.
                let len = unsafe { (*self.sh.slot(i)).payload_len as usize }.min(MAX_PAYLOAD);
                // SAFETY: as above.
                let payload = unsafe { std::slice::from_raw_parts(self.sh.payload(i), len) };
                into.results.push(checksum(payload));
            }
            self.sh.state(first).store(TAKEN, Ordering::Relaxed);
            self.cursor = first.wrapping_add(n);
            any = true;
        }
        any
    }

    fn complete(&mut self, entries: &[EntryRef], results: &[u64]) {
        for e in entries {
            let first = e.tag as u32;
            for k in 0..e.count {
                // SAFETY: the engine owns the entry's slots from take until the DONE store below; the caller reads
                // them only after seeing DONE (Acquire).
                unsafe {
                    (*self.sh.slot(first.wrapping_add(k))).result = results[(e.start + k) as usize]
                };
            }
            self.sh.state(first).store(DONE, Ordering::Release);
            self.done = self.done.wrapping_add(1);
        }
        self.sh.done_count().store(self.done, Ordering::Release);
        fence(Ordering::SeqCst);
        if self.sh.caller_waiting().load(Ordering::Relaxed) != 0 {
            self.sh.wake.wake_caller();
        }
    }

    fn has_work(&mut self) -> bool {
        self.sh.state(self.cursor).load(Ordering::Acquire) == REQUEST
    }

    fn prepare_sleep(&mut self) -> bool {
        self.sh.engine_sleeping().store(1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        if self.has_work() {
            self.sh.engine_sleeping().store(0, Ordering::Relaxed);
            return false;
        }
        true
    }

    fn finish_sleep(&self) {
        self.sh.engine_sleeping().store(0, Ordering::Relaxed);
    }

    fn on_start(&mut self) {
        self.sh.wake.set_engine_current();
    }
}

/// A Rust caller with the .NET caller's protocol, for the tests and Miri.
pub struct InPlaceCaller {
    sh: Arc<InPlaceShared>,
    cursor: u32,
    /// Outstanding entries: (first slot position, statement count), oldest first.
    outstanding: VecDeque<(u32, u32)>,
    max_spin: Duration,
    spin: SpinBudget,
}

impl InPlaceCaller {
    pub fn new(sh: Arc<InPlaceShared>, max_spin_ns: u32) -> InPlaceCaller {
        InPlaceCaller {
            sh,
            cursor: 0,
            outstanding: VecDeque::new(),
            max_spin: Duration::from_nanos(u64::from(max_spin_ns)),
            spin: SpinBudget::new(max_spin_ns),
        }
    }

    pub fn submit(&mut self, tag: u64, payloads: &[&[u8]]) -> bool {
        let n = payloads.len() as u32;
        assert!(n >= 1 && n <= self.sh.config.slots);
        for k in 0..n {
            if self
                .sh
                .state(self.cursor.wrapping_add(k))
                .load(Ordering::Acquire)
                != FREE
            {
                return false;
            }
        }
        let first = self.cursor;
        for (k, p) in payloads.iter().enumerate().rev() {
            let i = first.wrapping_add(k as u32);
            let len = p.len().min(MAX_PAYLOAD);
            // SAFETY: the slot is FREE (seen with Acquire after the caller's own Release store that freed it, or
            // never used), so the engine is not reading it; only the caller writes request fields.
            unsafe {
                let s = self.sh.slot(i);
                (*s).flags = if (k as u32) + 1 < n { FLAG_MORE } else { 0 };
                (*s).tag = tag;
                (*s).result = 0;
                (*s).payload_len = len as u32;
                (*s).batch_len = if k == 0 { n } else { 0 };
                std::ptr::copy_nonoverlapping(p.as_ptr(), self.sh.payload(i), len);
            }
            if k > 0 {
                self.sh.state(i).store(FOLLOWER, Ordering::Relaxed);
            }
        }
        self.sh.state(first).store(REQUEST, Ordering::Release);
        self.cursor = first.wrapping_add(n);
        self.outstanding.push_back((first, n));
        fence(Ordering::SeqCst);
        if self.sh.engine_sleeping().load(Ordering::Relaxed) != 0 {
            self.sh.wake.wake_engine();
        }
        true
    }

    pub fn reap(&mut self, out: &mut Vec<Cqe>) -> usize {
        let mut found = 0;
        let mut k = 0;
        while k < self.outstanding.len() {
            let (first, n) = self.outstanding[k];
            if self.sh.state(first).load(Ordering::Acquire) != DONE {
                k += 1;
                continue;
            }
            for j in 0..n {
                let i = first.wrapping_add(j);
                let (tag, result) =
                    // SAFETY: the engine wrote every result before its Release store of DONE, which we saw.
                    unsafe { ((*self.sh.slot(first)).tag, (*self.sh.slot(i)).result) };
                out.push(Cqe {
                    tag,
                    result,
                    index: j,
                    flags: if j + 1 < n { FLAG_MORE } else { 0 },
                    reserved: 0,
                });
            }
            for j in (0..n).rev() {
                self.sh
                    .state(first.wrapping_add(j))
                    .store(FREE, Ordering::Release);
            }
            self.outstanding.remove(k);
            found += 1;
        }
        found
    }

    pub fn wait(&mut self, out: &mut Vec<Cqe>) -> usize {
        let start = Instant::now();
        let seen = self.sh.done_count().load(Ordering::Acquire);
        let n = self.reap(out);
        if n > 0 || self.outstanding.is_empty() {
            return n;
        }
        if !self.max_spin.is_zero() {
            let budget = self.spin.budget();
            while start.elapsed() < budget {
                if self.sh.done_count().load(Ordering::Acquire) != seen {
                    self.spin.record(start.elapsed());
                    return self.reap(out);
                }
                std::hint::spin_loop();
            }
        }
        self.sh.wait_for_done(seen);
        if !self.max_spin.is_zero() {
            self.spin.record(start.elapsed());
        }
        self.reap(out)
    }
}
