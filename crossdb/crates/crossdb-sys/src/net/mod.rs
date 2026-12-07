//! TCP sockets through hand-written bindings (DB 3, JAM-730): glibc's socket calls on Linux, Winsock (`ws2_32.dll`)
//! on Windows.
//!
//! A [`Socket`] owns one TCP socket. Its blocking methods ([`Socket::accept`], [`Socket::connect`],
//! [`Socket::send`], [`Socket::recv`]) are what the runtime's thread-pool fallback calls. The completion reactors
//! (io_uring, IOCP) use the same sockets through [`crate::uring`] and [`crate::iocp`]. On Windows every socket is
//! created with `WSA_FLAG_OVERLAPPED`, so it works with both.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux as os;

#[cfg(windows)]
pub(crate) mod windows;
#[cfg(windows)]
pub(crate) use windows as os;

/// Which directions [`Socket::shutdown`] closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shutdown {
    Read,
    Write,
    Both,
}

/// An owned TCP socket.
pub struct Socket {
    pub(crate) inner: os::Socket,
}

impl Socket {
    /// A socket bound to `addr` and listening, with a backlog of `backlog` pending connections. On Linux
    /// `SO_REUSEADDR` is set first, as `std::net::TcpListener::bind` does, so a restarted server can bind its port
    /// while old connections are in `TIME_WAIT`; on Windows it is not, because there it would let another socket
    /// take over the port.
    pub fn listen(addr: SocketAddr, backlog: u32) -> io::Result<Socket> {
        Ok(Socket {
            inner: os::Socket::listen(&RawAddr::from(addr), backlog)?,
        })
    }

    /// An unconnected stream socket of `addr`'s family, for an asynchronous connect. On Windows it is also bound to
    /// the unspecified address and port 0, which `ConnectEx` requires.
    pub fn stream_for(addr: &SocketAddr) -> io::Result<Socket> {
        Ok(Socket {
            inner: os::Socket::stream_for(&RawAddr::from(*addr))?,
        })
    }

    /// Connects, blocking until the handshake completes.
    pub fn connect(addr: SocketAddr) -> io::Result<Socket> {
        let socket = Socket::stream_for(&addr)?;
        socket.inner.connect(&RawAddr::from(addr))?;
        Ok(socket)
    }

    /// Waits for and accepts one connection.
    pub fn accept(&self) -> io::Result<Socket> {
        Ok(Socket {
            inner: self.inner.accept()?,
        })
    }

    /// Sends from `buf`, blocking; returns the bytes sent (possibly fewer than `buf.len()`).
    pub fn send(&self, buf: &[u8]) -> io::Result<usize> {
        self.inner.send(buf)
    }

    /// Receives into `buf`, blocking; returns the bytes received, 0 when the peer closed its side.
    pub fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.recv(buf)
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()?.socket_addr()
    }

    /// Waits up to `timeout` (rounded up to a millisecond) until a blocking [`Socket::recv`] or [`Socket::accept`]
    /// (`readable`) or [`Socket::send`] would not block: `poll` on Linux, `WSAPoll` on Windows. `Ok(true)` also
    /// means an error or hang-up is pending, which the next call reports. The runtime's fallback uses it to wait in
    /// short slices, checking for cancellation between them.
    pub fn wait_ready(&self, readable: bool, timeout: std::time::Duration) -> io::Result<bool> {
        let ms = timeout.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
        self.inner.wait_ready(readable, ms)
    }

    /// Turns Nagle's algorithm off (`TCP_NODELAY`), so small messages are sent at once.
    pub fn set_nodelay(&self, on: bool) -> io::Result<()> {
        self.inner.set_nodelay(on)
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        self.inner.shutdown(how)
    }
}

impl std::fmt::Debug for Socket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Socket({:?})", self.local_addr().ok())
    }
}

#[cfg(target_os = "linux")]
impl std::os::fd::AsRawFd for Socket {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.inner.raw()
    }
}

#[cfg(windows)]
impl std::os::windows::io::AsRawSocket for Socket {
    fn as_raw_socket(&self) -> std::os::windows::io::RawSocket {
        self.inner.raw() as std::os::windows::io::RawSocket
    }
}

/// A socket address in the OS's `sockaddr_in` / `sockaddr_in6` layout, in storage aligned like
/// `sockaddr_storage`.
#[derive(Clone, Copy)]
#[repr(C, align(8))]
pub struct RawAddr {
    pub(crate) bytes: [u8; 128],
    pub(crate) len: u32,
}

/// `sockaddr_in` is 16 bytes, `sockaddr_in6` 28, on both Linux and Windows.
pub(crate) const SOCKADDR_IN_LEN: u32 = 16;
pub(crate) const SOCKADDR_IN6_LEN: u32 = 28;

impl RawAddr {
    pub(crate) fn empty() -> RawAddr {
        RawAddr {
            bytes: [0; 128],
            len: 128,
        }
    }

    pub(crate) fn family(&self) -> u16 {
        u16::from_ne_bytes([self.bytes[0], self.bytes[1]])
    }

    #[cfg(any(windows, test))]
    pub(crate) fn is_v6(&self) -> bool {
        self.family() == os::AF_INET6
    }

    /// `sin_family`/`sin6_family` in host order, the port in network order, then the address. `sin6_flowinfo` and
    /// `sin6_scope_id` are written in host order, as the standard library does.
    pub(crate) fn from(addr: SocketAddr) -> RawAddr {
        let mut raw = RawAddr {
            bytes: [0; 128],
            len: 0,
        };
        match addr {
            SocketAddr::V4(a) => {
                raw.bytes[0..2].copy_from_slice(&os::AF_INET.to_ne_bytes());
                raw.bytes[2..4].copy_from_slice(&a.port().to_be_bytes());
                raw.bytes[4..8].copy_from_slice(&a.ip().octets());
                raw.len = SOCKADDR_IN_LEN;
            }
            SocketAddr::V6(a) => {
                raw.bytes[0..2].copy_from_slice(&os::AF_INET6.to_ne_bytes());
                raw.bytes[2..4].copy_from_slice(&a.port().to_be_bytes());
                raw.bytes[4..8].copy_from_slice(&a.flowinfo().to_ne_bytes());
                raw.bytes[8..24].copy_from_slice(&a.ip().octets());
                raw.bytes[24..28].copy_from_slice(&a.scope_id().to_ne_bytes());
                raw.len = SOCKADDR_IN6_LEN;
            }
        }
        raw
    }

    pub(crate) fn socket_addr(&self) -> io::Result<SocketAddr> {
        let port = u16::from_be_bytes([self.bytes[2], self.bytes[3]]);
        let family = self.family();
        if family == os::AF_INET && self.len >= SOCKADDR_IN_LEN {
            let ip: [u8; 4] = self.bytes[4..8].try_into().expect("4 bytes");
            Ok(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(ip), port)))
        } else if family == os::AF_INET6 && self.len >= SOCKADDR_IN6_LEN {
            let flow = u32::from_ne_bytes(self.bytes[4..8].try_into().expect("4 bytes"));
            let ip: [u8; 16] = self.bytes[8..24].try_into().expect("16 bytes");
            let scope = u32::from_ne_bytes(self.bytes[24..28].try_into().expect("4 bytes"));
            Ok(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(ip),
                port,
                flow,
                scope,
            )))
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unsupported socket address family {family} (length {})",
                    self.len
                ),
            ))
        }
    }

    pub(crate) fn as_ptr(&self) -> *const u8 {
        self.bytes.as_ptr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_round_trip_through_the_os_layout() {
        let v4: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        let raw = RawAddr::from(v4);
        assert_eq!(raw.len, 16);
        assert_eq!(&raw.bytes[2..8], &[0x1F, 0x90, 127, 0, 0, 1]);
        assert!(!raw.is_v6());
        assert_eq!(raw.socket_addr().unwrap(), v4);
        let v6 = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 443, 7, 3));
        let raw = RawAddr::from(v6);
        assert_eq!(raw.len, 28);
        assert!(raw.is_v6());
        assert_eq!(raw.socket_addr().unwrap(), v6);
        let mut bad = RawAddr::empty();
        bad.bytes[0] = 0xEE;
        assert!(bad.socket_addr().is_err());
    }
}
