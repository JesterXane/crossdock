//! Tasks, wakers and join handles, shared by [`crate::RealRuntime`] and [`crate::SimRuntime`].
//!
//! A task is a pinned, boxed future that lives on one core for its whole life (tasks are not `Send`). Its waker is
//! the standard library's [`Wake`] trait over an `Arc`, so waking is safe code: the waker pushes the task's id into
//! its core's [`WakeQueue`] (a mutex-protected inbox) and, if the core is parked in its reactor, nudges it awake.
//! The same path serves wakes from the core's own thread, from a reactor helper thread, and from other cores.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering, fence};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Wake, Waker};

/// Identifies a task within its core's [`TaskSet`]: slot index and generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct TaskId {
    pub index: u32,
    pub generation: u32,
}

/// Wakes a parked core: an eventfd write (io_uring), a completion packet (IOCP) or a thread unpark (fallback).
pub(crate) trait Nudge: Send + Sync {
    fn nudge(&self);
}

/// The part of a core that other threads touch: woken task ids and the parked flag.
#[derive(Default)]
pub(crate) struct WakeQueue {
    inbox: Mutex<Vec<TaskId>>,
    parked: AtomicBool,
    nudge: OnceLock<Box<dyn Nudge>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A panic while holding this lock leaves only a `Vec` of ids behind, which is still valid.
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl WakeQueue {
    /// Sets how this core is nudged. Called once, after the core's reactor exists.
    pub fn set_nudge(&self, nudge: Box<dyn Nudge>) {
        let _ = self.nudge.set(nudge);
    }

    pub fn push(&self, id: TaskId) {
        lock(&self.inbox).push(id);
        self.notify();
    }

    /// Nudges the core if it is parked. Callers first publish their work (an inbox entry, a ring message), then
    /// call this. The fence pairs with the one in [`WakeQueue::park`]: either the core sees the work, or this call
    /// sees `parked` and nudges.
    pub fn notify(&self) {
        fence(Ordering::SeqCst);
        if self.parked.swap(false, Ordering::SeqCst)
            && let Some(n) = self.nudge.get()
        {
            n.nudge();
        }
    }

    pub fn drain(&self, out: &mut Vec<TaskId>) {
        out.append(&mut lock(&self.inbox));
    }

    /// Marks the core parked. After this the core must re-check every source of work (`has_work` covers the
    /// inbox; the caller checks its message rings) before blocking, and call [`WakeQueue::unpark`] when it stops.
    pub fn park(&self) {
        self.parked.store(true, Ordering::SeqCst);
        fence(Ordering::SeqCst);
    }

    pub fn has_work(&self) -> bool {
        !lock(&self.inbox).is_empty()
    }

    pub fn unpark(&self) {
        self.parked.store(false, Ordering::SeqCst);
    }
}

struct TaskWaker {
    id: TaskId,
    queue: Arc<WakeQueue>,
}

impl Wake for TaskWaker {
    fn wake(self: Arc<Self>) {
        self.queue.push(self.id);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.queue.push(self.id);
    }
}

/// How a task's future ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskExit {
    Finished,
    Aborted,
}

pub(crate) type BoxedTask = Pin<Box<dyn Future<Output = TaskExit>>>;

struct Slot {
    generation: u32,
    future: Option<BoxedTask>,
    waker: Option<Waker>,
    /// The task's spawn number within the runtime (the trace's task number).
    number: u32,
    /// The core the task runs on (always this core in the real runtime; any simulated core in the simulator).
    core: usize,
    /// In the run queue and not yet polled: further wakes are dropped.
    queued: bool,
    /// Being polled: the future is out of its slot.
    running: bool,
}

/// A core's tasks.
pub(crate) struct TaskSet {
    slots: Vec<Slot>,
    free: Vec<u32>,
    live: usize,
    queue: Arc<WakeQueue>,
}

/// What [`TaskSet::poll`] did.
pub(crate) enum Polled {
    /// The id was stale (the task already ended).
    #[cfg_attr(not(test), allow(dead_code))]
    Stale,
    Pending,
    Exited(TaskExit),
}

impl TaskSet {
    pub fn new(queue: Arc<WakeQueue>) -> TaskSet {
        TaskSet {
            slots: Vec::new(),
            free: Vec::new(),
            live: 0,
            queue,
        }
    }

    #[cfg(test)]
    pub fn queue(&self) -> &Arc<WakeQueue> {
        &self.queue
    }

    pub fn live(&self) -> usize {
        self.live
    }

    /// Adds a task and queues it to run. It is placed in the wake inbox, so it runs in spawn order with other
    /// woken tasks.
    pub fn insert(&mut self, future: BoxedTask, number: u32, core: usize) -> TaskId {
        let index = match self.free.pop() {
            Some(i) => i,
            None => {
                self.slots.push(Slot {
                    generation: 0,
                    future: None,
                    waker: None,
                    number: 0,
                    core: 0,
                    queued: false,
                    running: false,
                });
                (self.slots.len() - 1) as u32
            }
        };
        let slot = &mut self.slots[index as usize];
        slot.generation = slot.generation.wrapping_add(1);
        let id = TaskId {
            index,
            generation: slot.generation,
        };
        slot.future = Some(future);
        slot.waker = Some(Waker::from(Arc::new(TaskWaker {
            id,
            queue: Arc::clone(&self.queue),
        })));
        slot.number = number;
        slot.core = core;
        slot.queued = false;
        slot.running = false;
        self.live += 1;
        self.queue.push(id);
        id
    }

    fn slot(&self, id: TaskId) -> Option<&Slot> {
        self.slots
            .get(id.index as usize)
            .filter(|s| s.generation == id.generation && (s.future.is_some() || s.running))
    }

    /// Marks a woken task queued. Returns `false` if it is stale or already queued, so the caller drops the wake.
    pub fn mark_queued(&mut self, id: TaskId) -> bool {
        if self.slot(id).is_none() {
            return false;
        }
        let slot = &mut self.slots[id.index as usize];
        if slot.queued {
            return false;
        }
        slot.queued = true;
        true
    }

    pub fn number(&self, id: TaskId) -> Option<u32> {
        self.slot(id).map(|s| s.number)
    }

    pub fn core(&self, id: TaskId) -> Option<usize> {
        self.slot(id).map(|s| s.core)
    }

    /// Takes the task's future out of its slot for polling, so the future can spawn (which borrows the set) while
    /// it runs. Give it back with [`TaskSet::finish_poll`].
    pub fn begin_poll(&mut self, id: TaskId) -> Option<(BoxedTask, Waker)> {
        self.slot(id)?;
        let slot = &mut self.slots[id.index as usize];
        slot.queued = false;
        let future = slot.future.take()?;
        slot.running = true;
        Some((future, slot.waker.clone().expect("a live task has a waker")))
    }

    /// Returns a polled future to its slot, or frees the slot if the task ended.
    pub fn finish_poll(&mut self, id: TaskId, future: BoxedTask, done: bool) {
        let slot = &mut self.slots[id.index as usize];
        slot.running = false;
        if done {
            slot.waker = None;
            slot.queued = false;
            self.live -= 1;
            self.free.push(id.index);
            drop(future);
        } else {
            slot.future = Some(future);
        }
    }

    /// Polls one task. The caller must not hold a borrow of the set across this call (see [`TaskSet::begin_poll`]);
    /// this helper is for callers that own the set outright.
    #[cfg(test)]
    pub fn poll(&mut self, id: TaskId) -> Polled {
        let Some((mut future, waker)) = self.begin_poll(id) else {
            return Polled::Stale;
        };
        let mut cx = Context::from_waker(&waker);
        match future.as_mut().poll(&mut cx) {
            Poll::Pending => {
                self.finish_poll(id, future, false);
                Polled::Pending
            }
            Poll::Ready(exit) => {
                self.finish_poll(id, future, true);
                Polled::Exited(exit)
            }
        }
    }

    /// Removes every live task and returns them with their numbers and cores, in slot order. The caller drops the
    /// futures (outside any borrow of the set), which cancels their I/O.
    pub fn take_all(&mut self) -> Vec<(u32, usize, BoxedTask)> {
        let mut out = Vec::new();
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if let Some(f) = slot.future.take() {
                slot.waker = None;
                slot.queued = false;
                self.live -= 1;
                self.free.push(index as u32);
                out.push((slot.number, slot.core, f));
            }
        }
        out
    }
}

/// Why a [`JoinHandle`] has no output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinError {
    /// [`JoinHandle::abort`] dropped the task.
    Aborted,
    /// The runtime shut down before the task finished.
    Shutdown,
}

impl std::fmt::Display for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            JoinError::Aborted => "the task was aborted",
            JoinError::Shutdown => "the runtime shut down before the task finished",
        })
    }
}

impl std::error::Error for JoinError {}

struct JoinState<T> {
    output: Option<Result<T, JoinError>>,
    abort_requested: bool,
    join_waker: Option<Waker>,
    task_waker: Option<Waker>,
}

/// Waits for a spawned task's output. Dropping the handle detaches the task, which keeps running.
pub struct JoinHandle<T> {
    state: Rc<RefCell<JoinState<T>>>,
}

impl<T> JoinHandle<T> {
    /// Asks the task to stop: its future is dropped the next time the core reaches it, cancelling its I/O, and the
    /// handle yields [`JoinError::Aborted`]. Does nothing if the task already finished.
    pub fn abort(&self) {
        let mut st = self.state.borrow_mut();
        if st.output.is_some() {
            return;
        }
        st.abort_requested = true;
        if let Some(w) = st.task_waker.take() {
            drop(st);
            w.wake();
        }
    }

    pub fn is_finished(&self) -> bool {
        self.state.borrow().output.is_some()
    }
}

impl<T> Future for JoinHandle<T> {
    type Output = Result<T, JoinError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut st = self.state.borrow_mut();
        match st.output.take() {
            Some(out) => Poll::Ready(out),
            None => {
                st.join_waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

/// The task future that wraps a spawned future and reports to its [`JoinHandle`].
struct Wrapped<F: Future> {
    inner: Option<Pin<Box<F>>>,
    state: Rc<RefCell<JoinState<F::Output>>>,
}

impl<F: Future> Wrapped<F> {
    fn complete(&mut self, out: Result<F::Output, JoinError>) {
        let waker = {
            let mut st = self.state.borrow_mut();
            st.output = Some(out);
            st.task_waker = None;
            st.join_waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }
}

impl<F: Future> Future for Wrapped<F> {
    type Output = TaskExit;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<TaskExit> {
        // `Wrapped` is `Unpin`: the inner future is boxed.
        let this = self.get_mut();
        let Some(inner) = this.inner.as_mut() else {
            return Poll::Ready(TaskExit::Finished);
        };
        if this.state.borrow().abort_requested {
            this.inner = None;
            this.complete(Err(JoinError::Aborted));
            return Poll::Ready(TaskExit::Aborted);
        }
        this.state.borrow_mut().task_waker = Some(cx.waker().clone());
        match inner.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(out) => {
                this.inner = None;
                this.complete(Ok(out));
                Poll::Ready(TaskExit::Finished)
            }
        }
    }
}

impl<F: Future> Drop for Wrapped<F> {
    fn drop(&mut self) {
        if self.inner.is_some() {
            // Dropped before finishing: the runtime is shutting down.
            self.inner = None;
            self.complete(Err(JoinError::Shutdown));
        }
    }
}

/// Wraps `future` into a task and its handle.
pub(crate) fn wrap<F>(future: F) -> (BoxedTask, JoinHandle<F::Output>)
where
    F: Future + 'static,
    F::Output: 'static,
{
    let state = Rc::new(RefCell::new(JoinState {
        output: None,
        abort_requested: false,
        join_waker: None,
        task_waker: None,
    }));
    let task = Wrapped {
        inner: Some(Box::pin(future)),
        state: Rc::clone(&state),
    };
    (Box::pin(task), JoinHandle { state })
}

/// Yields once: the task is woken and queued behind the other ready tasks.
pub fn yield_now() -> YieldNow {
    YieldNow { yielded: false }
}

/// The future of [`yield_now`].
pub struct YieldNow {
    yielded: bool,
}

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.yielded {
            Poll::Ready(())
        } else {
            self.yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn run_all(set: &mut TaskSet) -> Vec<(TaskId, Polled)> {
        let mut out = Vec::new();
        loop {
            let mut woken = Vec::new();
            set.queue().drain(&mut woken);
            if woken.is_empty() {
                return out;
            }
            for id in woken {
                if set.mark_queued(id) {
                    let p = set.poll(id);
                    out.push((id, p));
                }
            }
        }
    }

    #[test]
    fn tasks_run_join_and_free_their_slots() {
        let mut set = TaskSet::new(Arc::new(WakeQueue::default()));
        let (task, handle) = wrap(async { 41 + 1 });
        let id = set.insert(task, 0, 0);
        assert_eq!(set.live(), 1);
        assert_eq!(set.number(id), Some(0));
        assert_eq!(set.core(id), Some(0));
        let polled = run_all(&mut set);
        assert!(matches!(polled[0].1, Polled::Exited(TaskExit::Finished)));
        assert_eq!(set.live(), 0);
        assert!(handle.is_finished());
        let mut handle = Box::pin(handle);
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert_eq!(handle.as_mut().poll(&mut cx), Poll::Ready(Ok(42)));
        assert!(matches!(set.poll(id), Polled::Stale));
        // The slot is reused with a new generation.
        let (task, _) = wrap(async {});
        let again = set.insert(task, 1, 0);
        assert_eq!(again.index, id.index);
        assert_ne!(again.generation, id.generation);
    }

    #[test]
    fn yield_requeues_and_duplicate_wakes_are_dropped() {
        let mut set = TaskSet::new(Arc::new(WakeQueue::default()));
        let polls = Rc::new(Cell::new(0));
        let p = Rc::clone(&polls);
        let (task, _h) = wrap(async move {
            p.set(p.get() + 1);
            yield_now().await;
            p.set(p.get() + 1);
        });
        let id = set.insert(task, 0, 0);
        // A second wake before the first poll is dropped.
        set.queue().push(id);
        let polled = run_all(&mut set);
        assert_eq!(polled.len(), 2);
        assert_eq!(polls.get(), 2);
    }

    #[test]
    fn abort_drops_the_future_and_shutdown_reports_it() {
        let mut set = TaskSet::new(Arc::new(WakeQueue::default()));
        let (task, handle) = wrap(std::future::pending::<()>());
        set.insert(task, 0, 0);
        run_all(&mut set);
        handle.abort();
        let polled = run_all(&mut set);
        assert!(matches!(polled[0].1, Polled::Exited(TaskExit::Aborted)));
        let mut handle = Box::pin(handle);
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(
            handle.as_mut().poll(&mut cx),
            Poll::Ready(Err(JoinError::Aborted))
        );
        handle.abort();

        let (task, handle) = wrap(std::future::pending::<()>());
        set.insert(task, 1, 0);
        run_all(&mut set);
        let all = set.take_all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0, 1);
        drop(all);
        let mut handle = Box::pin(handle);
        assert_eq!(
            handle.as_mut().poll(&mut cx),
            Poll::Ready(Err(JoinError::Shutdown))
        );
        assert_eq!(
            JoinError::Shutdown.to_string(),
            "the runtime shut down before the task finished"
        );
    }

    #[test]
    fn a_parked_queue_is_nudged_once() {
        struct Count(Arc<std::sync::atomic::AtomicU32>);
        impl Nudge for Count {
            fn nudge(&self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let n = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let q = WakeQueue::default();
        q.set_nudge(Box::new(Count(Arc::clone(&n))));
        let id = TaskId {
            index: 0,
            generation: 1,
        };
        q.push(id);
        assert_eq!(n.load(Ordering::SeqCst), 0, "not parked: no nudge");
        assert!(q.has_work());
        let mut out = Vec::new();
        q.drain(&mut out);
        q.park();
        q.push(id);
        q.push(id);
        assert_eq!(n.load(Ordering::SeqCst), 1, "one nudge per park");
        q.unpark();
    }
}
