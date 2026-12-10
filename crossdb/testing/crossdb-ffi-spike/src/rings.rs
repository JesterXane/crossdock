//! Candidates 1 and 2: a submission ring and a completion ring in shared memory (io_uring's design across the FFI).
//!
//! # Layout (version 1)
//!
//! One block ([`crate::mem::Shared`]), every offset a multiple of 128:
//!
//! | Offset | Size | Content |
//! | -- | -- | -- |
//! | 0 | 128 | [`RingConfig`]: magic, version, entry counts, offsets, total size |
//! | 128 | 128 | `sq_tail` (`u32`, written by the caller) |
//! | 256 | 128 | `sq_head` (`u32`, written by the engine) |
//! | 384 | 128 | `cq_tail` (`u32`, written by the engine) |
//! | 512 | 128 | `cq_head` (`u32`, written by the caller) |
//! | 640 | 128 | `engine_sleeping` (`u32`, written by the engine) |
//! | 768 | 128 | `caller_waiting` (`u32`, written by the `spike_ring_wait` export on the caller's thread) |
//! | `sq_offset` | 32 × entries | [`Sqe`] |
//! | `cq_offset` | 32 × entries | [`crate::mem::Cqe`] |
//! | `payload_offset` | [`MAX_PAYLOAD`] × entries | each submission slot's payload |
//!
//! Counters are free-running `u32`s; a counter's slot is `counter & (entries - 1)`.
//!
//! # Protocol
//!
//! - **Submit (caller).** Check room (`sq_tail - sq_head + n <= entries`, `sq_head` read with Acquire). Write the
//!   entry's statements as consecutive SQEs, [`FLAG_MORE`] on all but the last, with their payloads in the matching
//!   payload slots. Publish with a Release store of `sq_tail`. A SeqCst fence, then read `engine_sleeping`; if set,
//!   ring the doorbell (`spike_ring_doorbell`).
//! - **Take (engine).** Acquire-load `sq_tail`, read SQEs and payloads up to it, then Release-store `sq_head`. An entry
//!   is never split, because the caller publishes `sq_tail` only after an entry's last statement.
//! - **Complete (engine).** Write one CQE per statement, then Release-store `cq_tail`. A SeqCst fence, then read
//!   `caller_waiting`; if set, unpark the caller.
//! - **Reap (caller).** Acquire-load `cq_tail`, read CQEs, Release-store `cq_head`.
//! - **Sleep.** Each side sets its flag, fences (SeqCst), checks its ring once more, and only then parks
//!   ([`crate::wake`]).
//!
//! The caller keeps at most `entries` statements outstanding, so the completion ring (the same size) never overflows.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering, fence};
use std::time::{Duration, Instant};

use crate::engine::{EngineSide, EntryRef, SpinBudget, Taken};
use crate::mem::{Cqe, FLAG_MORE, LINE, Line, Shared, round_up};
use crate::wake::Wake;
use crate::work::{MAX_PAYLOAD, checksum};

/// "SQCQ" in ASCII, little-endian.
pub const RING_MAGIC: u32 = u32::from_le_bytes(*b"SQCQ");
pub const RING_VERSION: u32 = 1;

/// The first line of a ring block. `#[repr(C)]`; .NET reads it to find everything else.
#[repr(C, align(128))]
#[derive(Debug, Clone, Copy)]
pub struct RingConfig {
    pub magic: u32,
    pub version: u32,
    pub entries: u32,
    pub max_payload: u32,
    pub sq_offset: u32,
    pub cq_offset: u32,
    pub payload_offset: u32,
    pub total_size: u32,
}

/// A submission-ring entry: one statement. `#[repr(C)]`, 32 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Sqe {
    pub tag: u64,
    /// 0: a no-op statement (the only kind in the spike).
    pub op: u32,
    pub flags: u32,
    pub payload_len: u32,
    pub reserved: u32,
    pub reserved2: u64,
}

const OFF_SQ_TAIL: usize = LINE;
const OFF_SQ_HEAD: usize = 2 * LINE;
const OFF_CQ_TAIL: usize = 3 * LINE;
const OFF_CQ_HEAD: usize = 4 * LINE;
const OFF_ENGINE_SLEEPING: usize = 5 * LINE;
const OFF_CALLER_WAITING: usize = 6 * LINE;
const HEADER: usize = 7 * LINE;

/// The block and the threads to wake, shared by both sides.
pub struct RingShared {
    mem: Shared,
    config: RingConfig,
    pub wake: Wake,
}

impl RingShared {
    /// A ring of `entries` statements (a power of two, 2 to 65,536).
    pub fn new(entries: u32) -> Arc<RingShared> {
        assert!(entries.is_power_of_two() && (2..=65_536).contains(&entries));
        let n = entries as usize;
        let sq_offset = HEADER;
        let cq_offset = round_up(sq_offset + n * std::mem::size_of::<Sqe>());
        let payload_offset = round_up(cq_offset + n * std::mem::size_of::<Cqe>());
        let total = round_up(payload_offset + n * MAX_PAYLOAD);
        let config = RingConfig {
            magic: RING_MAGIC,
            version: RING_VERSION,
            entries,
            max_payload: MAX_PAYLOAD as u32,
            sq_offset: sq_offset as u32,
            cq_offset: cq_offset as u32,
            payload_offset: payload_offset as u32,
            total_size: total as u32,
        };
        let mem = Shared::new(total);
        // SAFETY: offset 0 is aligned to 128 and the block is at least HEADER bytes; nothing else accesses the block
        // yet, so this plain write cannot race.
        unsafe { mem.base().cast::<RingConfig>().write(config) };
        Arc::new(RingShared {
            mem,
            config,
            wake: Wake::default(),
        })
    }

    pub fn config(&self) -> RingConfig {
        self.config
    }

    pub fn base(&self) -> *mut u8 {
        self.mem.base()
    }

    fn line(&self, offset: usize) -> &AtomicU32 {
        // SAFETY: every OFF_* constant is a multiple of 128 below HEADER, inside the block, and zeroed memory is a
        // valid `Line`.
        unsafe { &self.mem.at::<Line>(offset).v }
    }

    fn mask(&self) -> u32 {
        self.config.entries - 1
    }

    fn sqe(&self, counter: u32) -> *mut Sqe {
        let i = (counter & self.mask()) as usize;
        self.mem
            .ptr(self.config.sq_offset as usize + i * std::mem::size_of::<Sqe>())
            .cast()
    }

    fn cqe(&self, counter: u32) -> *mut Cqe {
        let i = (counter & self.mask()) as usize;
        self.mem
            .ptr(self.config.cq_offset as usize + i * std::mem::size_of::<Cqe>())
            .cast()
    }

    fn payload(&self, counter: u32) -> *mut u8 {
        let i = (counter & self.mask()) as usize;
        self.mem
            .ptr(self.config.payload_offset as usize + i * MAX_PAYLOAD)
    }

    pub fn sq_tail(&self) -> &AtomicU32 {
        self.line(OFF_SQ_TAIL)
    }
    pub fn sq_head(&self) -> &AtomicU32 {
        self.line(OFF_SQ_HEAD)
    }
    pub fn cq_tail(&self) -> &AtomicU32 {
        self.line(OFF_CQ_TAIL)
    }
    pub fn cq_head(&self) -> &AtomicU32 {
        self.line(OFF_CQ_HEAD)
    }
    pub fn engine_sleeping(&self) -> &AtomicU32 {
        self.line(OFF_ENGINE_SLEEPING)
    }
    pub fn caller_waiting(&self) -> &AtomicU32 {
        self.line(OFF_CALLER_WAITING)
    }

    /// The blocking half of the caller's wait (`spike_ring_wait`): returns once the completion ring is not empty.
    /// The caller has already looked (and, for spin-then-park, spun) before calling this.
    pub fn wait_for_completion(&self) {
        self.wake.set_caller_current();
        self.caller_waiting().store(1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        while self.cq_tail().load(Ordering::Acquire) == self.cq_head().load(Ordering::Relaxed) {
            std::thread::park();
        }
        self.caller_waiting().store(0, Ordering::Relaxed);
    }
}

/// The engine's side.
pub struct RingEngine {
    sh: Arc<RingShared>,
    sq_head: u32,
    cq_tail: u32,
}

impl RingEngine {
    pub fn new(sh: Arc<RingShared>) -> RingEngine {
        RingEngine {
            sh,
            sq_head: 0,
            cq_tail: 0,
        }
    }
}

impl EngineSide for RingEngine {
    fn take(&mut self, into: &mut Taken) -> bool {
        let tail = self.sh.sq_tail().load(Ordering::Acquire);
        if tail == self.sq_head {
            return false;
        }
        let mut open = false;
        while self.sq_head != tail {
            // SAFETY: slots in `sq_head..tail` were written by the caller before its Release store of `sq_tail`,
            // which our Acquire load synchronizes with; the caller does not touch them again until our Release
            // store of `sq_head` passes them.
            let sqe = unsafe { self.sh.sqe(self.sq_head).read() };
            let len = (sqe.payload_len as usize).min(MAX_PAYLOAD);
            // SAFETY: as above, for the slot's payload bytes; `len` is clamped to the slot's size.
            let payload = unsafe { std::slice::from_raw_parts(self.sh.payload(self.sq_head), len) };
            if !open {
                into.entries.push(EntryRef {
                    tag: sqe.tag,
                    start: into.results.len() as u32,
                    count: 0,
                });
            }
            into.results.push(checksum(payload));
            if let Some(e) = into.entries.last_mut() {
                e.count += 1;
            }
            open = sqe.flags & FLAG_MORE != 0;
            self.sq_head = self.sq_head.wrapping_add(1);
        }
        debug_assert!(!open, "the caller published part of an entry");
        self.sh.sq_head().store(self.sq_head, Ordering::Release);
        true
    }

    fn complete(&mut self, entries: &[EntryRef], results: &[u64]) {
        let n = self.sh.config.entries;
        for e in entries {
            // The caller keeps at most `entries` statements outstanding, so this wait never happens in a correct
            // run; it protects against a caller that breaks the rule.
            while self
                .cq_tail
                .wrapping_sub(self.sh.cq_head().load(Ordering::Acquire))
                .wrapping_add(e.count)
                > n
            {
                std::hint::spin_loop();
            }
            for i in 0..e.count {
                let cqe = Cqe {
                    tag: e.tag,
                    result: results[(e.start + i) as usize],
                    index: i,
                    flags: if i + 1 < e.count { FLAG_MORE } else { 0 },
                    reserved: 0,
                };
                // SAFETY: the slot is free (checked above: the caller's Release store of `cq_head` past it happened
                // before our Acquire load) and only the engine writes completion slots.
                unsafe { self.sh.cqe(self.cq_tail).write(cqe) };
                self.cq_tail = self.cq_tail.wrapping_add(1);
            }
        }
        self.sh.cq_tail().store(self.cq_tail, Ordering::Release);
        fence(Ordering::SeqCst);
        if self.sh.caller_waiting().load(Ordering::Relaxed) != 0 {
            self.sh.wake.wake_caller();
        }
    }

    fn has_work(&mut self) -> bool {
        self.sh.sq_tail().load(Ordering::Acquire) != self.sq_head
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

/// A Rust caller, the same protocol as the .NET one (`benchmarks/Crossdock.CrossDb.Transport.Spike`). The tests and
/// the Miri run drive the rings through it.
pub struct RingCaller {
    sh: Arc<RingShared>,
    sq_tail: u32,
    cq_head: u32,
    max_spin: Duration,
    spin: SpinBudget,
}

impl RingCaller {
    /// `max_spin_ns` 0: the event policy (look once, then wait); otherwise spin-then-park with that cap.
    pub fn new(sh: Arc<RingShared>, max_spin_ns: u32) -> RingCaller {
        RingCaller {
            sh,
            sq_tail: 0,
            cq_head: 0,
            max_spin: Duration::from_nanos(u64::from(max_spin_ns)),
            spin: SpinBudget::new(max_spin_ns),
        }
    }

    /// Submits one entry of `payloads.len()` statements (1 to `entries`). Returns `false` if there is no room.
    pub fn submit(&mut self, tag: u64, payloads: &[&[u8]]) -> bool {
        let n = payloads.len() as u32;
        assert!(n >= 1 && n <= self.sh.config.entries);
        let head = self.sh.sq_head().load(Ordering::Acquire);
        if self.sq_tail.wrapping_sub(head).wrapping_add(n) > self.sh.config.entries {
            return false;
        }
        for (i, p) in payloads.iter().enumerate() {
            let len = p.len().min(MAX_PAYLOAD);
            let sqe = Sqe {
                tag,
                op: 0,
                flags: if (i as u32) + 1 < n { FLAG_MORE } else { 0 },
                payload_len: len as u32,
                reserved: 0,
                reserved2: 0,
            };
            // SAFETY: the slot is free (room was checked against `sq_head`, whose Release store by the engine our
            // Acquire load saw), and only the caller writes submission slots and payloads.
            unsafe {
                self.sh.sqe(self.sq_tail).write(sqe);
                std::ptr::copy_nonoverlapping(p.as_ptr(), self.sh.payload(self.sq_tail), len);
            }
            self.sq_tail = self.sq_tail.wrapping_add(1);
        }
        self.sh.sq_tail().store(self.sq_tail, Ordering::Release);
        fence(Ordering::SeqCst);
        if self.sh.engine_sleeping().load(Ordering::Relaxed) != 0 {
            self.sh.wake.wake_engine();
        }
        true
    }

    /// Appends every available completion to `out`; returns how many.
    pub fn reap(&mut self, out: &mut Vec<Cqe>) -> usize {
        let tail = self.sh.cq_tail().load(Ordering::Acquire);
        let mut n = 0;
        while self.cq_head != tail {
            // SAFETY: slots in `cq_head..tail` were written before the engine's Release store of `cq_tail`, which our
            // Acquire load synchronizes with; the engine does not reuse them until our Release store of `cq_head`.
            out.push(unsafe { self.sh.cqe(self.cq_head).read() });
            self.cq_head = self.cq_head.wrapping_add(1);
            n += 1;
        }
        if n > 0 {
            self.sh.cq_head().store(self.cq_head, Ordering::Release);
        }
        n
    }

    /// Waits for at least one completion and appends what is available.
    pub fn wait(&mut self, out: &mut Vec<Cqe>) -> usize {
        let n = self.reap(out);
        if n > 0 {
            return n;
        }
        if !self.max_spin.is_zero() {
            let start = Instant::now();
            let budget = self.spin.budget();
            while start.elapsed() < budget {
                if self.sh.cq_tail().load(Ordering::Acquire) != self.cq_head {
                    self.spin.record(start.elapsed());
                    return self.reap(out);
                }
                std::hint::spin_loop();
            }
            self.sh.wait_for_completion();
            self.spin.record(start.elapsed());
            return self.reap(out);
        }
        self.sh.wait_for_completion();
        self.reap(out)
    }
}
