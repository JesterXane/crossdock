//! The C interface the .NET benchmark loads. Every export catches panics (`catch_unwind`), because unwinding out of
//! an `extern "C"` function aborts the process (the Rust Reference, "Behavior considered undefined", and the
//! `extern "C"` ABI's unwind rules), and the benchmark should report a failure, not die.
//!
//! Handles are boxed objects passed as opaque pointers. Each handle has one caller thread at a time (the ORM's
//! session rule, JAM-956: Send, not Sync); the contract is the caller's, as it is for the real DB 27 ABI.
//!
//! Return codes: 0 or a count means success; [`ERR_PANIC`], [`ERR_ARG`], [`ERR_OS`] and [`ERR_FULL`] are failures.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use crate::engine::{Engine, EngineConfig};
use crate::inplace::{InPlaceEngine, InPlaceShared};
use crate::mem::Cqe;
use crate::queue::{CompletionFn, QueueCaller, queue_pair};
use crate::rings::{RingEngine, RingShared};
use crate::rivals::{KernelHandoff, KernelRoundTrip};
use crate::topology::{CoreInfo, core_info};
use crate::work::{MAX_BATCH, MAX_PAYLOAD, checksum};

pub const SPIKE_ABI_VERSION: u32 = 1;

pub const ERR_PANIC: i32 = -1;
pub const ERR_ARG: i32 = -2;
pub const ERR_OS: i32 = -3;
pub const ERR_FULL: i32 = -4;

fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

fn config(ptr: *const EngineConfig) -> EngineConfig {
    if ptr.is_null() {
        EngineConfig::PLAIN
    } else {
        // SAFETY: a non-null pointer is a readable `EngineConfig` for the duration of the call (the export's
        // contract); `read_unaligned` tolerates any alignment the caller used.
        unsafe { ptr.read_unaligned() }
    }
}

fn valid_entries(n: u32) -> bool {
    n.is_power_of_two() && (2..=65_536).contains(&n)
}

/// Borrows a handle.
///
/// # Safety
///
/// `h` is null or a pointer returned by this handle type's `create` and not yet destroyed, used by one thread at a
/// time.
unsafe fn handle<'a, T>(h: *mut T) -> Option<&'a mut T> {
    // SAFETY: the caller's contract above.
    unsafe { h.as_mut() }
}

/// Frees a handle.
///
/// # Safety
///
/// As [`handle`], and `h` is not used again.
unsafe fn destroy<T>(h: *mut T) {
    if !h.is_null() {
        // SAFETY: `h` came from `Box::into_raw` in a `create` export and is freed once.
        drop(unsafe { Box::from_raw(h) });
    }
}

// ---------------------------------------------------------------------------------------------------- utilities

// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub extern "C" fn spike_abi_version() -> u32 {
    SPIKE_ABI_VERSION
}

// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub extern "C" fn spike_max_payload() -> u32 {
    MAX_PAYLOAD as u32
}

// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub extern "C" fn spike_available_cpus() -> i32 {
    guard(ERR_PANIC, || crossdb_sys::thread::available_cpus() as i32)
}

/// The CPU counter used for per-operation stamps (`clock.rs`). Never panics, so it needs no guard.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub extern "C" fn spike_ticks() -> u64 {
    crate::clock::ticks()
}

/// 1 if the counter is invariant (constant rate across power states and cores), else 0.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub extern "C" fn spike_ticks_invariant() -> i32 {
    guard(ERR_PANIC, || i32::from(crate::clock::invariant()))
}

/// Pins the calling thread to `cpu`. 0 on success.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub extern "C" fn spike_pin_current_thread(cpu: i32) -> i32 {
    guard(ERR_PANIC, || {
        if cpu < 0 {
            return ERR_ARG;
        }
        match crossdb_sys::thread::pin_current_thread(cpu as usize) {
            Ok(()) => 0,
            Err(_) => ERR_OS,
        }
    })
}

/// Fills `*out` with `cpu`'s core. 0 on success.
///
/// # Safety
///
/// `out` is null or a writable `CoreInfo`.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_core_info(cpu: i32, out: *mut CoreInfo) -> i32 {
    guard(ERR_PANIC, || {
        if cpu < 0 || out.is_null() {
            return ERR_ARG;
        }
        match core_info(cpu as usize) {
            Some(info) => {
                // SAFETY: `out` is non-null and writable (the contract).
                unsafe { out.write_unaligned(info) };
                0
            }
            None => ERR_OS,
        }
    })
}

/// The one-way cache-line hand-off between `a` and `b`, in nanoseconds (the hardware limit), or a negative value on
/// failure.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub extern "C" fn spike_ping_pong(a: i32, b: i32, rounds: u64) -> f64 {
    guard(f64::from(ERR_PANIC), || {
        if a < 0 || b < 0 || rounds == 0 {
            return f64::from(ERR_ARG);
        }
        crossdb_bench::prims::ping_pong(a as usize, b as usize, rounds).unwrap_or(f64::from(ERR_OS))
    })
}

/// The result the engine returns for this payload (`xxh3-64`, seed 0). Used to precompute expected results outside
/// the timed loop.
///
/// # Safety
///
/// `data` is readable for `len` bytes (or `len` is 0).
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_checksum(data: *const u8, len: u32) -> u64 {
    guard(0, || {
        if len == 0 || data.is_null() {
            return checksum(&[]);
        }
        // SAFETY: the contract above.
        checksum(unsafe { std::slice::from_raw_parts(data, len as usize) })
    })
}

// ------------------------------------------------------------------------------ proven design and callbacks

pub struct QueueHandle {
    // Field order: the engine (its thread) stops before the caller's queue ends are dropped.
    _engine: Engine,
    caller: QueueCaller,
}

fn queue_create(
    entries: u32,
    cfg: *const EngineConfig,
    cb: Option<(CompletionFn, *mut c_void)>,
) -> *mut QueueHandle {
    guard(std::ptr::null_mut(), || {
        if !valid_entries(entries) {
            return std::ptr::null_mut();
        }
        let (caller, engine_side) = queue_pair(entries as usize, cb);
        match Engine::start(engine_side, config(cfg)) {
            Ok(engine) => Box::into_raw(Box::new(QueueHandle {
                _engine: engine,
                caller,
            })),
            Err(_) => std::ptr::null_mut(),
        }
    })
}

/// The proven design: completions are copied out through [`spike_q_poll`] and [`spike_q_wait`].
///
/// # Safety
///
/// `cfg` is null or a readable `EngineConfig`.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_q_create(
    entries: u32,
    cfg: *const EngineConfig,
) -> *mut QueueHandle {
    queue_create(entries, cfg, None)
}

/// The platform option: `f(context, completion)` is called on the engine thread for every completed statement.
///
/// # Safety
///
/// `cfg` is null or a readable `EngineConfig`. `f` stays callable, from any thread, with `context`, until
/// [`spike_q_destroy`] returns; it must not unwind.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_cb_create(
    entries: u32,
    cfg: *const EngineConfig,
    f: Option<CompletionFn>,
    context: *mut c_void,
) -> *mut QueueHandle {
    match f {
        Some(f) => queue_create(entries, cfg, Some((f, context))),
        None => std::ptr::null_mut(),
    }
}

/// Submits one entry of `count` statements (1 to 64). Statement `i`'s payload is `lens[i]` bytes of `data`, the
/// payloads laid end to end. 0, or [`ERR_FULL`].
///
/// # Safety
///
/// `h` is a live queue handle used by this thread only; `lens` is readable for `count` u32s and `data` for their
/// sum.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_q_submit(
    h: *mut QueueHandle,
    tag: u64,
    data: *const u8,
    lens: *const u32,
    count: u32,
) -> i32 {
    guard(ERR_PANIC, || {
        // SAFETY: the contract above.
        let Some(h) = (unsafe { handle(h) }) else {
            return ERR_ARG;
        };
        let n = count as usize;
        if n == 0 || n > MAX_BATCH || lens.is_null() {
            return ERR_ARG;
        }
        // SAFETY: `lens` is readable for `count` u32s (the contract).
        let lens = unsafe { std::slice::from_raw_parts(lens, n) };
        let total: usize = lens.iter().map(|&l| l as usize).sum();
        if lens.iter().any(|&l| l as usize > MAX_PAYLOAD) || (total > 0 && data.is_null()) {
            return ERR_ARG;
        }
        let bytes: &[u8] = if total == 0 {
            &[]
        } else {
            // SAFETY: `data` is readable for the sum of `lens` (the contract).
            unsafe { std::slice::from_raw_parts(data, total) }
        };
        let mut parts: [&[u8]; MAX_BATCH] = [&[]; MAX_BATCH];
        let mut at = 0;
        for (i, &l) in lens.iter().enumerate() {
            parts[i] = &bytes[at..at + l as usize];
            at += l as usize;
        }
        if h.caller.submit(tag, &parts[..n]) {
            0
        } else {
            ERR_FULL
        }
    })
}

/// Copies up to `cap` completions into `out` without blocking; returns how many.
///
/// # Safety
///
/// `h` is a live queue handle used by this thread only; `out` is writable for `cap` completions.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_q_poll(h: *mut QueueHandle, out: *mut Cqe, cap: u32) -> i32 {
    guard(ERR_PANIC, || {
        // SAFETY: the contract above.
        let Some(h) = (unsafe { handle(h) }) else {
            return ERR_ARG;
        };
        if out.is_null() || cap == 0 {
            return ERR_ARG;
        }
        // SAFETY: `out` is writable for `cap` completions (the contract); `Cqe` is plain data.
        let out = unsafe { std::slice::from_raw_parts_mut(out, cap as usize) };
        h.caller.poll(out) as i32
    })
}

/// As [`spike_q_poll`], but blocks until at least one completion is available.
///
/// # Safety
///
/// As [`spike_q_poll`].
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_q_wait(h: *mut QueueHandle, out: *mut Cqe, cap: u32) -> i32 {
    guard(ERR_PANIC, || {
        // SAFETY: the contract above.
        let Some(h) = (unsafe { handle(h) }) else {
            return ERR_ARG;
        };
        if out.is_null() || cap == 0 {
            return ERR_ARG;
        }
        // SAFETY: as in `spike_q_poll`.
        let out = unsafe { std::slice::from_raw_parts_mut(out, cap as usize) };
        h.caller.wait(out) as i32
    })
}

/// Stops the engine and frees the handle.
///
/// # Safety
///
/// `h` is null or a live queue handle, not used again.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_q_destroy(h: *mut QueueHandle) {
    guard((), || {
        // SAFETY: the contract above.
        unsafe { destroy(h) }
    })
}

// ------------------------------------------------------------------------------------------------ the rings

pub struct RingHandle {
    _engine: Engine,
    sh: Arc<RingShared>,
}

/// Candidates 1 and 2 (and 4, by pinning): a ring block of `entries` statements, laid out as `rings.rs` documents.
/// The caller reads the layout from the block's first line.
///
/// # Safety
///
/// `cfg` is null or a readable `EngineConfig`.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_ring_create(
    entries: u32,
    cfg: *const EngineConfig,
) -> *mut RingHandle {
    guard(std::ptr::null_mut(), || {
        if !valid_entries(entries) {
            return std::ptr::null_mut();
        }
        let sh = RingShared::new(entries);
        match Engine::start(RingEngine::new(Arc::clone(&sh)), config(cfg)) {
            Ok(engine) => Box::into_raw(Box::new(RingHandle {
                _engine: engine,
                sh,
            })),
            Err(_) => std::ptr::null_mut(),
        }
    })
}

/// The ring block's address; valid until [`spike_ring_destroy`].
///
/// # Safety
///
/// `h` is a live ring handle.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_ring_base(h: *mut RingHandle) -> *mut u8 {
    guard(std::ptr::null_mut(), || {
        // SAFETY: the contract above.
        unsafe { handle(h) }.map_or(std::ptr::null_mut(), |h| h.sh.base())
    })
}

/// The doorbell: wakes the engine. Called after publishing when `engine_sleeping` was set.
///
/// # Safety
///
/// `h` is a live ring handle.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_ring_doorbell(h: *mut RingHandle) {
    guard((), || {
        // SAFETY: the contract above.
        if let Some(h) = unsafe { handle(h) } {
            h.sh.wake.wake_engine();
        }
    })
}

/// Blocks the calling thread until the completion ring is not empty.
///
/// # Safety
///
/// `h` is a live ring handle, and this thread is its one caller.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_ring_wait(h: *mut RingHandle) -> i32 {
    guard(ERR_PANIC, || {
        // SAFETY: the contract above.
        let Some(h) = (unsafe { handle(h) }) else {
            return ERR_ARG;
        };
        h.sh.wait_for_completion();
        0
    })
}

/// # Safety
///
/// `h` is null or a live ring handle, not used again.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_ring_destroy(h: *mut RingHandle) {
    guard((), || {
        // SAFETY: the contract above.
        unsafe { destroy(h) }
    })
}

// ------------------------------------------------------------------------------------------ in-place slots

pub struct InPlaceHandle {
    _engine: Engine,
    sh: Arc<InPlaceShared>,
}

/// Candidate 3: an in-place slot block of `slots` slots, laid out as `inplace.rs` documents.
///
/// # Safety
///
/// `cfg` is null or a readable `EngineConfig`.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_inplace_create(
    slots: u32,
    cfg: *const EngineConfig,
) -> *mut InPlaceHandle {
    guard(std::ptr::null_mut(), || {
        if !valid_entries(slots) {
            return std::ptr::null_mut();
        }
        let sh = InPlaceShared::new(slots);
        match Engine::start(InPlaceEngine::new(Arc::clone(&sh)), config(cfg)) {
            Ok(engine) => Box::into_raw(Box::new(InPlaceHandle {
                _engine: engine,
                sh,
            })),
            Err(_) => std::ptr::null_mut(),
        }
    })
}

/// # Safety
///
/// `h` is a live in-place handle.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_inplace_base(h: *mut InPlaceHandle) -> *mut u8 {
    guard(std::ptr::null_mut(), || {
        // SAFETY: the contract above.
        unsafe { handle(h) }.map_or(std::ptr::null_mut(), |h| h.sh.base())
    })
}

/// # Safety
///
/// `h` is a live in-place handle.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_inplace_doorbell(h: *mut InPlaceHandle) {
    guard((), || {
        // SAFETY: the contract above.
        if let Some(h) = unsafe { handle(h) } {
            h.sh.wake.wake_engine();
        }
    })
}

/// Blocks until `done_count` differs from `seen` (read before the caller last looked at its slots).
///
/// # Safety
///
/// `h` is a live in-place handle, and this thread is its one caller.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_inplace_wait(h: *mut InPlaceHandle, seen: u32) -> i32 {
    guard(ERR_PANIC, || {
        // SAFETY: the contract above.
        let Some(h) = (unsafe { handle(h) }) else {
            return ERR_ARG;
        };
        h.sh.wait_for_done(seen);
        0
    })
}

/// # Safety
///
/// `h` is null or a live in-place handle, not used again.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_inplace_destroy(h: *mut InPlaceHandle) {
    guard((), || {
        // SAFETY: the contract above.
        unsafe { destroy(h) }
    })
}

// ---------------------------------------------------------------------------------------------- OS rivals

/// The kernel round trip (io_uring NOP or IOCP post), or null if the OS refuses (for example, io_uring disabled).
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub extern "C" fn spike_rival_roundtrip_create() -> *mut KernelRoundTrip {
    guard(std::ptr::null_mut(), || {
        KernelRoundTrip::new().map_or(std::ptr::null_mut(), |r| Box::into_raw(Box::new(r)))
    })
}

/// One round trip. 0 on success.
///
/// # Safety
///
/// `h` is a live round-trip handle, used by the thread that created it.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_rival_roundtrip_once(h: *mut KernelRoundTrip) -> i32 {
    guard(ERR_PANIC, || {
        // SAFETY: the contract above.
        match unsafe { handle(h) } {
            Some(h) => h.once().map_or(ERR_OS, |()| 0),
            None => ERR_ARG,
        }
    })
}

/// # Safety
///
/// `h` is null or a live round-trip handle, not used again.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_rival_roundtrip_destroy(h: *mut KernelRoundTrip) {
    guard((), || {
        // SAFETY: the contract above.
        unsafe { destroy(h) }
    })
}

/// The kernel hand-off, its engine thread pinned to `cpu` (-1: unpinned), or null on failure.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub extern "C" fn spike_rival_handoff_create(cpu: i32) -> *mut KernelHandoff {
    guard(std::ptr::null_mut(), || {
        let cpu = usize::try_from(cpu).ok();
        KernelHandoff::new(cpu).map_or(std::ptr::null_mut(), |r| Box::into_raw(Box::new(r)))
    })
}

/// # Safety
///
/// `h` is a live hand-off handle, used by the thread that created it.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_rival_handoff_once(h: *mut KernelHandoff) -> i32 {
    guard(ERR_PANIC, || {
        // SAFETY: the contract above.
        match unsafe { handle(h) } {
            Some(h) => h.once().map_or(ERR_OS, |()| 0),
            None => ERR_ARG,
        }
    })
}

/// # Safety
///
/// `h` is null or a live hand-off handle, not used again.
// SAFETY: the symbol name is unique in the library: every export starts with `spike_` and is defined once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn spike_rival_handoff_destroy(h: *mut KernelHandoff) {
    guard((), || {
        // SAFETY: the contract above.
        unsafe { destroy(h) }
    })
}
