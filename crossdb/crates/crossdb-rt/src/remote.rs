//! A one-shot channel for the result of work sent to another core ([`crate::Runtime::submit_to`]).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

struct State<T> {
    value: Option<T>,
    closed: bool,
    waker: Option<Waker>,
}

/// The remote core's end: delivers one value, or closes the channel when dropped without one.
pub(crate) struct Sender<T> {
    state: Arc<Mutex<State<T>>>,
}

/// The result of work submitted to another core: `Ok(value)`, or [`Canceled`] if the target core stopped (it shut
/// down, or the task was dropped) before producing it.
pub struct RemoteHandle<T> {
    state: Arc<Mutex<State<T>>>,
}

/// The remote work ended without a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Canceled;

impl std::fmt::Display for Canceled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the remote core stopped before producing a result")
    }
}

impl std::error::Error for Canceled {}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) fn channel<T>() -> (Sender<T>, RemoteHandle<T>) {
    let state = Arc::new(Mutex::new(State {
        value: None,
        closed: false,
        waker: None,
    }));
    (
        Sender {
            state: Arc::clone(&state),
        },
        RemoteHandle { state },
    )
}

impl<T> Sender<T> {
    pub fn send(self, value: T) {
        let waker = {
            let mut st = lock(&self.state);
            st.value = Some(value);
            st.closed = true;
            st.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
        // `Drop` sees `closed` and does nothing more.
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let waker = {
            let mut st = lock(&self.state);
            if st.closed {
                return;
            }
            st.closed = true;
            st.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }
}

impl<T> Future for RemoteHandle<T> {
    type Output = Result<T, Canceled>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut st = lock(&self.state);
        if let Some(v) = st.value.take() {
            return Poll::Ready(Ok(v));
        }
        if st.closed {
            return Poll::Ready(Err(Canceled));
        }
        st.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_arrive_and_dropped_senders_cancel() {
        let mut cx = Context::from_waker(Waker::noop());
        let (tx, rx) = channel();
        let mut rx = Box::pin(rx);
        assert!(rx.as_mut().poll(&mut cx).is_pending());
        tx.send(5);
        assert_eq!(rx.as_mut().poll(&mut cx), Poll::Ready(Ok(5)));

        let (tx, rx) = channel::<u8>();
        drop(tx);
        let mut rx = Box::pin(rx);
        assert_eq!(rx.as_mut().poll(&mut cx), Poll::Ready(Err(Canceled)));
        assert!(Canceled.to_string().contains("stopped"));
    }

    #[test]
    fn a_value_sent_from_another_thread_wakes_the_receiver() {
        let (tx, rx) = channel();
        let t = std::thread::spawn(move || tx.send(String::from("hi")));
        t.join().unwrap();
        let mut rx = Box::pin(rx);
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(rx.as_mut().poll(&mut cx), Poll::Ready(Ok("hi".into())));
    }
}
