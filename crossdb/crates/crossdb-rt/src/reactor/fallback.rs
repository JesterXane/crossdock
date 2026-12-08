//! The fallback reactor: blocking calls on a per-core pool of threads (default 32), for when neither io_uring nor
//! IOCP can be used (an old or locked-down kernel, a container that blocks io_uring, another OS) or when the
//! configuration forces it.
//!
//! Threads start on demand, up to the limit. A job that has not started when it is cancelled completes at once
//! with "canceled". Socket receives and accepts wait for readiness in 50 ms slices ([`Socket::wait_ready`]) and
//! check their cancel flag between slices, so a cancelled receive frees its thread promptly. File calls and
//! connects run to completion once started. Each completion unparks the core thread.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{JoinHandle, Thread};
use std::time::Duration;

use crossdb_sys::FileIo;
use crossdb_sys::net::Socket;

use super::{IoCompletion, IoDone, IoOp, Reactor, canceled, short_write};
use crate::metrics::ReactorKind;
use crate::task::Nudge;

const READY_SLICE: Duration = Duration::from_millis(50);

struct Job {
    id: u64,
    op: IoOp,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    idle: usize,
    stop: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    work: Condvar,
    done: Mutex<Vec<IoCompletion>>,
    core: Thread,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) struct Fallback {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    max_threads: usize,
    core: usize,
    cancels: HashMap<u64, Arc<AtomicBool>>,
}

struct Unpark(Thread);

impl Nudge for Unpark {
    fn nudge(&self) {
        self.0.unpark();
    }
}

impl Fallback {
    /// A reactor for the calling thread (the core thread it will unpark), with at most `max_threads` workers.
    pub fn new(core: usize, max_threads: usize) -> Fallback {
        Fallback {
            shared: Arc::new(Shared {
                queue: Mutex::new(Queue::default()),
                work: Condvar::new(),
                done: Mutex::new(Vec::new()),
                core: std::thread::current(),
            }),
            threads: Vec::new(),
            max_threads: max_threads.max(1),
            core,
            cancels: HashMap::new(),
        }
    }

    fn spawn_worker(&mut self) {
        let shared = Arc::clone(&self.shared);
        let name = format!("crossdb-core{}-io{}", self.core, self.threads.len());
        match std::thread::Builder::new()
            .name(name)
            .spawn(move || worker(shared))
        {
            Ok(t) => self.threads.push(t),
            // Out of threads: the jobs wait for the workers that exist. With none at all the first submit spins
            // here again on the next submit; the error is the OS's, so nothing better can be done.
            Err(_) if !self.threads.is_empty() => {}
            Err(e) => panic!("the fallback reactor could not start an I/O thread: {e}"),
        }
    }
}

fn worker(shared: Arc<Shared>) {
    loop {
        let job = {
            let mut q = lock(&shared.queue);
            loop {
                if let Some(job) = q.jobs.pop_front() {
                    break job;
                }
                if q.stop {
                    return;
                }
                q.idle += 1;
                q = shared.work.wait(q).unwrap_or_else(|p| p.into_inner());
                q.idle -= 1;
            }
        };
        let (result, buf) = run(job.op, &job.cancel);
        lock(&shared.done).push(IoCompletion {
            id: job.id,
            result,
            buf,
        });
        shared.core.unpark();
    }
}

/// Waits until `socket` is ready, in slices, giving up when `cancel` is set.
fn ready(socket: &Socket, readable: bool, cancel: &AtomicBool) -> io::Result<()> {
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(canceled());
        }
        if socket.wait_ready(readable, READY_SLICE)? {
            return Ok(());
        }
    }
}

fn run(op: IoOp, cancel: &AtomicBool) -> (io::Result<IoDone>, Option<crossdb_sys::IoBuf>) {
    if cancel.load(Ordering::Acquire) {
        return (Err(canceled()), op.into_buf());
    }
    match op {
        IoOp::Read {
            file, mut buf, at, ..
        } => {
            let r = read_full(&*file.file, &mut buf, at).map(IoDone::Bytes);
            (r, Some(buf))
        }
        IoOp::Write { file, buf, at, .. } => {
            let r = file.file.write_at(&buf, at).map(IoDone::Bytes);
            (r, Some(buf))
        }
        IoOp::WriteSync { file, buf, at, .. } => {
            let r = file.file.write_at(&buf, at).and_then(|n| {
                if n < buf.len() {
                    return Err(short_write(n, buf.len()));
                }
                file.file.sync_data().map(|()| IoDone::Bytes(n))
            });
            (r, Some(buf))
        }
        IoOp::Sync { file, data_only } => {
            let r = if data_only {
                file.file.sync_data()
            } else {
                file.file.sync_all()
            };
            (r.map(|()| IoDone::Done), None)
        }
        IoOp::Accept { listener, .. } => {
            let r = ready(&listener, true, cancel)
                .and_then(|()| listener.accept())
                .map(IoDone::Socket);
            (r, None)
        }
        IoOp::Connect { addr, .. } => (Socket::connect(addr).map(IoDone::Socket), None),
        IoOp::Send { socket, buf } => {
            let r = ready(&socket, false, cancel)
                .and_then(|()| socket.send(&buf))
                .map(IoDone::Bytes);
            (r, Some(buf))
        }
        IoOp::Recv { socket, mut buf } => {
            let r = ready(&socket, true, cancel)
                .and_then(|()| socket.recv(&mut buf))
                .map(IoDone::Bytes);
            (r, Some(buf))
        }
    }
}

/// Reads until `buf` is full or the file ends, as the completion reactors' single read does for regular files.
fn read_full(file: &dyn FileIo, buf: &mut [u8], at: u64) -> io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        match file.read_at(&mut buf[done..], at + done as u64)? {
            0 => break,
            n => done += n,
        }
    }
    Ok(done)
}

impl Reactor for Fallback {
    fn kind(&self) -> ReactorKind {
        ReactorKind::Fallback
    }

    fn nudger(&self) -> Box<dyn Nudge> {
        Box::new(Unpark(self.shared.core.clone()))
    }

    fn submit(&mut self, id: u64, op: IoOp) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancels.insert(id, Arc::clone(&cancel));
        let need_thread = {
            let mut q = lock(&self.shared.queue);
            q.jobs.push_back(Job { id, op, cancel });
            q.idle < q.jobs.len()
        };
        if need_thread && self.threads.len() < self.max_threads {
            self.spawn_worker();
        }
        self.shared.work.notify_one();
    }

    fn cancel(&mut self, id: u64) {
        let Some(flag) = self.cancels.get(&id) else {
            return;
        };
        flag.store(true, Ordering::Release);
        // A job still queued completes at once, without taking a thread.
        let job = {
            let mut q = lock(&self.shared.queue);
            let pos = q.jobs.iter().position(|j| j.id == id);
            pos.and_then(|p| q.jobs.remove(p))
        };
        if let Some(job) = job {
            lock(&self.shared.done).push(IoCompletion {
                id,
                result: Err(canceled()),
                buf: job.op.into_buf(),
            });
        }
    }

    fn wait(&mut self, timeout: Option<Duration>, out: &mut Vec<IoCompletion>) -> io::Result<()> {
        let before = out.len();
        out.append(&mut lock(&self.shared.done));
        if out.len() == before {
            match timeout {
                Some(t) if t.is_zero() => {}
                Some(t) => std::thread::park_timeout(t),
                None => std::thread::park(),
            }
            out.append(&mut lock(&self.shared.done));
        }
        for c in &out[before..] {
            self.cancels.remove(&c.id);
        }
        Ok(())
    }

    fn in_flight(&self) -> usize {
        self.cancels.len()
    }
}

impl Drop for Fallback {
    fn drop(&mut self) {
        for flag in self.cancels.values() {
            flag.store(true, Ordering::Release);
        }
        lock(&self.shared.queue).stop = true;
        self.shared.work.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reactor::FileRef;
    use crossdb_sys::{DirectFile, IoBuf, OpenOptions};

    fn collect(r: &mut Fallback, n: usize) -> Vec<IoCompletion> {
        let mut out = Vec::new();
        while out.len() < n {
            r.wait(Some(Duration::from_millis(100)), &mut out).unwrap();
        }
        out
    }

    #[test]
    fn files_and_sockets_run_on_the_pool() {
        let path = std::env::temp_dir().join("crossdb-rt-fallback-file");
        let _ = std::fs::remove_file(&path);
        let file = FileRef {
            file: Arc::new(DirectFile::open(&path, &OpenOptions::read_write()).unwrap()),
            slot: None,
        };
        let mut r = Fallback::new(0, 4);
        assert_eq!(r.kind(), ReactorKind::Fallback);
        r.submit(
            1,
            IoOp::WriteSync {
                file: file.clone(),
                buf: IoBuf::Vec(b"hello".to_vec()),
                fixed: None,
                at: 0,
            },
        );
        let c = collect(&mut r, 1).pop().unwrap();
        assert!(matches!(c.result, Ok(IoDone::Bytes(5))));
        r.submit(
            2,
            IoOp::Read {
                file,
                buf: IoBuf::Vec(vec![0; 8]),
                fixed: None,
                at: 0,
            },
        );
        let c = collect(&mut r, 1).pop().unwrap();
        assert!(matches!(c.result, Ok(IoDone::Bytes(5))), "short at the end");
        assert_eq!(&c.buf.unwrap()[..5], b"hello");
        assert_eq!(r.in_flight(), 0);

        let listener = Arc::new(Socket::listen("127.0.0.1:0".parse().unwrap(), 8).unwrap());
        let addr = listener.local_addr().unwrap();
        r.submit(
            3,
            IoOp::Accept {
                listener: Arc::clone(&listener),
                addr,
            },
        );
        r.submit(
            4,
            IoOp::Connect {
                socket: Arc::new(Socket::stream_for(&addr).unwrap()),
                addr,
            },
        );
        let done = collect(&mut r, 2);
        assert!(
            done.iter()
                .all(|c| matches!(c.result, Ok(IoDone::Socket(_))))
        );
    }

    #[test]
    fn a_cancelled_receive_frees_its_thread() {
        let listener = Socket::listen("127.0.0.1:0".parse().unwrap(), 8).unwrap();
        let client = Arc::new(Socket::connect(listener.local_addr().unwrap()).unwrap());
        let _server = listener.accept().unwrap();
        let mut r = Fallback::new(0, 1);
        r.submit(
            7,
            IoOp::Recv {
                socket: Arc::clone(&client),
                buf: IoBuf::Vec(vec![0; 16]),
            },
        );
        // A second job queues behind it on the single thread, and is cancelled before it starts.
        r.submit(
            8,
            IoOp::Recv {
                socket: client,
                buf: IoBuf::Vec(vec![0; 16]),
            },
        );
        std::thread::sleep(Duration::from_millis(20));
        r.cancel(8);
        r.cancel(7);
        r.cancel(99);
        let done = collect(&mut r, 2);
        for c in done {
            assert_eq!(c.result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            assert_eq!(c.buf.unwrap().len(), 16);
        }
        assert_eq!(r.in_flight(), 0);
    }

    #[test]
    fn a_nudge_ends_a_wait() {
        let mut r = Fallback::new(0, 1);
        let nudge = r.nudger();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            nudge.nudge();
        });
        let mut out = Vec::new();
        r.wait(None, &mut out).unwrap();
        t.join().unwrap();
        assert!(out.is_empty());
    }
}
