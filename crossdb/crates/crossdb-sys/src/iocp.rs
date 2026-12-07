//! I/O completion ports (DB 3, JAM-730). Windows only.
//!
//! A completion port is a kernel queue (`CreateIoCompletionPort`). A file or socket opened for overlapped I/O is
//! associated with one port; each overlapped call (`ReadFile`, `WriteFile`, `WSARecv`, `WSASend`, `AcceptEx`,
//! `ConnectEx`) then posts a completion packet there when it finishes, and `GetQueuedCompletionStatusEx` dequeues
//! many packets at once ("I/O Completion Ports", learn.microsoft.com).
//!
//! [`Port`] follows the same rules as [`crate::uring::Uring`]:
//!
//! - every [`Op`] owns its buffer and keep-alive value; the port holds the op in a heap box, whose `OVERLAPPED` is
//!   its first field, from submission until its packet is dequeued, and returns it in the [`Completion`];
//! - [`Port::cancel`] calls `CancelIoEx`; the packet still arrives and the buffer is released only then;
//! - dropping a port cancels everything in flight and waits for every packet.
//!
//! `FlushFileBuffers` takes no `OVERLAPPED` parameter, so [`Op::Flush`] runs on the port's helper thread, which posts the
//! packet itself with `PostQueuedCompletionStatus`. A [`Notifier`] wakes a thread blocked on the port from any
//! other thread.

use std::any::Any;
use std::ffi::c_void;
use std::io;
use std::net::SocketAddr;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use crate::iobuf::IoBuf;
use crate::net::os as winsock;
use crate::net::{RawAddr, Socket};
use crate::windows::{self as win, Bool, Dword, Handle, Overlapped};

const INFINITE: Dword = 0xFFFF_FFFF;
const WAIT_TIMEOUT: i32 = 258;
const ERROR_IO_PENDING: i32 = 997;
const ERROR_HANDLE_EOF: i32 = 38;
/// Completion key of packets posted by a [`Notifier`].
const WAKE_KEY: usize = usize::MAX;
/// Completion key of packets posted by the flush helper.
const FLUSH_KEY: usize = usize::MAX - 1;

/// `OVERLAPPED_ENTRY` (32 bytes on 64-bit Windows).
#[repr(C)]
#[derive(Clone, Copy)]
struct OverlappedEntry {
    completion_key: usize,
    overlapped: *mut Overlapped,
    internal: usize,
    transferred: Dword,
}

// SAFETY: each declaration matches the documented prototype in `ioapiset.h`, `processthreadsapi.h` and `winbase.h`
// with the `WINAPI` (`system`) convention: `HANDLE` and `ULONG_PTR`/`DWORD_PTR` are pointer-sized, `DWORD`/`ULONG`
// are `u32`, `BOOL` is `i32`, and `LPOVERLAPPED_ENTRY` points to an array of `OVERLAPPED_ENTRY`.
#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn CreateIoCompletionPort(file: Handle, existing: Handle, key: usize, threads: Dword)
    -> Handle;
    fn GetQueuedCompletionStatusEx(
        port: Handle,
        entries: *mut OverlappedEntry,
        count: u32,
        removed: *mut u32,
        timeout_ms: Dword,
        alertable: Bool,
    ) -> Bool;
    fn PostQueuedCompletionStatus(
        port: Handle,
        transferred: Dword,
        key: usize,
        overlapped: *mut Overlapped,
    ) -> Bool;
    fn CancelIoEx(file: Handle, overlapped: *mut Overlapped) -> Bool;
}

/// An operation and everything it owns while in flight. `RawHandle`s and raw sockets must stay open until the
/// completion arrives; pass the owning object as the op's keep-alive value.
pub enum Op {
    /// Reads `buf.len()` bytes at `at` from a file opened with `FILE_FLAG_OVERLAPPED`.
    Read {
        file: RawHandle,
        buf: IoBuf,
        at: u64,
    },
    Write {
        file: RawHandle,
        buf: IoBuf,
        at: u64,
    },
    /// `FlushFileBuffers`, run on the port's helper thread.
    Flush { file: RawHandle },
    /// `AcceptEx`: `accept` is a fresh socket of the listener's family that becomes the connection.
    Accept {
        listener: winsock::RawSock,
        /// Taken out into [`Outcome::Accepted`] on success.
        accept: Option<Socket>,
        addresses: Box<[u8; ACCEPT_ADDRESS_BYTES]>,
    },
    /// `ConnectEx` on a socket from [`Socket::stream_for`].
    Connect {
        socket: winsock::RawSock,
        addr: Box<RawAddr>,
    },
    Send {
        socket: winsock::RawSock,
        buf: IoBuf,
    },
    Recv {
        socket: winsock::RawSock,
        buf: IoBuf,
    },
}

/// `AcceptEx` needs room for both addresses, each "at least 16 bytes more than the maximum address length": two
/// `sockaddr_in6` (28 bytes) plus 16.
pub const ACCEPT_ADDRESS_BYTES: usize = 2 * (28 + 16);

impl Op {
    pub fn accept(listener: &Socket, family_of: &SocketAddr) -> io::Result<Op> {
        Ok(Op::Accept {
            listener: listener.inner.raw(),
            accept: Some(Socket {
                inner: winsock::Socket::new(RawAddr::from(*family_of).family())?,
            }),
            addresses: Box::new([0; ACCEPT_ADDRESS_BYTES]),
        })
    }

    pub fn connect(socket: &Socket, addr: SocketAddr) -> Op {
        Op::Connect {
            socket: socket.inner.raw(),
            addr: Box::new(RawAddr::from(addr)),
        }
    }

    /// The operation's buffer, if it has one.
    pub fn into_buf(self) -> Option<IoBuf> {
        match self {
            Op::Read { buf, .. } | Op::Write { buf, .. } => Some(buf),
            Op::Send { buf, .. } | Op::Recv { buf, .. } => Some(buf),
            _ => None,
        }
    }

    fn handle(&self) -> Handle {
        match self {
            Op::Read { file, .. } | Op::Write { file, .. } | Op::Flush { file } => *file,
            Op::Accept { listener, .. } => *listener as Handle,
            Op::Connect { socket, .. } | Op::Send { socket, .. } | Op::Recv { socket, .. } => {
                *socket as Handle
            }
        }
    }

    fn is_socket(&self) -> bool {
        matches!(
            self,
            Op::Accept { .. } | Op::Connect { .. } | Op::Send { .. } | Op::Recv { .. }
        )
    }
}

/// What a successful operation produced.
#[derive(Debug)]
pub enum Outcome {
    Bytes(usize),
    Done,
    Accepted(Socket),
}

/// A finished operation, with its resources handed back.
pub struct Completion {
    pub token: Token,
    pub result: io::Result<Outcome>,
    pub op: Op,
    pub keep: Option<Box<dyn Any>>,
}

/// Identifies an in-flight operation: slab index in the low 32 bits, generation in the high 32.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Token(pub u64);

/// The heap box an operation lives in while in flight. `overlapped` is first, so the `OVERLAPPED*` the kernel
/// hands back is also a pointer to the box.
#[repr(C)]
struct OpBox {
    overlapped: Overlapped,
    token: u64,
    op: Op,
    keep: Option<Box<dyn Any>>,
    /// Set by the flush helper before it posts the packet.
    flush_result: Option<io::Result<()>>,
}

struct Slot {
    generation: u32,
    /// The box, owned through a raw pointer while the kernel may write into its `OVERLAPPED`.
    boxed: Option<*mut OpBox>,
}

/// A job for the flush helper: the file handle and the box to complete, both as addresses (the helper only passes
/// them back to the OS and writes `flush_result`).
struct FlushJob {
    file: usize,
    boxed: usize,
}

/// Wakes a thread blocked in [`Port::wait`], from any thread.
#[derive(Clone)]
pub struct Notifier {
    port: Arc<OwnedHandle>,
}

impl Notifier {
    pub fn notify(&self) -> io::Result<()> {
        // SAFETY: the port handle is open (the `Arc` keeps it so); a null `OVERLAPPED` is allowed and marks the
        // packet as a wake-up.
        let ok = unsafe {
            PostQueuedCompletionStatus(self.port.as_raw_handle(), 0, WAKE_KEY, std::ptr::null_mut())
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

/// An owned completion port. Not `Send`: one thread owns it (thread-per-core).
pub struct Port {
    port: Arc<OwnedHandle>,
    slots: Vec<Slot>,
    free: Vec<u32>,
    in_flight: usize,
    /// Completions of operations that failed synchronously (no packet is queued for those).
    ready: Vec<Completion>,
    flush_jobs: Option<mpsc::Sender<FlushJob>>,
    flush_thread: Option<std::thread::JoinHandle<()>>,
    accept_ex: Option<winsock::AcceptExFn>,
    connect_ex: Option<winsock::ConnectExFn>,
}

impl Port {
    pub fn new() -> io::Result<Port> {
        // SAFETY: creating a new port: `INVALID_HANDLE_VALUE`, no existing port, key 0, and 1 concurrent thread
        // (only the owning core dequeues).
        let raw = unsafe {
            CreateIoCompletionPort(win::INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 1)
        };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Port {
            // SAFETY: `CreateIoCompletionPort` just returned this handle; nothing else owns it.
            port: Arc::new(unsafe { OwnedHandle::from_raw_handle(raw) }),
            slots: Vec::new(),
            free: Vec::new(),
            in_flight: 0,
            ready: Vec::new(),
            flush_jobs: None,
            flush_thread: None,
            accept_ex: None,
            connect_ex: None,
        })
    }

    pub fn notifier(&self) -> Notifier {
        Notifier {
            port: Arc::clone(&self.port),
        }
    }

    pub fn in_flight(&self) -> usize {
        self.in_flight
    }

    /// Associates a file opened with `FILE_FLAG_OVERLAPPED` ([`crate::WindowsIo::Overlapped`]) with this port. A
    /// handle can belong to only one port, for good.
    pub fn associate_file(&self, file: &crate::DirectFile) -> io::Result<()> {
        self.associate(file.as_raw_handle())
    }

    fn associate(&self, handle: RawHandle) -> io::Result<()> {
        // SAFETY: `handle` is an open file or socket handle owned by the caller; the key is unused (0).
        let raw = unsafe { CreateIoCompletionPort(handle, self.port.as_raw_handle(), 0, 0) };
        if raw.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn associate_socket(&self, socket: &Socket) -> io::Result<()> {
        self.associate(socket.inner.raw() as RawHandle)
    }

    fn insert(&mut self, op: Op, keep: Option<Box<dyn Any>>) -> (u64, *mut OpBox) {
        let index = match self.free.pop() {
            Some(i) => i,
            None => {
                self.slots.push(Slot {
                    generation: 0,
                    boxed: None,
                });
                (self.slots.len() - 1) as u32
            }
        };
        let slot = &mut self.slots[index as usize];
        slot.generation = slot.generation.wrapping_add(1);
        let token = (u64::from(slot.generation) << 32) | u64::from(index);
        let boxed = Box::into_raw(Box::new(OpBox {
            overlapped: Overlapped {
                internal: 0,
                internal_high: 0,
                offset: 0,
                offset_high: 0,
                h_event: std::ptr::null_mut(),
            },
            token,
            op,
            keep,
            flush_result: None,
        }));
        slot.boxed = Some(boxed);
        self.in_flight += 1;
        (token, boxed)
    }

    fn take(&mut self, token: u64) -> Option<Box<OpBox>> {
        let index = (token & 0xFFFF_FFFF) as usize;
        let slot = self.slots.get_mut(index)?;
        if slot.generation != (token >> 32) as u32 {
            return None;
        }
        let raw = slot.boxed.take()?;
        self.free.push(index as u32);
        self.in_flight -= 1;
        // SAFETY: `raw` came from `Box::into_raw` in `insert` and is taken out of the slab exactly once, after the
        // kernel (or the flush helper) is done with it.
        Some(unsafe { Box::from_raw(raw) })
    }

    /// Starts `op`. Its completion (success or failure) is returned later by [`Port::wait`]'s companion
    /// [`Port::completions`].
    pub fn submit(&mut self, op: Op, keep: Option<Box<dyn Any>>) -> Token {
        let loaded = match op {
            Op::Accept { .. } => self.load_accept_ex(&op),
            Op::Connect { .. } => self.load_connect_ex(&op),
            _ => Ok(()),
        };
        if let Err(e) = loaded {
            self.fail_now(op, keep, e);
            return Token(0);
        }
        let is_flush = matches!(op, Op::Flush { .. });
        let (token, boxed) = self.insert(op, keep);
        if is_flush {
            if let Err(e) = self.start_flush(boxed) {
                self.complete_sync_failure(token, e);
            }
            return Token(token);
        }
        // SAFETY: `boxed` is a live box owned by the slab until its packet is dequeued; its buffer, address and
        // OVERLAPPED stay in place (heap memory) for the whole operation. Each call's documented contract is met
        // in `start`.
        let started = unsafe { self.start(boxed) };
        if let Err(e) = started {
            self.complete_sync_failure(token, e);
        }
        Token(token)
    }

    fn fail_now(&mut self, op: Op, keep: Option<Box<dyn Any>>, error: io::Error) {
        self.ready.push(Completion {
            token: Token(0),
            result: Err(error),
            op,
            keep,
        });
    }

    fn complete_sync_failure(&mut self, token: u64, error: io::Error) {
        if let Some(b) = self.take(token) {
            let b = *b;
            let result = match (&b.op, error.raw_os_error()) {
                (Op::Read { .. }, Some(ERROR_HANDLE_EOF)) => Ok(Outcome::Bytes(0)),
                _ => Err(error),
            };
            self.ready.push(Completion {
                token: Token(token),
                result,
                op: b.op,
                keep: b.keep,
            });
        }
    }

    fn load_accept_ex(&mut self, op: &Op) -> io::Result<()> {
        if self.accept_ex.is_none()
            && let Op::Accept {
                accept: Some(accept),
                ..
            } = op
        {
            let f = accept.inner.extension(&winsock::WSAID_ACCEPTEX)?;
            // SAFETY: `WSAIoctl` returned the provider's `AcceptEx`, whose signature is `LPFN_ACCEPTEX`.
            let func = unsafe { std::mem::transmute::<*const c_void, winsock::AcceptExFn>(f) };
            self.accept_ex = Some(func);
        }
        Ok(())
    }

    fn load_connect_ex(&mut self, op: &Op) -> io::Result<()> {
        if self.connect_ex.is_none() && matches!(op, Op::Connect { .. }) {
            {
                // Looked up through a fresh TCP socket: the op only holds a raw socket, and the extension
                // function is the same for every socket of the TCP provider.
                let probe = winsock::Socket::new(winsock::AF_INET)?;
                let f = probe.extension(&winsock::WSAID_CONNECTEX)?;
                // SAFETY: `WSAIoctl` returned the provider's `ConnectEx`, whose signature is `LPFN_CONNECTEX`.
                let func = unsafe { std::mem::transmute::<*const c_void, winsock::ConnectExFn>(f) };
                self.connect_ex = Some(func);
            }
        }
        Ok(())
    }

    /// Issues the overlapped call for the op in `boxed`.
    ///
    /// # Safety
    ///
    /// `boxed` must be a live box from [`Port::insert`] that stays in the slab until its packet is dequeued.
    unsafe fn start(&mut self, boxed: *mut OpBox) -> io::Result<()> {
        // SAFETY: the caller guarantees `boxed` is live and exclusively ours until the call is issued; after that
        // only the kernel writes its `OVERLAPPED`, and we do not touch the box again until the packet arrives.
        let b = unsafe { &mut *boxed };
        let overlapped: *mut Overlapped = &mut b.overlapped;
        let mut done: Dword = 0;
        let pending = |ok: Bool, wsa: bool| -> io::Result<()> {
            if ok != 0 {
                return Ok(());
            }
            let error = if wsa {
                winsock::last_error()
            } else {
                io::Error::last_os_error()
            };
            match error.raw_os_error() {
                Some(ERROR_IO_PENDING) => Ok(()),
                _ => Err(error),
            }
        };
        match &mut b.op {
            Op::Read { file, buf, at } => {
                b.overlapped.offset = *at as u32;
                b.overlapped.offset_high = (*at >> 32) as u32;
                let len = Dword::try_from(buf.len()).unwrap_or(Dword::MAX);
                // SAFETY: `buf` is owned by the box and lives until the packet is dequeued; `overlapped` is the
                // box's and carries the offset.
                let ok = unsafe {
                    win::ReadFile(*file, buf.as_mut_ptr().cast(), len, &mut done, overlapped)
                };
                pending(ok, false)
            }
            Op::Write { file, buf, at } => {
                b.overlapped.offset = *at as u32;
                b.overlapped.offset_high = (*at >> 32) as u32;
                let len = Dword::try_from(buf.len()).unwrap_or(Dword::MAX);
                // SAFETY: as for `Read`.
                let ok = unsafe {
                    win::WriteFile(*file, buf.as_ptr().cast(), len, &mut done, overlapped)
                };
                pending(ok, false)
            }
            Op::Recv { socket, buf } => {
                let mut wsabuf = winsock::WsaBuf {
                    len: u32::try_from(buf.len()).unwrap_or(u32::MAX),
                    buf: buf.as_mut_ptr(),
                };
                let mut flags = 0u32;
                // SAFETY: `WSARecv` copies the `WSABUF` array before returning ("the WSABUF structure ... can be
                // freed" after the call, WSARecv docs); the buffer it points to is owned by the box.
                let ret = unsafe {
                    winsock::WSARecv(
                        *socket,
                        &mut wsabuf,
                        1,
                        std::ptr::null_mut(),
                        &mut flags,
                        overlapped,
                        std::ptr::null_mut(),
                    )
                };
                pending(if ret == 0 { 1 } else { 0 }, true)
            }
            Op::Send { socket, buf } => {
                let mut wsabuf = winsock::WsaBuf {
                    len: u32::try_from(buf.len()).unwrap_or(u32::MAX),
                    buf: buf.as_mut_ptr(),
                };
                // SAFETY: as for `Recv`.
                let ret = unsafe {
                    winsock::WSASend(
                        *socket,
                        &mut wsabuf,
                        1,
                        std::ptr::null_mut(),
                        0,
                        overlapped,
                        std::ptr::null_mut(),
                    )
                };
                pending(if ret == 0 { 1 } else { 0 }, true)
            }
            Op::Accept {
                listener,
                accept,
                addresses,
            } => {
                let f = self.accept_ex.expect("loaded in submit");
                let accept = accept.as_ref().expect("a fresh accept socket");
                let half = (ACCEPT_ADDRESS_BYTES / 2) as u32;
                // SAFETY: `f` is `AcceptEx`; `accept` is an unbound socket owned by the box, `addresses` a buffer
                // of the documented minimum size owned by the box; receive length 0 means no data is awaited.
                let ok = unsafe {
                    f(
                        *listener,
                        accept.inner.raw(),
                        addresses.as_mut_ptr().cast(),
                        0,
                        half,
                        half,
                        &mut done,
                        overlapped,
                    )
                };
                pending(ok, true)
            }
            Op::Connect { socket, addr } => {
                let f = self.connect_ex.expect("loaded in submit");
                // SAFETY: `f` is `ConnectEx`; `socket` is bound (`Socket::stream_for`), `addr` is owned by the box
                // and holds `addr.len` bytes; no data is sent with the connect.
                let ok = unsafe {
                    f(
                        *socket,
                        addr.as_ptr(),
                        addr.len as i32,
                        std::ptr::null(),
                        0,
                        &mut done,
                        overlapped,
                    )
                };
                pending(ok, true)
            }
            Op::Flush { .. } => unreachable!("flushes go to the helper thread"),
        }
    }

    fn start_flush(&mut self, boxed: *mut OpBox) -> io::Result<()> {
        if self.flush_jobs.is_none() {
            let (tx, rx) = mpsc::channel::<FlushJob>();
            let port = Arc::clone(&self.port);
            let thread = std::thread::Builder::new()
                .name("crossdb-iocp-flush".into())
                .spawn(move || flush_helper(rx, port))?;
            self.flush_jobs = Some(tx);
            self.flush_thread = Some(thread);
        }
        // SAFETY: `boxed` is live (just inserted); reading the file handle out of its op.
        let file = unsafe { (*boxed).op.handle() } as usize;
        self.flush_jobs
            .as_ref()
            .expect("created above")
            .send(FlushJob {
                file,
                boxed: boxed as usize,
            })
            .map_err(|_| io::Error::other("the flush helper thread stopped"))
    }

    /// Requests cancellation of `token`'s operation (`CancelIoEx`). Its completion still arrives, usually with
    /// `ERROR_OPERATION_ABORTED`. Flushes cannot be cancelled and simply finish.
    pub fn cancel(&mut self, token: Token) {
        let index = (token.0 & 0xFFFF_FFFF) as usize;
        let Some(slot) = self.slots.get(index) else {
            return;
        };
        if slot.generation != (token.0 >> 32) as u32 {
            return;
        }
        let Some(boxed) = slot.boxed else {
            return;
        };
        // SAFETY: `boxed` is live in the slab; only its handle and the address of its `OVERLAPPED` are read.
        let (handle, is_flush) = unsafe {
            (
                (*boxed).op.handle(),
                matches!((*boxed).op, Op::Flush { .. }),
            )
        };
        if is_flush {
            return;
        }
        // SAFETY: `handle` is open (the op's owner keeps it alive until completion) and the `OVERLAPPED` belongs to
        // an operation issued on it. `ERROR_NOT_FOUND` (already completed) is harmless.
        let _ = unsafe { CancelIoEx(handle, std::ptr::addr_of_mut!((*boxed).overlapped)) };
    }

    /// Waits until at least one packet is available or `timeout` passes (`None`: no limit), then appends every
    /// finished operation to `out`. Returns whether a [`Notifier`] wake-up was among the packets.
    pub fn wait(
        &mut self,
        timeout: Option<Duration>,
        out: &mut Vec<Completion>,
    ) -> io::Result<bool> {
        out.append(&mut self.ready);
        let timeout_ms = if !out.is_empty() {
            0
        } else {
            match timeout {
                None => INFINITE,
                Some(t) => {
                    let ms = t.as_millis();
                    // Round up so a 0.5 ms deadline does not spin.
                    let ms = if t.as_nanos() % 1_000_000 != 0 {
                        ms + 1
                    } else {
                        ms
                    };
                    ms.min(u128::from(INFINITE - 1)) as Dword
                }
            }
        };
        let mut entries = [OverlappedEntry {
            completion_key: 0,
            overlapped: std::ptr::null_mut(),
            internal: 0,
            transferred: 0,
        }; 64];
        let mut removed = 0u32;
        // SAFETY: `entries` is a writable array of 64 `OVERLAPPED_ENTRY`s and `removed` a live `ULONG`; not
        // alertable, so no APC runs here.
        let ok = unsafe {
            GetQueuedCompletionStatusEx(
                self.port.as_raw_handle(),
                entries.as_mut_ptr(),
                entries.len() as u32,
                &mut removed,
                timeout_ms,
                0,
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(WAIT_TIMEOUT) {
                return Ok(false);
            }
            return Err(error);
        }
        let mut woken = false;
        for entry in &entries[..removed as usize] {
            if entry.overlapped.is_null() {
                woken |= entry.completion_key == WAKE_KEY;
                continue;
            }
            // SAFETY: every non-null `OVERLAPPED` on this port is the first field of an `OpBox` in our slab (only
            // this module issues operations on handles associated with it); reading its token is sound because
            // the operation has completed.
            let token = unsafe { (*entry.overlapped.cast::<OpBox>()).token };
            let Some(b) = self.take(token) else {
                continue;
            };
            let completion = self.finish(*b, entry);
            out.push(completion);
        }
        Ok(woken)
    }

    fn finish(&mut self, mut b: OpBox, entry: &OverlappedEntry) -> Completion {
        let result = if entry.completion_key == FLUSH_KEY {
            b.flush_result
                .take()
                .unwrap_or_else(|| Err(io::Error::other("flush result missing")))
                .map(|()| Outcome::Done)
        } else {
            let mut transferred: Dword = 0;
            let handle = b.op.handle();
            let ok = if b.op.is_socket() {
                let mut flags = 0u32;
                // SAFETY: the operation on this socket has completed, so the call does not wait; the
                // `OVERLAPPED` is the box's own.
                unsafe {
                    winsock::WSAGetOverlappedResult(
                        handle as winsock::RawSock,
                        &mut b.overlapped,
                        &mut transferred,
                        0,
                        &mut flags,
                    )
                }
            } else {
                // SAFETY: the operation on this file has completed, so the call does not wait.
                unsafe { win::GetOverlappedResult(handle, &mut b.overlapped, &mut transferred, 0) }
            };
            if ok == 0 {
                let error = if b.op.is_socket() {
                    winsock::last_error()
                } else {
                    io::Error::last_os_error()
                };
                match (&b.op, error.raw_os_error()) {
                    (Op::Read { .. }, Some(ERROR_HANDLE_EOF)) => Ok(Outcome::Bytes(0)),
                    _ => Err(error),
                }
            } else {
                match &mut b.op {
                    Op::Accept {
                        listener, accept, ..
                    } => {
                        let socket = accept.take().expect("the accept socket is still in the op");
                        socket
                            .inner
                            .set_option(
                                winsock::SOL_SOCKET,
                                winsock::SO_UPDATE_ACCEPT_CONTEXT,
                                &listener.to_ne_bytes(),
                            )
                            .map(|()| Outcome::Accepted(socket))
                    }
                    Op::Connect { socket, .. } => {
                        // SAFETY: `SO_UPDATE_CONNECT_CONTEXT` takes no value (null, length 0).
                        let ret = unsafe {
                            winsock::setsockopt(
                                *socket,
                                winsock::SOL_SOCKET,
                                winsock::SO_UPDATE_CONNECT_CONTEXT,
                                std::ptr::null(),
                                0,
                            )
                        };
                        if ret == 0 {
                            Ok(Outcome::Done)
                        } else {
                            Err(winsock::last_error())
                        }
                    }
                    _ => Ok(Outcome::Bytes(transferred as usize)),
                }
            }
        };
        let token = Token(b.token);
        let op = b.op;
        Completion {
            token,
            result,
            op,
            keep: b.keep,
        }
    }
}

fn flush_helper(jobs: mpsc::Receiver<FlushJob>, port: Arc<OwnedHandle>) {
    for job in jobs {
        // SAFETY: the job's handle stays open until its completion is dequeued (the op's keep-alive owns the file),
        // and the call takes no pointers.
        let ok = unsafe { win::FlushFileBuffers(job.file as Handle) };
        let result = if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        let boxed = job.boxed as *mut OpBox;
        // SAFETY: the box stays in the owner's slab until this packet is dequeued, and nothing else touches it
        // meanwhile; the write happens before `PostQueuedCompletionStatus`, which the owner's dequeue synchronises
        // with.
        unsafe { (*boxed).flush_result = Some(result) };
        // SAFETY: the port is open (`Arc`); the `OVERLAPPED` pointer is the box's first field.
        unsafe {
            PostQueuedCompletionStatus(
                port.as_raw_handle(),
                0,
                FLUSH_KEY,
                std::ptr::addr_of_mut!((*boxed).overlapped),
            );
        }
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        let tokens: Vec<Token> = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.boxed.is_some())
            .map(|(i, s)| Token((u64::from(s.generation) << 32) | i as u64))
            .collect();
        for token in tokens {
            self.cancel(token);
        }
        let mut done = Vec::new();
        while self.in_flight > 0 {
            match self.wait(Some(Duration::from_millis(100)), &mut done) {
                Ok(_) => done.clear(),
                Err(_) => {
                    // The port is broken and no packet can arrive: leak the boxes rather than free memory the
                    // kernel might still write.
                    for slot in &mut self.slots {
                        slot.boxed = None;
                    }
                    break;
                }
            }
        }
        self.flush_jobs = None;
        if let Some(t) = self.flush_thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_sdk() {
        assert_eq!(std::mem::size_of::<OverlappedEntry>(), 32);
        assert_eq!(std::mem::offset_of!(OverlappedEntry, transferred), 24);
        assert_eq!(std::mem::offset_of!(OpBox, overlapped), 0);
        assert_eq!(std::mem::size_of::<Overlapped>(), 32);
    }
}
