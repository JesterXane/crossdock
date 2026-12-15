//! A host's shared state, its completion queue and the runtime that runs its service (wiki ARCH-RPC-FFI-Format,
//! "Handles and threads", "Calls" and "The completion queue").
//!
//! The caller's threads and the host's runtime thread meet only here, through locks, atomics and wakers:
//!
//! - The caller starts a call by pushing [`Cmd::Start`] into the host's inbox and waking the runtime's main task,
//!   which spawns the call's task. It sends, closes and cancels through the call's [`CallShared`], waking the call's
//!   task.
//! - The runtime hands messages and ends back through the [`Queue`], which the caller drains with `archrpc_poll`.
//!
//! crossdb-rt's wakers may be woken from any thread, so a caller's thread can wake a task on the runtime's core.

use std::collections::{HashMap, VecDeque};
use std::future::{Future, pending, poll_fn};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::task::{Context, Poll, Waker};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use arch_http::local::{Either, race};
use arch_wire::call::{Call, CallContext, Cancel, LocalBoxFuture, MethodInfo, Service};
use arch_wire::frame::{Failure, Status};
use arch_wire::meta::Metadata;
use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig};
use crossdb_sys::signal::Signal;

use crate::abi::{ARCHRPC_END, ARCHRPC_MAX_MESSAGE_BYTES, ARCHRPC_MESSAGE, ARCHRPC_QUEUE_BYTES};

/// Locks `m`, ignoring poisoning: every critical section here leaves its state consistent before anything that can
/// panic, and a panic in the ABI's own code poisons the host anyway.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------------------------
// The host

/// What the caller's threads and the runtime thread share.
pub(crate) struct Shared {
    inbox: Mutex<Inbox>,
    pub(crate) queue: Queue,
    /// The service's methods, set by the runtime thread before `archrpc_open` returns.
    pub(crate) methods: OnceLock<&'static [MethodInfo]>,
    pub(crate) poisoned: AtomicBool,
    /// Calls started and not yet released.
    pub(crate) in_flight: AtomicU32,
    /// Calls that have not ended, so poisoning can end each one.
    live: Mutex<Vec<Arc<CallShared>>>,
    /// The error record of the last export each thread called on this host (wiki, "Errors").
    errors: Mutex<HashMap<ThreadId, (i32, String)>>,
}

#[derive(Default)]
struct Inbox {
    cmds: VecDeque<Cmd>,
    waker: Option<Waker>,
}

pub(crate) enum Cmd {
    Start(Arc<CallShared>, Box<Start>),
    Shutdown,
}

/// A call's start, as `archrpc_call_start` read it.
pub(crate) struct Start {
    pub(crate) path: String,
    /// `archrpc_call_start`'s time plus `deadline_ns`.
    pub(crate) deadline: Option<Instant>,
    pub(crate) metadata: Metadata,
}

impl Shared {
    pub(crate) fn new() -> std::io::Result<Shared> {
        Ok(Shared {
            inbox: Mutex::new(Inbox::default()),
            queue: Queue::new()?,
            methods: OnceLock::new(),
            poisoned: AtomicBool::new(false),
            in_flight: AtomicU32::new(0),
            live: Mutex::new(Vec::new()),
            errors: Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn send(&self, cmd: Cmd) {
        let waker = {
            let mut inbox = lock(&self.inbox);
            inbox.cmds.push_back(cmd);
            inbox.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    /// The runtime's next command.
    async fn next(&self) -> Cmd {
        poll_fn(|cx| {
            let mut inbox = lock(&self.inbox);
            match inbox.cmds.pop_front() {
                Some(c) => Poll::Ready(c),
                None => {
                    inbox.waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        })
        .await
    }

    /// Records a new call, dropping the records of calls that have ended. A released call that has not ended stays
    /// recorded until it ends, so poisoning still ends it.
    pub(crate) fn add_live(&self, call: &Arc<CallShared>) {
        let mut live = lock(&self.live);
        live.retain(|c| !c.has_ended());
        live.push(Arc::clone(call));
    }

    /// Poisons the host: every call that has not ended gets its end completion, status 13 (wiki, "Panics and
    /// poisoning"). Later ends from the runtime are dropped, since each call ends once.
    pub(crate) fn poison(&self) {
        self.poisoned.store(true, Ordering::SeqCst);
        let live: Vec<Arc<CallShared>> = lock(&self.live).clone();
        for call in live {
            call.cancel();
            self.queue
                .push_end(&call, Status::INTERNAL.0, "the host is poisoned");
        }
    }

    pub(crate) fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::SeqCst)
    }

    /// Clears this thread's error record, at the start of every export but `archrpc_host_error`.
    pub(crate) fn clear_error(&self) {
        lock(&self.errors).remove(&std::thread::current().id());
    }

    pub(crate) fn set_error(&self, status: i32, message: String) {
        lock(&self.errors).insert(std::thread::current().id(), (status, message));
    }

    /// This thread's error record: its status and a pointer and length to its message, valid until the thread's next
    /// export on this host replaces or clears it (a `String`'s buffer does not move when the map does).
    pub(crate) fn error(&self) -> Option<(i32, *const u8, u64)> {
        lock(&self.errors)
            .get(&std::thread::current().id())
            .map(|(s, m)| (*s, m.as_ptr(), m.len() as u64))
    }
}

/// Starts the host's runtime thread and waits until its service is made. `Err` is the reason the runtime could not
/// start.
pub(crate) fn start(
    shared: &Arc<Shared>,
    make: fn() -> Box<dyn Service>,
) -> Result<std::thread::JoinHandle<()>, String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let thread_shared = Arc::clone(shared);
    let thread = std::thread::Builder::new()
        .name("archrpc-host".to_owned())
        .spawn(move || {
            let shared = thread_shared;
            let failed_tx = ready_tx.clone();
            let config = RuntimeConfig {
                cores: 1,
                pin_threads: false,
                ..RuntimeConfig::default()
            };
            let main_shared = Arc::clone(&shared);
            let run = catch_unwind(AssertUnwindSafe(|| {
                RealRuntime::block_on(config, move |rt| main(rt, main_shared, make, ready_tx))
            }));
            let reason = match run {
                Ok(Ok(())) => return,
                Ok(Err(e)) => format!("the host's runtime failed: {e}"),
                Err(_) => "the host's runtime panicked".to_owned(),
            };
            // Before the service was made, this tells `archrpc_open`; after, `archrpc_open` has returned and the
            // send fails harmlessly. Either way every call still running is answered.
            let _ = failed_tx.send(Err(reason));
            shared.poison();
        })
        .map_err(|e| format!("the host's runtime thread could not start: {e}"))?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(thread),
        Ok(Err(reason)) => {
            let _ = thread.join();
            Err(reason)
        }
        Err(_) => {
            let _ = thread.join();
            Err("the host's runtime stopped before its service was made".to_owned())
        }
    }
}

/// The runtime's main task: makes the service, then spawns one task per call until `Shutdown`.
async fn main(
    rt: RealRuntime,
    shared: Arc<Shared>,
    make: fn() -> Box<dyn Service>,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
) {
    let service: Rc<dyn Service> = match catch_unwind(make) {
        Ok(s) => Rc::from(s),
        Err(_) => {
            let _ = ready.send(Err("the service's constructor panicked".to_owned()));
            return;
        }
    };
    let _ = shared.methods.set(service.methods());
    let _ = ready.send(Ok(()));
    loop {
        match shared.next().await {
            Cmd::Shutdown => return,
            Cmd::Start(call, start) => {
                let start = *start;
                // Dropping the join handle detaches the task.
                drop(rt.spawn(run_call(
                    rt.clone(),
                    Rc::clone(&service),
                    Arc::clone(&shared),
                    call,
                    start,
                )));
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Calls

/// One call's state on both sides.
pub(crate) struct CallShared {
    pub(crate) tag: u64,
    /// The `archrpc_call` handle, as completions name it.
    pub(crate) handle: AtomicUsize,
    state: Mutex<CallState>,
    /// Whether the call's end completion is queued.
    pub(crate) ended: AtomicBool,
}

#[derive(Default)]
struct CallState {
    /// Messages from the caller the handler has not read.
    inbound: VecDeque<Vec<u8>>,
    /// The caller has ended its messages.
    closed: bool,
    cancelled: bool,
    recv_waker: Option<Waker>,
    cancel_waker: Option<Waker>,
}

impl CallShared {
    pub(crate) fn new(tag: u64) -> CallShared {
        CallShared {
            tag,
            handle: AtomicUsize::new(0),
            state: Mutex::new(CallState::default()),
            ended: AtomicBool::new(false),
        }
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    /// One message from the caller.
    pub(crate) fn push(&self, message: Vec<u8>) {
        let waker = {
            let mut s = lock(&self.state);
            s.inbound.push_back(message);
            s.recv_waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    /// The caller has ended its messages.
    pub(crate) fn close(&self) {
        let waker = {
            let mut s = lock(&self.state);
            s.closed = true;
            s.recv_waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    /// Cancels the handler, as RST_STREAM `CANCEL` does.
    pub(crate) fn cancel(&self) {
        let waker = {
            let mut s = lock(&self.state);
            s.cancelled = true;
            s.cancel_waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    /// Completes once the caller has cancelled the call.
    async fn cancelled(&self) {
        poll_fn(|cx| {
            let mut s = lock(&self.state);
            if s.cancelled {
                Poll::Ready(())
            } else {
                s.cancel_waker = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await
    }
}

/// Runs one call to its end and queues its end completion.
async fn run_call(
    rt: RealRuntime,
    service: Rc<dyn Service>,
    shared: Arc<Shared>,
    call: Arc<CallShared>,
    start: Start,
) {
    let end = serve(&rt, &*service, &shared, &call, start).await;
    match end {
        Ok(()) => shared.queue.push_end(&call, Status::OK.0, ""),
        Err(f) => shared.queue.push_end(&call, f.status.0, &f.message),
    }
}

/// A handler's future: a panic becomes `Err(())`, so the call ends with `INTERNAL`; dropped before it ends, it fires
/// the call's [`Cancel`] first, so whatever the handler's drop does sees the call as cancelled (as `arch-rpc`'s
/// server does, ARCH 7 decision 40).
struct Handler<F> {
    work: Option<Pin<Box<F>>>,
    cancel: Cancel,
}

impl<F> Drop for Handler<F> {
    fn drop(&mut self) {
        if self.work.is_some() {
            self.cancel.fire();
        }
        self.work = None;
    }
}

impl<F: Future> Future for Handler<F> {
    type Output = Result<F::Output, ()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let Some(work) = self.work.as_mut() else {
            return Poll::Pending;
        };
        let out = match catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(cx))) {
            Ok(Poll::Ready(v)) => Ok(v),
            Ok(Poll::Pending) => return Poll::Pending,
            Err(_) => Err(()),
        };
        self.work = None;
        Poll::Ready(out)
    }
}

/// Runs the handler for `start` until it ends, the caller cancels or the deadline passes.
async fn serve(
    rt: &RealRuntime,
    service: &dyn Service,
    shared: &Arc<Shared>,
    call: &Arc<CallShared>,
    start: Start,
) -> Result<(), Failure> {
    let Some(index) = service.methods().iter().position(|m| m.path == start.path) else {
        return Err(Failure::new(
            Status::UNIMPLEMENTED,
            format!("no method {}", start.path),
        ));
    };
    let cancel = Cancel::new();
    let mut ctx = CallContext::new()
        .with_cancel(cancel.clone())
        .with_metadata(start.metadata);
    let sleep: LocalBoxFuture<'static, ()> = match start.deadline {
        Some(d) => {
            let left = d.saturating_duration_since(Instant::now());
            ctx = ctx.with_deadline(rt.now().saturating_add(left));
            Box::pin(rt.sleep(left))
        }
        None => Box::pin(pending()),
    };
    let mut end = ServerEnd {
        shared: Arc::clone(shared),
        call: Arc::clone(call),
    };
    let handler = Handler {
        work: Some(Box::pin(service.call(index, &ctx, &mut end))),
        cancel,
    };
    match race(race(handler, call.cancelled()), sleep).await {
        Either::Left(Either::Left(Ok(r))) => r,
        Either::Left(Either::Left(Err(()))) => {
            Err(Failure::new(Status::INTERNAL, "the handler panicked"))
        }
        Either::Left(Either::Right(())) => {
            Err(Failure::new(Status::CANCELLED, "the call was cancelled"))
        }
        Either::Right(()) => Err(Failure::new(
            Status::DEADLINE_EXCEEDED,
            "the deadline passed before the handler finished",
        )),
    }
}

/// The service's end of a call.
struct ServerEnd {
    shared: Arc<Shared>,
    call: Arc<CallShared>,
}

impl Call for ServerEnd {
    fn send(&mut self, message: Vec<u8>) -> LocalBoxFuture<'_, Result<(), Failure>> {
        Box::pin(async move {
            let max = ARCHRPC_MAX_MESSAGE_BYTES as usize;
            if message.len() > max {
                return Err(Failure::new(
                    Status::RESOURCE_EXHAUSTED,
                    format!(
                        "a reply of {} bytes is over the limit of {max}",
                        message.len()
                    ),
                ));
            }
            self.shared.queue.push_message(&self.call, message).await
        })
    }

    fn close(&mut self) -> LocalBoxFuture<'_, Result<(), Failure>> {
        // The end completion follows when the handler returns.
        Box::pin(async { Ok(()) })
    }

    fn recv(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, Failure>>> {
        Box::pin(poll_fn(|cx| {
            let mut s = lock(&self.call.state);
            if let Some(m) = s.inbound.pop_front() {
                Poll::Ready(Some(Ok(m)))
            } else if s.closed {
                Poll::Ready(None)
            } else {
                s.recv_waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }))
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The completion queue

/// One completion, as queued.
pub(crate) struct Item {
    pub(crate) kind: u32,
    pub(crate) tag: u64,
    pub(crate) call: usize,
    pub(crate) message: Vec<u8>,
    pub(crate) status: i32,
    pub(crate) detail: String,
}

/// A host's completion queue: a lock, a condition variable for `archrpc_wait` and an OS signal for
/// `archrpc_wait_handle`, set while the queue is non-empty.
pub(crate) struct Queue {
    state: Mutex<QueueState>,
    cond: Condvar,
    signal: Signal,
}

#[derive(Default)]
struct QueueState {
    ready: VecDeque<Item>,
    /// The message bytes in `ready`.
    bytes: u64,
    signalled: bool,
    /// Handlers waiting for room under [`ARCHRPC_QUEUE_BYTES`].
    send_waiters: Vec<Waker>,
    /// The completions the last `archrpc_poll` returned, whose bytes the caller may still be reading.
    polled: Vec<Item>,
}

impl Queue {
    fn new() -> std::io::Result<Queue> {
        Ok(Queue {
            state: Mutex::new(QueueState::default()),
            cond: Condvar::new(),
            signal: Signal::new()?,
        })
    }

    fn push(&self, s: &mut QueueState, item: Item) {
        s.bytes += item.message.len() as u64;
        s.ready.push_back(item);
        if !s.signalled {
            s.signalled = true;
            // An OS failure here leaves `archrpc_wait_handle` unsignalled; `archrpc_poll` and `archrpc_wait` still
            // see the completion.
            let _ = self.signal.set();
        }
        self.cond.notify_all();
    }

    /// Queues one message, waiting while the queue holds [`ARCHRPC_QUEUE_BYTES`] or more of messages (a message is
    /// always taken into an empty queue). `CANCELLED` once the call has ended.
    async fn push_message(&self, call: &CallShared, message: Vec<u8>) -> Result<(), Failure> {
        let mut message = Some(message);
        poll_fn(|cx| {
            let mut s = lock(&self.state);
            if call.has_ended() {
                return Poll::Ready(Err(Failure::new(Status::CANCELLED, "the call has ended")));
            }
            let len = message.as_ref().map_or(0, |m| m.len() as u64);
            if s.bytes > 0 && s.bytes + len > ARCHRPC_QUEUE_BYTES {
                s.send_waiters.push(cx.waker().clone());
                return Poll::Pending;
            }
            let item = Item {
                kind: ARCHRPC_MESSAGE,
                tag: call.tag,
                call: call.handle.load(Ordering::SeqCst),
                message: message.take().unwrap_or_default(),
                status: 0,
                detail: String::new(),
            };
            self.push(&mut s, item);
            Poll::Ready(Ok(()))
        })
        .await
    }

    /// Queues the call's end completion, once: a later end of the same call is dropped.
    pub(crate) fn push_end(&self, call: &CallShared, status: u32, detail: &str) {
        let mut s = lock(&self.state);
        if call.ended.swap(true, Ordering::SeqCst) {
            return;
        }
        let item = Item {
            kind: ARCHRPC_END,
            tag: call.tag,
            call: call.handle.load(Ordering::SeqCst),
            message: Vec::new(),
            status: status as i32,
            detail: detail.to_owned(),
        };
        self.push(&mut s, item);
    }

    /// Moves up to `capacity` completions into the polled set, dropping the previous set, and calls `write` with
    /// them. Their bytes stay valid until the next `take`.
    pub(crate) fn take(&self, capacity: usize, write: impl FnOnce(&[Item])) {
        let mut s = lock(&self.state);
        s.polled.clear();
        let n = capacity.min(s.ready.len());
        let mut freed = 0;
        for _ in 0..n {
            if let Some(item) = s.ready.pop_front() {
                freed += item.message.len() as u64;
                s.polled.push(item);
            }
        }
        s.bytes -= freed;
        if freed > 0 {
            for w in s.send_waiters.drain(..) {
                w.wake();
            }
        }
        if s.ready.is_empty() && s.signalled {
            s.signalled = false;
            let _ = self.signal.reset();
        }
        write(&s.polled);
    }

    /// Blocks until the queue is non-empty (`true`) or `timeout` passes (`false`); `None` waits without a timeout.
    pub(crate) fn wait(&self, timeout: Option<Duration>) -> bool {
        let s = lock(&self.state);
        match timeout {
            None => {
                let _s = self
                    .cond
                    .wait_while(s, |s| s.ready.is_empty())
                    .unwrap_or_else(|e| e.into_inner());
                true
            }
            Some(t) => {
                let (s, _) = self
                    .cond
                    .wait_timeout_while(s, t, |s| s.ready.is_empty())
                    .unwrap_or_else(|e| e.into_inner());
                !s.ready.is_empty()
            }
        }
    }

    pub(crate) fn raw_signal(&self) -> u64 {
        self.signal.raw()
    }
}
