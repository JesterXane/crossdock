//! The proven design and the platform option.
//!
//! **Proven design: queue exports.** The caller submits each entry with one exported call (`spike_q_submit`), which
//! copies the statements into a single-producer single-consumer queue (`crossdb_prims::spsc`, the queue DB 3's
//! runtime uses between cores). The engine pushes one [`Cqe`] per statement into a second queue, and the caller
//! copies completions out with `spike_q_poll` (non-blocking) or `spike_q_wait` (blocking). This is the shape of
//! a conventional C client API with an asynchronous mode, for example PostgreSQL's libpq (`PQsendQuery`,
//! `PQconsumeInput` and `PQgetResult`, "Asynchronous Command Processing", PostgreSQL documentation, chapter 34.4):
//! every request and every result crosses the boundary through a call.
//!
//! **Platform option: callbacks.** The same submission queue, but the engine calls a function pointer for every
//! completion, on the engine thread. From .NET that pointer is an `[UnmanagedCallersOnly]` method, which the
//! runtime lets native code call directly ("Native interoperability best practices", learn.microsoft.com).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering, fence};

use crossdb_prims::spsc::{self, Consumer, Producer};

use crate::engine::{EngineSide, EntryRef, Taken};
use crate::mem::{Cqe, FLAG_MORE, Line};
use crate::wake::Wake;
use crate::work::{MAX_PAYLOAD, checksum};

/// One statement as it travels through the submission queue.
#[derive(Clone, Copy)]
pub struct Statement {
    pub tag: u64,
    pub flags: u32,
    pub len: u32,
    pub payload: [u8; MAX_PAYLOAD],
}

/// A completion callback: `(context, completion)`. Called on the engine thread.
///
/// # Safety
///
/// The engine calls it with the `context` given at creation and a `completion` valid only for that call. The
/// callback must not unwind across the C ABI, and must not keep the `completion` pointer after it returns.
pub type CompletionFn = unsafe extern "C" fn(*mut core::ffi::c_void, *const Cqe);

/// The flags both sides read; kept on their own lines.
#[derive(Default)]
pub struct QueueFlags {
    pub engine_sleeping: Line,
    pub caller_waiting: Line,
    pub wake: Wake,
}

impl Default for Line {
    fn default() -> Line {
        Line {
            v: AtomicU32::new(0),
        }
    }
}

/// How completions reach the caller.
pub enum Delivery {
    Queue(Producer<Cqe>),
    Callback {
        f: CompletionFn,
        context: *mut core::ffi::c_void,
    },
}

/// The engine's side.
pub struct QueueEngine {
    sq: Consumer<Statement>,
    out: Delivery,
    flags: Arc<QueueFlags>,
}

// SAFETY: `QueueEngine` moves to the engine thread once. Its `Consumer` and `Producer` are `Send`; the callback is a
// plain function pointer and its context a pointer the caller promised (`spike_cb_create`'s contract) may be used
// from the engine thread.
unsafe impl Send for QueueEngine {}

/// The caller's side.
pub struct QueueCaller {
    sq: Producer<Statement>,
    cq: Option<Consumer<Cqe>>,
    pub flags: Arc<QueueFlags>,
}

/// A queue pair for `entries` statements in flight.
pub fn queue_pair(
    entries: usize,
    callback: Option<(CompletionFn, *mut core::ffi::c_void)>,
) -> (QueueCaller, QueueEngine) {
    let (sq_tx, sq_rx) = spsc::channel::<Statement>(entries);
    let flags = Arc::new(QueueFlags::default());
    let (cq, out) = match callback {
        Some((f, context)) => (None, Delivery::Callback { f, context }),
        None => {
            let (tx, rx) = spsc::channel::<Cqe>(entries);
            (Some(rx), Delivery::Queue(tx))
        }
    };
    (
        QueueCaller {
            sq: sq_tx,
            cq,
            flags: Arc::clone(&flags),
        },
        QueueEngine {
            sq: sq_rx,
            out,
            flags,
        },
    )
}

impl QueueCaller {
    /// Submits one entry. Returns `false` if the queue lacks room for all its statements.
    pub fn submit(&mut self, tag: u64, payloads: &[&[u8]]) -> bool {
        let n = payloads.len();
        assert!(n >= 1 && n <= self.sq.capacity());
        if !self.sq.has_room() {
            return false;
        }
        // `has_room` only says one slot is free; check for the whole entry by pushing and refusing to split. The
        // caller keeps at most `capacity` statements outstanding, so in a correct run every push succeeds.
        for (i, p) in payloads.iter().enumerate() {
            let len = p.len().min(MAX_PAYLOAD);
            let mut s = Statement {
                tag,
                flags: if i + 1 < n { FLAG_MORE } else { 0 },
                len: len as u32,
                payload: [0; MAX_PAYLOAD],
            };
            s.payload[..len].copy_from_slice(&p[..len]);
            while self.sq.push(s).is_err() {
                std::hint::spin_loop();
            }
        }
        fence(Ordering::SeqCst);
        if self.flags.engine_sleeping.v.load(Ordering::Relaxed) != 0 {
            self.flags.wake.wake_engine();
        }
        true
    }

    /// Copies available completions into `out` (queue delivery only); returns how many.
    pub fn poll(&mut self, out: &mut [Cqe]) -> usize {
        let Some(cq) = self.cq.as_mut() else {
            return 0;
        };
        let mut n = 0;
        while n < out.len() {
            match cq.pop() {
                Some(c) => {
                    out[n] = c;
                    n += 1;
                }
                None => break,
            }
        }
        n
    }

    /// Blocks until at least one completion is available, then copies them out.
    pub fn wait(&mut self, out: &mut [Cqe]) -> usize {
        let n = self.poll(out);
        if n > 0 || self.cq.is_none() {
            return n;
        }
        self.flags.wake.set_caller_current();
        self.flags.caller_waiting.v.store(1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        loop {
            let n = self.poll(out);
            if n > 0 {
                self.flags.caller_waiting.v.store(0, Ordering::Relaxed);
                return n;
            }
            std::thread::park();
        }
    }
}

impl EngineSide for QueueEngine {
    fn take(&mut self, into: &mut Taken) -> bool {
        let mut any = false;
        let mut open = false;
        loop {
            if !open && into.entries.len() >= 4096 {
                break;
            }
            let Some(s) = self.sq.pop() else {
                // The caller pushes an entry's statements back to back, so a partly read entry finishes soon.
                if open {
                    std::hint::spin_loop();
                    continue;
                }
                break;
            };
            if !open {
                into.entries.push(EntryRef {
                    tag: s.tag,
                    start: into.results.len() as u32,
                    count: 0,
                });
            }
            let len = (s.len as usize).min(MAX_PAYLOAD);
            into.results.push(checksum(&s.payload[..len]));
            if let Some(e) = into.entries.last_mut() {
                e.count += 1;
            }
            open = s.flags & FLAG_MORE != 0;
            any = true;
        }
        any
    }

    fn complete(&mut self, entries: &[EntryRef], results: &[u64]) {
        for e in entries {
            for i in 0..e.count {
                let c = Cqe {
                    tag: e.tag,
                    result: results[(e.start + i) as usize],
                    index: i,
                    flags: if i + 1 < e.count { FLAG_MORE } else { 0 },
                    reserved: 0,
                };
                match &mut self.out {
                    Delivery::Queue(tx) => {
                        let mut c = c;
                        while let Err(back) = tx.push(c) {
                            c = back;
                            std::hint::spin_loop();
                        }
                    }
                    Delivery::Callback { f, context } => {
                        // SAFETY: `spike_cb_create`'s caller promised `f` is callable from any thread with this
                        // context and a pointer to a completion valid for the duration of the call.
                        unsafe { f(*context, &c) };
                    }
                }
            }
        }
        if matches!(self.out, Delivery::Queue(_)) {
            fence(Ordering::SeqCst);
            if self.flags.caller_waiting.v.load(Ordering::Relaxed) != 0 {
                self.flags.wake.wake_caller();
            }
        }
    }

    fn has_work(&mut self) -> bool {
        !self.sq.is_empty()
    }

    fn prepare_sleep(&mut self) -> bool {
        self.flags.engine_sleeping.v.store(1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        if self.has_work() {
            self.flags.engine_sleeping.v.store(0, Ordering::Relaxed);
            return false;
        }
        true
    }

    fn finish_sleep(&self) {
        self.flags.engine_sleeping.v.store(0, Ordering::Relaxed);
    }

    fn on_start(&mut self) {
        self.flags.wake.set_engine_current();
    }
}
