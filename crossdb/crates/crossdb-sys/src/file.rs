//! [`DirectFile`]: a file opened for positional I/O, optionally bypassing the OS page cache, with the flush,
//! preallocation and storage queries the durability self-test needs.

use std::io;
use std::path::{Path, PathBuf};

use crate::events::AlignmentSource;
use crate::fault::{self, FileIo, Op};
use crate::fs::FsInfo;
use crate::os;

/// What to do when the file exists or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Create {
    /// Fail if it exists.
    New,
    /// Create it, or open and truncate it.
    Truncate,
    /// It must exist.
    Existing,
    /// Create it if missing, otherwise open it as is.
    OpenOrCreate,
}

/// How Windows performs the I/O. Ignored on Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsIo {
    /// A synchronous handle: each call completes before it returns.
    Synchronous,
    /// An overlapped handle (`FILE_FLAG_OVERLAPPED`); each call waits for its own completion event.
    Overlapped,
}

/// How to open a [`DirectFile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOptions {
    pub write: bool,
    pub create: Create,
    /// Bypass the page cache: `O_DIRECT` on Linux, `FILE_FLAG_NO_BUFFERING` on Windows. Buffers, offsets and lengths
    /// must then be aligned (see [`DirectFile::alignment_hint`]).
    pub direct: bool,
    /// Every write is durable when it returns: `O_DSYNC` on Linux, `FILE_FLAG_WRITE_THROUGH` on Windows.
    pub write_through: bool,
    pub windows_io: WindowsIo,
}

impl OpenOptions {
    /// Read only, file must exist, buffered.
    pub fn read() -> OpenOptions {
        OpenOptions {
            write: false,
            create: Create::Existing,
            direct: false,
            write_through: false,
            windows_io: WindowsIo::Synchronous,
        }
    }

    /// Read and write, created if missing, buffered.
    pub fn read_write() -> OpenOptions {
        OpenOptions {
            write: true,
            create: Create::OpenOrCreate,
            ..OpenOptions::read()
        }
    }

    pub fn create(mut self, create: Create) -> OpenOptions {
        self.create = create;
        self
    }

    pub fn direct(mut self, direct: bool) -> OpenOptions {
        self.direct = direct;
        self
    }

    pub fn write_through(mut self, write_through: bool) -> OpenOptions {
        self.write_through = write_through;
        self
    }

    pub fn windows_io(mut self, io: WindowsIo) -> OpenOptions {
        self.windows_io = io;
        self
    }
}

/// What the OS reports about direct-I/O alignment for a file, before any trial.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlignmentHint {
    /// Required alignment of buffer addresses, if reported.
    pub memory: Option<u32>,
    /// Required alignment of file offsets and lengths, if reported.
    pub offset: Option<u32>,
    pub logical_sector: Option<u32>,
    pub physical_sector: Option<u32>,
    pub source: AlignmentSource,
}

/// An open file for positional reads and writes.
pub struct DirectFile {
    inner: os::File,
    path: PathBuf,
    options: OpenOptions,
}

impl DirectFile {
    pub fn open(path: &Path, options: &OpenOptions) -> io::Result<DirectFile> {
        fault::hook(Op::Open, path)?;
        let inner = os::open(path, options)?;
        Ok(DirectFile {
            inner,
            path: path.to_path_buf(),
            options: options.clone(),
        })
    }

    pub fn options(&self) -> &OpenOptions {
        &self.options
    }

    /// The file system the file lives on, with every network signal the OS gives.
    pub fn fs_info(&self) -> io::Result<FsInfo> {
        os::fs_info(&self.inner, &self.path)
    }

    /// What the OS says about direct-I/O alignment: `statx(STATX_DIOALIGN)` on Linux, `FILE_STORAGE_INFO` (and the
    /// volume's `IOCTL_STORAGE_QUERY_PROPERTY` when it answers) on Windows.
    pub fn alignment_hint(&self) -> io::Result<AlignmentHint> {
        os::alignment_hint(&self.inner, &self.path)
    }
}

#[cfg(target_os = "linux")]
impl std::os::fd::AsRawFd for DirectFile {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.inner.raw()
    }
}

#[cfg(windows)]
impl std::os::windows::io::AsRawHandle for DirectFile {
    fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
        self.inner.raw()
    }
}

impl FileIo for DirectFile {
    fn path(&self) -> &Path {
        &self.path
    }

    fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
        fault::hook(Op::Read, &self.path)?;
        self.inner.read_at(buf, at)
    }

    fn write_at(&self, buf: &[u8], at: u64) -> io::Result<usize> {
        fault::hook(Op::Write, &self.path)?;
        self.inner.write_at(buf, at)
    }

    /// `fdatasync` / `FlushFileBuffers`. A failure is final: the caller must not retry (see the crate docs).
    fn sync_data(&self) -> io::Result<()> {
        fault::hook(Op::SyncData, &self.path)?;
        os::sync_data(&self.inner)
    }

    /// `fsync` / `FlushFileBuffers`. A failure is final.
    fn sync_all(&self) -> io::Result<()> {
        fault::hook(Op::SyncAll, &self.path)?;
        os::sync_all(&self.inner)
    }

    /// Reserves disk blocks for `at..at + len` and extends the file size to `at + len` if it is smaller:
    /// `fallocate(fd, 0, ...)` on Linux, `FileAllocationInfo` then `FileEndOfFileInfo` on Windows.
    fn allocate(&self, at: u64, len: u64) -> io::Result<()> {
        fault::hook(Op::Allocate, &self.path)?;
        os::allocate(&self.inner, at, len)
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        fault::hook(Op::SetLen, &self.path)?;
        self.inner.set_len(len)
    }

    fn len(&self) -> io::Result<u64> {
        os::len(&self.inner)
    }
}

/// Makes a directory's entries durable, so that a file created, renamed or deleted in it survives a crash. On Linux
/// this is `fsync` on the directory (`fsync(2)`: "Calling fsync() does not necessarily ensure that the entry in the
/// directory containing the file has also reached disk"). On Windows it is `FlushFileBuffers` on a directory handle.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    fault::hook(Op::SyncDir, dir)?;
    os::sync_dir(dir)
}

/// Fills `buf` from the OS's cryptographic random source: `getrandom(2)` on Linux, `BCryptGenRandom` with the
/// system-preferred RNG on Windows.
pub fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
    os::fill_random(buf)
}
