//! Single-core async helpers. crossdb-rt is thread-per-core: tasks, sockets and these helpers stay on one core, so
//! they use `Rc` and `RefCell` and never lock.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

/// A boxed future that stays on its core.
pub type LocalBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Wakes every waiter registered before [`Notify::notify`]. A waiter that registers after a notify waits for the
/// next one, so callers check their condition, then wait, then check again.
#[derive(Default)]
pub struct Notify {
    generation: Cell<u64>,
    wakers: RefCell<Vec<Waker>>,
}

impl Notify {
    pub fn new() -> Rc<Notify> {
        Rc::new(Notify::default())
    }

    pub fn notify(&self) {
        self.generation.set(self.generation.get() + 1);
        for w in self.wakers.borrow_mut().drain(..) {
            w.wake();
        }
    }

    /// Completes at the next [`Notify::notify`].
    pub fn notified(self: &Rc<Notify>) -> Notified {
        Notified {
            notify: Rc::clone(self),
            generation: self.generation.get(),
        }
    }
}

pub struct Notified {
    notify: Rc<Notify>,
    generation: u64,
}

impl Future for Notified {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.notify.generation.get() != self.generation {
            return Poll::Ready(());
        }
        let mut wakers = self.notify.wakers.borrow_mut();
        if !wakers.iter().any(|w| w.will_wake(cx.waker())) {
            wakers.push(cx.waker().clone());
        }
        Poll::Pending
    }
}

/// The first of two futures to finish.
pub enum Either<A, B> {
    Left(A),
    Right(B),
}

/// Polls `a` then `b` until one finishes; the other is dropped (which cancels its I/O).
pub async fn race<A: Future, B: Future>(a: A, b: B) -> Either<A::Output, B::Output> {
    let mut a = std::pin::pin!(a);
    let mut b = std::pin::pin!(b);
    std::future::poll_fn(move |cx| {
        if let Poll::Ready(v) = a.as_mut().poll(cx) {
            return Poll::Ready(Either::Left(v));
        }
        if let Poll::Ready(v) = b.as_mut().poll(cx) {
            return Poll::Ready(Either::Right(v));
        }
        Poll::Pending
    })
    .await
}

/// A stop request shared by a server and its connections (wiki ARCH-Chassis-HTTP-Format, "Shutdown").
#[derive(Clone, Default)]
pub struct Shutdown {
    inner: Rc<ShutdownInner>,
}

#[derive(Default)]
struct ShutdownInner {
    stopping: Cell<bool>,
    notify: Rc<Notify>,
}

impl Shutdown {
    pub fn new() -> Shutdown {
        Shutdown::default()
    }

    /// Asks the server to stop. Repeated calls do nothing more.
    pub fn trigger(&self) {
        if !self.inner.stopping.replace(true) {
            self.inner.notify.notify();
        }
    }

    pub fn is_stopping(&self) -> bool {
        self.inner.stopping.get()
    }

    /// Completes once [`Shutdown::trigger`] has been called.
    pub async fn wait(&self) {
        while !self.is_stopping() {
            self.inner.notify.notified().await;
        }
    }
}

/// Counts live tasks, so a server can wait until all of its connections have closed.
#[derive(Clone, Default)]
pub struct Tracker {
    inner: Rc<(Cell<usize>, Rc<Notify>)>,
}

/// One tracked task; dropping it decrements the count.
pub struct Token {
    tracker: Tracker,
}

impl Tracker {
    pub fn token(&self) -> Token {
        self.inner.0.set(self.inner.0.get() + 1);
        Token {
            tracker: self.clone(),
        }
    }

    pub fn count(&self) -> usize {
        self.inner.0.get()
    }

    /// Completes when the count is zero.
    pub async fn idle(&self) {
        while self.count() > 0 {
            self.inner.1.notified().await;
        }
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        let c = &self.tracker.inner.0;
        c.set(c.get() - 1);
        if c.get() == 0 {
            self.tracker.inner.1.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::task::Wake;

    struct Flag(std::sync::atomic::AtomicUsize);
    impl Wake for Flag {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn notify_wakes_registered_waiters_once() {
        let flag = Arc::new(Flag(Default::default()));
        let waker = Waker::from(Arc::clone(&flag));
        let mut cx = Context::from_waker(&waker);
        let n = Notify::new();
        let mut f = Box::pin(n.notified());
        assert!(f.as_mut().poll(&mut cx).is_pending());
        assert!(f.as_mut().poll(&mut cx).is_pending());
        n.notify();
        assert_eq!(flag.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(f.as_mut().poll(&mut cx).is_ready());
    }

    #[test]
    fn tracker_counts_tokens() {
        let t = Tracker::default();
        let a = t.token();
        let b = t.token();
        assert_eq!(t.count(), 2);
        drop(a);
        drop(b);
        assert_eq!(t.count(), 0);
    }

    #[test]
    fn shutdown_is_sticky() {
        let s = Shutdown::new();
        assert!(!s.is_stopping());
        s.trigger();
        s.trigger();
        assert!(s.is_stopping());
    }
}
