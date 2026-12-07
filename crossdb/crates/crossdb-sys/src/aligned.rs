//! Heap buffers with a chosen alignment, for direct I/O.
//!
//! Direct I/O (`O_DIRECT` on Linux, `FILE_FLAG_NO_BUFFERING` on Windows) requires the buffer address to be aligned,
//! usually to the logical sector size or the memory page. `Vec<u8>` only guarantees an alignment of 1, so
//! [`AlignedBuf`] allocates through `std::alloc` with an explicit [`Layout`].
//!
//! This module calls no OS function, so all of its tests run under Miri (rule 15).

use std::alloc::{self, Layout};
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

/// An owned, zero-initialised byte buffer whose address is a multiple of `align`.
pub struct AlignedBuf {
    ptr: NonNull<u8>,
    layout: Layout,
}

/// Why an [`AlignedBuf`] could not be created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlignError {
    /// The length was zero; direct I/O never transfers zero bytes.
    ZeroLength,
    /// The alignment was zero or not a power of two, or the size overflows when rounded up to it.
    BadAlignment { len: usize, align: usize },
}

impl fmt::Display for AlignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AlignError::ZeroLength => write!(f, "an aligned buffer cannot be empty"),
            AlignError::BadAlignment { len, align } => write!(
                f,
                "cannot allocate {len} bytes aligned to {align}: the alignment must be a power of two"
            ),
        }
    }
}

impl std::error::Error for AlignError {}

impl AlignedBuf {
    /// A zeroed buffer of `len` bytes at an address that is a multiple of `align`.
    pub fn zeroed(len: usize, align: usize) -> Result<AlignedBuf, AlignError> {
        if len == 0 {
            return Err(AlignError::ZeroLength);
        }
        let layout = Layout::from_size_align(len, align)
            .map_err(|_| AlignError::BadAlignment { len, align })?;
        // SAFETY: `layout` has a non-zero size (checked above), which is the only requirement of `alloc_zeroed`.
        let raw = unsafe { alloc::alloc_zeroed(layout) };
        let ptr = match NonNull::new(raw) {
            Some(ptr) => ptr,
            None => alloc::handle_alloc_error(layout),
        };
        Ok(AlignedBuf { ptr, layout })
    }

    /// A buffer holding a copy of `data`, aligned to `align`.
    pub fn copy_of(data: &[u8], align: usize) -> Result<AlignedBuf, AlignError> {
        let mut buf = AlignedBuf::zeroed(data.len(), align)?;
        buf.copy_from_slice(data);
        Ok(buf)
    }

    /// The alignment the buffer was allocated with.
    pub fn align(&self) -> usize {
        self.layout.align()
    }

    /// The start address, for passing to the OS.
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    /// The start address, for passing to the OS as a destination.
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

impl Deref for AlignedBuf {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` points to an allocation of `layout.size()` bytes that this value owns; every byte was
        // initialised (zeroed) when it was allocated, and `&self` rules out a concurrent `&mut` borrow.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl DerefMut for AlignedBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `deref`, and `&mut self` guarantees this is the only live reference to the bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: `ptr` was returned by `alloc_zeroed` with exactly this `layout` and has not been freed: this is the
        // only place that frees it, and `drop` runs once.
        unsafe { alloc::dealloc(self.ptr.as_ptr(), self.layout) }
    }
}

// SAFETY: `AlignedBuf` owns its allocation exclusively, like `Box<[u8]>`; moving it to another thread moves that
// ownership, and nothing else holds the pointer.
unsafe impl Send for AlignedBuf {}

// SAFETY: shared access only hands out `&[u8]` (through `Deref`), which is safe to read from many threads, like
// `&Box<[u8]>`; mutation needs `&mut self`.
unsafe impl Sync for AlignedBuf {}

impl fmt::Debug for AlignedBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlignedBuf")
            .field("len", &self.len())
            .field("align", &self.align())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_is_aligned_and_the_bytes_are_zero() {
        for align in [1usize, 8, 512, 4096] {
            let buf = AlignedBuf::zeroed(3 * align + 1, align).unwrap();
            assert_eq!(buf.as_ptr() as usize % align, 0, "align {align}");
            assert_eq!(buf.len(), 3 * align + 1);
            assert!(buf.iter().all(|&b| b == 0));
            assert_eq!(buf.align(), align);
        }
    }

    #[test]
    fn writes_are_visible_through_reads() {
        let mut buf = AlignedBuf::zeroed(4096, 4096).unwrap();
        for (i, b) in buf.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        assert_eq!(buf[0], 0);
        assert_eq!(buf[4095], (4095 % 251) as u8);
        let copy = AlignedBuf::copy_of(&buf, 512).unwrap();
        assert_eq!(&copy[..], &buf[..]);
        assert_eq!(copy.as_ptr() as usize % 512, 0);
    }

    #[test]
    fn bad_requests_are_rejected() {
        assert_eq!(
            AlignedBuf::zeroed(0, 512).unwrap_err(),
            AlignError::ZeroLength
        );
        assert_eq!(
            AlignedBuf::zeroed(10, 3).unwrap_err(),
            AlignError::BadAlignment { len: 10, align: 3 }
        );
        assert_eq!(
            AlignedBuf::zeroed(10, 0).unwrap_err(),
            AlignError::BadAlignment { len: 10, align: 0 }
        );
    }

    #[test]
    fn it_can_move_between_threads() {
        let mut buf = AlignedBuf::zeroed(64, 64).unwrap();
        buf[5] = 7;
        let handle = std::thread::spawn(move || buf[5]);
        assert_eq!(handle.join().unwrap(), 7);
    }
}
