//! Linux bindings: hand-written `extern "C"` declarations against the C library `std` already links: glibc, or musl
//! for static binaries (JAM-727).
//!
//! Constants come from the kernel UAPI headers (`asm-generic/fcntl.h`, `arch/arm64/include/uapi/asm/fcntl.h`,
//! `asm-generic/mman-common.h`, `linux/mman.h`, `linux/fcntl.h`, `linux/stat.h`, `linux/random.h`). Where x86_64 and
//! aarch64 differ (`O_DIRECT`, `O_DIRECTORY`), each architecture has its own value. Tests check the values against
//! the running kernel (for example, that `O_DIRECT` really makes a misaligned read fail).
//!
//! Errors are read from `errno` through `std::io::Error::last_os_error`.

use std::ffi::{CString, c_char, c_int, c_uint, c_void};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

// ---- constants ----

pub const O_RDONLY: c_int = 0o0;
pub const O_RDWR: c_int = 0o2;
pub const O_CREAT: c_int = 0o100;
pub const O_EXCL: c_int = 0o200;
pub const O_TRUNC: c_int = 0o1000;
pub const O_DSYNC: c_int = 0o10000;
pub const O_CLOEXEC: c_int = 0o2000000;
#[cfg(target_arch = "x86_64")]
pub const O_DIRECT: c_int = 0o40000;
#[cfg(target_arch = "x86_64")]
pub const O_DIRECTORY: c_int = 0o200000;
#[cfg(target_arch = "aarch64")]
pub const O_DIRECT: c_int = 0o200000;
#[cfg(target_arch = "aarch64")]
pub const O_DIRECTORY: c_int = 0o40000;

pub const AT_EMPTY_PATH: c_int = 0x1000;
pub const AT_STATX_SYNC_AS_STAT: c_int = 0;
pub const STATX_BASIC_STATS: c_uint = 0x7FF;
pub const STATX_DIOALIGN: c_uint = 0x2000;

pub const PROT_READ: c_int = 0x1;
pub const PROT_WRITE: c_int = 0x2;
pub const MAP_SHARED: c_int = 0x01;
pub const MAP_PRIVATE: c_int = 0x02;
pub const MAP_ANONYMOUS: c_int = 0x20;
pub const MADV_NORMAL: c_int = 0;
pub const MADV_RANDOM: c_int = 1;
pub const MADV_SEQUENTIAL: c_int = 2;
pub const MADV_WILLNEED: c_int = 3;

pub const EINTR: i32 = 4;
pub const EAGAIN: i32 = 11;
pub const EACCES: i32 = 13;

// Open file description locks (`man 2 fcntl`, "Open file description locks"; values from `asm-generic/fcntl.h`,
// which x86_64 and aarch64 both use).
pub const F_OFD_SETLK: c_int = 37;
pub const F_WRLCK: i16 = 1;
pub const SEEK_SET: i16 = 0;

/// `struct flock` from `asm-generic/fcntl.h` on LP64 (32 bytes): `l_start` and `l_len` are `off_t` (`i64`), `l_pid` is
/// `pid_t` (`i32`); the padding after `l_whence` and `l_pid` comes from `repr(C)`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Flock {
    pub l_type: i16,
    pub l_whence: i16,
    pub l_start: i64,
    pub l_len: i64,
    /// Must be 0 for open file description locks.
    pub l_pid: i32,
}

/// `struct statx_timestamp` from `linux/stat.h` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct StatxTimestamp {
    pub tv_sec: i64,
    pub tv_nsec: u32,
    pub reserved: i32,
}

/// `struct statx` from `linux/stat.h` (256 bytes). The layout is the same on every architecture.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Statx {
    pub stx_mask: u32,
    pub stx_blksize: u32,
    pub stx_attributes: u64,
    pub stx_nlink: u32,
    pub stx_uid: u32,
    pub stx_gid: u32,
    pub stx_mode: u16,
    pub spare0: u16,
    pub stx_ino: u64,
    pub stx_size: u64,
    pub stx_blocks: u64,
    pub stx_attributes_mask: u64,
    pub stx_atime: StatxTimestamp,
    pub stx_btime: StatxTimestamp,
    pub stx_ctime: StatxTimestamp,
    pub stx_mtime: StatxTimestamp,
    pub stx_rdev_major: u32,
    pub stx_rdev_minor: u32,
    pub stx_dev_major: u32,
    pub stx_dev_minor: u32,
    pub stx_mnt_id: u64,
    pub stx_dio_mem_align: u32,
    pub stx_dio_offset_align: u32,
    pub stx_subvol: u64,
    pub stx_atomic_write_unit_min: u32,
    pub stx_atomic_write_unit_max: u32,
    pub stx_atomic_write_segments_max: u32,
    pub stx_dio_read_offset_align: u32,
    pub stx_atomic_write_unit_max_opt: u32,
    pub spare2: u32,
    pub spare3: [u64; 8],
}

/// Room for glibc's `struct statfs64`. Only `f_type`, its first field (`__fsword_t`, a `long`), is read; the
/// buffer is larger than the struct (120 bytes on LP64), so the kernel never writes past it.
#[repr(C)]
pub struct StatfsBuf {
    pub f_type: i64,
    pub rest: [u64; 31],
}

// SAFETY: these declarations match the glibc prototypes (`man 2 open`, `pread`, `pwrite`, `fdatasync`, `fsync`,
// `fallocate`, `ftruncate`, `statx`, `fstatfs`, `mmap`, `munmap`, `madvise`, `mprotect`, `getrandom`,
// `sched_setaffinity` with `cpu_set_t *` as a byte pointer, `fcntl`, `gethostname`) on LP64 Linux,
// where `off64_t` is `i64`, `size_t` is `usize` and `ssize_t` is `isize`. The `*64` symbols are glibc's large-file
// names, which exist on both x86_64 and aarch64. the pinned toolchain's musl `libc.a` defines no `*64` symbols (checked with `nm`); its
// `off_t` is `int64_t` on every architecture, so its plain `open`, `pread`, `pwrite`, `fallocate`, `ftruncate`,
// `fstatfs` and `mmap` have exactly these signatures, and `link_name` binds the same Rust names to them. musl's
// `struct statfs` also starts with `f_type` as an `unsigned long` and is smaller than `StatfsBuf`.
unsafe extern "C" {
    #[cfg_attr(target_env = "musl", link_name = "open")]
    pub fn open64(path: *const c_char, flags: c_int, ...) -> c_int;
    #[cfg_attr(target_env = "musl", link_name = "pread")]
    pub fn pread64(fd: c_int, buf: *mut c_void, count: usize, offset: i64) -> isize;
    #[cfg_attr(target_env = "musl", link_name = "pwrite")]
    pub fn pwrite64(fd: c_int, buf: *const c_void, count: usize, offset: i64) -> isize;
    pub fn fdatasync(fd: c_int) -> c_int;
    pub fn fsync(fd: c_int) -> c_int;
    #[cfg_attr(target_env = "musl", link_name = "fallocate")]
    pub fn fallocate64(fd: c_int, mode: c_int, offset: i64, len: i64) -> c_int;
    #[cfg_attr(target_env = "musl", link_name = "ftruncate")]
    pub fn ftruncate64(fd: c_int, length: i64) -> c_int;
    pub fn statx(
        dirfd: c_int,
        path: *const c_char,
        flags: c_int,
        mask: c_uint,
        buf: *mut Statx,
    ) -> c_int;
    #[cfg_attr(target_env = "musl", link_name = "fstatfs")]
    pub fn fstatfs64(fd: c_int, buf: *mut StatfsBuf) -> c_int;
    #[cfg_attr(target_env = "musl", link_name = "mmap")]
    pub fn mmap64(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    pub fn munmap(addr: *mut c_void, len: usize) -> c_int;
    pub fn madvise(addr: *mut c_void, len: usize, advice: c_int) -> c_int;
    pub fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
    pub fn getrandom(buf: *mut c_void, len: usize, flags: c_uint) -> isize;
    pub fn sched_setaffinity(pid: c_int, size: usize, mask: *const u8) -> c_int;
    pub fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    pub fn gethostname(name: *mut c_char, len: usize) -> c_int;
}

// ---- process isolation (ARCH 59, JAM-727 decision 8; safe wrappers in `isolation.rs`) ----

// SAFETY: these match the prototypes in glibc and musl on LP64 Linux (`man 2 mount`, `umount2`, `pivot_root`,
// `sethostname`, `setresuid`, `setresgid`, `setgroups`, `prctl`, `dup2`, `execve`, `_exit`, `fork`, `kill`, `waitid`,
// `waitpid`, `getpid`, `signal`, `syscall`, `socket`, `bind`, `send`, `recv`, declared exactly as in `net/linux.rs`, `statvfs`, `man 3 statvfs`, `statfs`, `man 2 statfs`, `read`, `man 2 read`, `ioctl`, `man 2 ioctl`, and `poll`, `man 2 poll`, with `struct pollfd` laid out as in
// `net/linux.rs`): `uid_t`, `gid_t`, `pid_t` and `id_t` are 32-bit, `idtype_t` is an `int`,
// `size_t` is `usize`, `ssize_t` is `isize`, `socklen_t` is 32-bit, and `siginfo_t` is passed as a pointer to a 128-byte buffer (`SigInfo`). Both C libraries export
// every one of these names (checked with `nm` against the pinned toolchain's musl `libc.a` and Ubuntu 24.04's glibc).
// Neither exports `clone3`, `pidfd_send_signal`, `seccomp`, `rt_sigprocmask` or `rt_sigtimedwait` wrappers that
// match the kernel's interface, so those go through `syscall` with the kernel's argument types.
unsafe extern "C" {
    pub fn mount(
        source: *const c_char,
        target: *const c_char,
        fstype: *const c_char,
        flags: std::ffi::c_ulong,
        data: *const c_void,
    ) -> c_int;
    pub fn umount2(target: *const c_char, flags: c_int) -> c_int;
    pub fn pivot_root(new_root: *const c_char, put_old: *const c_char) -> c_int;
    pub fn sethostname(name: *const c_char, len: usize) -> c_int;
    pub fn setresuid(ruid: c_uint, euid: c_uint, suid: c_uint) -> c_int;
    pub fn setresgid(rgid: c_uint, egid: c_uint, sgid: c_uint) -> c_int;
    pub fn setgroups(size: usize, list: *const c_uint) -> c_int;
    pub fn prctl(
        option: c_int,
        arg2: std::ffi::c_ulong,
        arg3: std::ffi::c_ulong,
        arg4: std::ffi::c_ulong,
        arg5: std::ffi::c_ulong,
    ) -> c_int;
    pub fn dup2(old: c_int, new: c_int) -> c_int;
    pub fn execve(
        path: *const c_char,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> c_int;
    pub fn _exit(status: c_int) -> !;
    pub fn fork() -> c_int;
    pub fn kill(pid: c_int, sig: c_int) -> c_int;
    pub fn waitid(idtype: c_int, id: c_uint, info: *mut SigInfo, options: c_int) -> c_int;
    pub fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    pub fn getpid() -> c_int;
    pub fn signal(sig: c_int, handler: usize) -> usize;
    pub fn syscall(number: std::ffi::c_long, ...) -> std::ffi::c_long;
    pub fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    pub fn bind(fd: c_int, addr: *const u8, len: u32) -> c_int;
    pub fn send(fd: c_int, buf: *const c_void, len: usize, flags: c_int) -> isize;
    pub fn recv(fd: c_int, buf: *mut c_void, len: usize, flags: c_int) -> isize;
    pub fn statvfs(path: *const c_char, buf: *mut StatvfsBuf) -> c_int;
    pub fn statfs(path: *const c_char, buf: *mut StatfsBuf) -> c_int;
    pub fn poll(fds: *mut PollFd, nfds: std::ffi::c_ulong, timeout: c_int) -> c_int;
    pub fn getsockopt(
        fd: c_int,
        level: c_int,
        name: c_int,
        value: *mut c_void,
        len: *mut u32,
    ) -> c_int;
    pub fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    pub fn ioctl(fd: c_int, request: std::ffi::c_ulong, ...) -> c_int;
}

/// `struct pollfd` (`<poll.h>`: an `int` and two `short`s, 8 bytes), the same layout as `net/linux.rs`'s.
#[repr(C)]
pub struct PollFd {
    pub fd: c_int,
    pub events: i16,
    pub revents: i16,
}

/// Room for `struct statvfs` (112 bytes in glibc and musl on LP64). Only `f_flag` is read: an `unsigned long` at byte
/// 72, after eight 8-byte counts and the 8-byte `f_fsid` in both libraries' headers (`bits/statvfs.h`, musl
/// `include/sys/statvfs.h`, where the `f_fsid` padding is zero bits wide on 64-bit targets).
#[repr(C, align(8))]
pub struct StatvfsBuf(pub [u8; 128]);

/// Room for `siginfo_t` (128 bytes on every Linux architecture, `asm-generic/siginfo.h` `SI_MAX_SIZE`). On LP64 the
/// SIGCHLD fields start at byte 16: `si_pid` (16), `si_uid` (20), `si_status` (24); `si_code` is at byte 8.
#[repr(C, align(8))]
pub struct SigInfo(pub [u8; 128]);

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "a path given to crossdb-sys contains a NUL byte",
        )
    })
}

fn check(ret: c_int) -> io::Result<()> {
    if ret == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn offset(value: u64) -> io::Result<i64> {
    i64::try_from(value)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "offset larger than i64::MAX"))
}

/// An open file descriptor. `OwnedFd` closes it on drop.
pub struct File {
    fd: OwnedFd,
}

impl File {
    pub fn open(path: &Path, flags: c_int) -> io::Result<File> {
        let path = c_path(path)?;
        loop {
            // SAFETY: `path` is a NUL-terminated string that outlives the call; the mode argument is a `c_uint`,
            // the promoted type of `mode_t` that `open` reads from its variadic arguments when `O_CREAT` is set.
            let fd = unsafe { open64(path.as_ptr(), flags | O_CLOEXEC, 0o644 as c_uint) };
            if fd >= 0 {
                // SAFETY: `open64` just returned this descriptor, so it is open and owned by nobody else.
                let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                return Ok(File { fd });
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(EINTR) {
                return Err(error);
            }
        }
    }

    pub fn raw(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    pub fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
        let at = offset(at)?;
        loop {
            // SAFETY: `buf` is a live, writable slice of `buf.len()` bytes for the whole call, and `self.fd` is open.
            let n = unsafe { pread64(self.raw(), buf.as_mut_ptr().cast(), buf.len(), at) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(EINTR) {
                return Err(error);
            }
        }
    }

    pub fn write_at(&self, buf: &[u8], at: u64) -> io::Result<usize> {
        let at = offset(at)?;
        loop {
            // SAFETY: `buf` is a live, readable slice of `buf.len()` bytes for the whole call, and `self.fd` is open.
            let n = unsafe { pwrite64(self.raw(), buf.as_ptr().cast(), buf.len(), at) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(EINTR) {
                return Err(error);
            }
        }
    }

    /// `fdatasync`. Never retried, not even on `EINTR`: a failed flush is reported to the caller as is.
    pub fn sync_data(&self) -> io::Result<()> {
        // SAFETY: `self.fd` is an open descriptor; `fdatasync` takes no pointers.
        check(unsafe { fdatasync(self.raw()) })
    }

    /// `fsync`. Never retried.
    pub fn sync_all(&self) -> io::Result<()> {
        // SAFETY: `self.fd` is an open descriptor; `fsync` takes no pointers.
        check(unsafe { fsync(self.raw()) })
    }

    /// `fallocate` with mode 0: allocate the range and extend the file size if needed.
    pub fn allocate(&self, at: u64, len: u64) -> io::Result<()> {
        let (at, len) = (offset(at)?, offset(len)?);
        // SAFETY: `self.fd` is an open descriptor; `fallocate` takes no pointers.
        check(unsafe { fallocate64(self.raw(), 0, at, len) })
    }

    pub fn set_len(&self, len: u64) -> io::Result<()> {
        let len = offset(len)?;
        // SAFETY: `self.fd` is an open descriptor; `ftruncate` takes no pointers.
        check(unsafe { ftruncate64(self.raw(), len) })
    }

    pub fn statx(&self, mask: c_uint) -> io::Result<Statx> {
        let mut out = Statx::default();
        // SAFETY: with `AT_EMPTY_PATH` and an empty path, `statx` describes `self.fd` itself; the path is a static
        // NUL-terminated empty string and `out` is a valid, writable `struct statx`.
        check(unsafe {
            statx(
                self.raw(),
                c"".as_ptr(),
                AT_EMPTY_PATH | AT_STATX_SYNC_AS_STAT,
                mask,
                &mut out,
            )
        })?;
        Ok(out)
    }

    pub fn fs_magic(&self) -> io::Result<u64> {
        let mut out = StatfsBuf {
            f_type: 0,
            rest: [0; 31],
        };
        // SAFETY: `out` is writable and larger than glibc's `struct statfs64`, and `self.fd` is open.
        check(unsafe { fstatfs64(self.raw(), &mut out) })?;
        Ok(out.f_type as u64)
    }
}

pub fn fill_random(buf: &mut [u8]) -> io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        let rest = &mut buf[filled..];
        // SAFETY: `rest` is a live, writable slice of `rest.len()` bytes; flags 0 means the default (blocking)
        // `/dev/urandom` source.
        let n = unsafe { getrandom(rest.as_mut_ptr().cast(), rest.len(), 0) };
        if n < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(EINTR) {
                continue;
            }
            return Err(error);
        }
        filled += n as usize;
    }
    Ok(())
}

/// A private, anonymous mapping of `len` bytes, readable and writable.
pub fn map_anonymous(len: usize) -> io::Result<*mut u8> {
    // SAFETY: a null address lets the kernel choose; an anonymous private mapping has no file (fd -1, offset 0).
    let ptr = unsafe {
        mmap64(
            std::ptr::null_mut(),
            len,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if ptr as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(ptr.cast())
}

/// A shared, read-write mapping of the first `len` bytes of the open file `fd` (DB 6, JAM-733). Stores through it
/// reach the file's page cache, so other processes mapping the same file see them, and they survive the death of the
/// process that made them.
pub fn map_shared_file(fd: c_int, len: usize) -> io::Result<*mut u8> {
    // SAFETY: a null address lets the kernel choose; `fd` is an open, read-write descriptor the caller keeps open for
    // the call, and offset 0 is page-aligned. A failed call returns `MAP_FAILED` and touches no memory.
    let ptr = unsafe {
        mmap64(
            std::ptr::null_mut(),
            len,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            fd,
            0,
        )
    };
    if ptr as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(ptr.cast())
}

/// # Safety
///
/// `ptr` and `len` must be exactly a mapping returned by [`map_anonymous`] or [`map_shared_file`] that has not been
/// unmapped, and no reference into it may be used afterwards.
pub unsafe fn unmap(ptr: *mut u8, len: usize) -> io::Result<()> {
    // SAFETY: the caller guarantees `ptr`/`len` describe a live mapping that nothing references any more.
    check(unsafe { munmap(ptr.cast(), len) })
}

/// # Safety
///
/// `ptr` and `len` must describe a live mapping from [`map_anonymous`], and no reference into it may be used in a
/// way the new protection forbids.
pub unsafe fn protect(ptr: *mut u8, len: usize, prot: c_int) -> io::Result<()> {
    // SAFETY: the caller guarantees the range is a live mapping and that no reference violates `prot`.
    check(unsafe { mprotect(ptr.cast(), len, prot) })
}

/// # Safety
///
/// `ptr` and `len` must describe a live mapping from [`map_anonymous`], and `advice` must not change its contents
/// (`MADV_NORMAL`, `MADV_RANDOM`, `MADV_SEQUENTIAL` or `MADV_WILLNEED`).
pub unsafe fn advise(ptr: *mut u8, len: usize, advice: c_int) -> io::Result<()> {
    // SAFETY: the caller guarantees the range is a live mapping and that the advice only affects performance.
    check(unsafe { madvise(ptr.cast(), len, advice) })
}

/// Pins the calling thread (pid 0) to `cpu` with a 1024-bit `cpu_set_t`.
pub fn pin_current_thread(cpu: usize) -> io::Result<()> {
    let mut set = [0u8; 128];
    if cpu >= set.len() * 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CPU index beyond the 1024 a cpu_set_t holds",
        ));
    }
    set[cpu / 8] |= 1 << (cpu % 8);
    // SAFETY: `set` is a live 128-byte `cpu_set_t` whose size is passed; pid 0 is the calling thread.
    check(unsafe { sched_setaffinity(0, set.len(), set.as_ptr()) })
}

/// One `F_OFD_SETLK` call of type `l_type` on `[start, start + 1)` of `fd`. Returns `Ok(false)` when another open
/// file description holds a conflicting lock (`EAGAIN` or `EACCES`). The lock is released when the open file
/// description's last descriptor closes.
pub fn ofd_lock_byte(fd: RawFd, start: u64, l_type: i16) -> io::Result<bool> {
    let lock = Flock {
        l_type,
        l_whence: SEEK_SET,
        l_start: offset(start)?,
        l_len: 1,
        l_pid: 0,
    };
    loop {
        // SAFETY: `fd` is an open descriptor the caller owns; `lock` is a live `struct flock` that `F_OFD_SETLK` only
        // reads.
        let ret = unsafe { fcntl(fd, F_OFD_SETLK, &lock as *const Flock) };
        if ret != -1 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(EINTR) => continue,
            Some(EAGAIN) | Some(EACCES) => return Ok(false),
            _ => return Err(error),
        }
    }
}

/// The host name (`gethostname(2)`). A name the kernel truncated is an error.
pub fn host_name() -> io::Result<String> {
    // The kernel's limit is 64 bytes (`HOST_NAME_MAX`); the buffer leaves room for the NUL.
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is writable for its length, which is passed.
    check(unsafe { gethostname(buf.as_mut_ptr().cast::<c_char>(), buf.len()) })?;
    let len = buf.iter().position(|&b| b == 0).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the host name has no NUL terminator",
        )
    })?;
    Ok(String::from_utf8_lossy(&buf[..len]).into_owned())
}

// ---- glue for `crate::file` ----

use crate::events::AlignmentSource;
use crate::file::{AlignmentHint, Create, OpenOptions};
use crate::fs::FsInfo;

pub(crate) fn open(path: &Path, options: &OpenOptions) -> io::Result<File> {
    let mut flags = if options.write { O_RDWR } else { O_RDONLY };
    flags |= match options.create {
        Create::New => O_CREAT | O_EXCL,
        Create::Truncate => O_CREAT | O_TRUNC,
        Create::Existing => 0,
        Create::OpenOrCreate => O_CREAT,
    };
    if options.direct {
        flags |= O_DIRECT;
    }
    if options.write_through {
        flags |= O_DSYNC;
    }
    File::open(path, flags)
}

pub(crate) fn fs_info(file: &File, _path: &Path) -> io::Result<FsInfo> {
    Ok(FsInfo::from_linux_magic(file.fs_magic()?))
}

pub(crate) fn alignment_hint(file: &File, _path: &Path) -> io::Result<AlignmentHint> {
    let stx = file.statx(STATX_DIOALIGN)?;
    let reported = stx.stx_mask & STATX_DIOALIGN != 0 && stx.stx_dio_offset_align != 0;
    Ok(AlignmentHint {
        memory: reported.then_some(stx.stx_dio_mem_align),
        offset: reported.then_some(stx.stx_dio_offset_align),
        logical_sector: None,
        physical_sector: None,
        source: if reported {
            AlignmentSource::Statx
        } else {
            AlignmentSource::Trial
        },
    })
}

pub(crate) fn sync_data(file: &File) -> io::Result<()> {
    file.sync_data()
}

pub(crate) fn sync_all(file: &File) -> io::Result<()> {
    file.sync_all()
}

pub(crate) fn allocate(file: &File, at: u64, len: u64) -> io::Result<()> {
    file.allocate(at, len)
}

pub(crate) fn len(file: &File) -> io::Result<u64> {
    Ok(file.statx(STATX_BASIC_STATS)?.stx_size)
}

pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir, O_RDONLY | O_DIRECTORY)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statx_has_the_uapi_layout() {
        assert_eq!(std::mem::size_of::<StatxTimestamp>(), 16);
        assert_eq!(std::mem::size_of::<Statx>(), 256);
        assert_eq!(std::mem::offset_of!(Statx, stx_ino), 32);
        assert_eq!(std::mem::offset_of!(Statx, stx_atime), 64);
        assert_eq!(std::mem::offset_of!(Statx, stx_rdev_major), 128);
        assert_eq!(std::mem::offset_of!(Statx, stx_mnt_id), 144);
        assert_eq!(std::mem::offset_of!(Statx, stx_dio_mem_align), 152);
        assert_eq!(std::mem::offset_of!(Statx, stx_dio_offset_align), 156);
        assert_eq!(std::mem::offset_of!(Statx, spare3), 192);
    }
}
