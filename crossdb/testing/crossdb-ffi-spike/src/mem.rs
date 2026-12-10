//! Memory both sides share: one zeroed, aligned allocation that the engine and the caller (Rust or .NET) read and
//! write through raw pointers, ordered by the atomics inside it.

use std::alloc::{self, Layout};
use std::ptr::NonNull;
use std::sync::atomic::AtomicU32;

/// The alignment of every shared block and of every [`Line`]: 128 bytes keeps two counters out of one 64-byte line
/// and out of the adjacent line the x86_64 spatial prefetcher pairs with it (as `crossdb_prims::spsc` does).
pub const LINE: usize = 128;

/// One counter or flag alone on its own 128-byte line.
#[repr(C, align(128))]
pub struct Line {
    pub v: AtomicU32,
}

/// Flag values for an entry's statements.
pub const FLAG_MORE: u32 = 1;

/// A completion as the callers see it. `#[repr(C)]`, 32 bytes: the ring designs' completion-ring entry, and the
/// record the queue design copies out through `spike_q_poll`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cqe {
    /// The caller's tag of the entry.
    pub tag: u64,
    /// The statement's result (`work::checksum` of its payload).
    pub result: u64,
    /// The statement's position within its entry, from 0.
    pub index: u32,
    /// [`FLAG_MORE`] on every statement of an entry but the last.
    pub flags: u32,
    pub reserved: u64,
}

/// An owned, zeroed block of `size` bytes aligned to [`LINE`].
pub struct Shared {
    ptr: NonNull<u8>,
    layout: Layout,
}

// SAFETY: the block is plain memory. Every access goes through raw pointers whose ordering is established by the
// atomics stored in the block (each design documents its protocol), so sharing the pointer between threads is
// sound; the block itself has no thread affinity.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

impl Shared {
    pub fn new(size: usize) -> Shared {
        let layout = Layout::from_size_align(size.max(LINE), LINE).expect("shared block size");
        // SAFETY: `layout` has a non-zero size (at least LINE bytes).
        let raw = unsafe { alloc::alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).unwrap_or_else(|| alloc::handle_alloc_error(layout));
        Shared { ptr, layout }
    }

    pub fn base(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    pub fn len(&self) -> usize {
        self.layout.size()
    }

    pub fn is_empty(&self) -> bool {
        self.layout.size() == 0
    }

    /// A reference to the `T` at byte `offset`.
    ///
    /// # Safety
    ///
    /// `offset` must be a multiple of `align_of::<T>()`, `offset + size_of::<T>()` must not exceed the block, and
    /// the bytes there must be a valid `T` (all-zero bytes are valid for every type this crate places in a block:
    /// atomics and plain integers).
    pub unsafe fn at<T>(&self, offset: usize) -> &T {
        debug_assert!(offset.is_multiple_of(std::mem::align_of::<T>()));
        debug_assert!(offset + std::mem::size_of::<T>() <= self.layout.size());
        // SAFETY: the caller guarantees alignment, bounds and validity; the block lives as long as `self`.
        unsafe { &*self.ptr.as_ptr().add(offset).cast::<T>() }
    }

    /// A raw pointer to byte `offset`.
    pub fn ptr(&self, offset: usize) -> *mut u8 {
        assert!(offset <= self.layout.size());
        // SAFETY: `offset` is within the block (or one past its end), so the result stays inside the allocation.
        unsafe { self.ptr.as_ptr().add(offset) }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: `ptr` was allocated with exactly `layout` in `new` and is freed once, here.
        unsafe { alloc::dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

/// Rounds `n` up to a multiple of [`LINE`].
pub const fn round_up(n: usize) -> usize {
    n.div_ceil(LINE) * LINE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_128_bytes_and_a_completion_32() {
        assert_eq!(std::mem::size_of::<Line>(), 128);
        assert_eq!(std::mem::align_of::<Line>(), 128);
        assert_eq!(std::mem::size_of::<Cqe>(), 32);
    }

    #[test]
    fn a_block_is_zeroed_and_aligned() {
        let s = Shared::new(1000);
        assert_eq!(s.base() as usize % LINE, 0);
        assert!(s.len() >= 1000);
        // SAFETY: offset 128 is aligned for AtomicU32 and in bounds; zero is a valid AtomicU32.
        let v = unsafe { s.at::<AtomicU32>(128) };
        assert_eq!(v.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}
