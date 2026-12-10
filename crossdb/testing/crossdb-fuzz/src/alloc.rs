//! The fuzz process's memory cap (DB 6, JAM-733; design decision L, 2026-12-08).
//!
//! [`Counting`] is a global allocator that forwards to the system allocator ([`std::alloc::System`]) and keeps the
//! number of live heap bytes. When a limit is set ([`set_limit`]) and an allocation would take the live bytes past it,
//! the allocator runs the out-of-memory callback ([`set_on_limit`], which marks the shared slot so the parent records a
//! crash of kind `oom`) and aborts the process. The cap counts live heap bytes, not resident memory (libFuzzer's
//! `-rss_limit_mb` measures resident memory), so it is exact and needs no OS call.
//!
//! The `crossdb-fuzz` binary installs it with `#[global_allocator]`; it lives in this library so its branches are never
//! instrumented. Without a limit it only counts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static LIVE: AtomicUsize = AtomicUsize::new(0);
static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);
static ON_LIMIT: OnceLock<fn()> = OnceLock::new();

/// Sets the live-heap limit in bytes.
pub fn set_limit(bytes: usize) {
    LIMIT.store(bytes, Ordering::SeqCst);
}

/// Live heap bytes now.
pub fn live() -> usize {
    LIVE.load(Ordering::Relaxed)
}

/// Sets the function run just before the allocator aborts at the limit. It must not allocate. Only the first call
/// takes effect.
pub fn set_on_limit(f: fn()) {
    let _ = ON_LIMIT.set(f);
}

#[cold]
fn over_limit() -> ! {
    // Lift the limit first, so whatever the callback does cannot re-enter here.
    LIMIT.store(usize::MAX, Ordering::SeqCst);
    if let Some(f) = ON_LIMIT.get() {
        f();
    }
    std::process::abort();
}

/// The counting allocator.
pub struct Counting;

impl Counting {
    #[inline]
    fn reserve(size: usize) {
        let before = LIVE.fetch_add(size, Ordering::Relaxed);
        if before.saturating_add(size) > LIMIT.load(Ordering::Relaxed) {
            over_limit();
        }
    }
}

// SAFETY: every method forwards to `System` with the caller's layout and pointer unchanged, so `System`'s guarantees
// hold; the bookkeeping only adds and subtracts sizes in atomics and never touches the memory.
unsafe impl GlobalAlloc for Counting {
    /// # Safety
    ///
    /// `layout` has a non-zero size (`GlobalAlloc::alloc`'s contract).
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        Counting::reserve(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract for `layout`.
        let p = unsafe { System.alloc(layout) };
        if p.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        }
        p
    }

    /// # Safety
    ///
    /// `layout` has a non-zero size (`GlobalAlloc::alloc_zeroed`'s contract).
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        Counting::reserve(layout.size());
        // SAFETY: as in `alloc`.
        let p = unsafe { System.alloc_zeroed(layout) };
        if p.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        }
        p
    }

    /// # Safety
    ///
    /// `ptr` was returned by this allocator for `layout` and is not used again (`GlobalAlloc::dealloc`'s contract).
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller guarantees `ptr` came from this allocator (so from `System`) with `layout`.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    /// # Safety
    ///
    /// `ptr` was returned by this allocator for `layout`, and `new_size` is non-zero and does not overflow `isize` when rounded up to the alignment (`GlobalAlloc::realloc`'s contract).
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() {
            Counting::reserve(new_size - layout.size());
        }
        // SAFETY: the caller upholds `GlobalAlloc::realloc`'s contract for `ptr`, `layout` and `new_size`.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if p.is_null() {
            if new_size > layout.size() {
                LIVE.fetch_sub(new_size - layout.size(), Ordering::Relaxed);
            }
        } else if new_size < layout.size() {
            LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_allocator_counts_live_bytes() {
        let a = Counting;
        let layout = Layout::from_size_align(1000, 8).unwrap();
        let before = live();
        // SAFETY: a non-zero-size layout; the pointer is freed below with the same layout.
        let p = unsafe { a.alloc(layout) };
        assert!(!p.is_null());
        assert_eq!(live() - before, 1000);
        // SAFETY: `p` came from `a.alloc(layout)`; 3000 is non-zero.
        let p = unsafe { a.realloc(p, layout, 3000) };
        assert!(!p.is_null());
        assert_eq!(live() - before, 3000);
        // SAFETY: `p` is live with size 3000.
        unsafe { a.dealloc(p, Layout::from_size_align(3000, 8).unwrap()) };
        assert_eq!(live(), before);
    }
}
