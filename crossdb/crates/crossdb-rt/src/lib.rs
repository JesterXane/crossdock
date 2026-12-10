//! CrossDB platform: own async runtime, io_uring, IOCP and a thread-per-core executor (DB 3, JAM-730).
//!
//! Layer: platform. Engine code is written once against the [`Runtime`] trait and runs on either implementation:
//!
//! - [`RealRuntime`]: one pinned thread per core, each with its own executor, timers and reactor: **io_uring** on
//!   Linux 6.1+, **I/O completion ports** on Windows, or a **fallback** of blocking calls on a per-core thread pool
//!   when neither can be used. Cores share nothing but message rings: work moves between them with
//!   [`Runtime::submit_to`].
//! - [`SimRuntime`]: the deterministic runtime. All cores run on one thread; a seeded generator picks the order of
//!   ready tasks and the latency of every simulated operation; files and the network are in memory; the clock jumps
//!   to the next event. The same seed gives the same run, recorded as a byte-identical [`trace`].
//!
//! Modules: [`wheel`] (timers), [`metrics`] (per-core counters and histograms), [`trace`] (the trace format of the
//! `CrossDB-Runtime-Trace-Format` wiki page) and [`sim`] (the simulator's configuration and workloads).
#![forbid(unsafe_code)]

mod buf;
pub mod diag;
pub mod metrics;
mod reactor;
mod real;
mod remote;
pub mod sim;
mod task;
pub mod trace;
pub mod wheel;

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

pub use buf::Buf;
pub use crossdb_sys::{Create, OpenOptions};
pub use metrics::{MetricsSnapshot, ReactorKind};
pub use real::{ReactorChoice, RealRuntime, RuntimeConfig};
pub use remote::{Canceled, RemoteHandle};
pub use sim::{SimConfig, SimRuntime};
pub use task::{JoinError, JoinHandle, YieldNow, yield_now};

/// The services an engine core uses: tasks, time, cross-core messages, files and TCP.
///
/// A runtime handle belongs to one core and is not `Send`: tasks, files and sockets stay on the core that created
/// them (thread-per-core). Work and data move between cores only through [`Runtime::submit_to`].
///
/// Every I/O method takes its buffer by value and returns it with the result, and every returned future is
/// `'static`, so it can be spawned. Dropping an I/O future cancels the operation.
pub trait Runtime: Clone + 'static {
    type File: 'static;
    type Listener: 'static;
    type Stream: 'static;

    /// This handle's core, `0..cores()`.
    fn core(&self) -> usize;
    fn cores(&self) -> usize;
    fn reactor(&self) -> ReactorKind;

    /// Time since the runtime started: the monotonic clock for [`RealRuntime`], virtual time for [`SimRuntime`].
    fn now(&self) -> Duration;
    /// Completes once [`Runtime::now`] has passed `now() + duration`. Never early; the real runtime may be up to one
    /// timer-wheel tick late.
    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + 'static;

    /// Runs `future` on this core.
    fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + 'static,
        F::Output: 'static;

    /// Runs `make(handle_of_target_core)` on core `core` and returns its output here.
    fn submit_to<F, Fut>(&self, core: usize, make: F) -> RemoteHandle<Fut::Output>
    where
        F: FnOnce(Self) -> Fut + Send + 'static,
        Fut: Future + 'static,
        Fut::Output: Send + 'static;

    /// A random number: from a generator seeded by the OS for [`RealRuntime`], from the run's seed for
    /// [`SimRuntime`].
    fn random_u64(&self) -> u64;

    /// Every core's metrics.
    fn metrics(&self) -> MetricsSnapshot;

    /// A buffer from this core's registered pool, if the reactor has one and a buffer is free.
    fn registered_buffer(&self) -> Option<Buf> {
        None
    }

    /// Opens a file (synchronously, on this core's thread).
    fn open(&self, path: &Path, options: &OpenOptions) -> io::Result<Self::File>;
    fn file_len(&self, file: &Self::File) -> io::Result<u64>;
    /// Reads up to `buf.len()` bytes at `at`; fewer only at the end of the file.
    fn read_at(
        &self,
        file: &Self::File,
        buf: Buf,
        at: u64,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static;
    /// Writes `buf` at `at`, returning how many bytes were written.
    fn write_at(
        &self,
        file: &Self::File,
        buf: Buf,
        at: u64,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static;
    /// Writes `buf` at `at`, then flushes the file's data (`fdatasync` semantics), as one operation: on io_uring the
    /// two are linked, so the flush starts only after the whole write succeeded. A short write is an error and the
    /// flush does not run.
    fn write_at_and_sync(
        &self,
        file: &Self::File,
        buf: Buf,
        at: u64,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static;
    /// Flushes the file's data (`data_only`: `fdatasync`) or its data and metadata (`fsync`).
    fn sync(
        &self,
        file: &Self::File,
        data_only: bool,
    ) -> impl Future<Output = io::Result<()>> + 'static;

    /// Listens for TCP connections on `addr` (port 0: any free port).
    fn listen(&self, addr: SocketAddr) -> io::Result<Self::Listener>;
    fn listener_addr(&self, listener: &Self::Listener) -> io::Result<SocketAddr>;
    fn accept(
        &self,
        listener: &Self::Listener,
    ) -> impl Future<Output = io::Result<Self::Stream>> + 'static;
    fn connect(&self, addr: SocketAddr)
    -> impl Future<Output = io::Result<Self::Stream>> + 'static;
    /// Sends some of `buf`, returning how many bytes were sent.
    fn send(
        &self,
        stream: &Self::Stream,
        buf: Buf,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static;
    /// Receives up to `buf.len()` bytes; 0 means the peer closed the connection.
    fn recv(
        &self,
        stream: &Self::Stream,
        buf: Buf,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static;
}

/// Sends all of `data`, looping over short sends.
pub async fn send_all<R: Runtime>(rt: &R, stream: &R::Stream, data: &[u8]) -> io::Result<()> {
    let mut sent = 0;
    while sent < data.len() {
        let (res, _) = rt.send(stream, Buf::from(data[sent..].to_vec())).await;
        match res? {
            0 => return Err(io::Error::from(io::ErrorKind::WriteZero)),
            n => sent += n,
        }
    }
    Ok(())
}

/// Receives exactly `len` bytes, looping over short receives. A connection closed early is `UnexpectedEof`.
pub async fn recv_exact<R: Runtime>(rt: &R, stream: &R::Stream, len: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let (res, buf) = rt.recv(stream, Buf::zeroed(len - out.len())).await;
        match res? {
            0 => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            n => out.extend_from_slice(&buf[..n]),
        }
    }
    Ok(out)
}
