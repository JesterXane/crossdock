//! Windows sockets: hand-written `extern "system"` declarations against `ws2_32.dll` (Winsock 2), linked with
//! `raw-dylib`. Prototypes and constants follow the Winsock reference on learn.microsoft.com and the Windows SDK
//! headers `WinSock2.h`, `ws2def.h` and `MSWSock.h` (SDK 10.0.22621).
//!
//! Errors come from `WSAGetLastError`, whose codes `std::io::Error::from_raw_os_error` understands.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawSocket, FromRawSocket, OwnedSocket, RawSocket};
use std::sync::OnceLock;

use super::{RawAddr, Shutdown};
use crate::windows::Overlapped;

pub type RawSock = usize;

pub const AF_INET: u16 = 2;
pub const AF_INET6: u16 = 23;
const SOCK_STREAM: i32 = 1;
const IPPROTO_TCP: i32 = 6;
pub const SOL_SOCKET: i32 = 0xFFFF;
const TCP_NODELAY: i32 = 0x0001;
pub const SO_UPDATE_ACCEPT_CONTEXT: i32 = 0x700B;
pub const SO_UPDATE_CONNECT_CONTEXT: i32 = 0x7010;
const SD_RECEIVE: i32 = 0;
const SD_SEND: i32 = 1;
const SD_BOTH: i32 = 2;
const WSA_FLAG_OVERLAPPED: u32 = 0x01;
const WSA_FLAG_NO_HANDLE_INHERIT: u32 = 0x80;
const INVALID_SOCKET: RawSock = !0;
const SOCKET_ERROR: i32 = -1;
/// `_WSAIORW(IOC_WS2, 6)` = `IOC_INOUT | IOC_WS2 | 6` (`ws2def.h`).
pub const SIO_GET_EXTENSION_FUNCTION_POINTER: u32 = 0x8000_0000 | 0x4000_0000 | 0x0800_0000 | 6;
pub const SOMAXCONN: i32 = 0x7FFF_FFFF;

/// `GUID`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

/// `WSAID_ACCEPTEX` (`MSWSock.h`).
pub const WSAID_ACCEPTEX: Guid = Guid {
    data1: 0xb536_7df1,
    data2: 0xcbac,
    data3: 0x11cf,
    data4: [0x95, 0xca, 0x00, 0x80, 0x5f, 0x48, 0xa1, 0x92],
};
/// `WSAID_CONNECTEX` (`MSWSock.h`).
pub const WSAID_CONNECTEX: Guid = Guid {
    data1: 0x25a2_07b9,
    data2: 0xddf3,
    data3: 0x4660,
    data4: [0x8e, 0xe9, 0x76, 0xe5, 0x8c, 0x74, 0x06, 0x3e],
};

/// `WSABUF`: the length comes first.
#[repr(C)]
pub struct WsaBuf {
    pub len: u32,
    pub buf: *mut u8,
}

/// `LPFN_ACCEPTEX` (`MSWSock.h`).
///
/// # Safety
///
/// Callers pass a listening socket, an unbound socket of the same family, an output buffer of at least
/// `local_len + remote_len + receive_len` bytes and an `OVERLAPPED`, all of which stay valid until the operation
/// completes (the `AcceptEx` documentation).
pub type AcceptExFn = unsafe extern "system" fn(
    listen: RawSock,
    accept: RawSock,
    output: *mut c_void,
    receive_len: u32,
    local_len: u32,
    remote_len: u32,
    received: *mut u32,
    overlapped: *mut Overlapped,
) -> i32;

/// `LPFN_CONNECTEX` (`MSWSock.h`).
///
/// # Safety
///
/// Callers pass a bound, unconnected socket, an address of `name_len` bytes, an optional send buffer and an
/// `OVERLAPPED`, all of which stay valid until the operation completes (the `LPFN_CONNECTEX` documentation).
pub type ConnectExFn = unsafe extern "system" fn(
    socket: RawSock,
    name: *const u8,
    name_len: i32,
    send_buf: *const c_void,
    send_len: u32,
    sent: *mut u32,
    overlapped: *mut Overlapped,
) -> i32;

// `WinSock2.h`: `POLLIN` is `POLLRDNORM | POLLRDBAND`, `POLLOUT` is `POLLWRNORM`.
const POLLIN: i16 = 0x0100 | 0x0200;
const POLLOUT: i16 = 0x0010;

/// `WSAPOLLFD` (`struct pollfd` in `WinSock2.h`).
#[repr(C)]
struct PollFd {
    fd: RawSock,
    events: i16,
    revents: i16,
}

// SAFETY: each declaration matches the documented Winsock 2 prototype (`WinSock2.h`) with the `WSAAPI` (`system`)
// calling convention: `SOCKET` is pointer-sized (`usize`), `int` is `i32`, `DWORD` is `u32`, `struct sockaddr *`
// is a byte pointer to an address of the given length, and `LPWSADATA` points to a buffer at least as large as
// `WSADATA` (408 bytes on 64-bit Windows; 512 are passed).
#[link(name = "ws2_32", kind = "raw-dylib")]
unsafe extern "system" {
    fn WSAStartup(version: u16, data: *mut u8) -> i32;
    fn WSAGetLastError() -> i32;
    fn WSASocketW(
        af: i32,
        kind: i32,
        protocol: i32,
        info: *mut c_void,
        group: u32,
        flags: u32,
    ) -> RawSock;
    fn bind(s: RawSock, name: *const u8, len: i32) -> i32;
    fn listen(s: RawSock, backlog: i32) -> i32;
    fn accept(s: RawSock, addr: *mut u8, len: *mut i32) -> RawSock;
    fn connect(s: RawSock, name: *const u8, len: i32) -> i32;
    fn send(s: RawSock, buf: *const u8, len: i32, flags: i32) -> i32;
    fn recv(s: RawSock, buf: *mut u8, len: i32, flags: i32) -> i32;
    fn shutdown(s: RawSock, how: i32) -> i32;
    fn getsockname(s: RawSock, name: *mut u8, len: *mut i32) -> i32;
    fn WSAPoll(fds: *mut PollFd, count: u32, timeout: i32) -> i32;
    pub fn setsockopt(s: RawSock, level: i32, name: i32, value: *const u8, len: i32) -> i32;
    pub fn WSAIoctl(
        s: RawSock,
        code: u32,
        in_buf: *const c_void,
        in_len: u32,
        out_buf: *mut c_void,
        out_len: u32,
        returned: *mut u32,
        overlapped: *mut Overlapped,
        routine: *mut c_void,
    ) -> i32;
    pub fn WSARecv(
        s: RawSock,
        bufs: *mut WsaBuf,
        count: u32,
        received: *mut u32,
        flags: *mut u32,
        overlapped: *mut Overlapped,
        routine: *mut c_void,
    ) -> i32;
    pub fn WSASend(
        s: RawSock,
        bufs: *mut WsaBuf,
        count: u32,
        sent: *mut u32,
        flags: u32,
        overlapped: *mut Overlapped,
        routine: *mut c_void,
    ) -> i32;
    pub fn WSAGetOverlappedResult(
        s: RawSock,
        overlapped: *mut Overlapped,
        transferred: *mut u32,
        wait: i32,
        flags: *mut u32,
    ) -> i32;
}

/// The last Winsock error as an `io::Error`.
pub fn last_error() -> io::Error {
    // SAFETY: `WSAGetLastError` takes no arguments and reads the calling thread's last Winsock error.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

/// Starts Winsock 2.2 once per process. `WSAStartup` is reference-counted, so this is compatible with the standard
/// library's own call; the count is never released, which keeps Winsock loaded until the process exits.
pub fn startup() -> io::Result<()> {
    static STARTED: OnceLock<i32> = OnceLock::new();
    let code = *STARTED.get_or_init(|| {
        let mut data = [0u8; 512];
        // SAFETY: `data` is writable and larger than `WSADATA`; version 2.2 is `MAKEWORD(2, 2)`.
        unsafe { WSAStartup(0x0202, data.as_mut_ptr()) }
    });
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code))
    }
}

fn check(ret: i32) -> io::Result<i32> {
    if ret == SOCKET_ERROR {
        Err(last_error())
    } else {
        Ok(ret)
    }
}

fn int_len(len: usize) -> i32 {
    i32::try_from(len).unwrap_or(i32::MAX)
}

pub struct Socket {
    sock: OwnedSocket,
}

impl Socket {
    /// A new overlapped TCP socket of `family`, not inherited by child processes.
    pub fn new(family: u16) -> io::Result<Socket> {
        startup()?;
        // SAFETY: a null protocol-info pointer and group 0 are documented defaults.
        let raw = unsafe {
            WSASocketW(
                i32::from(family),
                SOCK_STREAM,
                IPPROTO_TCP,
                std::ptr::null_mut(),
                0,
                WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
            )
        };
        if raw == INVALID_SOCKET {
            return Err(last_error());
        }
        Ok(Socket {
            // SAFETY: `WSASocketW` just returned this valid socket, owned by nobody else.
            sock: unsafe { OwnedSocket::from_raw_socket(raw as RawSocket) },
        })
    }

    pub fn raw(&self) -> RawSock {
        self.sock.as_raw_socket() as RawSock
    }

    pub fn listen(addr: &RawAddr, backlog: u32) -> io::Result<Socket> {
        let s = Socket::new(addr.family())?;
        s.bind(addr)?;
        let backlog = i32::try_from(backlog).unwrap_or(SOMAXCONN);
        // SAFETY: `listen` takes no pointers.
        check(unsafe { listen(s.raw(), backlog) })?;
        Ok(s)
    }

    fn bind(&self, addr: &RawAddr) -> io::Result<()> {
        // SAFETY: `addr` holds a socket address of `addr.len` bytes for the duration of the call.
        check(unsafe { bind(self.raw(), addr.as_ptr(), addr.len as i32) }).map(|_| ())
    }

    /// An unconnected socket bound to the unspecified address of `addr`'s family and port 0: `ConnectEx` refuses an
    /// unbound socket ("The socket must be bound", `LPFN_CONNECTEX` documentation).
    pub fn stream_for(addr: &RawAddr) -> io::Result<Socket> {
        let s = Socket::new(addr.family())?;
        let any = if addr.is_v6() {
            RawAddr::from("[::]:0".parse().expect("valid address"))
        } else {
            RawAddr::from("0.0.0.0:0".parse().expect("valid address"))
        };
        s.bind(&any)?;
        Ok(s)
    }

    pub fn connect(&self, addr: &RawAddr) -> io::Result<()> {
        // SAFETY: `addr` holds a socket address of `addr.len` bytes for the duration of the call.
        check(unsafe { connect(self.raw(), addr.as_ptr(), addr.len as i32) }).map(|_| ())
    }

    pub fn accept(&self) -> io::Result<Socket> {
        // SAFETY: null address and length pointers are allowed when the peer address is not wanted.
        let raw = unsafe { accept(self.raw(), std::ptr::null_mut(), std::ptr::null_mut()) };
        if raw == INVALID_SOCKET {
            return Err(last_error());
        }
        Ok(Socket {
            // SAFETY: `accept` just returned this valid socket, owned by nobody else.
            sock: unsafe { OwnedSocket::from_raw_socket(raw as RawSocket) },
        })
    }

    pub fn send(&self, buf: &[u8]) -> io::Result<usize> {
        // SAFETY: `buf` is a live, readable slice; at most `i32::MAX` bytes are passed.
        let n = check(unsafe { send(self.raw(), buf.as_ptr(), int_len(buf.len()), 0) })?;
        Ok(n as usize)
    }

    /// Waits up to `timeout_ms` for the socket to be readable (or acceptable) or writable (`WSAPoll`). `Ok(true)`
    /// also covers an error or hang-up, which the next call then reports.
    pub fn wait_ready(&self, readable: bool, timeout_ms: i32) -> io::Result<bool> {
        let mut fd = PollFd {
            fd: self.raw(),
            events: if readable { POLLIN } else { POLLOUT },
            revents: 0,
        };
        // SAFETY: `fd` is one live `WSAPOLLFD` and the count is 1.
        let n = check(unsafe { WSAPoll(&mut fd, 1, timeout_ms) })?;
        Ok(n > 0 && fd.revents != 0)
    }

    pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: `buf` is a live, writable slice; at most `i32::MAX` bytes are passed.
        let n = check(unsafe { recv(self.raw(), buf.as_mut_ptr(), int_len(buf.len()), 0) })?;
        Ok(n as usize)
    }

    pub fn local_addr(&self) -> io::Result<RawAddr> {
        let mut addr = RawAddr::empty();
        let mut len = addr.bytes.len() as i32;
        // SAFETY: `addr.bytes` is writable storage of `len` bytes, and `len` is a live `int`.
        check(unsafe { getsockname(self.raw(), addr.bytes.as_mut_ptr(), &mut len) })?;
        addr.len = len as u32;
        Ok(addr)
    }

    pub fn set_option(&self, level: i32, name: i32, value: &[u8]) -> io::Result<()> {
        // SAFETY: `value` is a live slice whose length is passed.
        check(unsafe {
            setsockopt(
                self.raw(),
                level,
                name,
                value.as_ptr(),
                int_len(value.len()),
            )
        })
        .map(|_| ())
    }

    pub fn set_nodelay(&self, on: bool) -> io::Result<()> {
        // `TCP_NODELAY` takes a `BOOL` (`int`).
        self.set_option(IPPROTO_TCP, TCP_NODELAY, &i32::from(on).to_ne_bytes())
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        let how = match how {
            Shutdown::Read => SD_RECEIVE,
            Shutdown::Write => SD_SEND,
            Shutdown::Both => SD_BOTH,
        };
        // SAFETY: `shutdown` takes no pointers.
        check(unsafe { shutdown(self.raw(), how) }).map(|_| ())
    }

    /// Looks up a Winsock extension function (`AcceptEx`, `ConnectEx`) for this socket's provider.
    pub fn extension(&self, id: &Guid) -> io::Result<*const c_void> {
        let mut func: *const c_void = std::ptr::null();
        let mut returned = 0u32;
        // SAFETY: the input is a `GUID` and the output a pointer-sized slot, with their sizes passed; no overlapped
        // structure or completion routine: the call is synchronous.
        check(unsafe {
            WSAIoctl(
                self.raw(),
                SIO_GET_EXTENSION_FUNCTION_POINTER,
                (id as *const Guid).cast(),
                std::mem::size_of::<Guid>() as u32,
                (&mut func as *mut *const c_void).cast(),
                std::mem::size_of::<*const c_void>() as u32,
                &mut returned,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        })?;
        if func.is_null() {
            return Err(io::Error::other("Winsock returned no extension function"));
        }
        Ok(func)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_sdk() {
        assert_eq!(std::mem::size_of::<PollFd>(), 16);
        assert_eq!(std::mem::size_of::<Guid>(), 16);
        assert_eq!(std::mem::size_of::<WsaBuf>(), 16);
        assert_eq!(std::mem::offset_of!(WsaBuf, buf), 8);
        assert_eq!(SIO_GET_EXTENSION_FUNCTION_POINTER, 0xC800_0006);
    }
}
