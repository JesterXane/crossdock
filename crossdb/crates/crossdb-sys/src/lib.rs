//! CrossDB platform: std-only OS bindings (DB 2, JAM-729). Layer: platform.
//!
//! Hand-written declarations of the OS calls the engine needs, behind safe types. The raw declarations stay private
//! to this crate (`linux` and `windows` modules); everything public is safe to call.
//!
//! - [`DirectFile`] and [`OpenOptions`]: positional I/O, optional direct I/O and write-through, flushes,
//!   preallocation, the file system's type and network signals, and direct-I/O alignment.
//! - [`sync_dir`]: makes directory entries durable.
//! - [`AlignedBuf`]: heap buffers aligned for direct I/O.
//! - [`Mapping`]: anonymous memory straight from the OS; [`SharedFileMapping`] (DB 6): a file shared between
//!   processes, seen as atomic words.
//! - [`random_bytes`]: the OS's cryptographic random source.
//! - [`fault`]: the [`FileIo`] trait, the fault-injecting [`fault::FaultyFile`], and (with the `fault-injection`
//!   feature) a hook in the real calls.
//! - [`events`]: typed events and sinks (rule 8).
//!
//! Added by DB 3 (JAM-730) for the async runtime:
//!
//! - [`IoBuf`]: owned buffers for completion-based I/O.
//! - [`uring`] (Linux): io_uring from raw system calls, with a feature probe and an [`uring::EventFd`] wake-up.
//! - [`iocp`] (Windows): I/O completion ports, with a [`iocp::Notifier`] wake-up.
//! - [`net`]: TCP sockets (glibc on Linux, Winsock on Windows).
//! - [`thread`]: pinning a thread to a CPU.
//!
//! Added by DB 9 (JAM-736) for the benchmark harness:
//!
//! - [`clock`]: the CPU's own counter (x86_64 `RDTSC`, aarch64 `CNTVCT_EL0`) and whether it is invariant.
//! - [`machine`]: memory, cores, OS build and CPU times, and raising the process's priority.
//!
//! Added by ARCH 59 (JAM-727) for the process runner:
//!
//! - [`isolation`] (Linux): starting a process in new namespaces through `clone3`, waiting on its pidfd, and the
//!   mount, user-ID, capability, seccomp and signal calls of its init stage.
//!
//! Added by DB 17a (JAM-953) for the data-directory lock:
//!
//! - [`lock`]: process-exclusive file locks (Linux open file description locks, Windows `LockFileEx`) and the host
//!   name.
//!
//! Supported targets: x86_64 and aarch64 Linux with glibc or musl, and x86_64 Windows. Anything else fails to compile.
//! musl was added by ARCH 59 (JAM-727) for static binaries: its `off_t` is always 64 bits, so where glibc has a
//! `*64` large-file name, musl's plain name is the same call (`linux.rs` links it with `link_name`).
//!
//! **Flushes are never retried.** On Linux, after `fsync` or `fdatasync` reports an error the kernel may already have
//! dropped the dirty pages, so a retry can "succeed" with the data lost (`fsync(2)`; the PostgreSQL "fsyncgate"
//! analysis at <https://wiki.postgresql.org/wiki/Fsync_Errors>). Callers treat a flush error as final; `crossdb-io`
//! decides whether that aborts the process or poisons the instance.

#[cfg(not(any(
    all(
        target_os = "linux",
        any(target_env = "gnu", target_env = "musl"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, target_arch = "x86_64"),
)))]
compile_error!(
    "crossdb-sys supports x86_64 and aarch64 Linux (glibc or musl) and x86_64 Windows only (DB 2, JAM-729; musl: JAM-727)"
);

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as os;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as os;

pub mod aligned;
pub mod clock;
pub mod diag;
pub mod events;
pub mod fault;
mod file;
pub mod fs;
pub mod iobuf;
#[cfg(windows)]
pub mod iocp;
#[cfg(target_os = "linux")]
pub mod isolation;
pub mod lock;
pub mod machine;
mod mapping;
pub mod net;
pub mod signal;
pub mod stop;
pub mod thread;
#[cfg(target_os = "linux")]
pub mod uring;

pub use aligned::{AlignError, AlignedBuf};
pub use fault::FileIo;
pub use file::{AlignmentHint, Create, DirectFile, OpenOptions, WindowsIo, random_bytes, sync_dir};
pub use iobuf::IoBuf;
#[cfg(target_os = "linux")]
pub use mapping::{Advice, ReadOnlyMapping};
pub use mapping::{Mapping, SharedFileMapping};
