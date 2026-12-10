//! [`Mapping`]: a region of anonymous, zero-filled, read-write memory taken straight from the OS (`mmap` on Linux,
//! `VirtualAlloc` on Windows), page-aligned and returned to the OS on drop. Later engine code (the buffer pool,
//! DB 9) builds on it.
//!
//! [`SharedFileMapping`] (DB 6, JAM-733): a file mapped read-write and shared between processes, seen only as
//! `AtomicU64` words, so access from any number of threads and processes is free of data races. The fuzzer's parent
//! and child processes use it to hand over the input in flight and a heartbeat.

use std::fs::File;
use std::io;
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::AtomicU64;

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

/// A file mapped read-write and shared (`MAP_SHARED` on Linux, a section view on Windows), seen as a slice of
/// [`AtomicU64`].
///
/// Every process that maps the same file sees the same words, and stores reach the file even if the process that made
/// them dies. All access goes through atomics, so concurrent use from threads or processes is never a data race;
/// ordering between processes follows the atomic orderings the caller chooses, as between threads.
pub struct SharedFileMapping {
    ptr: NonNull<u8>,
    len: usize,
    #[cfg(windows)]
    _section: std::os::windows::io::OwnedHandle,
    _file: File,
}

impl SharedFileMapping {
    /// Opens `path` read-write (creating it if missing), extends it to `len` bytes if it is shorter (new bytes read as
    /// zero) and maps its first `len` bytes. A longer file is not truncated. `len` must be a non-zero multiple of 8.
    pub fn open(path: &Path, len: usize) -> io::Result<SharedFileMapping> {
        if len == 0 || !len.is_multiple_of(8) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a shared mapping must be a non-zero multiple of 8 bytes",
            ));
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        if file.metadata()?.len() < len as u64 {
            file.set_len(len as u64)?;
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let raw = os::map_shared_file(file.as_raw_fd(), len)?;
            let ptr = NonNull::new(raw)
                .ok_or_else(|| io::Error::other("the OS returned a null mapping"))?;
            Ok(SharedFileMapping {
                ptr,
                len,
                _file: file,
            })
        }
        #[cfg(windows)]
        {
            let (section, raw) = os::map_shared_file(&file, len)?;
            let ptr = NonNull::new(raw)
                .ok_or_else(|| io::Error::other("the OS returned a null mapping"))?;
            Ok(SharedFileMapping {
                ptr,
                len,
                _section: section,
                _file: file,
            })
        }
    }

    /// The mapped length in bytes.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Always false: an empty mapping cannot be created.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// The mapping as `len / 8` atomic words.
    pub fn words(&self) -> &[AtomicU64] {
        // SAFETY: the mapping is `len` readable and writable bytes (`len` a multiple of 8) for as long as `self` lives,
        // and its base is page-aligned, so it is aligned for `AtomicU64`. `AtomicU64` has the size and alignment of
        // `u64` and every bit pattern is valid, and all access through the slice is atomic, so other threads and
        // processes writing the same words concurrently is not a data race. Every supported target (x86_64 and
        // aarch64; see the `compile_error!` in lib.rs) has lock-free 64-bit atomics (`target_has_atomic = "64"`), so
        // the atomicity holds across processes, not only between threads of one process.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr().cast::<AtomicU64>(), self.len / 8) }
    }
}

impl Drop for SharedFileMapping {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        // SAFETY: `ptr`/`len` are the mapping created in `open`, unmapped only here, once; no borrow of it can outlive
        // `self`.
        let _ = unsafe { os::unmap(self.ptr.as_ptr(), self.len) };
        #[cfg(windows)]
        // SAFETY: `ptr` is the view created in `open`, unmapped only here, once, before the section handle and the file
        // close (fields drop after this body); no borrow of it can outlive `self`.
        let _ = unsafe { os::unmap_view(self.ptr.as_ptr()) };
    }
}

// SAFETY: the value owns its view, file and section handle; moving them between threads is sound.
unsafe impl Send for SharedFileMapping {}

// SAFETY: shared access only hands out `&[AtomicU64]`, which is `Sync`.
unsafe impl Sync for SharedFileMapping {}
