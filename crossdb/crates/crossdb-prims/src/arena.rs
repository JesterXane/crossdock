//! A bump arena (DB 4, JAM-731): values of any type are placed one after another in large chunks, and an
//! allocation is a pointer increment. Chunks grow (each new chunk at least doubles the last), values with
//! destructors are dropped when the arena is reset or dropped (newest first), and [`Arena::reset`] keeps the chunks
//! for reuse, so a steady workload stops calling the system allocator.
//!
//! Allocation takes `&self` and returns `&mut T`: each allocation is fresh memory that no other reference points
//! to. `reset` takes `&mut self`, so the borrow checker proves no reference into the arena survives it. The arena
//! is neither `Send` nor `Sync`: values that are not `Send` may live in it.

use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

/// The size of the first chunk, unless the first value needs more.
pub const FIRST_CHUNK: usize = 4096;
/// Every chunk is aligned to this; larger alignments are reached by padding inside the chunk.
const CHUNK_ALIGN: usize = 16;

struct Chunk {
    ptr: NonNull<u8>,
    cap: usize,
}

impl Chunk {
    fn new(cap: usize) -> Chunk {
        let layout = Layout::from_size_align(cap, CHUNK_ALIGN).expect("chunk size fits isize");
        // SAFETY: `cap` is at least `FIRST_CHUNK`, so the layout is not zero-sized.
        let ptr = unsafe { alloc(layout) };
        Chunk {
            ptr: NonNull::new(ptr).unwrap_or_else(|| handle_alloc_error(layout)),
            cap,
        }
    }
}

impl Drop for Chunk {
    fn drop(&mut self) {
        // SAFETY: `ptr` was returned by `alloc` with exactly this layout and is freed once, here.
        unsafe {
            dealloc(
                self.ptr.as_ptr(),
                Layout::from_size_align_unchecked(self.cap, CHUNK_ALIGN),
            )
        }
    }
}

/// A value to drop at reset: its address and its type's `drop_in_place`.
struct PendingDrop {
    ptr: *mut u8,
    /// Drops the value at `ptr`.
    ///
    /// # Safety
    ///
    /// Called once, with `ptr`, while the value is live.
    drop: unsafe fn(*mut u8),
}

/// # Safety
///
/// `p` points to a live, initialized `T` that is dropped nowhere else.
unsafe fn drop_as<T>(p: *mut u8) {
    // SAFETY: the caller's guarantee.
    unsafe { std::ptr::drop_in_place(p.cast::<T>()) }
}

/// A bump arena.
pub struct Arena {
    chunks: RefCell<Vec<Chunk>>,
    /// The chunk being filled and the offset of its first free byte.
    current: Cell<usize>,
    offset: Cell<usize>,
    /// The current chunk's start and size, copied out of `chunks` so an allocation that fits (the fast path) reads
    /// two `Cell`s instead of borrowing the chunk list. `base` is null until the first chunk exists.
    base: Cell<*mut u8>,
    cap: Cell<usize>,
    drops: RefCell<Vec<PendingDrop>>,
    allocated: Cell<usize>,
}

impl Default for Arena {
    fn default() -> Self {
        Self::new()
    }
}

impl Arena {
    /// An empty arena; the first chunk is allocated by the first allocation.
    pub fn new() -> Arena {
        Arena {
            chunks: RefCell::new(Vec::new()),
            current: Cell::new(0),
            offset: Cell::new(0),
            base: Cell::new(std::ptr::null_mut()),
            cap: Cell::new(0),
            drops: RefCell::new(Vec::new()),
            allocated: Cell::new(0),
        }
    }

    /// Room for `layout`: a pointer to `layout.size()` writable bytes at `layout.align()`, never handed out before
    /// (since the last reset).
    #[inline]
    fn bump(&self, layout: Layout) -> NonNull<u8> {
        if layout.size() == 0 {
            // A dangling pointer is valid for zero-sized values; its address is the alignment, so it is aligned.
            return NonNull::without_provenance(
                std::num::NonZeroUsize::new(layout.align()).expect("align is not 0"),
            );
        }
        let base = self.base.get();
        if !base.is_null() {
            let addr = base.addr();
            let start = (addr + self.offset.get()).next_multiple_of(layout.align()) - addr;
            if let Some(end) = start.checked_add(layout.size())
                && end <= self.cap.get()
            {
                self.offset.set(end);
                self.allocated.set(self.allocated.get() + layout.size());
                // SAFETY: `start + size <= cap`, so the pointer stays inside the current chunk's allocation, which
                // `base` points to.
                return unsafe { NonNull::new_unchecked(base.add(start)) };
            }
        }
        self.bump_slow(layout)
    }

    /// [`Self::bump`] when the current chunk has no room: moves to the next chunk, kept from before a reset or new.
    #[cold]
    fn bump_slow(&self, layout: Layout) -> NonNull<u8> {
        let mut chunks = self.chunks.borrow_mut();
        loop {
            if let Some(chunk) = chunks.get(self.current.get()) {
                let base = chunk.ptr.as_ptr() as usize;
                let start = (base + self.offset.get()).next_multiple_of(layout.align()) - base;
                if let Some(end) = start.checked_add(layout.size())
                    && end <= chunk.cap
                {
                    self.offset.set(end);
                    self.allocated.set(self.allocated.get() + layout.size());
                    self.base.set(chunk.ptr.as_ptr());
                    self.cap.set(chunk.cap);
                    // SAFETY: `start + size <= cap`, so the pointer stays inside the chunk's allocation.
                    return unsafe { NonNull::new_unchecked(chunk.ptr.as_ptr().add(start)) };
                }
                // Not enough room: move to the next chunk (kept from before a reset, or new).
                self.current.set(self.current.get() + 1);
                self.offset.set(0);
                continue;
            }
            let need = layout
                .size()
                .checked_add(layout.align())
                .expect("allocation size overflows");
            let grow = chunks
                .last()
                .map_or(FIRST_CHUNK, |c| c.cap.saturating_mul(2));
            chunks.push(Chunk::new(grow.max(need).max(FIRST_CHUNK)));
            self.current.set(chunks.len() - 1);
            self.offset.set(0);
        }
    }

    /// Moves `value` into the arena. It is dropped when the arena is reset or dropped.
    #[expect(
        clippy::mut_from_ref,
        reason = "each allocation is fresh memory no other reference covers (module docs)"
    )]
    pub fn alloc<T>(&self, value: T) -> &mut T {
        let p = self.bump(Layout::new::<T>()).cast::<T>();
        // SAFETY: `p` is aligned for `T` and points to `size_of::<T>()` bytes no other reference covers.
        unsafe { p.as_ptr().write(value) };
        if std::mem::needs_drop::<T>() {
            self.drops.borrow_mut().push(PendingDrop {
                ptr: p.as_ptr().cast(),
                drop: drop_as::<T>,
            });
        }
        // SAFETY: the value was just initialized; the memory is not reused until `reset(&mut self)` or drop, which
        // the borrow of `self` in the returned lifetime rules out.
        unsafe { &mut *p.as_ptr() }
    }

    /// Copies `values` into the arena.
    #[expect(
        clippy::mut_from_ref,
        reason = "each allocation is fresh memory no other reference covers (module docs)"
    )]
    pub fn alloc_slice_copy<T: Copy>(&self, values: &[T]) -> &mut [T] {
        let layout = Layout::for_value(values);
        let p = self.bump(layout).cast::<T>();
        // SAFETY: `p` is aligned for `T` with room for `values.len()` elements, and does not overlap `values`
        // (fresh arena memory). `T: Copy` has no destructor to register.
        unsafe {
            std::ptr::copy_nonoverlapping(values.as_ptr(), p.as_ptr(), values.len());
            std::slice::from_raw_parts_mut(p.as_ptr(), values.len())
        }
    }

    /// Copies `s` into the arena.
    #[expect(
        clippy::mut_from_ref,
        reason = "each allocation is fresh memory no other reference covers (module docs)"
    )]
    pub fn alloc_str(&self, s: &str) -> &mut str {
        let bytes = self.alloc_slice_copy(s.as_bytes());
        // SAFETY: the bytes are a copy of a `str`, so they are valid UTF-8.
        unsafe { std::str::from_utf8_unchecked_mut(bytes) }
    }

    /// Drops every value (newest first) and makes all the chunks free for reuse, keeping their memory.
    pub fn reset(&mut self) {
        self.run_drops();
        self.current.set(0);
        self.offset.set(0);
        self.allocated.set(0);
        let first = self
            .chunks
            .get_mut()
            .first()
            .map(|c| (c.ptr.as_ptr(), c.cap));
        let (base, cap) = first.unwrap_or((std::ptr::null_mut(), 0));
        self.base.set(base);
        self.cap.set(cap);
    }

    fn run_drops(&mut self) {
        // Take the list first: a destructor that panics must not leave entries that would be dropped again.
        let drops = std::mem::take(self.drops.get_mut());
        for d in drops.into_iter().rev() {
            // SAFETY: each entry is a live value written by `alloc` and dropped only here, once; `&mut self` means
            // no reference into the arena is alive.
            unsafe { (d.drop)(d.ptr) };
        }
    }

    /// Bytes handed out since the last reset (without alignment padding).
    pub fn allocated_bytes(&self) -> usize {
        self.allocated.get()
    }

    /// Bytes of chunk memory the arena holds.
    pub fn capacity_bytes(&self) -> usize {
        self.chunks.borrow().iter().map(|c| c.cap).sum()
    }

    /// The number of chunks the arena holds.
    pub fn chunk_count(&self) -> usize {
        self.chunks.borrow().len()
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        self.run_drops();
        // The chunks are freed by their own `Drop`.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn values_of_any_type_and_alignment() {
        let a = Arena::new();
        let x = a.alloc(7u8);
        let y = a.alloc(0x1122_3344_5566_7788u64);
        #[repr(align(64))]
        struct Wide(u8);
        let w = a.alloc(Wide(3));
        assert_eq!(w as *mut Wide as usize % 64, 0);
        let z = a.alloc(());
        *x += 1;
        assert_eq!((*x, *y, w.0, *z), (8, 0x1122_3344_5566_7788, 3, ()));
        let s = a.alloc_str("arena");
        s.make_ascii_uppercase();
        assert_eq!(s, "ARENA");
        assert_eq!(a.alloc_slice_copy(&[1u32, 2, 3]), &[1, 2, 3]);
        assert_eq!(a.alloc_slice_copy::<u64>(&[]), &[] as &[u64]);
    }

    #[test]
    fn destructors_run_at_reset_and_drop_newest_first() {
        let log = Rc::new(RefCell::new(Vec::new()));
        struct Noisy(u32, Rc<RefCell<Vec<u32>>>);
        impl Drop for Noisy {
            fn drop(&mut self) {
                self.1.borrow_mut().push(self.0);
            }
        }
        let mut a = Arena::new();
        a.alloc(Noisy(1, log.clone()));
        a.alloc(Noisy(2, log.clone()));
        a.reset();
        assert_eq!(*log.borrow(), [2, 1]);
        a.alloc(Noisy(3, log.clone()));
        drop(a);
        assert_eq!(*log.borrow(), [2, 1, 3]);
        assert_eq!(Rc::strong_count(&log), 1);
    }

    #[test]
    fn chunks_grow_and_reset_reuses_them() {
        let mut a = Arena::new();
        let n = if cfg!(miri) { 2_000 } else { 100_000 };
        for i in 0..n {
            a.alloc(i as u64);
        }
        let chunks = a.chunk_count();
        let cap = a.capacity_bytes();
        assert!(chunks > 1 && cap >= n * 8);
        assert_eq!(a.allocated_bytes(), n * 8);
        for _ in 0..3 {
            a.reset();
            for i in 0..n {
                assert_eq!(*a.alloc(i as u64), i as u64);
            }
            assert_eq!((a.chunk_count(), a.capacity_bytes()), (chunks, cap));
        }
        // A value larger than any chunk so far gets its own chunk.
        let big = a.alloc([7u8; 3 * FIRST_CHUNK]);
        assert_eq!(big[3 * FIRST_CHUNK - 1], 7);
    }

    #[test]
    fn references_stay_valid_while_the_arena_grows() {
        let a = Arena::new();
        let first = a.alloc(String::from("first"));
        let mut all = Vec::new();
        for i in 0..if cfg!(miri) { 300 } else { 10_000 } {
            all.push(a.alloc(i));
        }
        first.push_str(" still here");
        assert_eq!(first, "first still here");
        assert!(all.iter().enumerate().all(|(i, v)| **v == i));
    }
}
