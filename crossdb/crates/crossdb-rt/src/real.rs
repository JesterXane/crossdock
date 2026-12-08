//! [`RealRuntime`]: thread-per-core on the OS.
//!
//! [`RealRuntime::block_on`] starts one thread per core, pins each to a CPU, and gives each its own task set, run
//! queue, timing wheel, operation table and reactor. Cores share nothing mutable except:
//!
//! - their [`WakeQueue`]s, through which wakers (from any thread) queue tasks and nudge a parked core;
//! - one single-producer, single-consumer ring per ordered pair of cores, which carries [`Runtime::submit_to`]
//!   messages; a full ring spills into a local overflow queue that is retried every turn;
//! - their metrics, which any core may read.
//!
//! One turn of a core's loop: run the messages that arrived, queue the woken tasks, poll up to `poll_budget`
//! tasks, fire due timers, then wait in the reactor (not at all if tasks are ready; otherwise until the next timer
//! or a nudge) and deliver the completions to the operations' futures.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use crossdb_prims::rng::Xoshiro256StarStar;
use crossdb_prims::spsc::{self, Consumer, Producer};
use crossdb_sys::events::{Event, EventSink, NoopSink};
use crossdb_sys::net::Socket;
use crossdb_sys::{DirectFile, FileIo, IoBuf, OpenOptions};

use crate::Runtime;
use crate::buf::{Buf, Pool, RegTag};
use crate::metrics::{CoreMetrics, MetricsSnapshot, ReactorKind};
use crate::reactor::{FileRef, IoCompletion, IoDone, IoOp, Reactor};
use crate::remote::{self, RemoteHandle};
use crate::task::{self, JoinHandle, TaskId, TaskSet, WakeQueue};
use crate::wheel::{TimerKey, TimingWheel, WheelConfig};

/// Which reactor to run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReactorChoice {
    /// io_uring on Linux if the probe accepts the kernel, IOCP on Windows, otherwise the fallback.
    Auto,
    /// io_uring or an error.
    IoUring,
    /// IOCP or an error.
    Iocp,
    /// The thread-pool fallback, even where a completion interface exists.
    Fallback,
}

impl ReactorChoice {
    pub fn label(self) -> &'static str {
        match self {
            ReactorChoice::Auto => "auto",
            ReactorChoice::IoUring => "io_uring",
            ReactorChoice::Iocp => "iocp",
            ReactorChoice::Fallback => "fallback",
        }
    }
}

/// How to start a [`RealRuntime`].
#[derive(Clone)]
pub struct RuntimeConfig {
    /// Cores (threads). Default: the CPUs available to the process.
    pub cores: usize,
    /// Pin core `i` to CPU `i` modulo the CPU count. Default: on. A pin that fails is reported in the
    /// `runtime.reactor` event (`pinned=false`) and the core runs unpinned.
    pub pin_threads: bool,
    pub reactor: ReactorChoice,
    /// io_uring submission queue entries per core. Default 256.
    pub ring_entries: u32,
    /// Timer wheel shape. Default: 1 ms ticks, 6 levels of 64 slots.
    pub wheel: WheelConfig,
    /// Fallback threads per core. Default 32.
    pub blocking_threads: usize,
    /// Registered buffers per core (io_uring). Default 32.
    pub registered_buffers: usize,
    /// Size of each registered buffer. Default 16 KiB.
    pub registered_buffer_size: usize,
    /// Registered file slots per core (io_uring). Default 1024.
    pub registered_files: u32,
    /// Capacity of each core-to-core message ring. Default 1024.
    pub message_capacity: usize,
    /// Tasks polled per turn before the core checks timers and I/O again. Default 128.
    pub poll_budget: usize,
    /// Where the runtime's events go. Default: dropped.
    pub events: Arc<dyn EventSink>,
}

impl Default for RuntimeConfig {
    fn default() -> RuntimeConfig {
        RuntimeConfig {
            cores: crossdb_sys::thread::available_cpus(),
            pin_threads: true,
            reactor: ReactorChoice::Auto,
            ring_entries: 256,
            wheel: WheelConfig::default(),
            blocking_threads: 32,
            registered_buffers: 32,
            registered_buffer_size: 16 * 1024,
            registered_files: 1024,
            message_capacity: 1024,
            poll_budget: 128,
            events: Arc::new(NoopSink),
        }
    }
}

impl std::fmt::Debug for RuntimeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeConfig")
            .field("cores", &self.cores)
            .field("pin_threads", &self.pin_threads)
            .field("reactor", &self.reactor)
            .field("ring_entries", &self.ring_entries)
            .field("wheel", &self.wheel)
            .field("blocking_threads", &self.blocking_threads)
            .field("registered_buffers", &self.registered_buffers)
            .field("registered_buffer_size", &self.registered_buffer_size)
            .field("registered_files", &self.registered_files)
            .field("message_capacity", &self.message_capacity)
            .field("poll_budget", &self.poll_budget)
            .finish_non_exhaustive()
    }
}

type Message = Box<dyn FnOnce(&RealRuntime) + Send>;

struct Shared {
    cores: usize,
    start: Instant,
    kind: ReactorKind,
    shutdown: AtomicBool,
    failure: Mutex<Option<String>>,
    queues: Vec<Arc<WakeQueue>>,
    metrics: Vec<Arc<CoreMetrics>>,
}

impl Shared {
    fn stop(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        for q in &self.queues {
            q.notify();
        }
    }

    fn fail(&self, error: String) {
        let mut f = self.failure.lock().unwrap_or_else(|p| p.into_inner());
        f.get_or_insert(error);
        drop(f);
        self.stop();
    }
}

struct TimerEntry {
    fired: Cell<bool>,
    waker: RefCell<Option<Waker>>,
}

enum OpState {
    Free,
    Waiting(Option<Waker>),
    Done(io::Result<IoDone>, Option<IoBuf>),
    /// The future was dropped; the completion is discarded when it arrives.
    Abandoned,
}

struct OpSlot {
    generation: u32,
    state: OpState,
    started: Instant,
    reg: Option<RegTag>,
}

#[derive(Default)]
struct OpTable {
    slots: Vec<OpSlot>,
    free: Vec<u32>,
}

impl OpTable {
    fn alloc(&mut self, reg: Option<RegTag>) -> u64 {
        let index = match self.free.pop() {
            Some(i) => i,
            None => {
                self.slots.push(OpSlot {
                    generation: 0,
                    state: OpState::Free,
                    started: Instant::now(),
                    reg: None,
                });
                (self.slots.len() - 1) as u32
            }
        };
        let slot = &mut self.slots[index as usize];
        slot.generation = slot.generation.wrapping_add(1);
        slot.state = OpState::Waiting(None);
        slot.started = Instant::now();
        slot.reg = reg;
        (u64::from(slot.generation) << 32) | u64::from(index)
    }

    fn slot(&mut self, id: u64) -> Option<&mut OpSlot> {
        let slot = self.slots.get_mut((id & 0xFFFF_FFFF) as usize)?;
        (slot.generation == (id >> 32) as u32 && !matches!(slot.state, OpState::Free))
            .then_some(slot)
    }

    fn release(&mut self, id: u64) -> Option<RegTag> {
        let index = (id & 0xFFFF_FFFF) as u32;
        let slot = &mut self.slots[index as usize];
        slot.state = OpState::Free;
        self.free.push(index);
        slot.reg.take()
    }
}

struct CoreCtx {
    core: usize,
    shared: Arc<Shared>,
    queue: Arc<WakeQueue>,
    metrics: Arc<CoreMetrics>,
    wheel_config: WheelConfig,
    poll_budget: usize,
    tasks: RefCell<TaskSet>,
    run_queue: RefCell<VecDeque<TaskId>>,
    next_task: Cell<u32>,
    wheel: RefCell<TimingWheel<Rc<TimerEntry>>>,
    ops: RefCell<OpTable>,
    pool: Option<Rc<Pool>>,
    outboxes: RefCell<Vec<Option<Producer<Message>>>>,
    overflow: RefCell<Vec<VecDeque<Message>>>,
    inboxes: RefCell<Vec<Option<Consumer<Message>>>>,
    rng: RefCell<Xoshiro256StarStar>,
    // Last: dropped after everything that may still cancel operations.
    reactor: RefCell<Box<dyn Reactor>>,
}

/// A core's handle to the real runtime. Cloning is cheap; it is not `Send`.
#[derive(Clone)]
pub struct RealRuntime {
    ctx: Rc<CoreCtx>,
}

/// A file opened on a [`RealRuntime`] core.
pub struct RealFile {
    file: FileRef,
    ctx: Weak<CoreCtx>,
}

impl RealFile {
    /// The underlying file, for synchronous calls.
    pub fn direct(&self) -> &DirectFile {
        &self.file.file
    }

    /// The io_uring registered-file slot, if the file has one.
    pub fn registered_slot(&self) -> Option<u32> {
        self.file.slot
    }
}

impl Drop for RealFile {
    fn drop(&mut self) {
        if let (Some(slot), Some(ctx)) = (self.file.slot, self.ctx.upgrade()) {
            ctx.reactor.borrow_mut().release_file(slot);
        }
    }
}

/// A listening TCP socket on a [`RealRuntime`] core.
pub struct RealListener {
    socket: Arc<Socket>,
    addr: SocketAddr,
}

/// A connected TCP socket on a [`RealRuntime`] core.
pub struct RealStream {
    socket: Arc<Socket>,
}

impl RealStream {
    pub fn socket(&self) -> &Socket {
        &self.socket
    }
}

fn chosen(
    choice: ReactorChoice,
    events: &dyn EventSink,
) -> io::Result<(ReactorKind, Option<String>)> {
    match choice {
        ReactorChoice::Fallback => Ok((ReactorKind::Fallback, None)),
        ReactorChoice::IoUring => {
            #[cfg(target_os = "linux")]
            {
                match probe_uring(events) {
                    Ok(()) => Ok((ReactorKind::IoUring, None)),
                    Err(reason) => Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        format!("io_uring was requested but cannot be used: {reason}"),
                    )),
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = events;
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "io_uring was requested but exists only on Linux",
                ))
            }
        }
        ReactorChoice::Iocp => {
            #[cfg(windows)]
            {
                probe_iocp(events)
                    .map(|()| (ReactorKind::Iocp, None))
                    .map_err(|reason| {
                        io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!("IOCP was requested but cannot be used: {reason}"),
                        )
                    })
            }
            #[cfg(not(windows))]
            {
                let _ = events;
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "IOCP was requested but exists only on Windows",
                ))
            }
        }
        ReactorChoice::Auto => {
            #[cfg(target_os = "linux")]
            {
                Ok(match probe_uring(events) {
                    Ok(()) => (ReactorKind::IoUring, None),
                    Err(reason) => (
                        ReactorKind::Fallback,
                        Some(format!("io_uring unavailable: {reason}")),
                    ),
                })
            }
            #[cfg(windows)]
            {
                Ok(match probe_iocp(events) {
                    Ok(()) => (ReactorKind::Iocp, None),
                    Err(reason) => (
                        ReactorKind::Fallback,
                        Some(format!("IOCP unavailable: {reason}")),
                    ),
                })
            }
            #[cfg(not(any(target_os = "linux", windows)))]
            {
                let _ = events;
                Ok((
                    ReactorKind::Fallback,
                    Some("no completion interface is implemented for this OS".into()),
                ))
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn probe_uring(events: &dyn EventSink) -> Result<(), String> {
    match crossdb_sys::uring::probe() {
        Ok(report) => {
            events.emit(&Event::RuntimeProbe {
                interface: "io_uring",
                available: true,
                detail: format!(
                    "kernel {} features {:#x} ops {} optional {}",
                    report.kernel.as_deref().unwrap_or("unknown"),
                    report.features,
                    report.supported_ops.join(","),
                    if report.optional_ops.is_empty() {
                        "none".to_string()
                    } else {
                        report.optional_ops.join(",")
                    }
                ),
            });
            Ok(())
        }
        Err(e) => {
            events.emit(&Event::RuntimeProbe {
                interface: "io_uring",
                available: false,
                detail: e.to_string(),
            });
            Err(e.to_string())
        }
    }
}

#[cfg(windows)]
fn probe_iocp(events: &dyn EventSink) -> Result<(), String> {
    match crossdb_sys::iocp::Port::new() {
        Ok(_) => {
            events.emit(&Event::RuntimeProbe {
                interface: "iocp",
                available: true,
                detail: "CreateIoCompletionPort succeeded".into(),
            });
            Ok(())
        }
        Err(e) => {
            events.emit(&Event::RuntimeProbe {
                interface: "iocp",
                available: false,
                detail: e.to_string(),
            });
            Err(e.to_string())
        }
    }
}

fn build_reactor(
    kind: ReactorKind,
    core: usize,
    config: &RuntimeConfig,
) -> io::Result<Box<dyn Reactor>> {
    match kind {
        #[cfg(target_os = "linux")]
        ReactorKind::IoUring => {
            let uring = crate::reactor::uring::UringConfig {
                entries: config.ring_entries,
                buffers: config.registered_buffers,
                buffer_size: config.registered_buffer_size,
                files: config.registered_files,
            };
            Ok(Box::new(crate::reactor::uring::UringReactor::new(
                core,
                &uring,
                &*config.events,
            )?))
        }
        #[cfg(windows)]
        ReactorKind::Iocp => Ok(Box::new(crate::reactor::iocp::IocpReactor::new()?)),
        ReactorKind::Fallback => Ok(Box::new(crate::reactor::fallback::Fallback::new(
            core,
            config.blocking_threads,
        ))),
        other => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("the {} reactor does not exist on this OS", other.label()),
        )),
    }
}

/// What a core thread reports before it starts running.
type Started = Result<bool, String>;

struct Gate {
    go: Mutex<Option<bool>>,
    cv: Condvar,
}

impl Gate {
    fn wait(&self) -> bool {
        let mut g = self.go.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if let Some(go) = *g {
                return go;
            }
            g = self.cv.wait(g).unwrap_or_else(|p| p.into_inner());
        }
    }

    fn open(&self, go: bool) {
        *self.go.lock().unwrap_or_else(|p| p.into_inner()) = Some(go);
        self.cv.notify_all();
    }
}

struct CoreParts {
    outboxes: Vec<Option<Producer<Message>>>,
    inboxes: Vec<Option<Consumer<Message>>>,
}

fn rings(cores: usize, capacity: usize) -> Vec<CoreParts> {
    let mut parts: Vec<CoreParts> = (0..cores)
        .map(|_| CoreParts {
            outboxes: (0..cores).map(|_| None).collect(),
            inboxes: (0..cores).map(|_| None).collect(),
        })
        .collect();
    for from in 0..cores {
        for to in 0..cores {
            if from != to {
                let (p, c) = spsc::channel(capacity);
                parts[from].outboxes[to] = Some(p);
                parts[to].inboxes[from] = Some(c);
            }
        }
    }
    parts
}

impl RealRuntime {
    /// Starts the runtime, runs `make(core 0's handle)` on core 0, and returns its output once it finishes. Then
    /// every core stops: tasks still running are dropped (their I/O is cancelled and waited for) and the threads
    /// exit.
    ///
    /// Fails if the configuration is invalid, a forced reactor cannot be used, a core's reactor cannot be created,
    /// or a reactor fails while running. A panic in a task panics the core's thread and then this call.
    pub fn block_on<F, Fut>(config: RuntimeConfig, make: F) -> io::Result<Fut::Output>
    where
        F: FnOnce(RealRuntime) -> Fut + Send,
        Fut: Future + 'static,
        Fut::Output: Send,
    {
        if config.cores == 0 || config.cores > usize::from(u16::MAX) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("cores must be 1 to 65535, not {}", config.cores),
            ));
        }
        if config.message_capacity == 0 || config.poll_budget == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "message_capacity and poll_budget must be at least 1",
            ));
        }
        config
            .wheel
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let (kind, reason) = chosen(config.reactor, &*config.events)?;
        config
            .events
            .emit(&crossdb_prims::simd::dispatch_report().event());
        let cores = config.cores;
        let shared = Arc::new(Shared {
            cores,
            start: Instant::now(),
            kind,
            shutdown: AtomicBool::new(false),
            failure: Mutex::new(None),
            queues: (0..cores).map(|_| Arc::new(WakeQueue::default())).collect(),
            metrics: (0..cores)
                .map(|c| Arc::new(CoreMetrics::new(c, kind)))
                .collect(),
        });
        let gate = Gate {
            go: Mutex::new(None),
            cv: Condvar::new(),
        };
        let (started_tx, started_rx) = mpsc::channel::<Started>();
        let config = &config;
        let gate = &gate;
        let cpus = crossdb_sys::thread::available_cpus().max(1);
        let mut make = Some(make);
        let output = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for (core, parts) in rings(cores, config.message_capacity)
                .into_iter()
                .enumerate()
            {
                let shared = Arc::clone(&shared);
                let started = started_tx.clone();
                let main = if core == 0 { make.take() } else { None };
                let thread = std::thread::Builder::new()
                    .name(format!("crossdb-core{core}"))
                    .spawn_scoped(scope, move || {
                        core_thread(core, cpus, config, shared, parts, started, gate, main)
                    });
                match thread {
                    Ok(t) => handles.push(t),
                    Err(e) => {
                        gate.open(false);
                        return Err(io::Error::other(format!(
                            "could not start core thread {core}: {e}"
                        )));
                    }
                }
            }
            drop(started_tx);
            let mut pinned = true;
            let mut failure = None;
            for _ in 0..cores {
                match started_rx.recv() {
                    Ok(Ok(p)) => pinned &= p,
                    Ok(Err(e)) => {
                        failure.get_or_insert(e);
                    }
                    Err(_) => {
                        failure.get_or_insert("a core thread exited during start-up".to_string());
                    }
                }
            }
            if let Some(e) = failure {
                gate.open(false);
                for h in handles {
                    let _ = h.join();
                }
                return Err(io::Error::other(e));
            }
            config.events.emit(&Event::RuntimeReactor {
                reactor: kind.label(),
                requested: config.reactor.label(),
                cores: cores as u32,
                pinned: config.pin_threads && pinned,
                reason,
            });
            gate.open(true);
            let mut output = None;
            for h in handles {
                match h.join() {
                    Ok(Some(v)) => output = Some(v),
                    Ok(None) => {}
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            Ok(output)
        })?;
        if let Some(e) = shared
            .failure
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            return Err(io::Error::other(e));
        }
        output.ok_or_else(|| io::Error::other("core 0 stopped before its main future finished"))
    }

    /// The reactor that [`ReactorChoice::Auto`] would pick here, with the reason when it is the fallback. Emits the
    /// probe events and the `prims.dispatch` event to `events`.
    pub fn probe(events: &dyn EventSink) -> (ReactorKind, Option<String>) {
        // `Auto` never fails.
        let choice = chosen(ReactorChoice::Auto, events).unwrap_or((ReactorKind::Fallback, None));
        events.emit(&crossdb_prims::simd::dispatch_report().event());
        choice
    }
}

#[allow(clippy::too_many_arguments)]
fn core_thread<F, Fut>(
    core: usize,
    cpus: usize,
    config: &RuntimeConfig,
    shared: Arc<Shared>,
    parts: CoreParts,
    started: mpsc::Sender<Started>,
    gate: &Gate,
    main: Option<F>,
) -> Option<Fut::Output>
where
    F: FnOnce(RealRuntime) -> Fut,
    Fut: Future + 'static,
{
    let pinned =
        !config.pin_threads || crossdb_sys::thread::pin_current_thread(core % cpus).is_ok();
    let reactor = match build_reactor(shared.kind, core, config) {
        Ok(r) => r,
        Err(e) => {
            let _ = started.send(Err(format!(
                "core {core}: {} reactor: {e}",
                shared.kind.label()
            )));
            return None;
        }
    };
    debug_assert_eq!(reactor.kind(), shared.kind);
    let queue = Arc::clone(&shared.queues[core]);
    queue.set_nudge(reactor.nudger());
    let mut seed = [0u8; 8];
    // The OS generator; if it fails, the time is a weaker but still varying seed.
    if crossdb_sys::random_bytes(&mut seed).is_err() {
        seed = (shared.start.elapsed().as_nanos() as u64 ^ core as u64).to_le_bytes();
    }
    let ctx = Rc::new(CoreCtx {
        core,
        queue: Arc::clone(&queue),
        metrics: Arc::clone(&shared.metrics[core]),
        wheel_config: config.wheel,
        poll_budget: config.poll_budget,
        tasks: RefCell::new(TaskSet::new(queue)),
        run_queue: RefCell::new(VecDeque::new()),
        next_task: Cell::new(0),
        wheel: RefCell::new(TimingWheel::new(&config.wheel)),
        ops: RefCell::new(OpTable::default()),
        pool: reactor.pool(),
        overflow: RefCell::new((0..shared.cores).map(|_| VecDeque::new()).collect()),
        outboxes: RefCell::new(parts.outboxes),
        inboxes: RefCell::new(parts.inboxes),
        rng: RefCell::new(Xoshiro256StarStar::seed_from_u64(u64::from_le_bytes(seed))),
        reactor: RefCell::new(reactor),
        shared,
    });
    let _ = started.send(Ok(pinned));
    drop(started);
    if !gate.wait() {
        teardown(&ctx);
        return None;
    }
    let rt = RealRuntime {
        ctx: Rc::clone(&ctx),
    };
    let main = main.map(|make| rt.spawn(make(rt.clone())));
    if let Err(e) = run(&rt, main.as_ref()) {
        ctx.shared.fail(format!("core {core}: reactor failed: {e}"));
    }
    drop(rt);
    teardown(&ctx);
    main.and_then(|h| {
        let mut h = std::pin::pin!(h);
        match h.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(Ok(v)) => Some(v),
            _ => None,
        }
    })
}

fn run<T>(rt: &RealRuntime, main: Option<&JoinHandle<T>>) -> io::Result<()> {
    let ctx = &rt.ctx;
    let mut woken = Vec::new();
    let mut completions = Vec::new();
    let mut fired = Vec::new();
    loop {
        ctx.receive_messages(rt);
        ctx.flush_overflow();
        ctx.collect_wakes(&mut woken);
        for _ in 0..ctx.poll_budget {
            let Some(id) = ctx.run_queue.borrow_mut().pop_front() else {
                break;
            };
            ctx.poll_task(id);
        }
        if main.is_some_and(|h| h.is_finished()) {
            ctx.shared.stop();
            return Ok(());
        }
        if ctx.shared.shutdown.load(Ordering::SeqCst) {
            return Ok(());
        }
        ctx.fire_timers(&mut fired);
        let ready = !ctx.run_queue.borrow().is_empty();
        let mut timeout = if ready {
            Some(Duration::ZERO)
        } else {
            ctx.next_timer_in()
        };
        let parked = timeout != Some(Duration::ZERO);
        if parked {
            ctx.queue.park();
            if ctx.queue.has_work()
                || ctx.has_messages()
                || ctx.overflow_can_flush()
                || ctx.shared.shutdown.load(Ordering::SeqCst)
            {
                timeout = Some(Duration::ZERO);
            }
        }
        let waited = ctx.reactor.borrow_mut().wait(timeout, &mut completions);
        if parked {
            ctx.queue.unpark();
        }
        waited?;
        for c in completions.drain(..) {
            ctx.complete(c);
        }
        ctx.metrics
            .queue_depth
            .store(ctx.run_queue.borrow().len() as u64, Ordering::Relaxed);
    }
}

fn teardown(ctx: &Rc<CoreCtx>) {
    // Drop every task (cancelling its operations), including tasks spawned by those drops.
    loop {
        let tasks = ctx.tasks.borrow_mut().take_all();
        if tasks.is_empty() {
            break;
        }
        drop(tasks);
    }
    ctx.run_queue.borrow_mut().clear();
    // Messages that never ran: dropping them cancels their remote handles.
    let pending: Vec<Message> = {
        let mut inboxes = ctx.inboxes.borrow_mut();
        let mut out = Vec::new();
        for c in inboxes.iter_mut().flatten() {
            while let Some(m) = c.pop() {
                out.push(m);
            }
        }
        out
    };
    drop(pending);
    ctx.overflow.borrow_mut().clear();
    // Abandoned operations still in flight: wait for their completions so their buffers are released here.
    let mut completions = Vec::new();
    while ctx.reactor.borrow().in_flight() > 0 {
        if ctx
            .reactor
            .borrow_mut()
            .wait(Some(Duration::from_millis(100)), &mut completions)
            .is_err()
        {
            break;
        }
        for c in completions.drain(..) {
            ctx.complete(c);
        }
    }
}

impl CoreCtx {
    fn now(&self) -> Duration {
        self.shared.start.elapsed()
    }

    fn receive_messages(&self, rt: &RealRuntime) {
        let messages: Vec<Message> = {
            let mut inboxes = self.inboxes.borrow_mut();
            let mut out = Vec::new();
            for (from, c) in inboxes.iter_mut().enumerate() {
                let Some(c) = c else {
                    continue;
                };
                let before = out.len();
                while let Some(m) = c.pop() {
                    out.push(m);
                }
                if out.len() > before {
                    // The ring has room again: a sender parked with messages in its overflow queue can go on.
                    self.shared.queues[from].notify();
                }
            }
            out
        };
        CoreMetrics::add(&self.metrics.messages_received, messages.len() as u64);
        for m in messages {
            m(rt);
        }
    }

    fn has_messages(&self) -> bool {
        self.inboxes
            .borrow_mut()
            .iter_mut()
            .flatten()
            .any(|c| !c.is_empty())
    }

    /// Whether some overflow queue could move messages into its ring now.
    fn overflow_can_flush(&self) -> bool {
        let overflow = self.overflow.borrow();
        let mut outboxes = self.outboxes.borrow_mut();
        overflow
            .iter()
            .zip(outboxes.iter_mut())
            .any(|(q, p)| !q.is_empty() && p.as_mut().is_some_and(|p| p.has_room()))
    }

    fn flush_overflow(&self) {
        let mut overflow = self.overflow.borrow_mut();
        let mut outboxes = self.outboxes.borrow_mut();
        for (target, queue) in overflow.iter_mut().enumerate() {
            if queue.is_empty() {
                continue;
            }
            let Some(p) = outboxes[target].as_mut() else {
                continue;
            };
            while let Some(m) = queue.pop_front() {
                if let Err(m) = p.push(m) {
                    queue.push_front(m);
                    break;
                }
            }
            self.shared.queues[target].notify();
        }
    }

    fn send(&self, target: usize, message: Message) {
        CoreMetrics::add(&self.metrics.messages_sent, 1);
        let mut overflow = self.overflow.borrow_mut();
        let queue = &mut overflow[target];
        if queue.is_empty() {
            let mut outboxes = self.outboxes.borrow_mut();
            let p = outboxes[target]
                .as_mut()
                .expect("a ring to every other core");
            if let Err(m) = p.push(message) {
                queue.push_back(m);
            }
        } else {
            queue.push_back(message);
        }
        self.shared.queues[target].notify();
    }

    fn collect_wakes(&self, woken: &mut Vec<TaskId>) {
        self.queue.drain(woken);
        let mut tasks = self.tasks.borrow_mut();
        let mut run = self.run_queue.borrow_mut();
        for id in woken.drain(..) {
            if tasks.mark_queued(id) {
                run.push_back(id);
            }
        }
    }

    fn poll_task(&self, id: TaskId) {
        let Some((mut future, waker)) = self.tasks.borrow_mut().begin_poll(id) else {
            return;
        };
        let started = Instant::now();
        let polled = future.as_mut().poll(&mut Context::from_waker(&waker));
        self.metrics
            .poll_time
            .record(started.elapsed().as_nanos() as u64);
        CoreMetrics::add(&self.metrics.polls, 1);
        let done = polled.is_ready();
        if done {
            CoreMetrics::add(&self.metrics.tasks_completed, 1);
        }
        self.tasks.borrow_mut().finish_poll(id, future, done);
    }

    fn now_ticks(&self) -> u64 {
        let tick = self.wheel_config.tick.as_nanos();
        u64::try_from(self.now().as_nanos() / tick).unwrap_or(u64::MAX)
    }

    fn fire_timers(&self, fired: &mut Vec<Rc<TimerEntry>>) {
        let now = self.now_ticks();
        self.wheel.borrow_mut().advance(now, fired);
        for e in fired.drain(..) {
            e.fired.set(true);
            let w = e.waker.borrow_mut().take();
            if let Some(w) = w {
                w.wake();
            }
        }
    }

    fn next_timer_in(&self) -> Option<Duration> {
        let tick = self.wheel.borrow().next_expiration()?;
        let at = self
            .wheel_config
            .tick
            .checked_mul(u32::try_from(tick).unwrap_or(u32::MAX))
            .unwrap_or(Duration::MAX);
        Some(at.saturating_sub(self.now()))
    }

    fn submit(&self, op: IoOp, reg: Option<RegTag>) -> u64 {
        let id = self.ops.borrow_mut().alloc(reg);
        CoreMetrics::add(&self.metrics.io_submitted, 1);
        self.reactor.borrow_mut().submit(id, op);
        id
    }

    fn complete(&self, c: IoCompletion) {
        let mut ops = self.ops.borrow_mut();
        let Some(slot) = ops.slot(c.id) else {
            return;
        };
        CoreMetrics::add(&self.metrics.io_completed, 1);
        self.metrics
            .io_latency
            .record(slot.started.elapsed().as_nanos() as u64);
        match std::mem::replace(&mut slot.state, OpState::Free) {
            OpState::Waiting(waker) => {
                slot.state = OpState::Done(c.result, c.buf);
                drop(ops);
                if let Some(w) = waker {
                    w.wake();
                }
            }
            OpState::Abandoned => {
                let reg = ops.release(c.id);
                drop(ops);
                // Return a registered buffer to its pool; free anything else.
                if let Some(io) = c.buf {
                    drop(Buf::join(io, reg));
                }
            }
            other => slot.state = other,
        }
    }
}

/// The future of one submitted operation. It submits on first poll; dropping it before completion cancels.
struct IoFuture {
    ctx: Rc<CoreCtx>,
    pending: Option<(IoOp, Option<RegTag>)>,
    id: Option<u64>,
    finished: bool,
}

impl IoFuture {
    fn new(ctx: &Rc<CoreCtx>, op: IoOp, reg: Option<RegTag>) -> IoFuture {
        IoFuture {
            ctx: Rc::clone(ctx),
            pending: Some((op, reg)),
            id: None,
            finished: false,
        }
    }
}

impl Future for IoFuture {
    type Output = (io::Result<IoDone>, Option<Buf>);

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Some((op, reg)) = self.pending.take() {
            let id = self.ctx.submit(op, reg);
            self.id = Some(id);
        }
        let id = self.id.expect("submitted");
        let mut ops = self.ctx.ops.borrow_mut();
        let Some(slot) = ops.slot(id) else {
            drop(ops);
            self.finished = true;
            return Poll::Ready((Err(io::Error::other("operation lost")), None));
        };
        match std::mem::replace(&mut slot.state, OpState::Free) {
            OpState::Done(result, buf) => {
                let reg = ops.release(id);
                drop(ops);
                self.finished = true;
                Poll::Ready((result, buf.map(|io| Buf::join(io, reg))))
            }
            OpState::Waiting(_) => {
                slot.state = OpState::Waiting(Some(cx.waker().clone()));
                Poll::Pending
            }
            other => {
                slot.state = other;
                Poll::Pending
            }
        }
    }
}

impl Drop for IoFuture {
    fn drop(&mut self) {
        let Some(id) = self.id else {
            return;
        };
        if self.finished {
            return;
        }
        {
            let mut ops = self.ctx.ops.borrow_mut();
            let Some(slot) = ops.slot(id) else {
                return;
            };
            if let OpState::Done(..) = slot.state {
                // Completed but never polled: release it here.
                let state = std::mem::replace(&mut slot.state, OpState::Free);
                let reg = ops.release(id);
                drop(ops);
                if let OpState::Done(_, Some(io)) = state {
                    drop(Buf::join(io, reg));
                }
                return;
            }
            slot.state = OpState::Abandoned;
        }
        self.ctx.reactor.borrow_mut().cancel(id);
    }
}

/// The future of [`Runtime::sleep`] on the real runtime.
struct RealSleep {
    ctx: Rc<CoreCtx>,
    deadline: Duration,
    timer: Option<(TimerKey, Rc<TimerEntry>)>,
}

impl Future for RealSleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.ctx.now() >= self.deadline
            || self.timer.as_ref().is_some_and(|(_, e)| e.fired.get())
        {
            if let Some((key, _)) = self.timer.take() {
                self.ctx.wheel.borrow_mut().remove(key);
            }
            return Poll::Ready(());
        }
        match &self.timer {
            Some((_, entry)) => *entry.waker.borrow_mut() = Some(cx.waker().clone()),
            None => {
                let entry = Rc::new(TimerEntry {
                    fired: Cell::new(false),
                    waker: RefCell::new(Some(cx.waker().clone())),
                });
                let tick = self.ctx.wheel_config.ticks_for(self.deadline);
                let key = self.ctx.wheel.borrow_mut().insert(tick, Rc::clone(&entry));
                self.timer = Some((key, entry));
            }
        }
        Poll::Pending
    }
}

impl Drop for RealSleep {
    fn drop(&mut self) {
        if let Some((key, _)) = self.timer.take() {
            self.ctx.wheel.borrow_mut().remove(key);
        }
    }
}

fn bytes(done: IoDone) -> usize {
    match done {
        IoDone::Bytes(n) => n,
        _ => 0,
    }
}

impl RealRuntime {
    fn file_op(
        &self,
        file: &RealFile,
        buf: Buf,
        at: u64,
        make: fn(FileRef, IoBuf, Option<u16>, u64) -> IoOp,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        let (io, reg) = buf.split();
        let fixed = reg.as_ref().map(|r| r.index);
        let op = make(file.file.clone(), io, fixed, at);
        let fut = IoFuture::new(&self.ctx, op, reg);
        async move {
            let (result, buf) = fut.await;
            (result.map(bytes), buf.unwrap_or_default())
        }
    }

    fn socket_op(
        &self,
        stream: &RealStream,
        buf: Buf,
        make: fn(Arc<Socket>, IoBuf) -> IoOp,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        let (io, reg) = buf.split();
        let op = make(Arc::clone(&stream.socket), io);
        let fut = IoFuture::new(&self.ctx, op, reg);
        async move {
            let (result, buf) = fut.await;
            (result.map(bytes), buf.unwrap_or_default())
        }
    }
}

impl Runtime for RealRuntime {
    type File = RealFile;
    type Listener = RealListener;
    type Stream = RealStream;

    fn core(&self) -> usize {
        self.ctx.core
    }

    fn cores(&self) -> usize {
        self.ctx.shared.cores
    }

    fn reactor(&self) -> ReactorKind {
        self.ctx.shared.kind
    }

    fn now(&self) -> Duration {
        self.ctx.now()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + 'static {
        RealSleep {
            ctx: Rc::clone(&self.ctx),
            deadline: self.ctx.now().saturating_add(duration),
            timer: None,
        }
    }

    fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + 'static,
        F::Output: 'static,
    {
        let (task, handle) = task::wrap(future);
        let number = self.ctx.next_task.get();
        self.ctx.next_task.set(number.wrapping_add(1));
        self.ctx
            .tasks
            .borrow_mut()
            .insert(task, number, self.ctx.core);
        CoreMetrics::add(&self.ctx.metrics.tasks_spawned, 1);
        handle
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
        let message: Message = Box::new(move |rt: &RealRuntime| {
            let fut = make(rt.clone());
            rt.spawn(async move { tx.send(fut.await) });
        });
        if core == self.core() {
            message(self);
        } else {
            self.ctx.send(core, message);
        }
        rx
    }

    fn random_u64(&self) -> u64 {
        self.ctx.rng.borrow_mut().next_u64()
    }

    fn metrics(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            cores: self
                .ctx
                .shared
                .metrics
                .iter()
                .map(|m| m.snapshot())
                .collect(),
        }
    }

    fn registered_buffer(&self) -> Option<Buf> {
        self.ctx.pool.as_ref()?.take()
    }

    fn open(&self, path: &Path, options: &OpenOptions) -> io::Result<RealFile> {
        #[allow(unused_mut)]
        let mut options = options.clone();
        // Overlapped on every Windows reactor: IOCP needs it, and the fallback's workers need it too, because
        // Windows serializes every request on a file object opened for synchronous I/O, so 32 workers sharing a
        // synchronous handle would read one at a time. A blocking call on an overlapped handle waits on its own
        // event (`crossdb_sys::WindowsIo::Overlapped`), so the workers' reads overlap.
        #[cfg(windows)]
        {
            options.windows_io = crossdb_sys::WindowsIo::Overlapped;
        }
        let file = Arc::new(DirectFile::open(path, &options)?);
        let slot = self.ctx.reactor.borrow_mut().prepare_file(&file)?;
        Ok(RealFile {
            file: FileRef { file, slot },
            ctx: Rc::downgrade(&self.ctx),
        })
    }

    fn file_len(&self, file: &RealFile) -> io::Result<u64> {
        file.file.file.len()
    }

    fn read_at(
        &self,
        file: &RealFile,
        buf: Buf,
        at: u64,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        self.file_op(file, buf, at, |file, buf, fixed, at| IoOp::Read {
            file,
            buf,
            fixed,
            at,
        })
    }

    fn write_at(
        &self,
        file: &RealFile,
        buf: Buf,
        at: u64,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        self.file_op(file, buf, at, |file, buf, fixed, at| IoOp::Write {
            file,
            buf,
            fixed,
            at,
        })
    }

    fn write_at_and_sync(
        &self,
        file: &RealFile,
        buf: Buf,
        at: u64,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        self.file_op(file, buf, at, |file, buf, fixed, at| IoOp::WriteSync {
            file,
            buf,
            fixed,
            at,
        })
    }

    fn sync(
        &self,
        file: &RealFile,
        data_only: bool,
    ) -> impl Future<Output = io::Result<()>> + 'static {
        let op = IoOp::Sync {
            file: file.file.clone(),
            data_only,
        };
        let fut = IoFuture::new(&self.ctx, op, None);
        async move { fut.await.0.map(|_| ()) }
    }

    fn listen(&self, addr: SocketAddr) -> io::Result<RealListener> {
        let socket = Socket::listen(addr, 1024)?;
        self.ctx.reactor.borrow_mut().prepare_socket(&socket)?;
        let addr = socket.local_addr()?;
        Ok(RealListener {
            socket: Arc::new(socket),
            addr,
        })
    }

    fn listener_addr(&self, listener: &RealListener) -> io::Result<SocketAddr> {
        Ok(listener.addr)
    }

    fn accept(
        &self,
        listener: &RealListener,
    ) -> impl Future<Output = io::Result<RealStream>> + 'static {
        let op = IoOp::Accept {
            listener: Arc::clone(&listener.socket),
            addr: listener.addr,
        };
        let fut = IoFuture::new(&self.ctx, op, None);
        async move {
            match fut.await.0? {
                IoDone::Socket(s) => Ok(RealStream {
                    socket: Arc::new(s),
                }),
                other => Err(io::Error::other(format!("accept completed with {other:?}"))),
            }
        }
    }

    fn connect(&self, addr: SocketAddr) -> impl Future<Output = io::Result<RealStream>> + 'static {
        let prepared = Socket::stream_for(&addr).and_then(|s| {
            self.ctx.reactor.borrow_mut().prepare_socket(&s)?;
            Ok(Arc::new(s))
        });
        let fut = prepared.map(|socket| {
            let op = IoOp::Connect {
                socket: Arc::clone(&socket),
                addr,
            };
            (socket, IoFuture::new(&self.ctx, op, None))
        });
        async move {
            let (socket, fut) = fut?;
            match fut.await.0? {
                IoDone::Socket(s) => Ok(RealStream {
                    socket: Arc::new(s),
                }),
                _ => Ok(RealStream { socket }),
            }
        }
    }

    fn send(
        &self,
        stream: &RealStream,
        buf: Buf,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        self.socket_op(stream, buf, |socket, buf| IoOp::Send { socket, buf })
    }

    fn recv(
        &self,
        stream: &RealStream,
        buf: Buf,
    ) -> impl Future<Output = (io::Result<usize>, Buf)> + 'static {
        self.socket_op(stream, buf, |socket, buf| IoOp::Recv { socket, buf })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_configurations_are_refused() {
        let bad = RuntimeConfig {
            cores: 0,
            ..RuntimeConfig::default()
        };
        assert!(RealRuntime::block_on(bad, |_| async {}).is_err());
        let bad = RuntimeConfig {
            wheel: crate::wheel::WheelConfig {
                slots_per_level: 3,
                ..crate::wheel::WheelConfig::default()
            },
            ..RuntimeConfig::default()
        };
        assert!(RealRuntime::block_on(bad, |_| async {}).is_err());
        #[cfg(not(windows))]
        {
            let iocp = RuntimeConfig {
                reactor: ReactorChoice::Iocp,
                ..RuntimeConfig::default()
            };
            let e = RealRuntime::block_on(iocp, |_| async {}).err().unwrap();
            assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let uring = RuntimeConfig {
                reactor: ReactorChoice::IoUring,
                ..RuntimeConfig::default()
            };
            let e = RealRuntime::block_on(uring, |_| async {}).err().unwrap();
            assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        }
        assert!(format!("{:?}", RuntimeConfig::default()).contains("blocking_threads: 32"));
        assert_eq!(ReactorChoice::Fallback.label(), "fallback");
    }
}
