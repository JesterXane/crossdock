//! Reactors: what a [`crate::RealRuntime`] core uses to run I/O. Each core owns one.
//!
//! - `uring` (Linux): io_uring, with a registered buffer pool, a sparse registered file table, linked
//!   write-then-flush and an eventfd for wake-ups.
//! - `iocp` (Windows): an I/O completion port; flushes run on the port's helper thread.
//! - `fallback` (any OS): blocking calls on a per-core pool of threads.
//!
//! The executor talks to all three through [`Reactor`]: it submits an [`IoOp`] under an id, may cancel it, and
//! collects [`IoCompletion`]s. A reactor owns every operation's buffer and file or socket until its completion has
//! been returned, including after a cancel.

use std::io;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crossdb_sys::net::Socket;
use crossdb_sys::{DirectFile, IoBuf};

use crate::buf::Pool;
use crate::metrics::ReactorKind;
use crate::task::Nudge;

pub(crate) mod fallback;
#[cfg(windows)]
pub(crate) mod iocp;
#[cfg(target_os = "linux")]
pub(crate) mod uring;

/// A file as the reactors see it: the open file, and its registered slot (io_uring) if it has one.
#[derive(Clone)]
pub(crate) struct FileRef {
    pub file: Arc<DirectFile>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub slot: Option<u32>,
}

/// One I/O operation. Buffers are owned; `fixed` is the registered-buffer index of `buf`, if it is one.
pub(crate) enum IoOp {
    Read {
        file: FileRef,
        buf: IoBuf,
        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        fixed: Option<u16>,
        at: u64,
    },
    Write {
        file: FileRef,
        buf: IoBuf,
        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        fixed: Option<u16>,
        at: u64,
    },
    /// Write, then flush the data, as one operation. A short write fails it and the flush does not run.
    WriteSync {
        file: FileRef,
        buf: IoBuf,
        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        fixed: Option<u16>,
        at: u64,
    },
    Sync {
        file: FileRef,
        data_only: bool,
    },
    Accept {
        listener: Arc<Socket>,
        /// The listener's address (its family picks the accepted socket's family on Windows).
        #[cfg_attr(not(windows), allow(dead_code))]
        addr: SocketAddr,
    },
    /// Connect `socket` (from [`Socket::stream_for`]) to `addr`. The fallback ignores `socket` and returns a new
    /// connected one as [`IoDone::Socket`].
    Connect {
        socket: Arc<Socket>,
        addr: SocketAddr,
    },
    Send {
        socket: Arc<Socket>,
        buf: IoBuf,
    },
    Recv {
        socket: Arc<Socket>,
        buf: IoBuf,
    },
}

impl IoOp {
    /// The operation kind code of the trace format (and the metrics).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn kind_code(&self) -> u32 {
        match self {
            IoOp::Read { .. } => 1,
            IoOp::Write { .. } => 2,
            IoOp::Sync {
                data_only: true, ..
            } => 3,
            IoOp::Sync { .. } => 4,
            IoOp::WriteSync { .. } => 5,
            IoOp::Accept { .. } => 6,
            IoOp::Connect { .. } => 7,
            IoOp::Send { .. } => 8,
            IoOp::Recv { .. } => 9,
        }
    }

    /// The buffer, if the operation has one.
    pub fn into_buf(self) -> Option<IoBuf> {
        match self {
            IoOp::Read { buf, .. }
            | IoOp::Write { buf, .. }
            | IoOp::WriteSync { buf, .. }
            | IoOp::Send { buf, .. }
            | IoOp::Recv { buf, .. } => Some(buf),
            _ => None,
        }
    }
}

/// What a successful operation produced.
#[derive(Debug)]
pub(crate) enum IoDone {
    Bytes(usize),
    Done,
    /// An accepted connection, or (fallback) a connected socket.
    Socket(Socket),
}

/// A finished operation: its id, result and buffer.
pub(crate) struct IoCompletion {
    pub id: u64,
    pub result: io::Result<IoDone>,
    pub buf: Option<IoBuf>,
}

/// The error a cancelled operation completes with, when the OS gives none of its own.
pub(crate) fn canceled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "operation canceled")
}

/// The error of a linked write-then-flush whose write was short.
pub(crate) fn short_write(written: usize, wanted: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::WriteZero,
        format!("short write: {written} of {wanted} bytes; the flush did not run"),
    )
}

pub(crate) trait Reactor {
    fn kind(&self) -> ReactorKind;
    /// How other threads wake this core while it waits in [`Reactor::wait`].
    fn nudger(&self) -> Box<dyn Nudge>;
    fn submit(&mut self, id: u64, op: IoOp);
    /// Asks the OS to stop operation `id`. Its completion still arrives (possibly successful).
    fn cancel(&mut self, id: u64);
    /// Submits queued work, waits up to `timeout` (`None`: until something happens) for completions or a nudge,
    /// and appends the completions to `out`.
    fn wait(&mut self, timeout: Option<Duration>, out: &mut Vec<IoCompletion>) -> io::Result<()>;
    /// Prepares a newly opened file: registers it (io_uring) or associates it (IOCP). Returns its slot, if any.
    fn prepare_file(&mut self, _file: &Arc<DirectFile>) -> io::Result<Option<u32>> {
        Ok(None)
    }
    /// Frees a file's registered slot.
    fn release_file(&mut self, _slot: u32) {}
    /// Prepares a new socket (IOCP associates it).
    fn prepare_socket(&mut self, _socket: &Socket) -> io::Result<()> {
        Ok(())
    }
    /// The registered buffer pool, if the reactor has one.
    fn pool(&self) -> Option<Rc<Pool>> {
        None
    }
    /// Operations submitted whose completions have not been returned yet.
    fn in_flight(&self) -> usize;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_codes_follow_the_trace_format() {
        let file = FileRef {
            file: Arc::new(
                DirectFile::open(
                    &std::env::temp_dir().join("crossdb-rt-kind-codes"),
                    &crossdb_sys::OpenOptions::read_write(),
                )
                .unwrap(),
            ),
            slot: None,
        };
        let buf = || IoBuf::Vec(vec![0; 1]);
        let read = IoOp::Read {
            file: file.clone(),
            buf: buf(),
            fixed: None,
            at: 0,
        };
        assert_eq!(read.kind_code(), 1);
        assert_eq!(read.into_buf().unwrap().len(), 1);
        let sync = IoOp::Sync {
            file: file.clone(),
            data_only: false,
        };
        assert_eq!(sync.kind_code(), 4);
        assert!(sync.into_buf().is_none());
        assert_eq!(
            IoOp::WriteSync {
                file,
                buf: buf(),
                fixed: None,
                at: 0
            }
            .kind_code(),
            5
        );
        assert!(short_write(1, 2).to_string().contains("1 of 2"));
        assert_eq!(canceled().kind(), io::ErrorKind::Interrupted);
    }
}
