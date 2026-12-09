//! A byte stream to a local server: TCP, or a Unix-domain socket.
//!
//! - Linux and other Unix systems: `std::os::unix::net::UnixStream`.
//! - Windows: Winsock's `AF_UNIX` support (Windows 10 version 1803 and later; Microsoft, "AF_UNIX comes to
//!   Windows"), called directly, because `std::os::windows::net::UnixStream` is unstable on the pinned toolchain
//!   (feature `windows_unix_domain_sockets`, rust-lang/rust#150487). User decision 2026-12-09.
//!
//! TCP connections set `TCP_NODELAY`, so small requests are not held back by Nagle's algorithm.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::Path;

/// A connected stream.
pub enum Stream {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(std::os::unix::net::UnixStream),
    #[cfg(windows)]
    Unix(win::UnixStream),
}

impl Stream {
    /// Connects over TCP to `addr` (for example `127.0.0.1:5432`).
    pub fn tcp(addr: &str) -> io::Result<Stream> {
        let s = TcpStream::connect(addr)?;
        s.set_nodelay(true)?;
        Ok(Stream::Tcp(s))
    }

    /// Connects to the Unix-domain socket at `path`.
    pub fn unix(path: &Path) -> io::Result<Stream> {
        #[cfg(unix)]
        {
            Ok(Stream::Unix(std::os::unix::net::UnixStream::connect(path)?))
        }
        #[cfg(windows)]
        {
            Ok(Stream::Unix(win::UnixStream::connect(path)?))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "no Unix-domain sockets on this platform",
            ))
        }
    }

    /// Which transport this is, for reports.
    pub fn transport(&self) -> &'static str {
        match self {
            Stream::Tcp(_) => "tcp",
            #[cfg(any(unix, windows))]
            Stream::Unix(_) => "unix",
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(s) => s.read(buf),
            #[cfg(any(unix, windows))]
            Stream::Unix(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(s) => s.write(buf),
            #[cfg(any(unix, windows))]
            Stream::Unix(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Tcp(s) => s.flush(),
            #[cfg(any(unix, windows))]
            Stream::Unix(s) => s.flush(),
        }
    }
}

#[cfg(windows)]
pub mod win {
    //! Winsock `AF_UNIX` stream sockets: the declarations below follow Microsoft's documentation of `WSAStartup`,
    //! `socket`, `connect`, `send`, `recv`, `closesocket` and `WSAGetLastError` (winsock2.h), and of `sockaddr_un`
    //! (afunix.h: `ADDRESS_FAMILY sun_family; char sun_path[UNIX_PATH_MAX]` with `UNIX_PATH_MAX` 108).

    use std::io::{self, Read, Write};
    use std::path::Path;
    use std::sync::OnceLock;

    type Socket = usize;
    const INVALID_SOCKET: Socket = !0;
    const SOCKET_ERROR: i32 = -1;
    const AF_UNIX: i32 = 1;
    const SOCK_STREAM: i32 = 1;
    const UNIX_PATH_MAX: usize = 108;

    #[repr(C)]
    struct SockaddrUn {
        sun_family: u16,
        sun_path: [u8; UNIX_PATH_MAX],
    }

    // SAFETY: the signatures match winsock2.h as documented by Microsoft (SOCKET is UINT_PTR; int is i32; the
    // buffers are `char *` with an `int` length); ws2_32 is the library Microsoft documents for them, and std links
    // it on Windows already.
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAStartup(version: u16, data: *mut u8) -> i32;
        fn socket(af: i32, ty: i32, protocol: i32) -> Socket;
        fn connect(s: Socket, name: *const SockaddrUn, namelen: i32) -> i32;
        fn send(s: Socket, buf: *const u8, len: i32, flags: i32) -> i32;
        fn recv(s: Socket, buf: *mut u8, len: i32, flags: i32) -> i32;
        fn closesocket(s: Socket) -> i32;
        fn WSAGetLastError() -> i32;
    }

    fn last_error() -> io::Error {
        // SAFETY: `WSAGetLastError` takes no arguments and only reads the calling thread's last Winsock error.
        io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
    }

    fn startup() -> io::Result<()> {
        static RESULT: OnceLock<i32> = OnceLock::new();
        let r = *RESULT.get_or_init(|| {
            // `WSADATA` is 408 bytes on 64-bit Windows; 512 leaves room, aligned for its fields.
            #[repr(C, align(8))]
            struct Data([u8; 512]);
            let mut data = Data([0; 512]);
            // SAFETY: `data` is writable and larger than `WSADATA`; version 2.2 is `MAKEWORD(2, 2)`. Winsock
            // initialisation is reference-counted, so one call for the process is enough and is never undone.
            unsafe { WSAStartup(0x0202, data.0.as_mut_ptr()) }
        });
        if r == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(r))
        }
    }

    /// A connected `AF_UNIX` stream socket.
    pub struct UnixStream(Socket);

    impl UnixStream {
        pub fn connect(path: &Path) -> io::Result<UnixStream> {
            startup()?;
            let bytes = path
                .to_str()
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "the socket path is not UTF-8")
                })?
                .as_bytes();
            if bytes.len() >= UNIX_PATH_MAX || bytes.contains(&0) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the socket path is too long or has a NUL",
                ));
            }
            let mut addr = SockaddrUn {
                sun_family: AF_UNIX as u16,
                sun_path: [0; UNIX_PATH_MAX],
            };
            addr.sun_path[..bytes.len()].copy_from_slice(bytes);
            // SAFETY: plain call with constant arguments; the result is checked.
            let s = unsafe { socket(AF_UNIX, SOCK_STREAM, 0) };
            if s == INVALID_SOCKET {
                return Err(last_error());
            }
            let stream = UnixStream(s);
            // SAFETY: `addr` is a valid, NUL-terminated `sockaddr_un` that lives across the call; its size is passed.
            let r = unsafe { connect(s, &addr, std::mem::size_of::<SockaddrUn>() as i32) };
            if r == SOCKET_ERROR {
                return Err(last_error());
            }
            Ok(stream)
        }
    }

    impl Read for UnixStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let len = buf.len().min(i32::MAX as usize) as i32;
            // SAFETY: `buf` is writable for `len` bytes; the socket is open until `drop`.
            let n = unsafe { recv(self.0, buf.as_mut_ptr(), len, 0) };
            if n == SOCKET_ERROR {
                Err(last_error())
            } else {
                Ok(n as usize)
            }
        }
    }

    impl Write for UnixStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let len = buf.len().min(i32::MAX as usize) as i32;
            // SAFETY: `buf` is readable for `len` bytes; the socket is open until `drop`.
            let n = unsafe { send(self.0, buf.as_ptr(), len, 0) };
            if n == SOCKET_ERROR {
                Err(last_error())
            } else {
                Ok(n as usize)
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for UnixStream {
        fn drop(&mut self) {
            // SAFETY: the socket is owned by this value and closed only here.
            unsafe { closesocket(self.0) };
        }
    }

    // SAFETY: a Winsock socket handle may be used from any thread; this type owns it exclusively.
    unsafe impl Send for UnixStream {}
}
