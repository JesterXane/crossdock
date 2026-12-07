//! The IOCP reactor (Windows): one I/O completion port per core.
//!
//! Files are opened with `FILE_FLAG_OVERLAPPED` and associated with the port when opened; sockets when created or
//! accepted. `FlushFileBuffers` takes no `OVERLAPPED` parameter, so the port runs flushes on its helper thread, which posts
//! the result to the port as a completion packet. A write-then-flush is the write followed, on its completion, by
//! the flush: Windows has no linked operations. Other threads wake the core with a `PostQueuedCompletionStatus`
//! packet.

use std::any::Any;
use std::collections::HashMap;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::AsRawSocket;
use std::sync::Arc;
use std::time::Duration;

use crossdb_sys::iocp::{Completion, Notifier, Op, Outcome, Port, Token};
use crossdb_sys::net::Socket;
use crossdb_sys::{DirectFile, IoBuf};

use super::{FileRef, IoCompletion, IoDone, IoOp, Reactor, short_write};
use crate::metrics::ReactorKind;
use crate::task::Nudge;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Single,
    /// The write of a write-then-flush; the flush is submitted when it completes.
    Write,
    Flush,
}

struct Keep {
    id: u64,
    part: Part,
    file: Option<Arc<DirectFile>>,
    _socket: Option<Arc<Socket>>,
}

pub(crate) struct IocpReactor {
    port: Port,
    tokens: HashMap<u64, Token>,
    /// Write-then-flush operations whose write finished: the bytes written and the buffer, until the flush ends.
    flushing: HashMap<u64, (usize, Option<IoBuf>)>,
    scratch: Vec<Completion>,
    /// Operations that failed before reaching the port, returned by the next wait.
    failed: Vec<IoCompletion>,
    in_flight: usize,
}

struct PortNudge(Notifier);

impl Nudge for PortNudge {
    fn nudge(&self) {
        let _ = self.0.notify();
    }
}

impl IocpReactor {
    pub fn new() -> io::Result<IocpReactor> {
        Ok(IocpReactor {
            port: Port::new()?,
            tokens: HashMap::new(),
            flushing: HashMap::new(),
            scratch: Vec::new(),
            failed: Vec::new(),
            in_flight: 0,
        })
    }

    fn keep(
        id: u64,
        part: Part,
        file: Option<&FileRef>,
        socket: Option<&Arc<Socket>>,
    ) -> Option<Box<dyn Any>> {
        Some(Box::new(Keep {
            id,
            part,
            file: file.map(|f| Arc::clone(&f.file)),
            _socket: socket.map(Arc::clone),
        }))
    }

    fn push(&mut self, id: u64, op: Op, keep: Option<Box<dyn Any>>) {
        let token = self.port.submit(op, keep);
        self.tokens.insert(id, token);
    }

    fn finish(&mut self, c: Completion, out: &mut Vec<IoCompletion>) {
        let Some(keep) = c.keep.and_then(|k| k.downcast::<Keep>().ok()) else {
            return;
        };
        let id = keep.id;
        match keep.part {
            Part::Single => {
                let result = match c.result {
                    Ok(Outcome::Bytes(n)) => Ok(IoDone::Bytes(n)),
                    Ok(Outcome::Done) => Ok(IoDone::Done),
                    Ok(Outcome::Accepted(s)) => {
                        self.port.associate_socket(&s).map(|()| IoDone::Socket(s))
                    }
                    Err(e) => Err(e),
                };
                self.complete(id, result, c.op.into_buf(), out);
            }
            Part::Write => {
                let buf = c.op.into_buf();
                let wanted = buf.as_ref().map_or(0, |b| b.len());
                match c.result {
                    Ok(Outcome::Bytes(n)) if n == wanted => {
                        let file = keep.file.clone().expect("a write has a file");
                        self.flushing.insert(id, (n, buf));
                        let op = Op::Flush {
                            file: file.as_raw_handle(),
                        };
                        let keep = Some(Box::new(Keep {
                            id,
                            part: Part::Flush,
                            file: Some(file),
                            _socket: None,
                        }) as Box<dyn Any>);
                        self.push(id, op, keep);
                    }
                    Ok(Outcome::Bytes(n)) => {
                        self.complete(id, Err(short_write(n, wanted)), buf, out)
                    }
                    Ok(_) => self.complete(id, Err(short_write(0, wanted)), buf, out),
                    Err(e) => self.complete(id, Err(e), buf, out),
                }
            }
            Part::Flush => {
                let (n, buf) = self.flushing.remove(&id).unwrap_or((0, None));
                let result = c.result.map(|_| IoDone::Bytes(n));
                self.complete(id, result, buf, out);
            }
        }
    }

    fn complete(
        &mut self,
        id: u64,
        result: io::Result<IoDone>,
        buf: Option<IoBuf>,
        out: &mut Vec<IoCompletion>,
    ) {
        self.tokens.remove(&id);
        self.in_flight -= 1;
        out.push(IoCompletion { id, result, buf });
    }
}

impl Reactor for IocpReactor {
    fn kind(&self) -> ReactorKind {
        ReactorKind::Iocp
    }

    fn nudger(&self) -> Box<dyn Nudge> {
        Box::new(PortNudge(self.port.notifier()))
    }

    fn submit(&mut self, id: u64, op: IoOp) {
        self.in_flight += 1;
        match op {
            IoOp::Read { file, buf, at, .. } => {
                let keep = Self::keep(id, Part::Single, Some(&file), None);
                let op = Op::Read {
                    file: file.file.as_raw_handle(),
                    buf,
                    at,
                };
                self.push(id, op, keep);
            }
            IoOp::Write { file, buf, at, .. } => {
                let keep = Self::keep(id, Part::Single, Some(&file), None);
                let op = Op::Write {
                    file: file.file.as_raw_handle(),
                    buf,
                    at,
                };
                self.push(id, op, keep);
            }
            IoOp::WriteSync { file, buf, at, .. } => {
                let keep = Self::keep(id, Part::Write, Some(&file), None);
                let op = Op::Write {
                    file: file.file.as_raw_handle(),
                    buf,
                    at,
                };
                self.push(id, op, keep);
            }
            IoOp::Sync { file, .. } => {
                // `FlushFileBuffers` flushes data and metadata; Windows has no data-only flush.
                let keep = Self::keep(id, Part::Single, Some(&file), None);
                self.push(
                    id,
                    Op::Flush {
                        file: file.file.as_raw_handle(),
                    },
                    keep,
                );
            }
            IoOp::Accept { listener, addr } => {
                let keep = Self::keep(id, Part::Single, None, Some(&listener));
                match Op::accept(&listener, &addr) {
                    Ok(op) => self.push(id, op, keep),
                    Err(e) => {
                        // No socket could be created for the connection: report it on the next wait.
                        self.in_flight -= 1;
                        self.failed.push(IoCompletion {
                            id,
                            result: Err(e),
                            buf: None,
                        });
                    }
                }
            }
            IoOp::Connect { socket, addr } => {
                let keep = Self::keep(id, Part::Single, None, Some(&socket));
                self.push(id, Op::connect(&socket, addr), keep);
            }
            IoOp::Send { socket, buf } => {
                let keep = Self::keep(id, Part::Single, None, Some(&socket));
                let op = Op::Send {
                    socket: socket.as_raw_socket() as usize,
                    buf,
                };
                self.push(id, op, keep);
            }
            IoOp::Recv { socket, buf } => {
                let keep = Self::keep(id, Part::Single, None, Some(&socket));
                let op = Op::Recv {
                    socket: socket.as_raw_socket() as usize,
                    buf,
                };
                self.push(id, op, keep);
            }
        }
    }

    fn cancel(&mut self, id: u64) {
        if let Some(&token) = self.tokens.get(&id) {
            self.port.cancel(token);
        }
    }

    fn wait(&mut self, timeout: Option<Duration>, out: &mut Vec<IoCompletion>) -> io::Result<()> {
        let timeout = if self.failed.is_empty() {
            timeout
        } else {
            Some(Duration::ZERO)
        };
        out.append(&mut self.failed);
        let mut done = std::mem::take(&mut self.scratch);
        self.port.wait(timeout, &mut done)?;
        for c in done.drain(..) {
            self.finish(c, out);
        }
        self.scratch = done;
        Ok(())
    }

    fn prepare_file(&mut self, file: &Arc<DirectFile>) -> io::Result<Option<u32>> {
        self.port.associate_file(file)?;
        Ok(None)
    }

    fn prepare_socket(&mut self, socket: &Socket) -> io::Result<()> {
        self.port.associate_socket(socket)
    }

    fn in_flight(&self) -> usize {
        self.in_flight
    }
}
