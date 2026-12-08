//! [`SimRuntime`]: the deterministic runtime.
//!
//! Every simulated core runs on the calling thread. The run is a loop over three kinds of step:
//!
//! 1. **Events that are due** (their virtual time has come) are processed one at a time, in time order and, for
//!    equal times, in the order they were scheduled: timers, I/O completions, connection attempts, data
//!    deliveries and cross-core messages.
//! 2. Otherwise, if tasks are ready, the seeded generator **picks one** (uniformly) and polls it, and the clock
//!    advances by a seeded poll cost.
//! 3. Otherwise the clock **jumps** to the next event. With no event left and the main task unfinished, the run is
//!    deadlocked and stops with [`SimError::Deadlock`].
//!
//! Files and TCP connections live in memory. Each operation's latency is drawn from the generator within the
//! configured range. Every scheduling choice and operation is written to the [`crate::trace`], so the same seed and
//! workload give the same bytes on every machine.

pub mod workloads;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crossdb_prims::rng::Xoshiro256StarStar;
use crossdb_sys::{Create, OpenOptions};

use crate::Runtime;
use crate::buf::Buf;
use crate::metrics::{CoreMetrics, MetricsSnapshot, ReactorKind};
use crate::remote::{self, RemoteHandle};
use crate::task::{self, JoinHandle, Polled, TaskExit, TaskId, TaskSet, WakeQueue};
use crate::trace::{self, Kind, Record, Trace};

/// An inclusive range of virtual nanoseconds.
pub type Range = (u64, u64);

/// How to run a simulation.
#[derive(Debug, Clone)]
pub struct SimConfig {
    pub seed: u64,
    /// Simulated cores. Default 2.
    pub cores: usize,
    /// Virtual time one poll costs. Default 1–10 µs.
    pub poll_cost: Range,
    /// File read latency. Default 20–200 µs.
    pub file_read: Range,
    /// File write latency. Default 20–200 µs.
    pub file_write: Range,
    /// Flush latency (also added to a write-then-flush). Default 0.5–5 ms.
    pub file_sync: Range,
    /// Connect and data-delivery latency. Default 10–100 µs.
    pub network: Range,
    /// Cross-core message latency. Default 1–20 µs.
    pub message: Range,
    /// The run stops with [`SimError::PollLimit`] after this many polls. Default 10 million.
    pub max_polls: u64,
}

impl Default for SimConfig {
    fn default() -> SimConfig {
        SimConfig {
            seed: 0,
            cores: 2,
            poll_cost: (1_000, 10_000),
            file_read: (20_000, 200_000),
            file_write: (20_000, 200_000),
            file_sync: (500_000, 5_000_000),
            network: (10_000, 100_000),
            message: (1_000, 20_000),
            max_polls: 10_000_000,
        }
    }
}

impl SimConfig {
    pub fn with_seed(seed: u64) -> SimConfig {
        SimConfig {
            seed,
            ..SimConfig::default()
        }
    }
}

/// Why a simulation stopped without its main task's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimError {
    /// No task was ready and no event was pending, but the main task had not finished.
    Deadlock {
        time: Duration,
        alive: usize,
    },
    PollLimit {
        polls: u64,
    },
    /// The configuration was refused.
    Config(String),
}

impl std::fmt::Display for SimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SimError::Deadlock { time, alive } => write!(
                f,
                "deadlock at {} ns: {alive} task(s) alive, none ready, no event pending",
                time.as_nanos()
            ),
            SimError::PollLimit { polls } => write!(f, "stopped after {polls} polls"),
            SimError::Config(why) => write!(f, "invalid simulation: {why}"),
        }
    }
}

impl std::error::Error for SimError {}

/// A finished simulation.
#[derive(Debug)]
pub struct SimOutcome<T> {
    /// The main task's output, or why there is none.
    pub output: Result<T, SimError>,
    pub trace: Trace,
    pub metrics: MetricsSnapshot,
    /// Virtual time at the end.
    pub end_time: Duration,
    pub polls: u64,
}

struct SimTimer {
    task: u32,
    core: u16,
    deadline: u64,
    fired: Cell<bool>,
    dropped: Cell<bool>,
    waker: RefCell<Option<Waker>>,
}

type Message = Box<dyn FnOnce(SimRuntime)>;

enum SimEvent {
    Timer(Rc<SimTimer>),
    /// Try to finish operation `n` now.
    Finish(u64),
    Connect(u64),
    Deliver(u64),
    Message {
        core: usize,
        from: usize,
        run: Message,
    },
}

#[derive(Default)]
struct Pipe {
    data: VecDeque<u8>,
    writer_closed: bool,
    reader_closed: bool,
    waiting: VecDeque<u64>,
}

struct ListenerState {
    backlog: VecDeque<SimStream>,
    waiting: VecDeque<u64>,
    open: bool,
}

type FileData = Rc<RefCell<Vec<u8>>>;

enum Work {
    Read {
        file: FileData,
        buf: Buf,
        at: u64,
    },
    Write {
        file: FileData,
        buf: Buf,
        at: u64,
        writable: bool,
    },
    Sync,
    Accept {
        listener: Rc<RefCell<ListenerState>>,
    },
    Connect {
        addr: SocketAddr,
    },
    Send {
        pipe: Rc<RefCell<Pipe>>,
        buf: Buf,
    },
    Recv {
        pipe: Rc<RefCell<Pipe>>,
        buf: Buf,
    },
}

enum Done {
    Bytes(usize),
    Unit,
    Stream(SimStream),
}

struct SimOp {
    task: u32,
    core: u16,
    work: Option<Work>,
    result: Option<(io::Result<Done>, Option<Buf>)>,
    waker: Option<Waker>,
    started: u64,
}

struct Sim {
    config: SimConfig,
    now: Cell<u64>,
    rng: RefCell<Xoshiro256StarStar>,
    trace: RefCell<trace::Writer>,
    tasks: RefCell<TaskSet>,
    ready: RefCell<Vec<TaskId>>,
    queue: Arc<WakeQueue>,
    /// The task being polled: number and core.
    current: Cell<Option<(u32, u16)>>,
    next_task: Cell<u32>,
    next_op: Cell<u64>,
    next_seq: Cell<u64>,
    events: RefCell<BTreeMap<(u64, u64), SimEvent>>,
    ops: RefCell<HashMap<u64, SimOp>>,
    files: RefCell<HashMap<PathBuf, FileData>>,
    listeners: RefCell<HashMap<SocketAddr, Rc<RefCell<ListenerState>>>>,
    next_port: Cell<u16>,
    metrics: Vec<Arc<CoreMetrics>>,
    polls: Cell<u64>,
}

/// A simulated core's handle. Cloning is cheap.
#[derive(Clone)]
pub struct SimRuntime {
    sim: Rc<Sim>,
    core: usize,
}

/// A file in the simulator's memory.
pub struct SimFile {
    data: FileData,
    writable: bool,
}

/// A simulated listening socket. Dropping it refuses later connections.
pub struct SimListener {
    addr: SocketAddr,
    state: Rc<RefCell<ListenerState>>,
    sim: Weak<Sim>,
}

/// One end of a simulated TCP connection. Dropping it closes the connection: the peer reads end-of-stream and its
/// sends fail with a broken pipe.
pub struct SimStream {
    inbound: Rc<RefCell<Pipe>>,
    outbound: Rc<RefCell<Pipe>>,
    sim: Weak<Sim>,
}

impl Drop for SimListener {
    fn drop(&mut self) {
        let waiting: Vec<u64> = {
            let mut st = self.state.borrow_mut();
            st.open = false;
            st.backlog.clear();
            st.waiting.drain(..).collect()
        };
        if let Some(sim) = self.sim.upgrade() {
            sim.listeners.borrow_mut().remove(&self.addr);
            for n in waiting {
                sim.schedule(0, SimEvent::Finish(n));
            }
        }
    }
}

impl Drop for SimStream {
    fn drop(&mut self) {
        self.inbound.borrow_mut().reader_closed = true;
        let waiting: Vec<u64> = {
            let mut out = self.outbound.borrow_mut();
            out.writer_closed = true;
            out.waiting.drain(..).collect()
        };
        if let Some(sim) = self.sim.upgrade() {
            for n in waiting {
                sim.schedule(0, SimEvent::Finish(n));
            }
        }
    }
}

impl Sim {
    fn now(&self) -> u64 {
        self.now.get()
    }

    fn draw(&self, range: Range) -> u64 {
        self.rng
            .borrow_mut()
            .in_range(range.0, range.1.max(range.0))
    }

    fn record(&self, kind: Kind, core: u16, task: u32, a: u64, b: u32) {
        self.trace.borrow_mut().push(Record {
            time: self.now(),
            kind,
            core,
            task,
            a,
            b,
        });
    }

    fn schedule(&self, delay: u64, event: SimEvent) {
        let seq = self.next_seq.get();
        self.next_seq.set(seq + 1);
        let at = self.now().saturating_add(delay);
        self.events.borrow_mut().insert((at, seq), event);
    }

    fn spawn_on<F>(&self, core: usize, parent: u64, future: F) -> (JoinHandle<F::Output>, u32)
    where
        F: Future + 'static,
        F::Output: 'static,
    {
        let (task, handle) = task::wrap(future);
        let number = self.next_task.get();
        self.next_task.set(number + 1);
        self.tasks.borrow_mut().insert(task, number, core);
        self.record(Kind::Spawn, core as u16, number, parent, 0);
        CoreMetrics::add(&self.metrics[core].tasks_spawned, 1);
        (handle, number)
    }

    fn submit(&self, core: u16, work: Work, kind: u32) -> u64 {
        let n = self.next_op.get();
        self.next_op.set(n + 1);
        let (task, _) = self.current.get().unwrap_or((trace::NO_TASK, core));
        self.record(Kind::IoSubmit, core, task, n, kind);
        CoreMetrics::add(&self.metrics[usize::from(core)].io_submitted, 1);
        let (delay, event) = match &work {
            Work::Read { .. } => (self.draw(self.config.file_read), SimEvent::Finish(n)),
            Work::Write { .. } if kind == 5 => {
                let d = self.draw(self.config.file_write) + self.draw(self.config.file_sync);
                (d, SimEvent::Finish(n))
            }
            Work::Write { .. } => (self.draw(self.config.file_write), SimEvent::Finish(n)),
            Work::Sync => (self.draw(self.config.file_sync), SimEvent::Finish(n)),
            Work::Accept { .. } | Work::Recv { .. } => (0, SimEvent::Finish(n)),
            Work::Connect { .. } => (self.draw(self.config.network), SimEvent::Connect(n)),
            Work::Send { .. } => (self.draw(self.config.network), SimEvent::Deliver(n)),
        };
        self.ops.borrow_mut().insert(
            n,
            SimOp {
                task,
                core,
                work: Some(work),
                result: None,
                waker: None,
                started: self.now(),
            },
        );
        self.schedule(delay, event);
        n
    }

    fn complete(&self, n: u64, result: io::Result<Done>, buf: Option<Buf>) {
        let waker = {
            let mut ops = self.ops.borrow_mut();
            let Some(op) = ops.get_mut(&n) else {
                return;
            };
            let code = match &result {
                Ok(Done::Bytes(b)) => i32::try_from(*b).unwrap_or(i32::MAX),
                Ok(_) => 0,
                Err(e) => trace::error_code::of(e.kind()),
            };
            self.record(Kind::IoComplete, op.core, op.task, n, code as u32);
            let m = &self.metrics[usize::from(op.core)];
            CoreMetrics::add(&m.io_completed, 1);
            m.io_latency.record(self.now() - op.started);
            op.result = Some((result, buf));
            op.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    /// Takes the work of operation `n`, if it is still wanted.
    fn take_work(&self, n: u64) -> Option<Work> {
        self.ops.borrow_mut().get_mut(&n)?.work.take()
    }

    fn put_back(&self, n: u64, work: Work) {
        if let Some(op) = self.ops.borrow_mut().get_mut(&n) {
            op.work = Some(work);
        }
    }

    fn process(self: &Rc<Sim>, event: SimEvent) {
        match event {
            SimEvent::Timer(t) => {
                if t.dropped.get() {
                    return;
                }
                t.fired.set(true);
                self.record(Kind::TimerFired, t.core, t.task, t.deadline, 0);
                let w = t.waker.borrow_mut().take();
                if let Some(w) = w {
                    w.wake();
                }
            }
            SimEvent::Message { core, from, run } => {
                let rt = SimRuntime {
                    sim: Rc::clone(self),
                    core,
                };
                CoreMetrics::add(&self.metrics[core].messages_received, 1);
                let before = self.next_task.get();
                run(rt);
                self.record(Kind::Message, core as u16, before, from as u64, 0);
            }
            SimEvent::Finish(n) => self.finish(n),
            SimEvent::Connect(n) => {
                let Some(Work::Connect { addr }) = self.take_work(n) else {
                    return;
                };
                let listener = self.listeners.borrow().get(&addr).cloned();
                let Some(listener) = listener else {
                    self.complete(n, Err(io::ErrorKind::ConnectionRefused.into()), None);
                    return;
                };
                let a = Rc::new(RefCell::new(Pipe::default()));
                let b = Rc::new(RefCell::new(Pipe::default()));
                let client = SimStream {
                    inbound: Rc::clone(&a),
                    outbound: Rc::clone(&b),
                    sim: Rc::downgrade(self),
                };
                let server = SimStream {
                    inbound: b,
                    outbound: a,
                    sim: Rc::downgrade(self),
                };
                let waiter = {
                    let mut l = listener.borrow_mut();
                    l.backlog.push_back(server);
                    l.waiting.pop_front()
                };
                if let Some(w) = waiter {
                    self.schedule(0, SimEvent::Finish(w));
                }
                self.complete(n, Ok(Done::Stream(client)), None);
            }
            SimEvent::Deliver(n) => {
                let Some(Work::Send { pipe, buf }) = self.take_work(n) else {
                    return;
                };
                let waiting: Vec<u64> = {
                    let mut p = pipe.borrow_mut();
                    if p.reader_closed {
                        drop(p);
                        self.complete(n, Err(io::ErrorKind::BrokenPipe.into()), Some(buf));
                        return;
                    }
                    p.data.extend(buf.iter());
                    p.waiting.drain(..).collect()
                };
                for w in waiting {
                    self.schedule(0, SimEvent::Finish(w));
                }
                let len = buf.len();
                self.complete(n, Ok(Done::Bytes(len)), Some(buf));
            }
        }
    }

    fn finish(self: &Rc<Sim>, n: u64) {
        let Some(work) = self.take_work(n) else {
            return;
        };
        match work {
            Work::Read { file, mut buf, at } => {
                let data = file.borrow();
                let start = usize::try_from(at).unwrap_or(usize::MAX).min(data.len());
                let len = buf.len().min(data.len() - start);
                buf[..len].copy_from_slice(&data[start..start + len]);
                drop(data);
                self.complete(n, Ok(Done::Bytes(len)), Some(buf));
            }
            Work::Write {
                file,
                buf,
                at,
                writable,
            } => {
                if !writable {
                    self.complete(n, Err(io::ErrorKind::PermissionDenied.into()), Some(buf));
                    return;
                }
                let mut data = file.borrow_mut();
                let start = at as usize;
                if data.len() < start + buf.len() {
                    data.resize(start + buf.len(), 0);
                }
                data[start..start + buf.len()].copy_from_slice(&buf);
                drop(data);
                let len = buf.len();
                self.complete(n, Ok(Done::Bytes(len)), Some(buf));
            }
            Work::Sync => self.complete(n, Ok(Done::Unit), None),
            Work::Accept { listener } => {
                let next = listener.borrow_mut().backlog.pop_front();
                match next {
                    Some(stream) => self.complete(n, Ok(Done::Stream(stream)), None),
                    None if !listener.borrow().open => {
                        self.complete(n, Err(io::ErrorKind::ConnectionAborted.into()), None)
                    }
                    None => {
                        listener.borrow_mut().waiting.push_back(n);
                        self.put_back(n, Work::Accept { listener });
                    }
                }
            }
            Work::Recv { pipe, mut buf } => {
                let mut p = pipe.borrow_mut();
                if p.data.is_empty() && !p.writer_closed {
                    p.waiting.push_back(n);
                    drop(p);
                    self.put_back(n, Work::Recv { pipe, buf });
                    return;
                }
                let len = buf.len().min(p.data.len());
                for (dst, src) in buf[..len].iter_mut().zip(p.data.drain(..len)) {
                    *dst = src;
                }
                drop(p);
                self.complete(n, Ok(Done::Bytes(len)), Some(buf));
            }
            work @ (Work::Connect { .. } | Work::Send { .. }) => self.put_back(n, work),
        }
    }

    fn cancel(&self, n: u64) {
        let op = self.ops.borrow_mut().remove(&n);
        if let Some(op) = op
            && op.result.is_none()
        {
            self.record(Kind::IoCancel, op.core, op.task, n, 0);
        }
    }
}

/// The future of one simulated operation.
struct SimIo {
    sim: Rc<Sim>,
    core: u16,
    kind: u32,
    work: Option<Work>,
    number: Option<u64>,
    finished: bool,
}

impl Future for SimIo {
    type Output = (io::Result<Done>, Option<Buf>);

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Some(work) = self.work.take() {
            let n = self.sim.submit(self.core, work, self.kind);
            self.number = Some(n);
        }
        let n = self.number.expect("submitted");
        let mut ops = self.sim.ops.borrow_mut();
        let op = ops
            .get_mut(&n)
            .expect("an operation lives until its future takes it");
        match op.result.take() {
            Some(result) => {
                ops.remove(&n);
                drop(ops);
                self.finished = true;
                Poll::Ready(result)
            }
            None => {
                op.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

impl Drop for SimIo {
    fn drop(&mut self) {
        if let (Some(n), false) = (self.number, self.finished) {
            self.sim.cancel(n);
        }
    }
}

/// The future of [`Runtime::sleep`] in the simulator.
struct SimSleep {
    sim: Rc<Sim>,
    core: u16,
    deadline: u64,
    timer: Option<Rc<SimTimer>>,
}

impl Future for SimSleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if let Some(t) = &self.timer {
            if t.fired.get() {
                return Poll::Ready(());
            }
            *t.waker.borrow_mut() = Some(cx.waker().clone());
            return Poll::Pending;
        }
        if self.sim.now() >= self.deadline {
            return Poll::Ready(());
        }
        let (task, _) = self
            .sim
            .current
            .get()
            .unwrap_or((trace::NO_TASK, self.core));
        let timer = Rc::new(SimTimer {
            task,
            core: self.core,
            deadline: self.deadline,
            fired: Cell::new(false),
            dropped: Cell::new(false),
            waker: RefCell::new(Some(cx.waker().clone())),
        });
        self.sim
            .record(Kind::TimerSet, self.core, task, self.deadline, 0);
        let delay = self.deadline - self.sim.now();
        self.sim.schedule(delay, SimEvent::Timer(Rc::clone(&timer)));
        self.timer = Some(timer);
        Poll::Pending
    }
}

impl Drop for SimSleep {
    fn drop(&mut self) {
        if let Some(t) = &self.timer {
            t.dropped.set(true);
        }
    }
}

impl SimRuntime {
    /// Runs `make(core 0's handle)` as the main task until it finishes, deadlocks or hits the poll limit, then drops
    /// every task still alive and returns the output with the trace and metrics.
    pub fn run<F, Fut>(config: SimConfig, make: F) -> SimOutcome<Fut::Output>
    where
        F: FnOnce(SimRuntime) -> Fut,
        Fut: Future + 'static,
        Fut::Output: 'static,
    {
        let cores = config.cores;
        let header = trace::Header {
            seed: config.seed,
            cores: cores as u32,
        };
        let empty = |error: SimError| SimOutcome {
            output: Err(error),
            trace: {
                let mut w = trace::Writer::new(header);
                w.push(Record {
                    time: 0,
                    kind: Kind::End,
                    core: 0,
                    task: trace::NO_TASK,
                    a: 0,
                    b: 0,
                });
                w.finish()
            },
            metrics: MetricsSnapshot { cores: Vec::new() },
            end_time: Duration::ZERO,
            polls: 0,
        };
        if cores == 0 || cores > usize::from(u16::MAX) {
            return empty(SimError::Config(format!(
                "cores must be 1 to 65535, not {cores}"
            )));
        }
        let queue = Arc::new(WakeQueue::default());
        let sim = Rc::new(Sim {
            rng: RefCell::new(Xoshiro256StarStar::seed_from_u64(config.seed)),
            trace: RefCell::new(trace::Writer::new(header)),
            tasks: RefCell::new(TaskSet::new(Arc::clone(&queue))),
            ready: RefCell::new(Vec::new()),
            queue,
            now: Cell::new(0),
            current: Cell::new(None),
            next_task: Cell::new(0),
            next_op: Cell::new(0),
            next_seq: Cell::new(0),
            events: RefCell::new(BTreeMap::new()),
            ops: RefCell::new(HashMap::new()),
            files: RefCell::new(HashMap::new()),
            listeners: RefCell::new(HashMap::new()),
            next_port: Cell::new(40_000),
            metrics: (0..cores)
                .map(|c| Arc::new(CoreMetrics::new(c, ReactorKind::Simulated)))
                .collect(),
            polls: Cell::new(0),
            config,
        });
        let rt = SimRuntime {
            sim: Rc::clone(&sim),
            core: 0,
        };
        let (main, _) = sim.spawn_on(0, u64::MAX, make(rt));
        let result = sim.run_loop(&main);
        // Drop every task still alive, recording each, then any they spawned while being dropped.
        let alive = sim.tasks.borrow().live();
        loop {
            let tasks = sim.tasks.borrow_mut().take_all();
            if tasks.is_empty() {
                break;
            }
            for (number, core, _) in &tasks {
                sim.record(Kind::Drop, *core as u16, *number, 0, trace::DROP_SHUTDOWN);
            }
            drop(tasks);
        }
        sim.record(Kind::End, 0, trace::NO_TASK, sim.polls.get(), alive as u32);
        let output = result.and_then(|()| {
            let mut main = std::pin::pin!(main);
            match main.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
                Poll::Ready(Ok(v)) => Ok(v),
                _ => Err(SimError::Deadlock {
                    time: Duration::from_nanos(sim.now()),
                    alive,
                }),
            }
        });
        // Free everything the simulation still holds (listeners, events with messages) before taking the trace.
        sim.events.borrow_mut().clear();
        sim.listeners.borrow_mut().clear();
        sim.ops.borrow_mut().clear();
        let trace =
            std::mem::replace(&mut *sim.trace.borrow_mut(), trace::Writer::new(header)).finish();
        SimOutcome {
            output,
            trace,
            metrics: MetricsSnapshot {
                cores: sim.metrics.iter().map(|m| m.snapshot()).collect(),
            },
            end_time: Duration::from_nanos(sim.now()),
            polls: sim.polls.get(),
        }
    }
}

impl Sim {
    fn run_loop<T>(self: &Rc<Sim>, main: &JoinHandle<T>) -> Result<(), SimError> {
        let mut woken = Vec::new();
        loop {
            self.queue.drain(&mut woken);
            {
                let mut tasks = self.tasks.borrow_mut();
                let mut ready = self.ready.borrow_mut();
                for id in woken.drain(..) {
                    if tasks.mark_queued(id) {
                        ready.push(id);
                    }
                }
            }
            if main.is_finished() {
                return Ok(());
            }
            if self.polls.get() >= self.config.max_polls {
                return Err(SimError::PollLimit {
                    polls: self.polls.get(),
                });
            }
            let due = {
                let mut events = self.events.borrow_mut();
                match events.first_key_value() {
                    Some((&(at, _), _)) if at <= self.now() => events.pop_first().map(|(_, e)| e),
                    _ => None,
                }
            };
            if let Some(event) = due {
                self.process(event);
                continue;
            }
            let pick = {
                let mut ready = self.ready.borrow_mut();
                if ready.is_empty() {
                    None
                } else {
                    let len = ready.len();
                    let index = self.rng.borrow_mut().below(len as u64) as usize;
                    Some((ready.swap_remove(index), len, index))
                }
            };
            if let Some((id, len, index)) = pick {
                self.poll_task(id, len, index);
                continue;
            }
            let next = self
                .events
                .borrow()
                .first_key_value()
                .map(|(&(at, _), _)| at);
            match next {
                Some(at) => self.now.set(at),
                None => {
                    return Err(SimError::Deadlock {
                        time: Duration::from_nanos(self.now()),
                        alive: self.tasks.borrow().live(),
                    });
                }
            }
        }
    }

    fn poll_task(&self, id: TaskId, ready: usize, index: usize) {
        let (number, core) = {
            let tasks = self.tasks.borrow();
            (tasks.number(id), tasks.core(id))
        };
        let (Some(number), Some(core)) = (number, core) else {
            return;
        };
        let Some((mut future, waker)) = self.tasks.borrow_mut().begin_poll(id) else {
            return;
        };
        self.record(Kind::Poll, core as u16, number, ready as u64, index as u32);
        self.current.set(Some((number, core as u16)));
        let polled = future.as_mut().poll(&mut Context::from_waker(&waker));
        self.current.set(None);
        let cost = self.draw(self.config.poll_cost);
        let m = &self.metrics[core];
        CoreMetrics::add(&m.polls, 1);
        m.poll_time.record(cost);
        let result = match polled {
            Poll::Pending => Polled::Pending,
            Poll::Ready(exit) => Polled::Exited(exit),
        };
        match result {
            Polled::Exited(TaskExit::Finished) => {
                CoreMetrics::add(&m.tasks_completed, 1);
                self.record(Kind::Finish, core as u16, number, 0, 0);
            }
            Polled::Exited(TaskExit::Aborted) => {
                self.record(Kind::Drop, core as u16, number, 0, trace::DROP_ABORTED);
            }
            _ => {}
        }
        self.tasks
            .borrow_mut()
            .finish_poll(id, future, matches!(result, Polled::Exited(_)));
        self.polls.set(self.polls.get() + 1);
        self.now.set(self.now() + cost);
    }
}

fn bytes(done: Done) -> usize {
    match done {
        Done::Bytes(n) => n,
        _ => 0,
    }
}

impl SimRuntime {
    fn io(&self, kind: u32, work: Work) -> SimIo {
        SimIo {
            sim: Rc::clone(&self.sim),
            core: self.core as u16,
            kind,
            work: Some(work),
            number: None,
            finished: false,
        }
    }

    fn buffer_io(
        &self,
        kind: u32,
        work: Work,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        let fut = self.io(kind, work);
        async move {
            let (result, buf) = fut.await;
            (result.map(bytes), buf.unwrap_or_default())
        }
    }
}

impl Runtime for SimRuntime {
    type File = SimFile;
    type Listener = SimListener;
    type Stream = SimStream;

    fn core(&self) -> usize {
        self.core
    }

    fn cores(&self) -> usize {
        self.sim.config.cores
    }

    fn reactor(&self) -> ReactorKind {
        ReactorKind::Simulated
    }

    fn now(&self) -> Duration {
        Duration::from_nanos(self.sim.now())
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + 'static {
        let d = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        SimSleep {
            sim: Rc::clone(&self.sim),
            core: self.core as u16,
            deadline: self.sim.now().saturating_add(d),
            timer: None,
        }
    }

    fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + 'static,
        F::Output: 'static,
    {
        let parent = self
            .sim
            .current
            .get()
            .map_or(u64::MAX, |(n, _)| u64::from(n));
        self.sim.spawn_on(self.core, parent, future).0
    }

    fn submit_to<F, Fut>(&self, core: usize, make: F) -> RemoteHandle<Fut::Output>
    where
        F: FnOnce(Self) -> Fut + Send + 'static,
        Fut: Future + 'static,
        Fut::Output: Send + 'static,
    {
        assert!(
            core < self.cores(),
            "core {core} does not exist ({} cores)",
            self.cores()
        );
        let (tx, rx) = remote::channel();
        let run: Message = Box::new(move |rt: SimRuntime| {
            let fut = make(rt.clone());
            rt.sim
                .spawn_on(rt.core, u64::MAX, async move { tx.send(fut.await) });
        });
        if core == self.core {
            run(self.clone());
        } else {
            CoreMetrics::add(&self.sim.metrics[self.core].messages_sent, 1);
            let delay = self.sim.draw(self.sim.config.message);
            self.sim.schedule(
                delay,
                SimEvent::Message {
                    core,
                    from: self.core,
                    run,
                },
            );
        }
        rx
    }

    fn random_u64(&self) -> u64 {
        self.sim.rng.borrow_mut().next_u64()
    }

    fn metrics(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            cores: self.sim.metrics.iter().map(|m| m.snapshot()).collect(),
        }
    }

    fn open(&self, path: &Path, options: &OpenOptions) -> io::Result<SimFile> {
        let mut files = self.sim.files.borrow_mut();
        let existing = files.get(path).cloned();
        let data = match (options.create, existing) {
            (Create::New, Some(_)) => return Err(io::ErrorKind::AlreadyExists.into()),
            (Create::Existing, None) => return Err(io::ErrorKind::NotFound.into()),
            (Create::Truncate, Some(d)) => {
                d.borrow_mut().clear();
                d
            }
            (_, Some(d)) => d,
            (_, None) => {
                let d: FileData = Rc::default();
                files.insert(path.to_path_buf(), Rc::clone(&d));
                d
            }
        };
        Ok(SimFile {
            data,
            writable: options.write,
        })
    }

    fn file_len(&self, file: &SimFile) -> io::Result<u64> {
        Ok(file.data.borrow().len() as u64)
    }

    fn read_at(
        &self,
        file: &SimFile,
        buf: Buf,
        at: u64,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        self.buffer_io(
            1,
            Work::Read {
                file: Rc::clone(&file.data),
                buf,
                at,
            },
        )
    }

    fn write_at(
        &self,
        file: &SimFile,
        buf: Buf,
        at: u64,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        self.buffer_io(
            2,
            Work::Write {
                file: Rc::clone(&file.data),
                buf,
                at,
                writable: file.writable,
            },
        )
    }

    fn write_at_and_sync(
        &self,
        file: &SimFile,
        buf: Buf,
        at: u64,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        self.buffer_io(
            5,
            Work::Write {
                file: Rc::clone(&file.data),
                buf,
                at,
                writable: file.writable,
            },
        )
    }

    fn sync(
        &self,
        _file: &SimFile,
        data_only: bool,
    ) -> impl Future<Output = io::Result<()>> + 'static {
        let fut = self.io(if data_only { 3 } else { 4 }, Work::Sync);
        async move { fut.await.0.map(|_| ()) }
    }

    fn listen(&self, addr: SocketAddr) -> io::Result<SimListener> {
        let mut addr = addr;
        let mut listeners = self.sim.listeners.borrow_mut();
        if addr.port() == 0 {
            loop {
                let port = self.sim.next_port.get();
                self.sim
                    .next_port
                    .set(port.checked_add(1).unwrap_or(40_000));
                addr.set_port(port);
                if !listeners.contains_key(&addr) {
                    break;
                }
            }
        } else if listeners.contains_key(&addr) {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        let state = Rc::new(RefCell::new(ListenerState {
            backlog: VecDeque::new(),
            waiting: VecDeque::new(),
            open: true,
        }));
        listeners.insert(addr, Rc::clone(&state));
        Ok(SimListener {
            addr,
            state,
            sim: Rc::downgrade(&self.sim),
        })
    }

    fn listener_addr(&self, listener: &SimListener) -> io::Result<SocketAddr> {
        Ok(listener.addr)
    }

    fn accept(
        &self,
        listener: &SimListener,
    ) -> impl Future<Output = io::Result<SimStream>> + 'static {
        let fut = self.io(
            6,
            Work::Accept {
                listener: Rc::clone(&listener.state),
            },
        );
        async move {
            match fut.await.0? {
                Done::Stream(s) => Ok(s),
                _ => Err(io::Error::other("accept completed without a connection")),
            }
        }
    }

    fn connect(&self, addr: SocketAddr) -> impl Future<Output = io::Result<SimStream>> + 'static {
        let fut = self.io(7, Work::Connect { addr });
        async move {
            match fut.await.0? {
                Done::Stream(s) => Ok(s),
                _ => Err(io::Error::other("connect completed without a connection")),
            }
        }
    }

    fn send(
        &self,
        stream: &SimStream,
        buf: Buf,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        self.buffer_io(
            8,
            Work::Send {
                pipe: Rc::clone(&stream.outbound),
                buf,
            },
        )
    }

    fn recv(
        &self,
        stream: &SimStream,
        buf: Buf,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        self.buffer_io(
            9,
            Work::Recv {
                pipe: Rc::clone(&stream.inbound),
                buf,
            },
        )
    }
}
