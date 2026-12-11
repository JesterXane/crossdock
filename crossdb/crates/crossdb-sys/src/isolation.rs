//! Process isolation for the process runner (ARCH 59, JAM-727 decisions 8 and 43): starting a process in new
//! namespaces, waiting for it through a pidfd, and the calls its init stage makes inside them (mounts, `pivot_root`,
//! host name, user IDs, capabilities, seccomp, signals). Linux only.
//!
//! Values come from the kernel UAPI headers: `linux/sched.h` (`CLONE_*`, `struct clone_args`), `linux/mount.h`
//! (`MS_*`, `MNT_DETACH`), `linux/prctl.h`, `linux/seccomp.h`, `linux/filter.h` (`struct sock_filter`,
//! `struct sock_fprog`), `asm-generic/siginfo.h` and the system call tables `arch/x86/entry/syscalls/syscall_64.tbl` and
//! `include/uapi/asm-generic/unistd.h` (aarch64). Numbers from 424 up are the same on every architecture.
//!
//! The one delicate call is [`spawn`]: its child is a copy of a possibly multithreaded process, so between `clone3`
//! and `execve` it makes only async-signal-safe calls (`dup2`, `execve`, `_exit`) on memory prepared before the
//! clone (`man 7 signal-safety`). Everything else here runs in a single-threaded init stage or in the runner itself.

use crate::linux::{self as sys, PollFd, SigInfo, StatfsBuf, StatvfsBuf};
use std::ffi::{CString, c_char, c_int, c_long, c_ulong};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

// SAFETY: this matches the glibc and musl prototype `int fcntl(int fd, int cmd, ...)` (`man 2 fcntl`); every call here
// passes one `int` argument (F_DUPFD_CLOEXEC's lowest number, F_SETFD's flags). It is declared here rather than in
// `linux.rs`, with the same signature lane 1 (DB 17a) adds there, so the two declarations never clash.
unsafe extern "C" {
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
}

// ---- namespaces (`linux/sched.h`) ----

pub const CLONE_NEWNS: u64 = 0x0002_0000;
pub const CLONE_NEWUTS: u64 = 0x0400_0000;
pub const CLONE_NEWIPC: u64 = 0x0800_0000;
pub const CLONE_NEWUSER: u64 = 0x1000_0000;
pub const CLONE_NEWPID: u64 = 0x2000_0000;
pub const CLONE_NEWNET: u64 = 0x4000_0000;
/// The six namespaces of decision 43.
pub const ALL_NAMESPACES: u64 =
    CLONE_NEWNS | CLONE_NEWUTS | CLONE_NEWIPC | CLONE_NEWUSER | CLONE_NEWPID | CLONE_NEWNET;
const CLONE_PIDFD: u64 = 0x1000;

// ---- mounts (`linux/mount.h`) ----

pub const MS_RDONLY: u64 = 1;
pub const MS_NOSUID: u64 = 2;
pub const MS_NODEV: u64 = 4;
pub const MS_NOEXEC: u64 = 8;
pub const MS_REMOUNT: u64 = 32;
pub const MS_BIND: u64 = 4096;
pub const MS_REC: u64 = 16384;
pub const MS_PRIVATE: u64 = 1 << 18;
pub const MNT_DETACH: c_int = 2;

// ---- signals ----

pub const SIGHUP: c_int = 1;
pub const SIGINT: c_int = 2;
pub const SIGQUIT: c_int = 3;
pub const SIGKILL: c_int = 9;
pub const SIGPIPE: c_int = 13;
pub const SIGTERM: c_int = 15;
pub const SIGCHLD: c_int = 17;

// ---- system call numbers ----

const SYS_PIDFD_SEND_SIGNAL: c_long = 424;
const SYS_PIDFD_OPEN: c_long = 434;
/// `pidfd_getfd` (Linux 5.6); one number on every architecture (`include/uapi/asm-generic/unistd.h`).
const SYS_PIDFD_GETFD: c_long = 438;
const SYS_CLONE3: c_long = 435;
#[cfg(target_arch = "x86_64")]
const SYS_RT_SIGPROCMASK: c_long = 14;
#[cfg(target_arch = "x86_64")]
const SYS_RT_SIGTIMEDWAIT: c_long = 128;
#[cfg(target_arch = "x86_64")]
const SYS_SECCOMP: c_long = 317;
#[cfg(target_arch = "x86_64")]
const SYS_SETRESUID: c_long = 117;
#[cfg(target_arch = "x86_64")]
const SYS_SETRESGID: c_long = 119;
#[cfg(target_arch = "aarch64")]
const SYS_SETRESUID: c_long = 147;
#[cfg(target_arch = "aarch64")]
const SYS_SETRESGID: c_long = 149;
#[cfg(target_arch = "aarch64")]
const SYS_RT_SIGPROCMASK: c_long = 135;
#[cfg(target_arch = "aarch64")]
const SYS_RT_SIGTIMEDWAIT: c_long = 137;
#[cfg(target_arch = "aarch64")]
const SYS_SECCOMP: c_long = 277;

const P_PIDFD: c_int = 3;
const WEXITED: c_int = 4;
const WNOHANG: c_int = 1;
const CLD_EXITED: i32 = 1;
const CLD_KILLED: i32 = 2;
const CLD_DUMPED: i32 = 3;
const ECHILD: i32 = 10;
const EINTR: i32 = 4;
const PR_CAPBSET_DROP: c_int = 24;
const PR_SET_NO_NEW_PRIVS: c_int = 38;
const SECCOMP_SET_MODE_FILTER: c_ulong = 1;
/// Log every action except allow (`man 2 seccomp`), so a refused call shows in the kernel log (decision 15).
const SECCOMP_FILTER_FLAG_LOG: c_ulong = 2;
/// `SECCOMP_FILTER_FLAG_NEW_LISTENER` (Linux 5.0): the call returns a descriptor for user notifications.
const SECCOMP_FILTER_FLAG_NEW_LISTENER: c_ulong = 8;
/// `SECCOMP_GET_NOTIF_SIZES`: the kernel's sizes of the notification structures.
const SECCOMP_GET_NOTIF_SIZES: c_ulong = 3;
/// `SECCOMP_RET_USER_NOTIF` (`linux/seccomp.h`): pass the call to the listener.
pub const SECCOMP_RET_USER_NOTIF: u32 = 0x7fc0_0000;
/// `SECCOMP_USER_NOTIF_FLAG_CONTINUE` (Linux 5.5): the kernel runs the call as if no filter had stopped it.
const SECCOMP_USER_NOTIF_FLAG_CONTINUE: u32 = 1;
/// `SECCOMP_IOCTL_NOTIF_RECV = SECCOMP_IOWR(0, struct seccomp_notif)`: `_IOC(READ|WRITE, '!', 0, 80)`.
const SECCOMP_IOCTL_NOTIF_RECV: c_ulong = 0xC050_2100;
/// `SECCOMP_IOCTL_NOTIF_SEND = SECCOMP_IOWR(1, struct seccomp_notif_resp)`: `_IOC(READ|WRITE, '!', 1, 24)`.
const SECCOMP_IOCTL_NOTIF_SEND: c_ulong = 0xC018_2101;
const ENOENT: i32 = 2;
const F_DUPFD_CLOEXEC: c_int = 1030;
const POLLIN: i16 = 0x001;
const F_SETFD: c_int = 2;
const FD_CLOEXEC: c_int = 1;
/// The lowest descriptor number the sources of [`spawn`]'s descriptor moves are copied to, so no source can be
/// overwritten by an earlier move's target.
const HIGH_FD: c_int = 100;

/// `struct clone_args` up to `tls` (`CLONE_ARGS_SIZE_VER0`, 64 bytes).
#[repr(C)]
struct CloneArgs {
    flags: u64,
    pidfd: u64,
    child_tid: u64,
    parent_tid: u64,
    exit_signal: u64,
    stack: u64,
    stack_size: u64,
    tls: u64,
}

fn check(ret: c_int) -> io::Result<c_int> {
    if ret == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

fn check_long(ret: c_long) -> io::Result<c_long> {
    if ret == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

fn c_str(s: &[u8]) -> io::Result<CString> {
    CString::new(s)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a string contains a NUL byte"))
}

fn c_path(p: &Path) -> io::Result<CString> {
    c_str(p.as_os_str().as_bytes())
}

/// How a process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitStatus {
    /// Exited with this code (0 to 255).
    Exited(i32),
    /// Killed by this signal.
    Signaled(i32),
}

/// A process started by [`spawn`], held by its pidfd so it can be waited for and signalled without pid reuse races.
#[derive(Debug)]
pub struct Child {
    pid: i32,
    pidfd: OwnedFd,
}

impl Child {
    /// Opens a process that is not (or no longer) the caller's child, by its pid in the caller's pid namespace
    /// (`man 2 pidfd_open`). It can be signalled and watched with [`Child::wait_exit`]; [`Child::wait`] works only for
    /// the caller's own children.
    pub fn open(pid: i32) -> io::Result<Child> {
        if pid <= 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pid must be positive",
            ));
        }
        // SAFETY: pidfd_open takes (pid_t pid, unsigned int flags); flags 0 returns a new close-on-exec pidfd.
        let fd = check_long(unsafe { sys::syscall(SYS_PIDFD_OPEN, pid, 0u32) })?;
        // SAFETY: `fd` was just returned by pidfd_open, so it is open and owned by nobody else.
        let pidfd = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
        Ok(Child { pid, pidfd })
    }

    /// Waits up to `timeout_ms` (-1: no limit) for the process to exit, without reaping it: a pidfd is readable once
    /// its process has exited (`man 2 pidfd_open`, "poll"). `EINTR` counts as "not yet".
    pub fn wait_exit(&self, timeout_ms: i32) -> io::Result<bool> {
        wait_readable(self.pidfd.as_fd(), timeout_ms)
    }

    /// The process ID as the caller's pid namespace sees it.
    /// A copy of the process's descriptor `fd` (`pidfd_getfd`, Linux 5.6), close-on-exec. Needs ptrace access to
    /// the process (`PTRACE_MODE_ATTACH_REALCREDS`), which root has.
    pub fn get_fd(&self, fd: RawFd) -> io::Result<OwnedFd> {
        // SAFETY: pidfd_getfd(int pidfd, int targetfd, unsigned int flags) with plain integers.
        let r = unsafe { sys::syscall(SYS_PIDFD_GETFD, self.pidfd.as_raw_fd(), fd, 0u32) };
        let n = check_long(r)? as c_int;
        // SAFETY: `n` was just returned by the kernel and is owned by nobody else.
        Ok(unsafe { OwnedFd::from_raw_fd(n) })
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// The pidfd: readable (for `poll`) once the process has exited.
    pub fn pidfd(&self) -> BorrowedFd<'_> {
        self.pidfd.as_fd()
    }

    /// Sends `sig` through the pidfd (`man 2 pidfd_send_signal`).
    pub fn signal(&self, sig: c_int) -> io::Result<()> {
        // SAFETY: pidfd_send_signal takes (int pidfd, int sig, siginfo_t *info, unsigned int flags); a null info and
        // flags 0 send the signal as kill(2) would. The pidfd is open for the life of `self`.
        let r = unsafe {
            sys::syscall(
                SYS_PIDFD_SEND_SIGNAL,
                self.pidfd.as_raw_fd(),
                sig,
                std::ptr::null::<SigInfo>(),
                0u32,
            )
        };
        check_long(r).map(drop)
    }

    /// Blocks until the process exits and reaps it (`waitid(P_PIDFD, ...)`).
    pub fn wait(&self) -> io::Result<WaitStatus> {
        loop {
            let mut info = SigInfo([0; 128]);
            let fd = self.pidfd.as_raw_fd() as u32;
            // SAFETY: `info` is a live 128-byte siginfo buffer; the pidfd is open for the life of `self`.
            let r = unsafe { sys::waitid(P_PIDFD, fd, &mut info, WEXITED) };
            if r == -1 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(EINTR) {
                    continue;
                }
                return Err(e);
            }
            let code = i32::from_ne_bytes(info.0[8..12].try_into().unwrap());
            let status = i32::from_ne_bytes(info.0[24..28].try_into().unwrap());
            return match code {
                CLD_EXITED => Ok(WaitStatus::Exited(status)),
                CLD_KILLED | CLD_DUMPED => Ok(WaitStatus::Signaled(status)),
                other => Err(io::Error::other(format!(
                    "waitid: unexpected si_code {other}"
                ))),
            };
        }
    }
}

/// Starts `exe` with `argv` and `envp` in the new namespaces `namespaces` (a subset of [`ALL_NAMESPACES`]).
///
/// `fds` moves descriptors into the child: each `(source, target)` puts `source` at descriptor number `target`
/// (0 to 63, all distinct), without close-on-exec. Every other descriptor of the caller should be close-on-exec (Rust's
/// std opens everything that way), so the child starts with exactly these. The child does nothing between `clone3` and
/// `execve` but `dup2`, so it is safe in a multithreaded caller; if a move or the exec fails it exits with 126 or 127.
pub fn spawn(
    namespaces: u64,
    exe: &Path,
    argv: &[&[u8]],
    envp: &[&[u8]],
    fds: Vec<(OwnedFd, RawFd)>,
) -> io::Result<Child> {
    spawn_inner(namespaces, exe, argv, envp, fds, None)
}

/// [`spawn`], but the child waits before it execs until one byte can be read from `gate` (the caller writes it once
/// the child's uid and gid maps are written), and with `CLONE_NEWUSER` it then becomes uid and gid 0 of its new user
/// namespace.
///
/// Why: a process keeps the capabilities it was given in a new user namespace across `execve` only if it is root in
/// that namespace at the exec (`man 7 capabilities`, "Capabilities and execution of programs by root";
/// `man 7 user_namespaces`). Until its uid map is written it is no one there, so it must wait, then switch, then
/// exec. The switch uses the raw `setresgid` and `setresuid` system calls, which change only the calling thread, as
/// is right in the single-threaded child; the C library's wrappers would try to reach the parent's other threads.
/// The child holds its own copy of every descriptor of the caller until it execs, the gate's write end included, so
/// the gate never reads as closed: a caller that gives up kills the child. A failed read or ID switch exits 125.
pub fn spawn_gated(
    namespaces: u64,
    exe: &Path,
    argv: &[&[u8]],
    envp: &[&[u8]],
    fds: Vec<(OwnedFd, RawFd)>,
    gate: OwnedFd,
) -> io::Result<Child> {
    spawn_inner(namespaces, exe, argv, envp, fds, Some(gate))
}

fn spawn_inner(
    namespaces: u64,
    exe: &Path,
    argv: &[&[u8]],
    envp: &[&[u8]],
    fds: Vec<(OwnedFd, RawFd)>,
    gate: Option<OwnedFd>,
) -> io::Result<Child> {
    if namespaces & !ALL_NAMESPACES != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unknown namespace flags",
        ));
    }
    let mut targets: Vec<RawFd> = fds.iter().map(|(_, t)| *t).collect();
    targets.sort_unstable();
    targets.dedup();
    if targets.len() != fds.len() || targets.iter().any(|t| !(0..64).contains(t)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "descriptor targets must be distinct and 0 to 63",
        ));
    }
    // Copy every source above the target range first, so the moves can't clobber each other.
    let mut high: Vec<OwnedFd> = Vec::with_capacity(fds.len());
    for (fd, _) in &fds {
        // SAFETY: `fd` is open; F_DUPFD_CLOEXEC returns a new descriptor (>= HIGH_FD) that we own from here on.
        let n = check(unsafe { fcntl(fd.as_raw_fd(), F_DUPFD_CLOEXEC, HIGH_FD) })?;
        // SAFETY: `n` was just returned by fcntl, so it is open and owned by nobody else.
        high.push(unsafe { OwnedFd::from_raw_fd(n) });
    }
    // The gate, copied above the targets too, close-on-exec: it is gone once the child execs.
    let gate_high: Option<OwnedFd> = match &gate {
        None => None,
        Some(g) => {
            // SAFETY: `g` is open; F_DUPFD_CLOEXEC returns a new descriptor (>= HIGH_FD) that we own from here on.
            let n = check(unsafe { fcntl(g.as_raw_fd(), F_DUPFD_CLOEXEC, HIGH_FD) })?;
            // SAFETY: `n` was just returned by fcntl, so it is open and owned by nobody else.
            Some(unsafe { OwnedFd::from_raw_fd(n) })
        }
    };
    let gate_fd: c_int = gate_high.as_ref().map_or(-1, |g| g.as_raw_fd());
    let become_root = namespaces & CLONE_NEWUSER != 0;
    let moves: Vec<(c_int, c_int)> = high
        .iter()
        .zip(&fds)
        .map(|(h, (_, t))| (h.as_raw_fd(), *t))
        .collect();
    let exe = c_path(exe)?;
    let argv: Vec<CString> = argv.iter().map(|a| c_str(a)).collect::<io::Result<_>>()?;
    let envp: Vec<CString> = envp.iter().map(|e| c_str(e)).collect::<io::Result<_>>()?;
    let mut argv_p: Vec<*const c_char> = argv.iter().map(|a| a.as_ptr()).collect();
    argv_p.push(std::ptr::null());
    let mut envp_p: Vec<*const c_char> = envp.iter().map(|e| e.as_ptr()).collect();
    envp_p.push(std::ptr::null());

    let mut pidfd: c_int = -1;
    let args = CloneArgs {
        flags: namespaces | CLONE_PIDFD,
        pidfd: &mut pidfd as *mut c_int as u64,
        child_tid: 0,
        parent_tid: 0,
        exit_signal: SIGCHLD as u64,
        stack: 0,
        stack_size: 0,
        tls: 0,
    };
    // SAFETY: clone3 takes (struct clone_args *, size_t); `args` is a live, fully initialised VER0 struct and its
    // pidfd field points at a live c_int. With stack 0 the child runs on a copy of this stack, like fork.
    let r = unsafe {
        sys::syscall(
            SYS_CLONE3,
            &args as *const CloneArgs,
            std::mem::size_of::<CloneArgs>(),
        )
    };
    if r == 0 {
        // The child. Only async-signal-safe calls on memory prepared above: no allocation, no locks, no return.
        for &(from, to) in &moves {
            // SAFETY: `from` is open (copied above, inherited by the clone); dup2 is async-signal-safe and clears
            // close-on-exec on `to`.
            if unsafe { sys::dup2(from, to) } == -1 {
                // SAFETY: _exit is async-signal-safe and never returns.
                unsafe { sys::_exit(126) }
            }
        }
        if gate_fd >= 0 {
            let mut byte = 0u8;
            loop {
                // SAFETY: read is async-signal-safe; `byte` is a live one-byte buffer and `gate_fd` was copied above.
                let n = unsafe { sys::read(gate_fd, (&mut byte as *mut u8).cast(), 1) };
                if n == 1 {
                    break;
                }
                // Reading errno allocates nothing.
                if n == -1 && io::Error::last_os_error().raw_os_error() == Some(EINTR) {
                    continue;
                }
                // SAFETY: _exit is async-signal-safe and never returns.
                unsafe { sys::_exit(125) }
            }
            if become_root {
                // SAFETY: raw setresgid/setresuid with plain integer IDs change only this (the only) thread.
                let g = unsafe { sys::syscall(SYS_SETRESGID, 0u32, 0u32, 0u32) };
                // SAFETY: as above.
                let u = unsafe { sys::syscall(SYS_SETRESUID, 0u32, 0u32, 0u32) };
                if g != 0 || u != 0 {
                    // SAFETY: _exit is async-signal-safe and never returns.
                    unsafe { sys::_exit(125) }
                }
            }
        }
        // SAFETY: the three pointers are NUL-terminated strings and NULL-terminated arrays built before the clone and
        // still mapped in the child's copy of memory.
        unsafe { sys::execve(exe.as_ptr(), argv_p.as_ptr(), envp_p.as_ptr()) };
        // SAFETY: execve failed; _exit is async-signal-safe and never returns.
        unsafe { sys::_exit(127) }
    }
    let pid = check_long(r)? as i32;
    drop(high);
    drop(fds);
    drop((gate, gate_high));
    // SAFETY: clone3 with CLONE_PIDFD stored a new pidfd that we own from here on.
    let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd) };
    Ok(Child { pid, pidfd })
}

// ---- the init stage: single-threaded, inside the new namespaces ----

/// `mount(2)`.
pub fn mount(
    source: Option<&Path>,
    target: &Path,
    fstype: Option<&str>,
    flags: u64,
    data: Option<&str>,
) -> io::Result<()> {
    let source = source.map(c_path).transpose()?;
    let target = c_path(target)?;
    let fstype = fstype.map(|f| c_str(f.as_bytes())).transpose()?;
    let data = data.map(|d| c_str(d.as_bytes())).transpose()?;
    let p = |c: &Option<CString>| c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
    // SAFETY: every pointer is null or a NUL-terminated string that outlives the call.
    check(unsafe {
        sys::mount(
            p(&source),
            target.as_ptr(),
            p(&fstype),
            flags as c_ulong,
            p(&data).cast(),
        )
    })
    .map(drop)
}

/// The mount flags of the file system holding `path` (`statvfs` `f_flag`; the `ST_*` bits equal the `MS_*` bits
/// they report, `man 3 statvfs`).
pub fn mount_flags(path: &Path) -> io::Result<u64> {
    let p = c_path(path)?;
    let mut buf = StatvfsBuf([0; 128]);
    // SAFETY: `p` is a NUL-terminated path and `buf` is larger than either library's `struct statvfs`.
    check(unsafe { sys::statvfs(p.as_ptr(), &mut buf) })?;
    Ok(u64::from_ne_bytes(buf.0[72..80].try_into().unwrap()))
}

/// `TMPFS_MAGIC` (`linux/magic.h`): the `f_type` of a tmpfs.
pub const TMPFS_MAGIC: u64 = 0x0102_1994;
/// `PROC_SUPER_MAGIC` (`linux/magic.h`).
pub const PROC_SUPER_MAGIC: u64 = 0x9fa0;

/// The type of the file system holding `path` (`statfs` `f_type`, compared with the `linux/magic.h` constants).
pub fn file_system_type(path: &Path) -> io::Result<u64> {
    let p = c_path(path)?;
    let mut buf = StatfsBuf {
        f_type: 0,
        rest: [0; 31],
    };
    // SAFETY: `p` is a NUL-terminated path and `buf` (256 bytes) is larger than either library's `struct statfs`
    // (120 bytes on LP64), whose first field is `f_type` in both.
    check(unsafe { sys::statfs(p.as_ptr(), &mut buf) })?;
    Ok(buf.f_type as u64)
}

/// Flags a remount inside a user namespace must keep when the source mount has them, because the kernel locks them
/// (`man 7 mount_namespaces`, "Restrictions on mount namespaces"): nosuid, nodev, noexec and the atime flags.
const LOCKED: u64 = MS_NOSUID | MS_NODEV | MS_NOEXEC | (1 << 10) | (1 << 11) | (1 << 21);

/// Remounts the bind mount at `target` read-only, keeping its locked flags and adding `extra` (for example
/// `MS_NOSUID | MS_NODEV`).
pub fn remount_read_only(target: &Path, extra: u64) -> io::Result<()> {
    let keep = mount_flags(target)? & LOCKED;
    mount(
        None,
        target,
        None,
        MS_REMOUNT | MS_BIND | MS_RDONLY | keep | extra,
        None,
    )
}

/// `umount2(2)`.
pub fn unmount(target: &Path, flags: c_int) -> io::Result<()> {
    let target = c_path(target)?;
    // SAFETY: `target` is a NUL-terminated string that outlives the call.
    check(unsafe { sys::umount2(target.as_ptr(), flags) }).map(drop)
}

/// `pivot_root(2)`.
pub fn pivot_root(new_root: &Path, put_old: &Path) -> io::Result<()> {
    let (n, o) = (c_path(new_root)?, c_path(put_old)?);
    // SAFETY: both are NUL-terminated strings that outlive the call.
    check(unsafe { sys::pivot_root(n.as_ptr(), o.as_ptr()) }).map(drop)
}

/// `sethostname(2)`.
pub fn set_hostname(name: &str) -> io::Result<()> {
    // SAFETY: `name` is a live buffer of `name.len()` bytes; sethostname does not need a terminator.
    check(unsafe { sys::sethostname(name.as_ptr().cast(), name.len()) }).map(drop)
}

/// Clears the supplementary groups, then sets the real, effective and saved group and user IDs. Changing all three
/// user IDs away from 0 clears the permitted, effective and ambient capabilities (`man 7 capabilities`).
pub fn set_ids(uid: u32, gid: u32) -> io::Result<()> {
    // SAFETY: a zero-length list with a null pointer clears the groups; the other two calls take plain integers.
    unsafe {
        check(sys::setgroups(0, std::ptr::null()))?;
        check(sys::setresgid(gid, gid, gid))?;
        check(sys::setresuid(uid, uid, uid))?;
    }
    Ok(())
}

/// Drops capabilities 0 to `last` (from `/proc/sys/kernel/cap_last_cap`) from the bounding set.
pub fn drop_bounding_set(last: u32) -> io::Result<()> {
    for cap in 0..=last {
        // SAFETY: prctl(PR_CAPBSET_DROP, cap, 0, 0, 0) takes plain integers.
        check(unsafe { sys::prctl(PR_CAPBSET_DROP, cap as c_ulong, 0, 0, 0) })?;
    }
    Ok(())
}

/// `prctl(PR_SET_NO_NEW_PRIVS, 1)`: exec can never grant privileges again; required before a seccomp filter.
pub fn set_no_new_privs() -> io::Result<()> {
    // SAFETY: prctl with plain integer arguments.
    check(unsafe { sys::prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) }).map(drop)
}

/// One classic BPF instruction, `struct sock_filter` (8 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SockFilter {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

/// `struct sock_fprog`.
#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

/// Installs a seccomp filter for the calling thread and its future children, with every non-allow action logged.
/// Needs [`set_no_new_privs`] first (or `CAP_SYS_ADMIN`).
pub fn install_seccomp(program: &[SockFilter]) -> io::Result<()> {
    let len = u16::try_from(program.len())
        .ok()
        .filter(|&n| (1..=4096).contains(&n))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a filter has 1 to 4096 instructions",
            )
        })?;
    let prog = SockFprog {
        len,
        filter: program.as_ptr(),
    };
    // SAFETY: seccomp(SECCOMP_SET_MODE_FILTER, flags, struct sock_fprog *); `prog` points at `program`, which
    // outlives the call (the kernel copies it).
    let r = unsafe {
        sys::syscall(
            SYS_SECCOMP,
            SECCOMP_SET_MODE_FILTER,
            SECCOMP_FILTER_FLAG_LOG,
            &prog as *const SockFprog,
        )
    };
    check_long(r).map(drop)
}

/// Like [`install_seccomp`], but the filter may return [`SECCOMP_RET_USER_NOTIF`]: the kernel then stops the call
/// and hands it to the returned listener (`man 2 seccomp_unotify`). Used by `arch-run record` (JAM-727 decision 73).
pub fn install_seccomp_listener(program: &[SockFilter]) -> io::Result<OwnedFd> {
    let len = u16::try_from(program.len())
        .ok()
        .filter(|&n| (1..=4096).contains(&n))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a filter has 1 to 4096 instructions",
            )
        })?;
    let prog = SockFprog {
        len,
        filter: program.as_ptr(),
    };
    // SAFETY: as in install_seccomp; with NEW_LISTENER the call returns a new close-on-exec descriptor.
    let r = unsafe {
        sys::syscall(
            SYS_SECCOMP,
            SECCOMP_SET_MODE_FILTER,
            SECCOMP_FILTER_FLAG_NEW_LISTENER,
            &prog as *const SockFprog,
        )
    };
    let fd = check_long(r)? as c_int;
    // SAFETY: `fd` was just returned by the kernel and is owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `struct seccomp_data` (64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct SeccompData {
    nr: c_int,
    arch: u32,
    instruction_pointer: u64,
    args: [u64; 6],
}

/// `struct seccomp_notif` (80 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct SeccompNotif {
    id: u64,
    pid: u32,
    flags: u32,
    data: SeccompData,
}

/// `struct seccomp_notif_resp` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct SeccompNotifResp {
    id: u64,
    val: i64,
    error: c_int,
    flags: u32,
}

/// `struct seccomp_notif_sizes`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct SeccompNotifSizes {
    seccomp_notif: u16,
    seccomp_notif_resp: u16,
    seccomp_data: u16,
}

/// One stopped system call: the notification's ID, the ID of the thread that made the call (the kernel's
/// `seccomp_notif.pid`: a thread ID, as the listener's pid namespace sees it, so it equals the process ID only on the
/// process's main thread), the call's audit architecture and number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Notification {
    pub id: u64,
    pub pid: u32,
    pub arch: u32,
    pub nr: i32,
}

/// The listener end of a user-notification filter. [`Listener::recv`] waits for the next stopped call;
/// [`Listener::resume`] lets it run unchanged.
#[derive(Debug)]
pub struct Listener(OwnedFd);

impl Listener {
    /// Takes a listener descriptor, checking that the kernel's notification structures have the sizes this code
    /// uses (`SECCOMP_GET_NOTIF_SIZES`, as `man 2 seccomp_unotify` advises).
    pub fn new(fd: OwnedFd) -> io::Result<Listener> {
        let mut sizes = SeccompNotifSizes::default();
        // SAFETY: seccomp(SECCOMP_GET_NOTIF_SIZES, 0, struct seccomp_notif_sizes *); `sizes` is a live struct.
        let r = unsafe {
            sys::syscall(
                SYS_SECCOMP,
                SECCOMP_GET_NOTIF_SIZES,
                0 as c_ulong,
                &mut sizes as *mut SeccompNotifSizes,
            )
        };
        check_long(r)?;
        let want = (
            std::mem::size_of::<SeccompNotif>(),
            std::mem::size_of::<SeccompNotifResp>(),
            std::mem::size_of::<SeccompData>(),
        );
        let got = (
            sizes.seccomp_notif as usize,
            sizes.seccomp_notif_resp as usize,
            sizes.seccomp_data as usize,
        );
        if got != want {
            return Err(io::Error::other(format!(
                "the kernel's seccomp notification sizes {got:?} differ from {want:?}"
            )));
        }
        Ok(Listener(fd))
    }

    /// Waits for the next stopped call. `Ok(None)` once no process holds the filter any more (the read end of the
    /// listener reports `POLLHUP`, `man 2 seccomp_unotify`).
    pub fn recv(&self) -> io::Result<Option<Notification>> {
        loop {
            let mut p = PollFd {
                fd: self.0.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            };
            // SAFETY: poll on one live PollFd.
            let n = unsafe { sys::poll(&mut p, 1, -1) };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(EINTR) {
                    continue;
                }
                return Err(e);
            }
            if p.revents & POLLIN == 0 {
                return Ok(None);
            }
            let mut n = SeccompNotif::default();
            // SAFETY: the RECV ioctl fills a zeroed struct seccomp_notif of the size checked in `new`.
            let r = unsafe {
                sys::ioctl(
                    self.0.as_raw_fd(),
                    SECCOMP_IOCTL_NOTIF_RECV,
                    &mut n as *mut SeccompNotif,
                )
            };
            if r < 0 {
                let e = io::Error::last_os_error();
                // ENOENT: the caller went away (a signal) before we received it; EINTR: try again.
                if matches!(e.raw_os_error(), Some(ENOENT) | Some(EINTR)) {
                    continue;
                }
                return Err(e);
            }
            return Ok(Some(Notification {
                id: n.id,
                pid: n.pid,
                arch: n.data.arch,
                nr: n.data.nr,
            }));
        }
    }

    /// Lets the stopped call run as if no filter had stopped it (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`). A caller that
    /// has gone away meanwhile (`ENOENT`) is no error.
    pub fn resume(&self, id: u64) -> io::Result<()> {
        let mut resp = SeccompNotifResp {
            id,
            val: 0,
            error: 0,
            flags: SECCOMP_USER_NOTIF_FLAG_CONTINUE,
        };
        // SAFETY: the SEND ioctl reads a struct seccomp_notif_resp of the size checked in `new`.
        let r = unsafe {
            sys::ioctl(
                self.0.as_raw_fd(),
                SECCOMP_IOCTL_NOTIF_SEND,
                &mut resp as *mut SeccompNotifResp,
            )
        };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(ENOENT) {
                return Ok(());
            }
            return Err(e);
        }
        Ok(())
    }
}

fn sigset(sigs: &[c_int]) -> u64 {
    sigs.iter().fold(0u64, |s, &n| s | 1u64 << (n - 1))
}

/// Blocks `sigs` for the calling thread (`rt_sigprocmask(SIG_BLOCK, ...)` with the kernel's 8-byte set).
pub fn block_signals(sigs: &[c_int]) -> io::Result<()> {
    let set = sigset(sigs);
    // SAFETY: rt_sigprocmask(int how, const kernel_sigset_t *set, kernel_sigset_t *old, size_t size); `set` is a live
    // u64, old is null, and 8 is the kernel's sigset size on every Linux architecture.
    check_long(unsafe {
        sys::syscall(
            SYS_RT_SIGPROCMASK,
            0 as c_int,
            &set as *const u64,
            std::ptr::null_mut::<u64>(),
            8usize,
        )
    })
    .map(drop)
}

/// Unblocks every signal (`SIG_SETMASK` with an empty set).
pub fn unblock_all_signals() -> io::Result<()> {
    let set = 0u64;
    // SAFETY: as in `block_signals`, with how = SIG_SETMASK (2).
    check_long(unsafe {
        sys::syscall(
            SYS_RT_SIGPROCMASK,
            2 as c_int,
            &set as *const u64,
            std::ptr::null_mut::<u64>(),
            8usize,
        )
    })
    .map(drop)
}

/// Waits for one of `sigs` (which must be blocked) and returns its number (`rt_sigtimedwait` with no timeout).
pub fn wait_signal(sigs: &[c_int]) -> io::Result<c_int> {
    let set = sigset(sigs);
    loop {
        let mut info = SigInfo([0; 128]);
        // SAFETY: rt_sigtimedwait(const kernel_sigset_t *, siginfo_t *, const struct timespec *, size_t); `set` and
        // `info` are live, a null timeout waits for ever, 8 is the kernel's sigset size.
        let r = unsafe {
            sys::syscall(
                SYS_RT_SIGTIMEDWAIT,
                &set as *const u64,
                &mut info as *mut SigInfo,
                std::ptr::null::<u8>(),
                8usize,
            )
        };
        if r == -1 && io::Error::last_os_error().raw_os_error() == Some(EINTR) {
            continue;
        }
        return check_long(r).map(|n| n as c_int);
    }
}

/// Restores the default action for `sig` (`signal(sig, SIG_DFL)`). Rust's runtime ignores SIGPIPE, and an ignored
/// signal stays ignored across exec, so the init stage resets it before starting the entry.
pub fn reset_signal(sig: c_int) -> io::Result<()> {
    // SAFETY: signal(int, sighandler_t) with SIG_DFL (0) installs no Rust code as a handler.
    let r = unsafe { sys::signal(sig, 0) };
    if r == usize::MAX {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// How many threads the calling process has: the entries of `/proc/self/task` (`man 5 proc`).
pub fn thread_count() -> io::Result<usize> {
    Ok(std::fs::read_dir("/proc/self/task")?.count())
}

fn single_threaded() -> io::Result<()> {
    match thread_count()? {
        1 => Ok(()),
        n => Err(io::Error::other(format!(
            "the process has {n} threads; this call needs exactly one"
        ))),
    }
}

/// Forks the calling process. Returns `Some(child pid)` in the parent and `None` in the child.
///
/// Refuses unless the process has exactly one thread (JAM-727 decision 63): with one thread, the child's copy of
/// memory holds no lock taken by a thread that no longer exists. The check cannot race, because only the one thread
/// that is making this call could start another.
pub fn fork_single_threaded() -> io::Result<Option<i32>> {
    single_threaded()?;
    // SAFETY: checked just above that this is the only thread, and no other thread can appear before fork returns;
    // fork takes no arguments.
    let r = check(unsafe { sys::fork() })?;
    Ok(if r == 0 { None } else { Some(r) })
}

/// Bit `n` set once descriptor `n` has been adopted.
static ADOPTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Takes ownership of descriptor `fd` (3 to 63), which the process inherited at exec, and marks it close-on-exec.
///
/// Refuses (JAM-727 decision 63) unless the process has exactly one thread, the descriptor is open, and it has not
/// been adopted before. Call it at the start of `main`, before anything opens a file: a descriptor opened by this
/// process could otherwise take a number that was not inherited.
pub fn adopt_inherited_fd(fd: RawFd) -> io::Result<OwnedFd> {
    if !(3..64).contains(&fd) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only descriptors 3 to 63 can be adopted",
        ));
    }
    single_threaded()?;
    let bit = 1u64 << fd;
    if ADOPTED.fetch_or(bit, std::sync::atomic::Ordering::SeqCst) & bit != 0 {
        return Err(io::Error::other(format!(
            "descriptor {fd} was already adopted"
        )));
    }
    // SAFETY: fcntl(F_SETFD, FD_CLOEXEC) on a plain integer descriptor; it fails with EBADF if `fd` is not open.
    check(unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) })?;
    // SAFETY: `fd` is open (checked above), was inherited at exec (the caller adopts at the start of main, before
    // opening anything), and the ADOPTED bit makes this the only OwnedFd ever made for it here.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Waits up to `timeout_ms` (-1: no limit) for `fd` to be readable, or at end of file or in error, which the next
/// read reports. `EINTR` counts as "not yet".
pub fn wait_readable(fd: BorrowedFd<'_>, timeout_ms: i32) -> io::Result<bool> {
    let mut p = PollFd {
        fd: fd.as_raw_fd(),
        events: POLLIN,
        revents: 0,
    };
    // SAFETY: `p` is one live `struct pollfd` and nfds is 1; the descriptor is borrowed for the call.
    let n = unsafe { sys::poll(&mut p, 1, timeout_ms) };
    if n < 0 {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(EINTR) {
            Ok(false)
        } else {
            Err(e)
        };
    }
    Ok(n > 0 && p.revents != 0)
}

/// One descriptor for [`poll`]: the events to wait for, and those that happened. A number that is not an open
/// descriptor is not unsafe to poll: the kernel reports `POLLNVAL` for it (`man 2 poll`).
pub use crate::linux::PollFd as PollEntry;

/// `POLLIN`, `POLLOUT`, `POLLERR`, `POLLHUP` and `POLLNVAL` (`<poll.h>`; the same values on x86_64 and aarch64).
pub const POLL_IN: i16 = POLLIN;
pub const POLL_OUT: i16 = 0x004;
pub const POLL_ERR: i16 = 0x008;
pub const POLL_HUP: i16 = 0x010;
pub const POLL_NVAL: i16 = 0x020;

/// Waits up to `timeout_ms` (-1: no limit) until one of `fds` is ready, and returns how many are. Each entry's
/// `revents` is set. `EINTR` returns 0, as if the time ran out.
pub fn poll(fds: &mut [PollEntry], timeout_ms: i32) -> io::Result<usize> {
    for f in fds.iter_mut() {
        f.revents = 0;
    }
    // SAFETY: `fds` is a live slice of `struct pollfd` (PollFd is `#[repr(C)]` with its layout) and nfds is its
    // length; the kernel writes only the `revents` fields.
    let n = unsafe { sys::poll(fds.as_mut_ptr(), fds.len() as c_ulong, timeout_ms) };
    if n < 0 {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(EINTR) {
            Ok(0)
        } else {
            Err(e)
        };
    }
    Ok(n as usize)
}

/// The user ID of the process at the other end of a connected Unix domain socket, as the kernel recorded it when
/// the connection was made (`SO_PEERCRED`, `man 7 unix`). `SOL_SOCKET` is 1 and `SO_PEERCRED` 17 on x86_64 and
/// aarch64 (`asm-generic/socket.h`); `struct ucred` is a pid, a uid and a gid, 4 bytes each (`man 7 unix`).
pub fn peer_uid(socket: BorrowedFd<'_>) -> io::Result<u32> {
    const SOL_SOCKET: c_int = 1;
    const SO_PEERCRED: c_int = 17;
    let mut cred = [0u32; 3];
    let mut len = std::mem::size_of_val(&cred) as u32;
    // SAFETY: getsockopt writes at most `len` (12) bytes into `cred`, a live 12-byte buffer, and the new length into
    // `len`; the socket is borrowed for the call.
    check(unsafe {
        sys::getsockopt(
            socket.as_raw_fd(),
            SOL_SOCKET,
            SO_PEERCRED,
            cred.as_mut_ptr().cast(),
            &mut len,
        )
    })?;
    if len as usize != std::mem::size_of_val(&cred) {
        return Err(io::Error::other(format!(
            "SO_PEERCRED returned {len} bytes, not 12"
        )));
    }
    Ok(cred[1])
}

/// Makes standard input, output or error (`target` 0 to 2) a copy of `fd`, as a child does before exec. Only these
/// three numbers are allowed: they belong to the process as a whole, so replacing one closes no descriptor another
/// part of the program owns.
pub fn redirect_stdio(fd: BorrowedFd<'_>, target: RawFd) -> io::Result<()> {
    if !(0..=2).contains(&target) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only descriptors 0, 1 and 2 can be redirected",
        ));
    }
    // SAFETY: dup2 on an open descriptor borrowed for the call and a standard stream number; it clears close-on-exec
    // on the copy.
    check(unsafe { sys::dup2(fd.as_raw_fd(), target) }).map(drop)
}

/// Marks a descriptor close-on-exec.
pub fn set_cloexec(fd: BorrowedFd<'_>) -> io::Result<()> {
    // SAFETY: fcntl(F_SETFD, FD_CLOEXEC) on an open descriptor borrowed for the call.
    check(unsafe { fcntl(fd.as_raw_fd(), F_SETFD, FD_CLOEXEC) }).map(drop)
}

// ---- rtnetlink sockets (`man 7 netlink`, `man 7 rtnetlink`; JAM-727 decision 65) ----

const AF_NETLINK: c_int = 16;
const SOCK_RAW: c_int = 3;
const SOCK_CLOEXEC: c_int = 0o2000000;
const NETLINK_ROUTE: c_int = 0;

/// `struct sockaddr_nl`: family, padding, port ID, multicast groups.
#[repr(C)]
struct SockaddrNl {
    family: u16,
    pad: u16,
    pid: u32,
    groups: u32,
}

/// A `NETLINK_ROUTE` socket bound to the kernel (port 0). The caller builds and parses the messages.
#[derive(Debug)]
pub struct RouteSocket {
    fd: OwnedFd,
}

impl RouteSocket {
    /// Opens a socket in the caller's network namespace.
    pub fn open() -> io::Result<RouteSocket> {
        // SAFETY: socket(int, int, int) with plain integers; a successful return is a new descriptor we own.
        let fd = check(unsafe { sys::socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_ROUTE) })?;
        // SAFETY: `fd` was just returned by socket, so it is open and owned by nobody else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let addr = SockaddrNl {
            family: AF_NETLINK as u16,
            pad: 0,
            pid: 0,
            groups: 0,
        };
        // SAFETY: `addr` is a live sockaddr_nl and its size is passed with it.
        check(unsafe {
            sys::bind(
                fd.as_raw_fd(),
                (&addr as *const SockaddrNl).cast(),
                std::mem::size_of::<SockaddrNl>() as u32,
            )
        })?;
        Ok(RouteSocket { fd })
    }

    /// Sends one buffer of netlink messages to the kernel (the default destination of a bound netlink socket).
    pub fn send(&self, msg: &[u8]) -> io::Result<()> {
        // SAFETY: `msg` is live for the call, with its length passed alongside.
        let n = unsafe { sys::send(self.fd.as_raw_fd(), msg.as_ptr().cast(), msg.len(), 0) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n as usize != msg.len() {
            return Err(io::Error::other("netlink: short send"));
        }
        Ok(())
    }

    /// Receives one datagram of netlink messages into `buf` and returns its length.
    pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let (fd, len) = (self.fd.as_raw_fd(), buf.len());
            // SAFETY: `buf` is live and writable for `len` bytes.
            let n = unsafe { sys::recv(fd, buf.as_mut_ptr().cast(), len, 0) };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(EINTR) {
                    continue;
                }
                return Err(e);
            }
            return Ok(n as usize);
        }
    }
}

/// Replaces the process image; returns only on failure.
pub fn exec(path: &Path, argv: &[&[u8]], envp: &[&[u8]]) -> io::Error {
    let built = (|| -> io::Result<_> {
        let path = c_path(path)?;
        let argv: Vec<CString> = argv.iter().map(|a| c_str(a)).collect::<io::Result<_>>()?;
        let envp: Vec<CString> = envp.iter().map(|e| c_str(e)).collect::<io::Result<_>>()?;
        Ok((path, argv, envp))
    })();
    let (path, argv, envp) = match built {
        Ok(b) => b,
        Err(e) => return e,
    };
    let mut a: Vec<*const c_char> = argv.iter().map(|s| s.as_ptr()).collect();
    a.push(std::ptr::null());
    let mut e: Vec<*const c_char> = envp.iter().map(|s| s.as_ptr()).collect();
    e.push(std::ptr::null());
    // SAFETY: NUL-terminated strings and NULL-terminated arrays that outlive the call.
    unsafe { sys::execve(path.as_ptr(), a.as_ptr(), e.as_ptr()) };
    io::Error::last_os_error()
}

/// Ends the process at once, without running destructors or flushing buffers (`_exit(2)`).
pub fn exit_now(code: c_int) -> ! {
    // SAFETY: _exit takes a plain integer and never returns.
    unsafe { sys::_exit(code) }
}

/// Reaps one exited child (`waitpid(-1, ...)`). `Ok(None)` when no child has exited yet (with `block` false) or the
/// caller has no children left.
pub fn reap(block: bool) -> io::Result<Option<(i32, WaitStatus)>> {
    loop {
        let mut status: c_int = 0;
        // SAFETY: `status` is a live int.
        let r = unsafe { sys::waitpid(-1, &mut status, if block { 0 } else { WNOHANG }) };
        if r == -1 {
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(EINTR) => continue,
                Some(ECHILD) => return Ok(None),
                _ => return Err(e),
            }
        }
        if r == 0 {
            return Ok(None);
        }
        // The wait status encoding of `man 2 waitpid` (WIFEXITED: low 7 bits zero).
        let ws = if status & 0x7f == 0 {
            WaitStatus::Exited((status >> 8) & 0xff)
        } else {
            WaitStatus::Signaled(status & 0x7f)
        };
        return Ok(Some((r, ws)));
    }
}

/// `kill(2)`.
pub fn kill(pid: i32, sig: c_int) -> io::Result<()> {
    // SAFETY: kill takes plain integers.
    check(unsafe { sys::kill(pid, sig) }).map(drop)
}

/// The caller's process ID in its own pid namespace.
pub fn getpid() -> i32 {
    // SAFETY: getpid takes no arguments and cannot fail.
    unsafe { sys::getpid() }
}

/// Reads a file such as `/proc/sys/kernel/cap_last_cap` as one decimal number.
pub fn read_number(path: &Path) -> io::Result<u64> {
    let s = std::fs::read_to_string(path)?;
    s.trim().parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: not a number", path.display()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};

    #[test]
    fn layouts_match_the_uapi_headers() {
        assert_eq!(size_of::<CloneArgs>(), 64);
        assert_eq!(size_of::<SockFilter>(), 8);
        // linux/seccomp.h
        assert_eq!(size_of::<SeccompData>(), 64);
        assert_eq!(size_of::<SeccompNotif>(), 80);
        assert_eq!(size_of::<SeccompNotifResp>(), 24);
        // _IOC(dir, type, nr, size) = dir << 30 | size << 16 | type << 8 | nr, with '!' = 0x21 and READ|WRITE = 3.
        let iowr =
            |nr: c_ulong, size: usize| (3 << 30) | ((size as c_ulong) << 16) | (0x21 << 8) | nr;
        assert_eq!(SECCOMP_IOCTL_NOTIF_RECV, iowr(0, size_of::<SeccompNotif>()));
        assert_eq!(
            SECCOMP_IOCTL_NOTIF_SEND,
            iowr(1, size_of::<SeccompNotifResp>())
        );
        assert_eq!(size_of::<SockFprog>(), 16);
        assert_eq!(size_of::<SigInfo>(), 128);
        assert_eq!(align_of::<SigInfo>(), 8);
    }

    #[test]
    fn sigset_bits_are_signal_minus_one() {
        assert_eq!(sigset(&[SIGHUP]), 1);
        assert_eq!(sigset(&[SIGTERM, SIGCHLD]), (1 << 14) | (1 << 16));
    }

    #[test]
    fn spawn_without_namespaces_runs_and_reports_the_exit() {
        // No new namespaces needs no privilege, so this runs in every CI job.
        let (r, w) = std::io::pipe().unwrap();
        let child = spawn(
            0,
            Path::new("/bin/sh"),
            &[b"sh", b"-c", b"echo out; exit 7"],
            &[b"PATH=/bin:/usr/bin"],
            vec![(OwnedFd::from(w), 1)],
        )
        .unwrap();
        let mut out = String::new();
        use std::io::Read;
        let mut r = r;
        r.read_to_string(&mut out).unwrap();
        assert_eq!(out, "out\n");
        assert_eq!(child.wait().unwrap(), WaitStatus::Exited(7));
    }

    #[test]
    fn a_gated_child_execs_only_after_its_byte() {
        let (gate_r, mut gate_w) = std::io::pipe().unwrap();
        let (r, w) = std::io::pipe().unwrap();
        let child = spawn_gated(
            0,
            Path::new("/bin/sh"),
            &[b"sh", b"-c", b"echo ran"],
            &[b"PATH=/bin:/usr/bin"],
            vec![(OwnedFd::from(w), 1)],
            gate_r.into(),
        )
        .unwrap();
        assert!(!child.wait_exit(200).unwrap(), "waits at the gate");
        std::io::Write::write_all(&mut gate_w, b"g").unwrap();
        let mut out = String::new();
        std::io::Read::read_to_string(&mut { r }, &mut out).unwrap();
        assert_eq!(out, "ran\n");
        assert_eq!(child.wait().unwrap(), WaitStatus::Exited(0));

        let (gate_r, _gate_w) = std::io::pipe().unwrap();
        let child = spawn_gated(
            0,
            Path::new("/bin/true"),
            &[b"true"],
            &[],
            vec![],
            gate_r.into(),
        )
        .unwrap();
        assert!(!child.wait_exit(100).unwrap(), "still at the gate");
        child.signal(SIGKILL).unwrap();
        assert_eq!(child.wait().unwrap(), WaitStatus::Signaled(SIGKILL));
    }

    /// The child half of the next test, run in a fresh copy of the test binary: stops only `getpid` with
    /// SECCOMP_RET_USER_NOTIF, prints the listener's number, then calls `getpid`, which waits for the parent.
    #[test]
    fn listener_child() {
        if std::env::var_os("CROSSDB_SYS_LISTENER_CHILD").is_none() {
            return;
        }
        #[cfg(target_arch = "x86_64")]
        const GETPID: u32 = 39;
        #[cfg(target_arch = "aarch64")]
        const GETPID: u32 = 172;
        let prog = [
            SockFilter {
                code: 0x20,
                jt: 0,
                jf: 0,
                k: 0,
            },
            SockFilter {
                code: 0x15,
                jt: 0,
                jf: 1,
                k: GETPID,
            },
            SockFilter {
                code: 0x06,
                jt: 0,
                jf: 0,
                k: SECCOMP_RET_USER_NOTIF,
            },
            SockFilter {
                code: 0x06,
                jt: 0,
                jf: 0,
                k: 0x7fff_0000,
            },
        ];
        set_no_new_privs().unwrap();
        let l = install_seccomp_listener(&prog).unwrap();
        use std::io::Write;
        // The pipe on descriptor 1, opened afresh: the test harness may capture what goes through std's stdout.
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .open("/proc/self/fd/1")
            .unwrap();
        writeln!(out, "listener {}", l.as_raw_fd()).unwrap();
        out.flush().unwrap();
        // SAFETY: getpid takes no arguments; the raw call bypasses any C library caching of the pid.
        let pid = unsafe { sys::syscall(GETPID as c_long) };
        writeln!(out, "pid {pid}").unwrap();
        out.flush().unwrap();
        std::process::exit(0);
    }

    #[test]
    fn a_listener_taken_with_pidfd_getfd_sees_and_resumes_the_stopped_call() {
        let exe = std::env::current_exe().unwrap();
        let (r, w) = std::io::pipe().unwrap();
        let path = CString::new(exe.as_os_str().as_bytes()).unwrap();
        let child = spawn(
            0,
            Path::new(path.to_str().unwrap()),
            &[
                b"t".as_slice(),
                b"--exact",
                b"isolation::tests::listener_child",
                b"--nocapture",
                b"--test-threads=1",
            ],
            &[b"CROSSDB_SYS_LISTENER_CHILD=1"],
            vec![(OwnedFd::from(w), 1)],
        )
        .unwrap();
        // A watchdog: if anything below waits for good, killing the child closes the pipe and the listener, so every
        // wait ends and the test fails instead of hanging.
        let pid = child.pid();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(30));
            let _ = kill(pid, SIGKILL);
        });
        // If an assertion below fails, kill the child: it holds its own copy of the listener, so its stopped call
        // would otherwise wait for good after this process exits.
        struct KillOnPanic(i32);
        impl Drop for KillOnPanic {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let _ = kill(self.0, SIGKILL);
                }
            }
        }
        let _guard = KillOnPanic(pid);
        let mut lines = std::io::BufRead::lines(std::io::BufReader::new(r));
        let fd: RawFd = loop {
            let l = lines
                .next()
                .expect("the child printed no listener")
                .unwrap();
            // The harness prints "test <name> ... " with no newline before the test's own output.
            if let Some((_, n)) = l.split_once("listener ") {
                break n.parse().unwrap();
            }
        };
        let listener = Listener::new(child.get_fd(fd).unwrap()).unwrap();
        let n = listener.recv().unwrap().expect("a stopped call");
        // The harness runs the test on a thread of its own, so the stopped thread's ID is not the child's pid; its
        // thread group is.
        let status = std::fs::read_to_string(format!("/proc/{}/status", n.pid)).unwrap();
        let tgid = status
            .lines()
            .find_map(|l| l.strip_prefix("Tgid:"))
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        assert_eq!(tgid, child.pid(), "the stopped call came from the child");
        #[cfg(target_arch = "x86_64")]
        assert_eq!((n.nr, n.arch), (39, 0xC000_003E));
        #[cfg(target_arch = "aarch64")]
        assert_eq!((n.nr, n.arch), (172, 0xC000_00B7));
        listener.resume(n.id).unwrap();
        let printed = loop {
            let l = lines.next().expect("the child printed no pid").unwrap();
            if let Some((_, p)) = l.split_once("pid ") {
                break p.parse::<i32>().unwrap();
            }
        };
        assert_eq!(
            printed,
            child.pid(),
            "the resumed call ran and returned the real pid"
        );
        assert_eq!(child.wait().unwrap(), WaitStatus::Exited(0));
    }

    #[test]
    fn poll_reports_the_readable_descriptor_and_peer_uid_is_our_own() {
        use std::io::Write;
        let (a, mut b) = std::os::unix::net::UnixStream::pair().unwrap();
        let (r, _w) = std::io::pipe().unwrap();
        let mut fds = [
            PollEntry {
                fd: a.as_raw_fd(),
                events: POLL_IN,
                revents: 0,
            },
            PollEntry {
                fd: r.as_raw_fd(),
                events: POLL_IN,
                revents: 0,
            },
        ];
        assert_eq!(poll(&mut fds, 0).unwrap(), 0);
        b.write_all(b"x").unwrap();
        assert_eq!(poll(&mut fds, 1000).unwrap(), 1);
        assert_eq!(fds[0].revents & POLL_IN, POLL_IN);
        assert_eq!(fds[1].revents, 0);
        // `/proc/self` is owned by the process's effective user (`man 5 proc`).
        let me = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata("/proc/self").unwrap());
        assert_eq!(peer_uid(a.as_fd()).unwrap(), me);
        let (pr, _pw) = std::io::pipe().unwrap();
        assert!(peer_uid(pr.as_fd()).is_err(), "a pipe is not a socket");
    }

    #[test]
    fn a_signal_through_the_pidfd_is_reported() {
        let child = spawn(0, Path::new("/bin/sleep"), &[b"sleep", b"30"], &[], vec![]).unwrap();
        child.signal(SIGKILL).unwrap();
        assert_eq!(child.wait().unwrap(), WaitStatus::Signaled(SIGKILL));
    }

    #[test]
    fn a_missing_program_exits_127_and_bad_targets_are_refused() {
        let child = spawn(0, Path::new("/nonexistent/x"), &[b"x"], &[], vec![]).unwrap();
        assert_eq!(child.wait().unwrap(), WaitStatus::Exited(127));
        let (_, w) = std::io::pipe().unwrap();
        let (_, w2) = std::io::pipe().unwrap();
        assert!(
            spawn(
                0,
                Path::new("/bin/true"),
                &[b"true"],
                &[],
                vec![(w.into(), 3), (w2.into(), 3)]
            )
            .is_err()
        );
        assert!(spawn(1, Path::new("/bin/true"), &[b"true"], &[], vec![]).is_err());
    }

    #[test]
    fn fork_and_adopt_refuse_a_multithreaded_process() {
        // The test harness runs each test on its own thread, so this process always has more than one.
        assert!(thread_count().unwrap() > 1);
        assert!(
            fork_single_threaded()
                .unwrap_err()
                .to_string()
                .contains("threads")
        );
        assert!(adopt_inherited_fd(5).is_err());
        assert_eq!(
            adopt_inherited_fd(2).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn a_route_socket_answers_a_link_dump() {
        // RTM_GETLINK (18) with NLM_F_REQUEST | NLM_F_DUMP (0x301): any process may list its namespace's links.
        let s = RouteSocket::open().unwrap();
        let mut req = Vec::new();
        req.extend_from_slice(&32u32.to_ne_bytes());
        req.extend_from_slice(&18u16.to_ne_bytes());
        req.extend_from_slice(&0x301u16.to_ne_bytes());
        req.extend_from_slice(&1u32.to_ne_bytes());
        req.extend_from_slice(&0u32.to_ne_bytes());
        req.extend_from_slice(&[0u8; 16]); // struct ifinfomsg
        s.send(&req).unwrap();
        let mut buf = vec![0u8; 1 << 16];
        let n = s.recv(&mut buf).unwrap();
        assert!(n >= 16);
        let kind = u16::from_ne_bytes([buf[4], buf[5]]);
        assert!(
            kind == 16 || kind == 3,
            "RTM_NEWLINK or NLMSG_DONE, got {kind}"
        );
    }

    #[test]
    fn mount_flags_read_the_nosuid_nodev_noexec_bits_of_proc() {
        // Most systems mount /proc nosuid, nodev and noexec, but not all (some microVM guests mount it plain), so
        // the expected bits come from the mount's options in /proc/self/mountinfo (proc(5): field 5 is the mount
        // point, field 6 the per-mount options).
        let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        let options = info
            .lines()
            .map(|l| l.split(' ').collect::<Vec<_>>())
            .rfind(|f| f.len() > 5 && f[4] == "/proc")
            .map(|f| f[5].to_owned())
            .unwrap();
        let mut expected = 0;
        for (name, bit) in [
            ("nosuid", MS_NOSUID),
            ("nodev", MS_NODEV),
            ("noexec", MS_NOEXEC),
        ] {
            if options.split(',').any(|o| o == name) {
                expected |= bit;
            }
        }
        let f = mount_flags(Path::new("/proc")).unwrap();
        assert_eq!(
            f & (MS_NOSUID | MS_NODEV | MS_NOEXEC),
            expected,
            "{f:#x}, mountinfo options {options}"
        );
        assert!(mount_flags(Path::new("/nonexistent/x")).is_err());
    }

    #[test]
    fn a_pidfd_from_open_sees_the_exit_of_a_process_that_is_not_a_child() {
        let mut c = std::process::Command::new("sleep")
            .arg("0.2")
            .spawn()
            .unwrap();
        let p = Child::open(c.id() as i32).unwrap();
        assert!(!p.wait_exit(0).unwrap(), "still running");
        assert!(p.wait_exit(5_000).unwrap(), "readable once it exits");
        c.wait().unwrap();
        assert!(Child::open(0).is_err());
    }

    #[test]
    fn wait_readable_times_out_then_sees_data_and_stdio_redirect_is_limited() {
        let (r, mut w) = std::io::pipe().unwrap();
        assert!(!wait_readable(r.as_fd(), 10).unwrap());
        std::io::Write::write_all(&mut w, b"x").unwrap();
        assert!(wait_readable(r.as_fd(), 1_000).unwrap());
        assert!(redirect_stdio(r.as_fd(), 3).is_err());
    }

    #[test]
    fn file_system_types_tell_proc_and_tmpfs_apart() {
        assert_eq!(
            file_system_type(Path::new("/proc")).unwrap(),
            PROC_SUPER_MAGIC
        );
        // /dev/shm is a tmpfs on every systemd distribution and in WSL (`man 7 file-hierarchy`, `man 7 shm_overview`).
        assert_eq!(
            file_system_type(Path::new("/dev/shm")).unwrap(),
            TMPFS_MAGIC
        );
        assert!(file_system_type(Path::new("/nonexistent/x")).is_err());
    }
}
