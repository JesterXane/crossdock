//! The io_uring reactor (Linux 6.1+): one ring per core, created on the core's own thread (the ring is set up with
//! `IORING_SETUP_SINGLE_ISSUER` and `IORING_SETUP_DEFER_TASKRUN`, so only that thread may submit, and completion
//! work runs when that thread waits).
//!
//! - **Registered buffers**: a pool of aligned buffers registered once with the ring; reads and writes into them
//!   use `READ_FIXED` / `WRITE_FIXED`.
//! - **Registered files**: a sparse file table; each file opened on the core takes a slot and is addressed by it.
//! - **Linked write-then-flush**: `WRITE` and `FSYNC(DATASYNC)` are submitted as one `IOSQE_IO_LINK` chain.
//! - **Wake-ups**: an eventfd with an 8-byte read always armed; another thread writes the eventfd to end a wait.
//!
//! If registering buffers or files fails (for example `RLIMIT_MEMLOCK` is too low for the buffers), the core
//! carries on without them and a `runtime.registration_skipped` event says so.

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crossdb_sys::events::{Event, EventSink};
use crossdb_sys::uring::{Completion, EventFd, Op, Outcome, Target, Uring};
use crossdb_sys::{AlignedBuf, DirectFile, IoBuf};

use super::{FileRef, IoCompletion, IoDone, IoOp, Reactor, short_write};
use crate::buf::Pool;
use crate::metrics::ReactorKind;
use crate::task::Nudge;

/// Which part of a runtime operation a ring operation is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    Single,
    Write,
    Sync,
    Wake,
}

/// The ring operation's keep-alive value: the runtime id, the part, and the file or socket it uses.
struct Keep {
    id: u64,
    part: Part,
    _file: Option<Arc<DirectFile>>,
    _socket: Option<Arc<crossdb_sys::net::Socket>>,
}

/// The two halves of a linked write-then-flush.
#[derive(Default)]
struct Pair {
    wanted: usize,
    write: Option<(io::Result<usize>, Option<IoBuf>)>,
    sync: Option<io::Result<()>>,
}

pub(crate) struct UringReactor {
    ring: Uring,
    event: Arc<EventFd>,
    tokens: HashMap<u64, Vec<crossdb_sys::uring::Token>>,
    pairs: HashMap<u64, Pair>,
    backlog: VecDeque<(u64, IoOp)>,
    pool: Option<Rc<Pool>>,
    free_slots: Vec<u32>,
    scratch: Vec<Completion>,
    /// Completions made by the reactor itself (cancelled before submission, ring full), returned by the next wait.
    failed: Vec<IoCompletion>,
    in_flight: usize,
}

struct EventNudge(Arc<EventFd>);

impl Nudge for EventNudge {
    fn nudge(&self) {
        // A failed write (the counter is at its maximum) still leaves the eventfd readable, which is the point.
        let _ = self.0.notify();
    }
}

/// What to set up on a core's ring.
pub(crate) struct UringConfig {
    pub entries: u32,
    pub buffers: usize,
    pub buffer_size: usize,
    pub files: u32,
}

impl UringReactor {
    pub fn new(
        core: usize,
        config: &UringConfig,
        events: &dyn EventSink,
    ) -> io::Result<UringReactor> {
        let ring = Uring::new(config.entries).map_err(|e| io::Error::other(e.to_string()))?;
        let mut reactor = UringReactor {
            ring,
            event: Arc::new(EventFd::new()?),
            tokens: HashMap::new(),
            pairs: HashMap::new(),
            backlog: VecDeque::new(),
            pool: None,
            free_slots: Vec::new(),
            scratch: Vec::new(),
            failed: Vec::new(),
            in_flight: 0,
        };
        let skipped = |resource: &'static str, error: String| {
            events.emit(&Event::RuntimeRegistrationSkipped {
                core: core as u32,
                resource,
                error,
            });
        };
        if config.buffers > 0 && config.buffer_size > 0 {
            match reactor.register_pool(config) {
                Ok(pool) => reactor.pool = Some(pool),
                Err(e) => skipped("buffers", e.to_string()),
            }
        }
        if config.files > 0 {
            match reactor.ring.register_files_sparse(config.files) {
                Ok(()) => reactor.free_slots = (0..config.files).rev().collect(),
                Err(e) => skipped("files", e.to_string()),
            }
        }
        reactor.arm_wake();
        Ok(reactor)
    }

    fn register_pool(&mut self, config: &UringConfig) -> io::Result<Rc<Pool>> {
        let count = config.buffers.min(usize::from(u16::MAX));
        let buffers = (0..count)
            .map(|_| AlignedBuf::zeroed(config.buffer_size, 4096))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let slices: Vec<&[u8]> = buffers.iter().map(|b| &b[..]).collect();
        self.ring.register_buffers(&slices)?;
        Ok(Pool::new(buffers))
    }

    fn arm_wake(&mut self) {
        let keep = Keep {
            id: u64::MAX,
            part: Part::Wake,
            _file: None,
            _socket: None,
        };
        let op = Op::Read {
            target: Target::Fd(self.event.raw()),
            buf: IoBuf::Vec(vec![0; 8]),
            at: 0,
        };
        // The ring was just created or a completion was just taken, so there is room.
        let _ = self.ring.push(op, Some(Box::new(keep)));
    }

    fn target(file: &FileRef) -> Target {
        match file.slot {
            Some(slot) => Target::Fixed(slot),
            None => Target::Fd(file.file.as_raw_fd()),
        }
    }

    fn keep(
        id: u64,
        part: Part,
        file: Option<&FileRef>,
        socket: Option<&Arc<crossdb_sys::net::Socket>>,
    ) -> Box<dyn Any> {
        Box::new(Keep {
            id,
            part,
            _file: file.map(|f| Arc::clone(&f.file)),
            _socket: socket.map(Arc::clone),
        })
    }

    fn rw_op(write: bool, file: &FileRef, buf: IoBuf, fixed: Option<u16>, at: u64) -> Op {
        let target = Self::target(file);
        match (fixed, buf) {
            (Some(index), IoBuf::Aligned(buf)) if write => Op::WriteFixed {
                target,
                buf,
                index,
                at,
            },
            (Some(index), IoBuf::Aligned(buf)) => Op::ReadFixed {
                target,
                buf,
                index,
                at,
            },
            (_, buf) if write => Op::Write { target, buf, at },
            (_, buf) => Op::Read { target, buf, at },
        }
    }

    /// Pushes `op` if the ring has room for it; otherwise gives it back.
    fn try_push(&mut self, id: u64, op: IoOp) -> Result<(), IoOp> {
        let needed = if matches!(op, IoOp::WriteSync { .. }) {
            2
        } else {
            1
        };
        if self.ring.space() < needed {
            let _ = self.ring.submit();
            if self.ring.space() < needed {
                return Err(op);
            }
        }
        let pushed = match op {
            IoOp::Read {
                file,
                buf,
                fixed,
                at,
            } => {
                let keep = Self::keep(id, Part::Single, Some(&file), None);
                self.ring
                    .push(Self::rw_op(false, &file, buf, fixed, at), Some(keep))
                    .map(|t| vec![t])
            }
            IoOp::Write {
                file,
                buf,
                fixed,
                at,
            } => {
                let keep = Self::keep(id, Part::Single, Some(&file), None);
                self.ring
                    .push(Self::rw_op(true, &file, buf, fixed, at), Some(keep))
                    .map(|t| vec![t])
            }
            IoOp::WriteSync {
                file,
                buf,
                fixed,
                at,
            } => {
                self.pairs.insert(
                    id,
                    Pair {
                        wanted: buf.len(),
                        ..Pair::default()
                    },
                );
                let write = (
                    Self::rw_op(true, &file, buf, fixed, at),
                    Some(Self::keep(id, Part::Write, Some(&file), None)),
                );
                let sync = (
                    Op::Fsync {
                        target: Self::target(&file),
                        datasync: true,
                    },
                    Some(Self::keep(id, Part::Sync, Some(&file), None)),
                );
                self.ring.push_linked(write, sync).map(|(a, b)| vec![a, b])
            }
            IoOp::Sync { file, data_only } => {
                let keep = Self::keep(id, Part::Single, Some(&file), None);
                let op = Op::Fsync {
                    target: Self::target(&file),
                    datasync: data_only,
                };
                self.ring.push(op, Some(keep)).map(|t| vec![t])
            }
            IoOp::Accept { listener, .. } => {
                let keep = Self::keep(id, Part::Single, None, Some(&listener));
                self.ring
                    .push(
                        Op::Accept {
                            fd: listener.as_raw_fd(),
                        },
                        Some(keep),
                    )
                    .map(|t| vec![t])
            }
            IoOp::Connect { socket, addr } => {
                let keep = Self::keep(id, Part::Single, None, Some(&socket));
                self.ring
                    .push(Op::connect(socket.as_raw_fd(), addr), Some(keep))
                    .map(|t| vec![t])
            }
            IoOp::Send { socket, buf } => {
                let keep = Self::keep(id, Part::Single, None, Some(&socket));
                let op = Op::Send {
                    fd: socket.as_raw_fd(),
                    buf,
                };
                self.ring.push(op, Some(keep)).map(|t| vec![t])
            }
            IoOp::Recv { socket, buf } => {
                let keep = Self::keep(id, Part::Single, None, Some(&socket));
                let op = Op::Recv {
                    fd: socket.as_raw_fd(),
                    buf,
                };
                self.ring.push(op, Some(keep)).map(|t| vec![t])
            }
        };
        match pushed {
            Ok(tokens) => {
                self.tokens.insert(id, tokens);
            }
            Err(crossdb_sys::uring::PushError::Full(op, _)) => {
                // Not expected after the space check; report it on the operation instead of losing it.
                self.pairs.remove(&id);
                self.scratch_error(id, op);
            }
        }
        Ok(())
    }

    fn scratch_error(&mut self, id: u64, op: Op) {
        self.in_flight -= 1;
        self.failed.push(IoCompletion {
            id,
            result: Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "submission ring full",
            )),
            buf: op.into_buf(),
        });
    }

    fn drain_backlog(&mut self) {
        while let Some((id, op)) = self.backlog.pop_front() {
            if let Err(op) = self.try_push(id, op) {
                self.backlog.push_front((id, op));
                break;
            }
        }
    }

    fn finish(&mut self, c: Completion, out: &mut Vec<IoCompletion>) {
        let Some(keep) = c.keep.and_then(|k| k.downcast::<Keep>().ok()) else {
            return;
        };
        if keep.part == Part::Wake {
            self.arm_wake();
            return;
        }
        let id = keep.id;
        match keep.part {
            Part::Single => {
                self.tokens.remove(&id);
                self.in_flight -= 1;
                let result = c.result.map(|o| match o {
                    Outcome::Bytes(n) => IoDone::Bytes(n),
                    Outcome::Done => IoDone::Done,
                    Outcome::Accepted(s) => IoDone::Socket(s),
                });
                out.push(IoCompletion {
                    id,
                    result,
                    buf: c.op.into_buf(),
                });
            }
            Part::Write | Part::Sync => {
                let pair = self.pairs.entry(id).or_default();
                if keep.part == Part::Write {
                    let bytes = c.result.map(|o| match o {
                        Outcome::Bytes(n) => n,
                        _ => 0,
                    });
                    pair.write = Some((bytes, c.op.into_buf()));
                } else {
                    pair.sync = Some(c.result.map(|_| ()));
                }
                if pair.write.is_some() && pair.sync.is_some() {
                    let pair = self.pairs.remove(&id).expect("present");
                    self.tokens.remove(&id);
                    self.in_flight -= 1;
                    let (write, buf) = pair.write.expect("present");
                    let result = match (write, pair.sync.expect("present")) {
                        (Err(e), _) => Err(e),
                        (Ok(n), _) if n < pair.wanted => Err(short_write(n, pair.wanted)),
                        (Ok(_), Err(e)) => Err(e),
                        (Ok(n), Ok(())) => Ok(IoDone::Bytes(n)),
                    };
                    out.push(IoCompletion { id, result, buf });
                }
            }
            Part::Wake => unreachable!(),
        }
    }
}

impl Reactor for UringReactor {
    fn kind(&self) -> ReactorKind {
        ReactorKind::IoUring
    }

    fn nudger(&self) -> Box<dyn Nudge> {
        Box::new(EventNudge(Arc::clone(&self.event)))
    }

    fn submit(&mut self, id: u64, op: IoOp) {
        self.in_flight += 1;
        if !self.backlog.is_empty() {
            self.backlog.push_back((id, op));
            return;
        }
        if let Err(op) = self.try_push(id, op) {
            self.backlog.push_back((id, op));
        }
    }

    fn cancel(&mut self, id: u64) {
        if let Some(pos) = self.backlog.iter().position(|(i, _)| *i == id) {
            let (_, op) = self.backlog.remove(pos).expect("present");
            self.in_flight -= 1;
            self.failed.push(IoCompletion {
                id,
                result: Err(super::canceled()),
                buf: op.into_buf(),
            });
            return;
        }
        if let Some(tokens) = self.tokens.get(&id).cloned() {
            for t in tokens {
                // A full submission ring: the cancel is lost, and the operation simply runs to completion.
                let _ = self.ring.cancel(t);
            }
        }
    }

    fn wait(&mut self, timeout: Option<Duration>, out: &mut Vec<IoCompletion>) -> io::Result<()> {
        self.drain_backlog();
        if !self.failed.is_empty() {
            out.append(&mut self.failed);
            self.ring.submit()?;
        } else {
            match timeout {
                Some(t) if t.is_zero() => self.ring.submit()?,
                t => self.ring.wait(t)?,
            }
        }
        let mut done = std::mem::take(&mut self.scratch);
        self.ring.completions(&mut done);
        for c in done.drain(..) {
            self.finish(c, out);
        }
        self.scratch = done;
        self.drain_backlog();
        Ok(())
    }

    fn prepare_file(&mut self, file: &Arc<DirectFile>) -> io::Result<Option<u32>> {
        let Some(slot) = self.free_slots.pop() else {
            return Ok(None);
        };
        match self.ring.update_file(slot, Some(file.as_raw_fd())) {
            Ok(()) => Ok(Some(slot)),
            Err(_) => {
                self.free_slots.push(slot);
                Ok(None)
            }
        }
    }

    fn release_file(&mut self, slot: u32) {
        if self.ring.update_file(slot, None).is_ok() {
            self.free_slots.push(slot);
        }
    }

    fn pool(&self) -> Option<Rc<Pool>> {
        self.pool.clone()
    }

    fn in_flight(&self) -> usize {
        self.in_flight
    }
}
