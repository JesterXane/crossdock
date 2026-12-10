//! The OS completion-ring rivals, through `crossdb-sys` (the same wrappers DB 3's runtime uses).
//!
//! - **Kernel round trip** ([`KernelRoundTrip`]): one thread submits a no-op to the kernel's completion queue and
//!   waits for its completion. Linux: an io_uring `IORING_OP_NOP` (`io_uring_enter(2)`, `io_uring_prep_nop(3)`).
//!   Windows: `PostQueuedCompletionStatus` then `GetQueuedCompletionStatusEx` on an I/O completion port. This is the
//!   cost of one trip into the kernel's completion machinery with no second thread.
//! - **Kernel hand-off** ([`KernelHandoff`]): the same no-op crossing to an engine thread that waits in the kernel
//!   and back. Linux: the engine waits in `io_uring_enter` on an 8-byte read of an `eventfd` the caller signals, then
//!   signals a second `eventfd` the caller reads. Windows: the engine waits on one completion port, the caller on
//!   another, and each posts to the other's. This is what a transport built on the OS's completion queues costs.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

#[cfg(windows)]
mod os {
    use super::*;
    use crossdb_sys::iocp::{Notifier, Port};

    pub struct RoundTrip {
        port: Port,
        notifier: Notifier,
        out: Vec<crossdb_sys::iocp::Completion>,
    }

    impl RoundTrip {
        pub fn new() -> io::Result<RoundTrip> {
            let port = Port::new()?;
            let notifier = port.notifier();
            Ok(RoundTrip {
                port,
                notifier,
                out: Vec::new(),
            })
        }

        pub fn once(&mut self) -> io::Result<()> {
            self.notifier.notify()?;
            loop {
                if self.port.wait(None, &mut self.out)? {
                    return Ok(());
                }
            }
        }
    }

    pub struct Handoff {
        mine: Port,
        to_engine: Notifier,
        out: Vec<crossdb_sys::iocp::Completion>,
        stop: Arc<AtomicBool>,
        engine: Option<JoinHandle<io::Result<()>>>,
    }

    impl Handoff {
        pub fn new(cpu: Option<usize>) -> io::Result<Handoff> {
            let mine = Port::new()?;
            let to_me = mine.notifier();
            let stop = Arc::new(AtomicBool::new(false));
            let stop2 = Arc::clone(&stop);
            let (tx, rx) = std::sync::mpsc::channel::<io::Result<Notifier>>();
            let engine = std::thread::spawn(move || -> io::Result<()> {
                let setup = (|| {
                    if let Some(c) = cpu {
                        crossdb_sys::thread::pin_current_thread(c)?;
                    }
                    Port::new()
                })();
                let mut port = match setup {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return Ok(());
                    }
                };
                let _ = tx.send(Ok(port.notifier()));
                let mut out = Vec::new();
                loop {
                    let woken = port.wait(None, &mut out)?;
                    if stop2.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    if woken {
                        to_me.notify()?;
                    }
                }
            });
            let to_engine = rx
                .recv()
                .map_err(|_| io::Error::other("the rival engine thread ended"))??;
            Ok(Handoff {
                mine,
                to_engine,
                out: Vec::new(),
                stop,
                engine: Some(engine),
            })
        }

        pub fn once(&mut self) -> io::Result<()> {
            self.to_engine.notify()?;
            loop {
                if self.mine.wait(None, &mut self.out)? {
                    return Ok(());
                }
            }
        }
    }

    impl Drop for Handoff {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            let _ = self.to_engine.notify();
            if let Some(t) = self.engine.take() {
                let _ = t.join();
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;
    use crossdb_sys::iobuf::IoBuf;
    use crossdb_sys::uring::{EventFd, Op, Target, Uring};

    fn ring() -> io::Result<Uring> {
        Uring::new(8)
            .map_err(|_| io::Error::new(io::ErrorKind::Unsupported, "io_uring is unavailable"))
    }

    fn push(ring: &mut Uring, op: Op) -> io::Result<()> {
        ring.push(op, None)
            .map(|_| ())
            .map_err(|_| io::Error::other("the submission ring is full"))
    }

    pub struct RoundTrip {
        ring: Uring,
        out: Vec<crossdb_sys::uring::Completion>,
    }

    impl RoundTrip {
        pub fn new() -> io::Result<RoundTrip> {
            Ok(RoundTrip {
                ring: ring()?,
                out: Vec::new(),
            })
        }

        pub fn once(&mut self) -> io::Result<()> {
            push(&mut self.ring, Op::Nop)?;
            loop {
                self.ring.wait(None)?;
                self.out.clear();
                self.ring.completions(&mut self.out);
                if !self.out.is_empty() {
                    return Ok(());
                }
            }
        }
    }

    pub struct Handoff {
        to_engine: Arc<EventFd>,
        to_me: Arc<EventFd>,
        stop: Arc<AtomicBool>,
        engine: Option<JoinHandle<io::Result<()>>>,
    }

    impl Handoff {
        pub fn new(cpu: Option<usize>) -> io::Result<Handoff> {
            let to_engine = Arc::new(EventFd::new()?);
            let to_me = Arc::new(EventFd::new()?);
            let stop = Arc::new(AtomicBool::new(false));
            let (e2, m2, s2) = (
                Arc::clone(&to_engine),
                Arc::clone(&to_me),
                Arc::clone(&stop),
            );
            let (tx, rx) = std::sync::mpsc::channel::<io::Result<()>>();
            let engine = std::thread::spawn(move || -> io::Result<()> {
                let setup = (|| {
                    if let Some(c) = cpu {
                        crossdb_sys::thread::pin_current_thread(c)?;
                    }
                    ring()
                })();
                let mut ring = match setup {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return Ok(());
                    }
                };
                let _ = tx.send(Ok(()));
                let mut out = Vec::new();
                loop {
                    // An 8-byte read of the eventfd; offset -1 (u64::MAX) means "the current position", which
                    // io_uring requires for files that cannot seek (io_uring_prep_read(3)).
                    push(
                        &mut ring,
                        Op::Read {
                            target: Target::Fd(e2.raw()),
                            buf: IoBuf::Vec(vec![0u8; 8]),
                            at: u64::MAX,
                        },
                    )?;
                    loop {
                        ring.wait(None)?;
                        out.clear();
                        ring.completions(&mut out);
                        if !out.is_empty() {
                            break;
                        }
                    }
                    if s2.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    m2.notify()?;
                }
            });
            rx.recv()
                .map_err(|_| io::Error::other("the rival engine thread ended"))??;
            Ok(Handoff {
                to_engine,
                to_me,
                stop,
                engine: Some(engine),
            })
        }

        pub fn once(&mut self) -> io::Result<()> {
            self.to_engine.notify()?;
            self.to_me.read_blocking().map(|_| ())
        }
    }

    impl Drop for Handoff {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            let _ = self.to_engine.notify();
            if let Some(t) = self.engine.take() {
                let _ = t.join();
            }
        }
    }
}

/// One thread, one no-op through the kernel's completion queue.
pub struct KernelRoundTrip(os::RoundTrip);

impl KernelRoundTrip {
    pub fn new() -> io::Result<KernelRoundTrip> {
        os::RoundTrip::new().map(KernelRoundTrip)
    }

    pub fn once(&mut self) -> io::Result<()> {
        self.0.once()
    }
}

/// A no-op to an engine thread waiting in the kernel, and back.
pub struct KernelHandoff(os::Handoff);

impl KernelHandoff {
    /// `cpu`: where to pin the engine thread.
    pub fn new(cpu: Option<usize>) -> io::Result<KernelHandoff> {
        os::Handoff::new(cpu).map(KernelHandoff)
    }

    pub fn once(&mut self) -> io::Result<()> {
        self.0.once()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "calls the OS")]
    fn both_rivals_complete_round_trips() {
        let mut a = match KernelRoundTrip::new() {
            Ok(a) => a,
            // io_uring may be disabled (containers, kernel.io_uring_disabled); the rival is then reported missing.
            Err(e) if e.kind() == io::ErrorKind::Unsupported => return,
            Err(e) => panic!("{e}"),
        };
        for _ in 0..100 {
            a.once().unwrap();
        }
        let mut b = KernelHandoff::new(None).unwrap();
        for _ in 0..100 {
            b.once().unwrap();
        }
    }
}
