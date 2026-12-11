//! The writer queue (decisions 2 and 6): one write transaction at a time; the others wait first in, first out until
//! their deadline. DB 30 replaces it with locks in `crossdb-lock`.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

struct State {
    /// Whether a write transaction holds the writer's turn.
    held: bool,
    /// The next ticket to hand out.
    next: u64,
    /// The tickets waiting, in arrival order.
    waiting: VecDeque<u64>,
}

pub(crate) struct WriterQueue {
    state: Mutex<State>,
    cv: Condvar,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl WriterQueue {
    pub(crate) fn new() -> WriterQueue {
        WriterQueue {
            state: Mutex::new(State {
                held: false,
                next: 0,
                waiting: VecDeque::new(),
            }),
            cv: Condvar::new(),
        }
    }

    /// Takes the writer's turn, waiting behind earlier callers for at most `deadline`. `Err` with the time waited
    /// when the deadline passes first.
    pub(crate) fn acquire(&self, deadline: Duration) -> Result<(), Duration> {
        let start = Instant::now();
        let mut st = lock(&self.state);
        let ticket = st.next;
        st.next += 1;
        st.waiting.push_back(ticket);
        loop {
            if !st.held && st.waiting.front() == Some(&ticket) {
                st.waiting.pop_front();
                st.held = true;
                return Ok(());
            }
            let waited = start.elapsed();
            if waited >= deadline {
                st.waiting.retain(|&t| t != ticket);
                drop(st);
                // The caller behind may now be first.
                self.cv.notify_all();
                return Err(waited);
            }
            st = self
                .cv
                .wait_timeout(st, deadline - waited)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }

    /// Gives the writer's turn to the next caller in line.
    pub(crate) fn release(&self) {
        lock(&self.state).held = false;
        self.cv.notify_all();
    }

    /// How many callers are waiting.
    pub(crate) fn waiting(&self) -> usize {
        lock(&self.state).waiting.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_second_caller_waits_until_the_deadline() {
        let q = WriterQueue::new();
        q.acquire(Duration::ZERO).unwrap();
        let waited = q.acquire(Duration::from_millis(30)).unwrap_err();
        assert!(waited >= Duration::from_millis(30));
        assert_eq!(q.waiting(), 0);
        q.release();
        q.acquire(Duration::ZERO).unwrap();
    }

    #[test]
    fn waiters_are_served_first_in_first_out() {
        let q = Arc::new(WriterQueue::new());
        q.acquire(Duration::ZERO).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut threads = Vec::new();
        for n in 0..4 {
            // Each waiter is queued before the next starts.
            while q.waiting() != n {
                std::thread::yield_now();
            }
            let (q, order) = (Arc::clone(&q), Arc::clone(&order));
            threads.push(std::thread::spawn(move || {
                q.acquire(Duration::from_secs(30)).unwrap();
                lock(&order).push(n);
                q.release();
            }));
        }
        while q.waiting() != 4 {
            std::thread::yield_now();
        }
        q.release();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(*lock(&order), [0, 1, 2, 3]);
    }
}
