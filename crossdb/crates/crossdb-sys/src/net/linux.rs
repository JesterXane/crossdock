//! Linux sockets: `extern "C"` declarations against glibc (`man 2 socket`, `bind`, `listen`, `accept4`, `connect`,
//! `send`, `recv`, `shutdown`, `getsockname`, `setsockopt`). Constants come from `bits/socket.h`,
//! `bits/socket_type.h`, `asm-generic/socket.h`, `netinet/in.h` and `linux/tcp.h`; they are the same on x86_64 and
//! aarch64, and the values were checked with a C program against Ubuntu 24.04's headers.

use std::ffi::{c_int, c_void};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use super::{RawAddr, Shutdown};

pub const AF_INET: u16 = 2;
pub const AF_INET6: u16 = 10;
const SOCK_STREAM: c_int = 1;
pub const SOCK_CLOEXEC: c_int = 0o2000000;
const SOL_SOCKET: c_int = 1;
const SO_REUSEADDR: c_int = 2;
const IPPROTO_TCP: c_int = 6;
const TCP_NODELAY: c_int = 1;
pub const MSG_NOSIGNAL: c_int = 0x4000;
const SHUT_RD: c_int = 0;
const SHUT_WR: c_int = 1;
const SHUT_RDWR: c_int = 2;
const EINTR: i32 = 4;
// `<poll.h>` (asm-generic/poll.h); `struct pollfd` is 8 bytes and `nfds_t` is `unsigned long`, checked with gcc.
const POLLIN: i16 = 0x001;
const POLLOUT: i16 = 0x004;

/// `struct pollfd`.
#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

// SAFETY: these match the glibc prototypes on LP64 Linux: `socklen_t` is `u32`, `size_t` is `usize`, `ssize_t` is
// `isize`, and `struct sockaddr *` is passed as a byte pointer to a `sockaddr_in`/`sockaddr_in6` (or storage for
// one) of the length given.
unsafe extern "C" {
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn bind(fd: c_int, addr: *const u8, len: u32) -> c_int;
    fn listen(fd: c_int, backlog: c_int) -> c_int;
    fn accept4(fd: c_int, addr: *mut u8, len: *mut u32, flags: c_int) -> c_int;
    fn connect(fd: c_int, addr: *const u8, len: u32) -> c_int;
    fn send(fd: c_int, buf: *const c_void, len: usize, flags: c_int) -> isize;
    fn recv(fd: c_int, buf: *mut c_void, len: usize, flags: c_int) -> isize;
    fn shutdown(fd: c_int, how: c_int) -> c_int;
    fn getsockname(fd: c_int, addr: *mut u8, len: *mut u32) -> c_int;
    fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, len: u32) -> c_int;
    fn poll(fds: *mut PollFd, nfds: std::ffi::c_ulong, timeout: c_int) -> c_int;
}

fn check(ret: c_int) -> io::Result<c_int> {
    if ret == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

fn interrupted(error: &io::Error) -> bool {
    error.raw_os_error() == Some(EINTR)
}

pub struct Socket {
    fd: OwnedFd,
}

impl Socket {
    /// Takes ownership of a descriptor the kernel just returned (for example an io_uring accept).
    ///
    /// # Safety
    ///
    /// `fd` must be an open socket descriptor that nothing else owns.
    pub unsafe fn from_raw(fd: RawFd) -> Socket {
        Socket {
            // SAFETY: guaranteed by the caller.
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        }
    }

    fn new(family: u16) -> io::Result<Socket> {
        // SAFETY: `socket` takes no pointers.
        let fd = check(unsafe { socket(c_int::from(family), SOCK_STREAM | SOCK_CLOEXEC, 0) })?;
        // SAFETY: `socket` just returned this descriptor; nothing else owns it.
        Ok(unsafe { Socket::from_raw(fd) })
    }

    pub fn raw(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    fn set_int(&self, level: c_int, name: c_int, value: c_int) -> io::Result<()> {
        // SAFETY: `value` is a live `int` and its size is passed.
        check(unsafe {
            setsockopt(
                self.raw(),
                level,
                name,
                (&value as *const c_int).cast(),
                std::mem::size_of::<c_int>() as u32,
            )
        })
        .map(|_| ())
    }

    pub fn listen(addr: &RawAddr, backlog: u32) -> io::Result<Socket> {
        let s = Socket::new(addr.family())?;
        s.set_int(SOL_SOCKET, SO_REUSEADDR, 1)?;
        // SAFETY: `addr` holds a `sockaddr_in`/`sockaddr_in6` of `addr.len` bytes for the duration of the call.
        check(unsafe { bind(s.raw(), addr.as_ptr(), addr.len) })?;
        let backlog = c_int::try_from(backlog).unwrap_or(c_int::MAX);
        // SAFETY: `listen` takes no pointers.
        check(unsafe { listen(s.raw(), backlog) })?;
        Ok(s)
    }

    pub fn stream_for(addr: &RawAddr) -> io::Result<Socket> {
        Socket::new(addr.family())
    }

    pub fn connect(&self, addr: &RawAddr) -> io::Result<()> {
        // SAFETY: `addr` holds a socket address of `addr.len` bytes for the duration of the call.
        check(unsafe { connect(self.raw(), addr.as_ptr(), addr.len) }).map(|_| ())
    }

    pub fn accept(&self) -> io::Result<Socket> {
        loop {
            // SAFETY: null address and length pointers are allowed when the peer address is not wanted.
            let ret = unsafe {
                accept4(
                    self.raw(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    SOCK_CLOEXEC,
                )
            };
            match check(ret) {
                // SAFETY: `accept4` just returned this descriptor; nothing else owns it.
                Ok(fd) => return Ok(unsafe { Socket::from_raw(fd) }),
                Err(e) if interrupted(&e) => continue,
                Err(e) => return Err(e),
            }
        }
    }

    pub fn send(&self, buf: &[u8]) -> io::Result<usize> {
        loop {
            // SAFETY: `buf` is a live, readable slice of `buf.len()` bytes for the whole call. `MSG_NOSIGNAL`: a
            // closed peer gives `EPIPE` instead of a `SIGPIPE` signal.
            let n = unsafe { send(self.raw(), buf.as_ptr().cast(), buf.len(), MSG_NOSIGNAL) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let e = io::Error::last_os_error();
            if !interrupted(&e) {
                return Err(e);
            }
        }
    }

    /// Waits up to `timeout_ms` for the socket to be readable (or acceptable) or writable. `Ok(true)` also covers an
    /// error or hang-up, which the next call then reports. `EINTR` counts as "not ready yet".
    pub fn wait_ready(&self, readable: bool, timeout_ms: i32) -> io::Result<bool> {
        let mut fd = PollFd {
            fd: self.raw(),
            events: if readable { POLLIN } else { POLLOUT },
            revents: 0,
        };
        // SAFETY: `fd` is one live `struct pollfd` and `nfds` is 1.
        let n = unsafe { poll(&mut fd, 1, timeout_ms) };
        if n < 0 {
            let e = io::Error::last_os_error();
            return if interrupted(&e) { Ok(false) } else { Err(e) };
        }
        Ok(n > 0 && fd.revents != 0)
    }

    pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            // SAFETY: `buf` is a live, writable slice of `buf.len()` bytes for the whole call.
            let n = unsafe { recv(self.raw(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let e = io::Error::last_os_error();
            if !interrupted(&e) {
                return Err(e);
            }
        }
    }

    pub fn local_addr(&self) -> io::Result<RawAddr> {
        let mut addr = RawAddr::empty();
        let mut len = addr.bytes.len() as u32;
        // SAFETY: `addr.bytes` is writable storage of `len` bytes, and `len` is a live `socklen_t`.
        check(unsafe { getsockname(self.raw(), addr.bytes.as_mut_ptr(), &mut len) })?;
        addr.len = len;
        Ok(addr)
    }

    pub fn set_nodelay(&self, on: bool) -> io::Result<()> {
        self.set_int(IPPROTO_TCP, TCP_NODELAY, c_int::from(on))
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        let how = match how {
            Shutdown::Read => SHUT_RD,
            Shutdown::Write => SHUT_WR,
            Shutdown::Both => SHUT_RDWR,
        };
        // SAFETY: `shutdown` takes no pointers.
        check(unsafe { shutdown(self.raw(), how) }).map(|_| ())
    }
}
