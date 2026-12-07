//! io_uring from raw system calls (DB 3, JAM-730). Linux only.
//!
//! An io_uring instance is two rings shared with the kernel (`man 7 io_uring`): the application writes submission
//! queue entries (SQEs) and advances the submission tail; the kernel posts completion queue entries (CQEs) and
//! advances the completion tail. One `io_uring_enter` call submits many entries and can wait for completions.
//!
//! [`Uring`] makes this safe to use:
//!
//! - **Owned resources.** Every [`Op`] owns its buffer (an [`IoBuf`] or a registered [`AlignedBuf`]), its socket
//!   address and an optional keep-alive value (for example the file it targets). The ring keeps the op in a slab
//!   while the kernel may touch it and returns it in the [`Completion`]. A buffer can therefore never be freed or
//!   reused while the kernel writes into it, even if the caller gives up on the operation (see [`Uring::cancel`]).
//! - **Single issuer.** The ring is created with `IORING_SETUP_SINGLE_ISSUER | IORING_SETUP_DEFER_TASKRUN` (Linux
//!   6.1, the minimum CrossDB requires), so only the creating thread may use it; [`Uring`] holds raw pointers and is
//!   therefore neither `Send` nor `Sync`.
//! - **Drop waits.** Dropping a ring cancels everything in flight and waits for every completion before the memory
//!   is released.
//!
//! [`probe`] reports whether this kernel and process can use io_uring at all, which features and operations it
//! supports, and why not when it cannot.

mod sys;

use std::any::Any;
use std::ffi::{c_int, c_long, c_uint, c_void};
use std::io;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::aligned::AlignedBuf;
use crate::iobuf::IoBuf;
use crate::linux;
use crate::net::{RawAddr, Socket};

pub use sys::{Cqe, Sqe};

/// The setup flags every CrossDB ring uses. `SINGLE_ISSUER` (6.0) and `DEFER_TASKRUN` (6.1) suit a thread-per-core
/// runtime: one thread owns the ring, and completion work runs only when that thread asks for events. `CLAMP` caps
/// the size at the kernel's maximum instead of failing.
const SETUP_FLAGS: u32 =
    sys::IORING_SETUP_SINGLE_ISSUER | sys::IORING_SETUP_DEFER_TASKRUN | sys::IORING_SETUP_CLAMP;

/// Features CrossDB requires (`man 2 io_uring_setup`): one mmap for both rings (5.4), no dropped completions (5.5),
/// stable submission data (5.5), and `io_uring_enter` timeouts through `IORING_ENTER_EXT_ARG` (5.11).
const REQUIRED_FEATURES: [(u32, &str); 4] = [
    (sys::IORING_FEAT_SINGLE_MMAP, "IORING_FEAT_SINGLE_MMAP"),
    (sys::IORING_FEAT_NODROP, "IORING_FEAT_NODROP"),
    (sys::IORING_FEAT_SUBMIT_STABLE, "IORING_FEAT_SUBMIT_STABLE"),
    (sys::IORING_FEAT_EXT_ARG, "IORING_FEAT_EXT_ARG"),
];

/// Operations CrossDB requires.
const REQUIRED_OPS: [(u8, &str); 11] = [
    (sys::IORING_OP_NOP, "NOP"),
    (sys::IORING_OP_READ, "READ"),
    (sys::IORING_OP_WRITE, "WRITE"),
    (sys::IORING_OP_READ_FIXED, "READ_FIXED"),
    (sys::IORING_OP_WRITE_FIXED, "WRITE_FIXED"),
    (sys::IORING_OP_FSYNC, "FSYNC"),
    (sys::IORING_OP_ACCEPT, "ACCEPT"),
    (sys::IORING_OP_CONNECT, "CONNECT"),
    (sys::IORING_OP_SEND, "SEND"),
    (sys::IORING_OP_RECV, "RECV"),
    (sys::IORING_OP_ASYNC_CANCEL, "ASYNC_CANCEL"),
];

/// Newer operations that are probed and reported but not used yet.
const PROBED_OPS: [(u8, &str); 3] = [
    (sys::IORING_OP_MSG_RING, "MSG_RING"),
    (sys::IORING_OP_SEND_ZC, "SEND_ZC"),
    (sys::IORING_OP_READ_MULTISHOT, "READ_MULTISHOT"),
];

const EINTR: i32 = 4;
const EAGAIN: i32 = 11;
const EBUSY: i32 = 16;
const ETIME: i32 = 62;

/// `user_data` of cancel requests, whose completions are discarded.
const CANCEL_TAG: u64 = u64::MAX;

/// What [`probe`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    /// `/proc/sys/kernel/osrelease`, if readable.
    pub kernel: Option<String>,
    /// The `features` field `io_uring_setup` returned.
    pub features: u32,
    /// Required operations the kernel supports, by name.
    pub supported_ops: Vec<&'static str>,
    /// Newer, optional operations the kernel supports.
    pub optional_ops: Vec<&'static str>,
}

/// Why io_uring cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// `io_uring_setup` failed: `ENOSYS` (no io_uring, or a seccomp filter), `EPERM` (`kernel.io_uring_disabled`,
    /// or a seccomp filter), `EINVAL` (a kernel older than 6.1 rejects the setup flags), or another error.
    Setup { errno: i32, reason: String },
    /// A required feature bit is missing.
    MissingFeature(&'static str),
    /// A required operation is missing.
    MissingOp(&'static str),
    /// Registering the probe failed.
    Probe { errno: i32 },
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unavailable::Setup { errno, reason } => {
                write!(f, "io_uring_setup failed (errno {errno}): {reason}")
            }
            Unavailable::MissingFeature(name) => write!(f, "kernel lacks {name}"),
            Unavailable::MissingOp(name) => write!(f, "kernel lacks IORING_OP_{name}"),
            Unavailable::Probe { errno } => {
                write!(f, "IORING_REGISTER_PROBE failed (errno {errno})")
            }
        }
    }
}

fn setup_reason(errno: i32) -> String {
    match errno {
        38 => "ENOSYS: the kernel has no io_uring, or a seccomp filter blocks it".into(),
        1 => "EPERM: io_uring is disabled (kernel.io_uring_disabled) or blocked by a seccomp filter".into(),
        22 => "EINVAL: the kernel rejects IORING_SETUP_SINGLE_ISSUER or IORING_SETUP_DEFER_TASKRUN, which need Linux 6.1".into(),
        12 => "ENOMEM: no memory for the rings".into(),
        24 | 23 => "EMFILE/ENFILE: too many open files".into(),
        _ => io::Error::from_raw_os_error(errno).to_string(),
    }
}

/// Whether this process can use io_uring with CrossDB's flags, features and operations. Creates and closes a small
/// ring.
pub fn probe() -> Result<ProbeReport, Unavailable> {
    let ring = Uring::with_flags(8, SETUP_FLAGS).map_err(|e| {
        let errno = e.raw_os_error().unwrap_or(0);
        Unavailable::Setup {
            errno,
            reason: setup_reason(errno),
        }
    })?;
    ring.check_requirements()
}

/// An owned io_uring instance. See the module docs.
pub struct Uring {
    fd: OwnedFd,
    ring: Mapped,
    sqes: Mapped,
    sq: SubmissionQueue,
    cq: CompletionQueue,
    features: u32,
    slots: Vec<Slot>,
    free: Vec<u32>,
    in_flight: usize,
}

/// A memory mapping of the ring fd, unmapped on drop.
struct Mapped {
    ptr: NonNull<u8>,
    len: usize,
}

impl Mapped {
    fn new(fd: RawFd, len: usize, offset: i64) -> io::Result<Mapped> {
        // SAFETY: a null address lets the kernel choose; `fd` is an io_uring fd, `offset` one of its documented
        // mmap offsets and `len` the size `io_uring_setup` reported for it (`man 2 io_uring_setup`).
        let ptr = unsafe {
            linux::mmap64(
                std::ptr::null_mut(),
                len,
                linux::PROT_READ | linux::PROT_WRITE,
                sys::MAP_SHARED | sys::MAP_POPULATE,
                fd,
                offset,
            )
        };
        if ptr as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        let ptr = NonNull::new(ptr.cast()).ok_or_else(|| io::Error::other("mmap returned null"))?;
        Ok(Mapped { ptr, len })
    }

    /// The address `offset` bytes into the mapping.
    fn at(&self, offset: u32) -> *mut u8 {
        assert!((offset as usize) < self.len, "ring offset out of range");
        // SAFETY: `offset` is inside the mapping (checked above), so the result stays in the same allocation.
        unsafe { self.ptr.as_ptr().add(offset as usize) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: `ptr`/`len` are exactly the mapping created in `Mapped::new`; the ring that owns it is being
        // dropped, after every in-flight operation completed (`Uring::drop`), so nothing refers to it any more.
        unsafe {
            linux::munmap(self.ptr.as_ptr().cast(), self.len);
        }
    }
}

/// The application's view of the submission ring: pointers into shared memory, plus the tail it has not yet
/// published.
struct SubmissionQueue {
    head: *const AtomicU32,
    tail: *const AtomicU32,
    mask: u32,
    entries: u32,
    sqes: *mut Sqe,
    local_tail: u32,
}

impl SubmissionQueue {
    /// # Safety
    ///
    /// `ring` must point to an SQ ring laid out as `off` describes, with `off.array` followed by `entries` `u32`s
    /// and `sqes` to `entries` SQEs, both live for as long as the queue is used.
    unsafe fn new(ring: *mut u8, off: &sys::SqringOffsets, sqes: *mut Sqe) -> SubmissionQueue {
        // SAFETY: the offsets come from the kernel for this mapping (caller's contract), and `ring_mask` and
        // `ring_entries` are `u32`s it initialised.
        unsafe {
            let entries = *ring.add(off.ring_entries as usize).cast::<u32>();
            let mask = *ring.add(off.ring_mask as usize).cast::<u32>();
            let array = ring.add(off.array as usize).cast::<u32>();
            // The indirection array maps ring position i to SQE i, once and for all.
            for i in 0..entries {
                array.add(i as usize).write(i);
            }
            let tail = ring.add(off.tail as usize).cast::<AtomicU32>();
            SubmissionQueue {
                head: ring.add(off.head as usize).cast::<AtomicU32>(),
                tail,
                mask,
                entries,
                sqes,
                local_tail: (*tail).load(Ordering::Relaxed),
            }
        }
    }

    fn head(&self) -> u32 {
        // SAFETY: `head` points to the kernel-written `u32` of a live mapping (constructor contract); it is only
        // read here, with Acquire so that the kernel's reads of consumed entries happen before we reuse them.
        unsafe { (*self.head).load(Ordering::Acquire) }
    }

    /// Free entries.
    fn space(&self) -> u32 {
        self.entries - self.local_tail.wrapping_sub(self.head())
    }

    /// Entries written but not yet consumed by the kernel.
    fn pending(&self) -> u32 {
        self.local_tail.wrapping_sub(self.head())
    }

    /// Writes one entry. The caller checked `space() > 0`.
    fn push(&mut self, sqe: Sqe) {
        debug_assert!(self.space() > 0);
        let index = (self.local_tail & self.mask) as usize;
        // SAFETY: `index <= mask < entries`, so the slot is inside the SQE array; it is free because
        // `local_tail - head < entries`, so the kernel is not reading it.
        unsafe { self.sqes.add(index).write(sqe) };
        self.local_tail = self.local_tail.wrapping_add(1);
    }

    /// Makes written entries visible to the kernel. Release: the SQE writes happen before the kernel sees the tail.
    fn publish(&self) {
        // SAFETY: `tail` points to the application-owned `u32` of a live mapping (constructor contract).
        unsafe { (*self.tail).store(self.local_tail, Ordering::Release) };
    }
}

/// The application's view of the completion ring.
struct CompletionQueue {
    head: *const AtomicU32,
    tail: *const AtomicU32,
    mask: u32,
    cqes: *const Cqe,
}

impl CompletionQueue {
    /// # Safety
    ///
    /// `ring` must point to a CQ ring laid out as `off` describes, live for as long as the queue is used.
    unsafe fn new(ring: *mut u8, off: &sys::CqringOffsets) -> CompletionQueue {
        // SAFETY: the offsets come from the kernel for this mapping (caller's contract).
        unsafe {
            CompletionQueue {
                head: ring.add(off.head as usize).cast::<AtomicU32>(),
                tail: ring.add(off.tail as usize).cast::<AtomicU32>(),
                mask: *ring.add(off.ring_mask as usize).cast::<u32>(),
                cqes: ring.add(off.cqes as usize).cast::<Cqe>(),
            }
        }
    }

    /// Takes every posted completion, oldest first. Acquire on the tail: the kernel's CQE writes happen before we
    /// read them; Release on the head: our reads finish before the kernel reuses the slots.
    fn drain(&self, out: &mut Vec<Cqe>) {
        // SAFETY: `head` and `tail` point into a live mapping (constructor contract); the application owns `head`.
        unsafe {
            let head = (*self.head).load(Ordering::Relaxed);
            let tail = (*self.tail).load(Ordering::Acquire);
            let mut i = head;
            while i != tail {
                out.push(self.cqes.add((i & self.mask) as usize).read());
                i = i.wrapping_add(1);
            }
            (*self.head).store(tail, Ordering::Release);
        }
    }
}

/// The file an operation targets: a descriptor, or an index into the ring's registered file table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Fd(RawFd),
    Fixed(u32),
}

/// An operation and everything it owns while in flight.
pub enum Op {
    Nop,
    /// Reads `buf.len()` bytes at `at`.
    Read {
        target: Target,
        buf: IoBuf,
        at: u64,
    },
    /// Writes all of `buf` at `at`.
    Write {
        target: Target,
        buf: IoBuf,
        at: u64,
    },
    /// Reads into a buffer registered at `index` with [`Uring::register_buffers`].
    ReadFixed {
        target: Target,
        buf: AlignedBuf,
        index: u16,
        at: u64,
    },
    WriteFixed {
        target: Target,
        buf: AlignedBuf,
        index: u16,
        at: u64,
    },
    /// `fdatasync` (`datasync: true`) or `fsync`.
    Fsync {
        target: Target,
        datasync: bool,
    },
    /// Accepts one connection on a listening socket; the result is [`Outcome::Accepted`].
    Accept {
        fd: RawFd,
    },
    /// Connects a stream socket.
    Connect {
        fd: RawFd,
        addr: Box<RawAddr>,
    },
    Send {
        fd: RawFd,
        buf: IoBuf,
    },
    Recv {
        fd: RawFd,
        buf: IoBuf,
    },
}

impl Op {
    pub fn connect(fd: RawFd, addr: SocketAddr) -> Op {
        Op::Connect {
            fd,
            addr: Box::new(RawAddr::from(addr)),
        }
    }

    /// The operation's buffer, if it has one, given back after completion.
    pub fn into_buf(self) -> Option<IoBuf> {
        match self {
            Op::Read { buf, .. } | Op::Write { buf, .. } => Some(buf),
            Op::Send { buf, .. } | Op::Recv { buf, .. } => Some(buf),
            Op::ReadFixed { buf, .. } | Op::WriteFixed { buf, .. } => Some(IoBuf::Aligned(buf)),
            _ => None,
        }
    }

    fn sqe(&mut self, user_data: u64) -> Sqe {
        fn target(sqe: &mut Sqe, t: Target) {
            match t {
                Target::Fd(fd) => sqe.fd = fd,
                Target::Fixed(index) => {
                    sqe.fd = index as i32;
                    sqe.flags |= sys::IOSQE_FIXED_FILE;
                }
            }
        }
        let mut sqe = Sqe {
            user_data,
            ..Sqe::default()
        };
        match self {
            Op::Nop => sqe.opcode = sys::IORING_OP_NOP,
            Op::Read { target: t, buf, at } => {
                sqe.opcode = sys::IORING_OP_READ;
                target(&mut sqe, *t);
                sqe.addr = buf.as_mut_ptr() as u64;
                sqe.len = len32(buf.len());
                sqe.off = *at;
            }
            Op::Write { target: t, buf, at } => {
                sqe.opcode = sys::IORING_OP_WRITE;
                target(&mut sqe, *t);
                sqe.addr = buf.as_ptr() as u64;
                sqe.len = len32(buf.len());
                sqe.off = *at;
            }
            Op::ReadFixed {
                target: t,
                buf,
                index,
                at,
            } => {
                sqe.opcode = sys::IORING_OP_READ_FIXED;
                target(&mut sqe, *t);
                sqe.addr = buf.as_mut_ptr() as u64;
                sqe.len = len32(buf.len());
                sqe.off = *at;
                sqe.buf_index = *index;
            }
            Op::WriteFixed {
                target: t,
                buf,
                index,
                at,
            } => {
                sqe.opcode = sys::IORING_OP_WRITE_FIXED;
                target(&mut sqe, *t);
                sqe.addr = buf.as_ptr() as u64;
                sqe.len = len32(buf.len());
                sqe.off = *at;
                sqe.buf_index = *index;
            }
            Op::Fsync {
                target: t,
                datasync,
            } => {
                sqe.opcode = sys::IORING_OP_FSYNC;
                target(&mut sqe, *t);
                if *datasync {
                    sqe.op_flags = sys::IORING_FSYNC_DATASYNC;
                }
            }
            Op::Accept { fd } => {
                sqe.opcode = sys::IORING_OP_ACCEPT;
                sqe.fd = *fd;
                sqe.op_flags = crate::net::os::SOCK_CLOEXEC as u32;
            }
            Op::Connect { fd, addr } => {
                // liburing's `io_uring_prep_connect` passes the address length in `off`.
                sqe.opcode = sys::IORING_OP_CONNECT;
                sqe.fd = *fd;
                sqe.addr = addr.as_ptr() as u64;
                sqe.off = u64::from(addr.len);
            }
            Op::Send { fd, buf } => {
                sqe.opcode = sys::IORING_OP_SEND;
                sqe.fd = *fd;
                sqe.addr = buf.as_ptr() as u64;
                sqe.len = len32(buf.len());
                sqe.op_flags = crate::net::os::MSG_NOSIGNAL as u32;
            }
            Op::Recv { fd, buf } => {
                sqe.opcode = sys::IORING_OP_RECV;
                sqe.fd = *fd;
                sqe.addr = buf.as_mut_ptr() as u64;
                sqe.len = len32(buf.len());
            }
        }
        sqe
    }
}

/// io_uring transfers are at most `u32::MAX` bytes; longer buffers are transferred partially (short count).
fn len32(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// Identifies an in-flight operation: slab index in the low 32 bits, its generation in the high 32.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Token(pub u64);

/// What a successful operation produced.
#[derive(Debug)]
pub enum Outcome {
    /// Bytes transferred (reads, writes, send, recv).
    Bytes(usize),
    /// The operation finished with no value (fsync, connect, nop).
    Done,
    /// A newly accepted connection.
    Accepted(Socket),
}

/// A finished operation, with its resources handed back.
pub struct Completion {
    pub token: Token,
    pub result: io::Result<Outcome>,
    pub op: Op,
    pub keep: Option<Box<dyn Any>>,
}

struct InFlight {
    op: Op,
    keep: Option<Box<dyn Any>>,
}

struct Slot {
    generation: u32,
    entry: Option<InFlight>,
}

/// Why [`Uring::push`] did not queue an operation.
pub enum PushError {
    /// The submission ring is full even after submitting; the op is given back.
    Full(Op, Option<Box<dyn Any>>),
}

impl Uring {
    /// A ring with `entries` submission slots (rounded up to a power of two by the kernel) and CrossDB's flags,
    /// checked against [`REQUIRED_FEATURES`] and [`REQUIRED_OPS`].
    pub fn new(entries: u32) -> Result<Uring, Unavailable> {
        let ring = Uring::with_flags(entries, SETUP_FLAGS).map_err(|e| {
            let errno = e.raw_os_error().unwrap_or(0);
            Unavailable::Setup {
                errno,
                reason: setup_reason(errno),
            }
        })?;
        ring.check_requirements()?;
        Ok(ring)
    }

    fn with_flags(entries: u32, flags: u32) -> io::Result<Uring> {
        let mut params = sys::Params {
            flags,
            ..sys::Params::default()
        };
        // SAFETY: `params` is a valid, writable `struct io_uring_params` that outlives the call.
        let ret = unsafe {
            sys::syscall(
                sys::SYS_IO_URING_SETUP,
                entries as c_uint,
                &mut params as *mut sys::Params,
            )
        };
        if ret < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `io_uring_setup` just returned this descriptor; nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(ret as c_int) };
        if params.features & sys::IORING_FEAT_SINGLE_MMAP == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "kernel lacks IORING_FEAT_SINGLE_MMAP",
            ));
        }
        let sq_len = params.sq_off.array as usize + params.sq_entries as usize * 4;
        let cq_len =
            params.cq_off.cqes as usize + params.cq_entries as usize * std::mem::size_of::<Cqe>();
        let ring = Mapped::new(fd.as_raw_fd(), sq_len.max(cq_len), sys::IORING_OFF_SQ_RING)?;
        let sqes = Mapped::new(
            fd.as_raw_fd(),
            params.sq_entries as usize * std::mem::size_of::<Sqe>(),
            sys::IORING_OFF_SQES,
        )?;
        // SAFETY: with `IORING_FEAT_SINGLE_MMAP` the SQ and CQ rings share the mapping at `IORING_OFF_SQ_RING`,
        // laid out as `params.sq_off`/`params.cq_off` say, and `sqes` maps `sq_entries` SQEs. Both mappings are
        // owned by the returned `Uring` and outlive the queues.
        let (sq, cq) = unsafe {
            (
                SubmissionQueue::new(ring.at(0), &params.sq_off, sqes.ptr.as_ptr().cast()),
                CompletionQueue::new(ring.at(0), &params.cq_off),
            )
        };
        Ok(Uring {
            fd,
            ring,
            sqes,
            sq,
            cq,
            features: params.features,
            slots: Vec::new(),
            free: Vec::new(),
            in_flight: 0,
        })
    }

    fn check_requirements(&self) -> Result<ProbeReport, Unavailable> {
        for (bit, name) in REQUIRED_FEATURES {
            if self.features & bit == 0 {
                return Err(Unavailable::MissingFeature(name));
            }
        }
        // SAFETY: `Probe` is plain data (integers only), so all-zero bytes are a valid value.
        let mut probe: Box<sys::Probe> = Box::new(unsafe { std::mem::zeroed() });
        // SAFETY: `probe` is writable and has room for 256 `io_uring_probe_op`s, the count passed.
        let ret = unsafe {
            sys::syscall(
                sys::SYS_IO_URING_REGISTER,
                self.fd.as_raw_fd(),
                sys::IORING_REGISTER_PROBE,
                &mut *probe as *mut sys::Probe,
                256 as c_uint,
            )
        };
        if ret < 0 {
            return Err(Unavailable::Probe {
                errno: io::Error::last_os_error().raw_os_error().unwrap_or(0),
            });
        }
        let supported = |op: u8| {
            op <= probe.last_op
                && (op as usize) < probe.ops_len as usize
                && probe.ops[op as usize].flags & sys::IO_URING_OP_SUPPORTED != 0
        };
        let mut supported_ops = Vec::new();
        for (op, name) in REQUIRED_OPS {
            if !supported(op) {
                return Err(Unavailable::MissingOp(name));
            }
            supported_ops.push(name);
        }
        let optional_ops = PROBED_OPS
            .iter()
            .filter(|(op, _)| supported(*op))
            .map(|(_, name)| *name)
            .collect();
        Ok(ProbeReport {
            kernel: std::fs::read_to_string("/proc/sys/kernel/osrelease")
                .ok()
                .map(|s| s.trim().to_string()),
            features: self.features,
            supported_ops,
            optional_ops,
        })
    }

    pub fn features(&self) -> u32 {
        self.features
    }

    /// Operations submitted (or queued) whose completion has not been taken yet.
    pub fn in_flight(&self) -> usize {
        self.in_flight
    }

    /// Free submission slots.
    pub fn space(&self) -> u32 {
        self.sq.space()
    }

    fn insert(&mut self, entry: InFlight) -> u64 {
        let index = match self.free.pop() {
            Some(i) => i,
            None => {
                self.slots.push(Slot {
                    generation: 0,
                    entry: None,
                });
                (self.slots.len() - 1) as u32
            }
        };
        let slot = &mut self.slots[index as usize];
        slot.generation = slot.generation.wrapping_add(1);
        slot.entry = Some(entry);
        self.in_flight += 1;
        (u64::from(slot.generation) << 32) | u64::from(index)
    }

    fn take(&mut self, user_data: u64) -> Option<InFlight> {
        let index = (user_data & 0xFFFF_FFFF) as usize;
        let generation = (user_data >> 32) as u32;
        let slot = self.slots.get_mut(index)?;
        if slot.generation != generation {
            return None;
        }
        let entry = slot.entry.take()?;
        self.free.push(index as u32);
        self.in_flight -= 1;
        Some(entry)
    }

    /// Makes room for `n` entries, submitting what is queued if needed.
    fn reserve(&mut self, n: u32) -> io::Result<bool> {
        if self.sq.space() >= n {
            return Ok(true);
        }
        self.enter(0, None)?;
        Ok(self.sq.space() >= n)
    }

    /// Queues `op`. It is sent to the kernel by the next [`Uring::submit`] or [`Uring::wait`].
    pub fn push(&mut self, op: Op, keep: Option<Box<dyn Any>>) -> Result<Token, PushError> {
        match self.reserve(1) {
            Ok(true) => {}
            _ => return Err(PushError::Full(op, keep)),
        }
        let user_data = self.insert(InFlight { op, keep });
        let sqe = self.sqe_for(user_data, 0);
        self.sq.push(sqe);
        Ok(Token(user_data))
    }

    /// Queues `first` and `second` as a link (`IOSQE_IO_LINK`): the kernel starts `second` only after `first`
    /// succeeded in full; otherwise `second` completes with `ECANCELED`. Used for write-then-flush.
    pub fn push_linked(
        &mut self,
        first: (Op, Option<Box<dyn Any>>),
        second: (Op, Option<Box<dyn Any>>),
    ) -> Result<(Token, Token), PushError> {
        match self.reserve(2) {
            Ok(true) => {}
            _ => return Err(PushError::Full(first.0, first.1)),
        }
        let a = self.insert(InFlight {
            op: first.0,
            keep: first.1,
        });
        let b = self.insert(InFlight {
            op: second.0,
            keep: second.1,
        });
        let sqe_a = self.sqe_for(a, sys::IOSQE_IO_LINK);
        let sqe_b = self.sqe_for(b, 0);
        self.sq.push(sqe_a);
        self.sq.push(sqe_b);
        Ok((Token(a), Token(b)))
    }

    fn sqe_for(&mut self, user_data: u64, extra_flags: u8) -> Sqe {
        let index = (user_data & 0xFFFF_FFFF) as usize;
        let entry = self.slots[index]
            .entry
            .as_mut()
            .expect("slot was just filled");
        let mut sqe = entry.op.sqe(user_data);
        sqe.flags |= extra_flags;
        sqe
    }

    /// Asks the kernel to cancel `token`'s operation. Its completion still arrives (usually with `ECANCELED`), and
    /// its buffer stays owned by the ring until then. A token that already completed is ignored.
    pub fn cancel(&mut self, token: Token) -> io::Result<()> {
        let index = (token.0 & 0xFFFF_FFFF) as usize;
        let live = self
            .slots
            .get(index)
            .is_some_and(|s| s.generation == (token.0 >> 32) as u32 && s.entry.is_some());
        if !live {
            return Ok(());
        }
        self.push_cancel(token.0, 0)
    }

    fn push_cancel(&mut self, target: u64, flags: u32) -> io::Result<()> {
        if !self.reserve(1)? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "submission ring full",
            ));
        }
        self.sq.push(Sqe {
            opcode: sys::IORING_OP_ASYNC_CANCEL,
            addr: target,
            op_flags: flags,
            user_data: CANCEL_TAG,
            ..Sqe::default()
        });
        Ok(())
    }

    /// Submits queued entries without waiting.
    pub fn submit(&mut self) -> io::Result<()> {
        self.enter(0, None)
    }

    /// Submits queued entries and waits until at least one completion is available or `timeout` passes (`None`:
    /// no limit). Returns early on a signal. Completions are then taken with [`Uring::completions`].
    pub fn wait(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.enter(1, timeout)
    }

    fn enter(&mut self, min_complete: u32, timeout: Option<Duration>) -> io::Result<()> {
        self.sq.publish();
        let to_submit = self.sq.pending();
        let ts = timeout.map(|t| sys::KernelTimespec {
            tv_sec: t.as_secs().min(i64::MAX as u64) as i64,
            tv_nsec: i64::from(t.subsec_nanos()),
        });
        let arg = sys::GeteventsArg {
            sigmask: 0,
            sigmask_sz: 8,
            pad: 0,
            ts: ts
                .as_ref()
                .map_or(0, |t| t as *const sys::KernelTimespec as u64),
        };
        // SAFETY: `arg` (and the timespec it points to, if any) live for the duration of the call; its size is
        // passed with `IORING_ENTER_EXT_ARG`, which `check_requirements` confirmed the kernel supports.
        let ret = unsafe {
            sys::syscall(
                sys::SYS_IO_URING_ENTER,
                self.fd.as_raw_fd(),
                to_submit as c_uint,
                min_complete as c_uint,
                sys::IORING_ENTER_GETEVENTS | sys::IORING_ENTER_EXT_ARG,
                &arg as *const sys::GeteventsArg as *const c_void,
                std::mem::size_of::<sys::GeteventsArg>(),
            )
        };
        if ret < 0 {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(EINTR) | Some(ETIME) | Some(EAGAIN) | Some(EBUSY) => Ok(()),
                _ => Err(error),
            };
        }
        Ok(())
    }

    /// Takes every available completion, appending them to `out`.
    pub fn completions(&mut self, out: &mut Vec<Completion>) {
        let mut cqes = Vec::new();
        self.cq.drain(&mut cqes);
        for cqe in cqes {
            if cqe.user_data == CANCEL_TAG {
                continue;
            }
            let Some(entry) = self.take(cqe.user_data) else {
                continue;
            };
            let result = if cqe.res < 0 {
                Err(io::Error::from_raw_os_error(-cqe.res))
            } else {
                Ok(match entry.op {
                    Op::Accept { .. } => {
                        // SAFETY: a successful accept completion's `res` is a new descriptor that nothing else owns.
                        let inner = unsafe { crate::net::os::Socket::from_raw(cqe.res) };
                        Outcome::Accepted(Socket { inner })
                    }
                    Op::Fsync { .. } | Op::Connect { .. } | Op::Nop => Outcome::Done,
                    _ => Outcome::Bytes(cqe.res as usize),
                })
            };
            out.push(Completion {
                token: Token(cqe.user_data),
                result,
                op: entry.op,
                keep: entry.keep,
            });
        }
    }

    fn register(&self, opcode: c_uint, arg: *const c_void, nr: c_uint) -> io::Result<c_long> {
        // SAFETY: each caller passes an `arg` that matches `opcode` (`man 2 io_uring_register`) and stays live for
        // the call.
        let ret = unsafe {
            sys::syscall(
                sys::SYS_IO_URING_REGISTER,
                self.fd.as_raw_fd(),
                opcode,
                arg,
                nr,
            )
        };
        if ret < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(ret)
        }
    }

    /// Registers `buffers` as fixed buffers 0..n for [`Op::ReadFixed`] and [`Op::WriteFixed`]. The kernel pins the
    /// pages and checks, for every fixed operation, that its address range lies inside the registered buffer of
    /// that index (`-EFAULT` otherwise), so a fixed op can only touch the memory of the buffer it owns. The caller
    /// keeps the registered buffers alive (CrossDB's pool owns them) until [`Uring::unregister_buffers`] or drop.
    pub fn register_buffers(&mut self, buffers: &[&[u8]]) -> io::Result<()> {
        let iovecs: Vec<sys::Iovec> = buffers
            .iter()
            .map(|b| sys::Iovec {
                base: b.as_ptr().cast_mut().cast(),
                len: b.len(),
            })
            .collect();
        self.register(
            sys::IORING_REGISTER_BUFFERS,
            iovecs.as_ptr().cast(),
            iovecs.len() as c_uint,
        )
        .map(|_| ())
    }

    pub fn unregister_buffers(&mut self) -> io::Result<()> {
        self.register(sys::IORING_UNREGISTER_BUFFERS, std::ptr::null(), 0)
            .map(|_| ())
    }

    /// Creates an empty (sparse) registered file table of `count` slots.
    pub fn register_files_sparse(&mut self, count: u32) -> io::Result<()> {
        let reg = sys::RsrcRegister {
            nr: count,
            flags: sys::IORING_RSRC_REGISTER_SPARSE,
            ..sys::RsrcRegister::default()
        };
        self.register(
            sys::IORING_REGISTER_FILES2,
            (&reg as *const sys::RsrcRegister).cast(),
            std::mem::size_of::<sys::RsrcRegister>() as c_uint,
        )
        .map(|_| ())
    }

    /// Puts `fd` into registered slot `slot` (`None` empties it). The kernel takes its own reference to the file,
    /// so operations already submitted keep working if the descriptor is closed later.
    pub fn update_file(&mut self, slot: u32, fd: Option<RawFd>) -> io::Result<()> {
        let fds: [i32; 1] = [fd.unwrap_or(-1)];
        let update = sys::RsrcUpdate2 {
            offset: slot,
            data: fds.as_ptr() as u64,
            nr: 1,
            ..sys::RsrcUpdate2::default()
        };
        self.register(
            sys::IORING_REGISTER_FILES_UPDATE2,
            (&update as *const sys::RsrcUpdate2).cast(),
            std::mem::size_of::<sys::RsrcUpdate2>() as c_uint,
        )
        .map(|_| ())
    }
}

impl Drop for Uring {
    fn drop(&mut self) {
        // Cancel everything, then wait for every completion, so no buffer is released while the kernel may still
        // write into it. Each round re-sends the cancel in case new work started (a cancelled link's successor).
        let mut done = Vec::new();
        while self.in_flight > 0 {
            let _ = self.push_cancel(0, sys::IORING_ASYNC_CANCEL_ANY);
            if self.wait(Some(Duration::from_millis(100))).is_err() {
                // The ring itself is broken; nothing can complete any more. Leak the in-flight ops (and their
                // buffers) rather than free memory the kernel might still own.
                for slot in &mut self.slots {
                    if let Some(entry) = slot.entry.take() {
                        std::mem::forget(entry);
                    }
                }
                break;
            }
            self.completions(&mut done);
            done.clear();
        }
        // `ring` and `sqes` are unmapped by their own `Drop`, then `fd` is closed.
        let _ = (&self.ring, &self.sqes);
    }
}

/// An `eventfd`: other threads [`EventFd::notify`] it to wake a ring waiting in `io_uring_enter`, where the owner
/// keeps an [`Op::Read`] of 8 bytes armed on it.
pub struct EventFd {
    fd: OwnedFd,
}

impl EventFd {
    pub fn new() -> io::Result<EventFd> {
        // SAFETY: `eventfd` takes no pointers; `EFD_CLOEXEC` equals `O_CLOEXEC`.
        let fd = unsafe { sys::eventfd(0, crate::net::os::SOCK_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(EventFd {
            // SAFETY: `eventfd` just returned this descriptor; nothing else owns it.
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    pub fn raw(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Adds 1 to the counter, which makes a pending read complete.
    pub fn notify(&self) -> io::Result<()> {
        let one = 1u64.to_ne_bytes();
        loop {
            // SAFETY: `one` is 8 readable bytes, the size an eventfd write requires.
            let n = unsafe { sys::write(self.raw(), one.as_ptr().cast(), 8) };
            if n == 8 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(EINTR) => continue,
                // The counter is at its maximum: a wake-up is already pending.
                Some(EAGAIN) => return Ok(()),
                _ => return Err(error),
            }
        }
    }

    /// Reads and resets the counter, blocking while it is 0.
    pub fn read_blocking(&self) -> io::Result<u64> {
        let mut value = [0u8; 8];
        // SAFETY: `value` is 8 writable bytes, the size an eventfd read requires.
        let n = unsafe { sys::read(self.raw(), value.as_mut_ptr().cast(), 8) };
        if n != 8 {
            return Err(io::Error::last_os_error());
        }
        Ok(u64::from_ne_bytes(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake SQ/CQ ring in heap memory, laid out like the kernel's, to run the queue logic under Miri. The test
    /// plays the kernel's part: it consumes SQEs by advancing the SQ head and posts CQEs by advancing the CQ tail.
    #[test]
    fn queues_follow_the_ring_protocol_on_fake_memory() {
        const ENTRIES: u32 = 4;
        // Layout: [sq head, sq tail, mask, entries, array x4] then [cq head, cq tail, mask, entries, cqes x8].
        let mut ring = vec![0u64; 64];
        let base = ring.as_mut_ptr().cast::<u8>();
        let sq_off = sys::SqringOffsets {
            head: 0,
            tail: 4,
            ring_mask: 8,
            ring_entries: 12,
            array: 16,
            ..Default::default()
        };
        let cq_off = sys::CqringOffsets {
            head: 64,
            tail: 68,
            ring_mask: 72,
            ring_entries: 76,
            cqes: 80,
            ..Default::default()
        };
        let mut sqes = vec![Sqe::default(); ENTRIES as usize];
        // SAFETY: the fake memory is live for the whole test, its fields are 4-byte aligned, and the offsets fit.
        let (mut sq, cq) = unsafe {
            base.add(8).cast::<u32>().write(ENTRIES - 1);
            base.add(12).cast::<u32>().write(ENTRIES);
            base.add(72).cast::<u32>().write(7);
            base.add(76).cast::<u32>().write(8);
            (
                SubmissionQueue::new(base, &sq_off, sqes.as_mut_ptr()),
                CompletionQueue::new(base, &cq_off),
            )
        };
        assert_eq!(sq.space(), 4);
        for i in 0..4 {
            sq.push(Sqe {
                user_data: i,
                ..Sqe::default()
            });
        }
        assert_eq!(sq.space(), 0);
        assert_eq!(sq.pending(), 4);
        sq.publish();
        // SAFETY: reading the fake ring's fields, which are live and aligned.
        unsafe {
            assert_eq!(*base.add(4).cast::<u32>(), 4, "tail published");
            assert_eq!(*base.add(16 + 4 * 3).cast::<u32>(), 3, "identity array");
            // The "kernel" consumes two entries.
            (*base.cast::<AtomicU32>()).store(2, Ordering::Release);
        }
        assert_eq!(sq.space(), 2);
        assert_eq!(sq.pending(), 2);
        sq.push(Sqe {
            user_data: 9,
            ..Sqe::default()
        });
        assert_eq!(sqes[0].user_data, 9, "position 4 wraps to slot 0");
        // The "kernel" posts two completions.
        // SAFETY: as above; CQE slots 0 and 1 are inside the fake ring.
        unsafe {
            let cqes = base.add(80).cast::<Cqe>();
            cqes.write(Cqe {
                user_data: 1,
                res: 10,
                flags: 0,
            });
            cqes.add(1).write(Cqe {
                user_data: 2,
                res: -5,
                flags: 0,
            });
            (*base.add(68).cast::<AtomicU32>()).store(2, Ordering::Release);
        }
        let mut out = Vec::new();
        cq.drain(&mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].res, -5);
        // SAFETY: as above.
        assert_eq!(unsafe { *base.add(64).cast::<u32>() }, 2, "head advanced");
        cq.drain(&mut out);
        assert_eq!(out.len(), 2, "nothing new");
        drop(ring);
    }

    #[test]
    fn ops_encode_their_sqes() {
        let mut read = Op::Read {
            target: Target::Fixed(3),
            buf: IoBuf::Vec(vec![0; 4096]),
            at: 8192,
        };
        let sqe = read.sqe(77);
        assert_eq!(sqe.opcode, sys::IORING_OP_READ);
        assert_eq!(sqe.fd, 3);
        assert_eq!(sqe.flags, sys::IOSQE_FIXED_FILE);
        assert_eq!((sqe.len, sqe.off, sqe.user_data), (4096, 8192, 77));
        let mut sync = Op::Fsync {
            target: Target::Fd(5),
            datasync: true,
        };
        let sqe = sync.sqe(1);
        assert_eq!(
            (sqe.opcode, sqe.fd, sqe.op_flags),
            (sys::IORING_OP_FSYNC, 5, 1)
        );
        let mut connect = Op::connect(6, "127.0.0.1:80".parse().unwrap());
        let sqe = connect.sqe(2);
        assert_eq!((sqe.opcode, sqe.off), (sys::IORING_OP_CONNECT, 16));
        assert!(matches!(
            Op::Recv {
                fd: 1,
                buf: IoBuf::Vec(vec![1])
            }
            .into_buf(),
            Some(IoBuf::Vec(_))
        ));
        assert!(Op::Nop.into_buf().is_none());
    }
}
