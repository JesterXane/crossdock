//! [`Mapping`]: a region of anonymous, zero-filled, read-write memory taken straight from the OS (`mmap` on Linux,
//! `VirtualAlloc` on Windows), page-aligned and returned to the OS on drop. Later engine code (the buffer pool,
//! DB 9) builds on it.

use std::io;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

use crate::os;

/// An owned anonymous memory mapping.
pub struct Mapping {
    ptr: NonNull<u8>,
    len: usize,
}

/// How the pages of a [`Mapping`] will be used (`madvise(2)`). Linux only.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advice {
    Normal,
    Random,
    Sequential,
    WillNeed,
}

impl Mapping {
    /// Maps `len` bytes of zeroed memory. `len` must not be zero.
    pub fn anonymous(len: usize) -> io::Result<Mapping> {
        if len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a mapping cannot be empty",
            ));
        }
        let raw = os::map_anonymous(len)?;
        let ptr =
            NonNull::new(raw).ok_or_else(|| io::Error::other("the OS returned a null mapping"))?;
        Ok(Mapping { ptr, len })
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    /// Tells the kernel how the pages will be used. Advice changes performance, never contents.
    #[cfg(target_os = "linux")]
    pub fn advise(&self, advice: Advice) -> io::Result<()> {
        let value = match advice {
            Advice::Normal => os::MADV_NORMAL,
            Advice::Random => os::MADV_RANDOM,
            Advice::Sequential => os::MADV_SEQUENTIAL,
            Advice::WillNeed => os::MADV_WILLNEED,
        };
        // SAFETY: `ptr`/`len` are exactly the live mapping this value owns, and none of these advice values changes
        // the contents or validity of the memory.
        unsafe { os::advise(self.ptr.as_ptr(), self.len, value) }
    }

    /// Makes the mapping read only (`mprotect(PROT_READ)`). The result has no `DerefMut`, so no write can reach the
    /// protected pages; [`ReadOnlyMapping::make_writable`] turns it back. Linux only.
    #[cfg(target_os = "linux")]
    pub fn make_read_only(self) -> io::Result<ReadOnlyMapping> {
        // SAFETY: the range is the live mapping this value owns, and taking `self` by value means no `&mut [u8]` into
        // it is alive; the returned type only hands out `&[u8]`, which reading pages allows.
        unsafe { os::protect(self.ptr.as_ptr(), self.len, os::PROT_READ) }?;
        Ok(ReadOnlyMapping { inner: self })
    }
}

/// A [`Mapping`] whose pages are read only. Linux only.
#[cfg(target_os = "linux")]
pub struct ReadOnlyMapping {
    inner: Mapping,
}

#[cfg(target_os = "linux")]
impl ReadOnlyMapping {
    /// Restores read-write access (`mprotect(PROT_READ | PROT_WRITE)`).
    pub fn make_writable(self) -> io::Result<Mapping> {
        // SAFETY: the range is the live mapping owned by `self.inner`; widening the protection invalidates nothing.
        unsafe {
            os::protect(
                self.inner.ptr.as_ptr(),
                self.inner.len,
                os::PROT_READ | os::PROT_WRITE,
            )
        }?;
        Ok(self.inner)
    }
}

#[cfg(target_os = "linux")]
impl Deref for ReadOnlyMapping {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.inner
    }
}

impl Deref for Mapping {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: the mapping is `len` readable bytes, zero-filled by the OS when created and owned by this value for
        // as long as the borrow lasts.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for Mapping {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `deref`, the mapping is readable and writable (it is created read-write), and `&mut self`
        // makes this the only live reference.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `ptr`/`len` are the mapping created in `anonymous`, released only here, once; no borrow of it can
        // outlive `self`.
        let _ = unsafe { os::unmap(self.ptr.as_ptr(), self.len) };
    }
}

// SAFETY: a `Mapping` exclusively owns its memory, like `Box<[u8]>`, so moving it between threads is sound.
unsafe impl Send for Mapping {}

// SAFETY: shared access only hands out `&[u8]`; mutation needs `&mut self`.
unsafe impl Sync for Mapping {}
