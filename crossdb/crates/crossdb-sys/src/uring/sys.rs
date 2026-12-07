//! Raw io_uring declarations: the structs and constants of the kernel UAPI header `include/uapi/linux/io_uring.h`,
//! and the three system calls, reached through glibc's `syscall` because glibc has no wrappers for them.
//!
//! Layouts and values were taken from the header shipped with Ubuntu 24.04's `linux-libc-dev` 6.8 and are checked
//! by the layout tests below. The system call numbers are 425, 426 and 427 on both x86_64
//! (`arch/x86/entry/syscalls/syscall_64.tbl`, `asm/unistd_64.h`) and aarch64 (`include/uapi/asm-generic/unistd.h`).

use std::ffi::{c_int, c_long, c_uint, c_void};

pub const SYS_IO_URING_SETUP: c_long = 425;
pub const SYS_IO_URING_ENTER: c_long = 426;
pub const SYS_IO_URING_REGISTER: c_long = 427;

// ---- setup flags (`IORING_SETUP_*`) ----
pub const IORING_SETUP_CLAMP: u32 = 1 << 4;
pub const IORING_SETUP_SINGLE_ISSUER: u32 = 1 << 12;
pub const IORING_SETUP_DEFER_TASKRUN: u32 = 1 << 13;

// ---- features (`IORING_FEAT_*`) ----
pub const IORING_FEAT_SINGLE_MMAP: u32 = 1 << 0;
pub const IORING_FEAT_NODROP: u32 = 1 << 1;
pub const IORING_FEAT_SUBMIT_STABLE: u32 = 1 << 2;
pub const IORING_FEAT_EXT_ARG: u32 = 1 << 8;

// ---- SQE flags (`IOSQE_*`) ----
pub const IOSQE_FIXED_FILE: u8 = 1 << 0;
pub const IOSQE_IO_LINK: u8 = 1 << 2;

// ---- opcodes (`enum io_uring_op`) ----
pub const IORING_OP_NOP: u8 = 0;
pub const IORING_OP_FSYNC: u8 = 3;
pub const IORING_OP_READ_FIXED: u8 = 4;
pub const IORING_OP_WRITE_FIXED: u8 = 5;
pub const IORING_OP_ACCEPT: u8 = 13;
pub const IORING_OP_ASYNC_CANCEL: u8 = 14;
pub const IORING_OP_CONNECT: u8 = 16;
pub const IORING_OP_READ: u8 = 22;
pub const IORING_OP_WRITE: u8 = 23;
pub const IORING_OP_SEND: u8 = 26;
pub const IORING_OP_RECV: u8 = 27;
pub const IORING_OP_MSG_RING: u8 = 40;
pub const IORING_OP_SEND_ZC: u8 = 47;
pub const IORING_OP_READ_MULTISHOT: u8 = 49;

pub const IORING_FSYNC_DATASYNC: u32 = 1 << 0;
pub const IORING_ASYNC_CANCEL_ANY: u32 = 1 << 2;

// ---- io_uring_enter flags ----
pub const IORING_ENTER_GETEVENTS: c_uint = 1 << 0;
pub const IORING_ENTER_EXT_ARG: c_uint = 1 << 3;

// ---- io_uring_register opcodes ----
pub const IORING_REGISTER_BUFFERS: c_uint = 0;
pub const IORING_UNREGISTER_BUFFERS: c_uint = 1;
pub const IORING_REGISTER_PROBE: c_uint = 8;
pub const IORING_REGISTER_FILES2: c_uint = 13;
pub const IORING_REGISTER_FILES_UPDATE2: c_uint = 14;
pub const IORING_RSRC_REGISTER_SPARSE: u32 = 1 << 0;

pub const IO_URING_OP_SUPPORTED: u16 = 1 << 0;

// ---- mmap offsets ----
pub const IORING_OFF_SQ_RING: i64 = 0;
pub const IORING_OFF_SQES: i64 = 0x1000_0000;

pub const MAP_SHARED: c_int = 0x01;
pub const MAP_POPULATE: c_int = 0x8000;

/// `struct io_sqring_offsets`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct SqringOffsets {
    pub head: u32,
    pub tail: u32,
    pub ring_mask: u32,
    pub ring_entries: u32,
    pub flags: u32,
    pub dropped: u32,
    pub array: u32,
    pub resv1: u32,
    pub user_addr: u64,
}

/// `struct io_cqring_offsets`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct CqringOffsets {
    pub head: u32,
    pub tail: u32,
    pub ring_mask: u32,
    pub ring_entries: u32,
    pub overflow: u32,
    pub cqes: u32,
    pub flags: u32,
    pub resv1: u32,
    pub user_addr: u64,
}

/// `struct io_uring_params`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Params {
    pub sq_entries: u32,
    pub cq_entries: u32,
    pub flags: u32,
    pub sq_thread_cpu: u32,
    pub sq_thread_idle: u32,
    pub features: u32,
    pub wq_fd: u32,
    pub resv: [u32; 3],
    pub sq_off: SqringOffsets,
    pub cq_off: CqringOffsets,
}

/// `struct io_uring_sqe` (64 bytes), with each union reduced to the member this crate uses:
/// `off` (also `addr2`), `addr`, `op_flags` (`rw_flags`, `fsync_flags`, `msg_flags`, `accept_flags`,
/// `cancel_flags`, ...), `buf_index`, `file_index` (also `splice_fd_in`), `addr3`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Sqe {
    pub opcode: u8,
    pub flags: u8,
    pub ioprio: u16,
    pub fd: i32,
    pub off: u64,
    pub addr: u64,
    pub len: u32,
    pub op_flags: u32,
    pub user_data: u64,
    pub buf_index: u16,
    pub personality: u16,
    pub file_index: u32,
    pub addr3: u64,
    pub pad2: u64,
}

/// `struct io_uring_cqe` (16 bytes; this crate never sets `IORING_SETUP_CQE32`).
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Cqe {
    pub user_data: u64,
    pub res: i32,
    pub flags: u32,
}

/// `struct __kernel_timespec`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct KernelTimespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

/// `struct io_uring_getevents_arg`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct GeteventsArg {
    pub sigmask: u64,
    pub sigmask_sz: u32,
    pub pad: u32,
    pub ts: u64,
}

/// `struct io_uring_probe_op`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct ProbeOp {
    pub op: u8,
    pub resv: u8,
    pub flags: u16,
    pub resv2: u32,
}

/// `struct io_uring_probe` followed by room for 256 `io_uring_probe_op`s (an opcode is a `u8`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Probe {
    pub last_op: u8,
    pub ops_len: u8,
    pub resv: u16,
    pub resv2: [u32; 3],
    pub ops: [ProbeOp; 256],
}

/// `struct io_uring_rsrc_register`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct RsrcRegister {
    pub nr: u32,
    pub flags: u32,
    pub resv2: u64,
    pub data: u64,
    pub tags: u64,
}

/// `struct io_uring_rsrc_update2`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct RsrcUpdate2 {
    pub offset: u32,
    pub resv: u32,
    pub data: u64,
    pub tags: u64,
    pub nr: u32,
    pub resv2: u32,
}

/// `struct iovec`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Iovec {
    pub base: *mut c_void,
    pub len: usize,
}

// SAFETY: these match the glibc prototypes `long syscall(long number, ...)` (`man 2 syscall`),
// `int eventfd(unsigned int initval, int flags)` (`man 2 eventfd`), and `ssize_t read/write(int, void *, size_t)` on
// LP64 Linux. The io_uring calls are passed to `syscall` with the argument types of `man 2 io_uring_setup`,
// `io_uring_enter` and `io_uring_register`.
unsafe extern "C" {
    pub fn syscall(number: c_long, ...) -> c_long;
    pub fn eventfd(initval: c_uint, flags: c_int) -> c_int;
    pub fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    pub fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn layouts_match_the_uapi_header() {
        assert_eq!(size_of::<Sqe>(), 64);
        assert_eq!(offset_of!(Sqe, fd), 4);
        assert_eq!(offset_of!(Sqe, off), 8);
        assert_eq!(offset_of!(Sqe, addr), 16);
        assert_eq!(offset_of!(Sqe, len), 24);
        assert_eq!(offset_of!(Sqe, op_flags), 28);
        assert_eq!(offset_of!(Sqe, user_data), 32);
        assert_eq!(offset_of!(Sqe, buf_index), 40);
        assert_eq!(offset_of!(Sqe, personality), 42);
        assert_eq!(offset_of!(Sqe, file_index), 44);
        assert_eq!(offset_of!(Sqe, addr3), 48);
        assert_eq!(size_of::<Cqe>(), 16);
        assert_eq!(size_of::<SqringOffsets>(), 40);
        assert_eq!(size_of::<CqringOffsets>(), 40);
        assert_eq!(size_of::<Params>(), 120);
        assert_eq!(offset_of!(Params, sq_off), 40);
        assert_eq!(offset_of!(Params, cq_off), 80);
        assert_eq!(size_of::<GeteventsArg>(), 24);
        assert_eq!(size_of::<KernelTimespec>(), 16);
        assert_eq!(size_of::<ProbeOp>(), 8);
        assert_eq!(offset_of!(Probe, ops), 16);
        assert_eq!(size_of::<RsrcRegister>(), 32);
        assert_eq!(size_of::<RsrcUpdate2>(), 32);
        assert_eq!(size_of::<Iovec>(), 16);
    }
}
