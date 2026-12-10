//! The writer queue: one write transaction at a time.
//!
//! A writer that finds the slot taken waits its turn, first in first out, up to a deadline; past it the call fails with
//! [`TxnError::Busy`] and the writer leaves the queue (DB 28a decision 2, the user, 2026-12-09). The slot is released when
//! the [`WriterPermit`] is dropped, which hands it to the writer at the head of the queue.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::TxnError;

/// How long a writer waits for the slot when the caller gives no deadline (DB 28a decision 2: 5 seconds).
pub const DEFAULT_WRITER_WAIT: Duration = Duration::from_secs(5);

/// Admits one writer at a time.
#[derive(Debug, Default)]
pub struct WriterQueue {
    state: Mutex<State>,
    turn: Condvar,
}

#[derive(Debug, Default)]
struct State {
    /// A permit is alive.
    held: bool,
    /// The next waiter's ticket.
    next: u64,
    /// The tickets of the waiting writers, oldest first.
    waiting: VecDeque<u64>,
}

/// The writer slot, held until dropped.
#[derive(Debug)]
pub struct WriterPermit {
    queue: Arc<WriterQueue>,
}

impl WriterQueue {
    pub fn new() -> Arc<WriterQueue> {
        Arc::new(WriterQueue::default())
    }

    /// Takes the writer slot, waiting up to `wait` ([`DEFAULT_WRITER_WAIT`] when `None`) behind the writers already
    /// queued. `Some(Duration::ZERO)` never waits.
    pub fn acquire(self: &Arc<Self>, wait: Option<Duration>) -> Result<WriterPermit, TxnError> {
        let wait = wait.unwrap_or(DEFAULT_WRITER_WAIT);
        // A wait too long to add to now (`checked_add` overflows) has no deadline.
        let deadline = Instant::now().checked_add(wait);
        let mut state = self.lock();
        if !state.held && state.waiting.is_empty() {
            state.held = true;
            return Ok(self.permit());
        }
        let ticket = state.next;
        state.next += 1;
        state.waiting.push_back(ticket);
        loop {
            if !state.held && state.waiting.front() == Some(&ticket) {
                state.waiting.pop_front();
                state.held = true;
                return Ok(self.permit());
            }
            let now = Instant::now();
            match deadline {
                Some(d) if now >= d => {
                    state.waiting.retain(|&t| t != ticket);
                    // The writer behind this one may now be at the head with the slot free.
                    self.turn.notify_all();
                    return Err(TxnError::Busy);
                }
                Some(d) => {
                    state = self
                        .turn
                        .wait_timeout(state, d - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                None => state = self.turn.wait(state).unwrap_or_else(|e| e.into_inner()),
            }
        }
    }

    /// The number of writers waiting for the slot.
    pub fn waiting(&self) -> usize {
        self.lock().waiting.len()
    }

    /// Whether a permit is alive.
    pub fn is_held(&self) -> bool {
        self.lock().held
    }

    fn permit(self: &Arc<Self>) -> WriterPermit {
        WriterPermit {
            queue: Arc::clone(self),
        }
    }

    /// The state lock. No code panics while holding it, so a poisoned lock still holds consistent state.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for WriterPermit {
    fn drop(&mut self) {
        self.queue.lock().held = false;
        self.queue.turn.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    /// Spins until `n` writers are queued, so tests order their threads without sleeping for a guessed time.
    /// Fails the test after 30 s instead of spinning forever if the count is never reached.
    fn until_waiting(q: &WriterQueue, n: usize) {
        let give_up = Instant::now() + Duration::from_secs(30);
        while q.waiting() != n {
            assert!(
                Instant::now() < give_up,
                "{n} writers never queued (now {})",
                q.waiting()
            );
            thread::yield_now();
        }
    }

    #[test]
    fn a_free_slot_is_taken_at_once_and_released_on_drop() {
        let q = WriterQueue::new();
        let p = q.acquire(Some(Duration::ZERO)).unwrap();
        assert!(q.is_held());
        drop(p);
        assert!(!q.is_held());
        q.acquire(Some(Duration::ZERO)).unwrap();
    }

    #[test]
    fn a_second_writer_fails_busy_at_its_deadline() {
        let q = WriterQueue::new();
        let _p = q.acquire(None).unwrap();
        let start = Instant::now();
        assert_eq!(
            q.acquire(Some(Duration::from_millis(50))).unwrap_err(),
            TxnError::Busy
        );
        assert!(start.elapsed() >= Duration::from_millis(50));
        assert_eq!(q.waiting(), 0, "a writer that gave up leaves the queue");
        assert_eq!(q.acquire(Some(Duration::ZERO)).unwrap_err(), TxnError::Busy);
    }

    #[test]
    fn the_default_wait_is_five_seconds() {
        assert_eq!(DEFAULT_WRITER_WAIT, Duration::from_secs(5));
    }

    #[test]
    fn a_waiting_writer_gets_the_slot_when_the_holder_drops_it() {
        let q = WriterQueue::new();
        let p = q.acquire(None).unwrap();
        let q2 = Arc::clone(&q);
        let t = thread::spawn(move || q2.acquire(Some(Duration::from_secs(60))).map(|_| ()));
        until_waiting(&q, 1);
        drop(p);
        t.join().unwrap().unwrap();
    }

    #[test]
    fn waiting_writers_are_admitted_first_in_first_out() {
        let q = WriterQueue::new();
        let first = q.acquire(None).unwrap();
        let (tx, rx) = mpsc::channel();
        let mut threads = Vec::new();
        for i in 0..5 {
            let (q2, tx) = (Arc::clone(&q), tx.clone());
            threads.push(thread::spawn(move || {
                let p = q2.acquire(Some(Duration::from_secs(60))).unwrap();
                tx.send(i).unwrap();
                drop(p);
            }));
            until_waiting(&q, i + 1);
        }
        drop(first);
        for t in threads {
            t.join().unwrap();
        }
        let order: Vec<usize> = rx.try_iter().collect();
        assert_eq!(order, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn a_writer_that_times_out_does_not_block_the_one_behind_it() {
        let q = WriterQueue::new();
        let holder = q.acquire(None).unwrap();
        let q2 = Arc::clone(&q);
        // 2 s, so the second writer can queue behind it before it gives up even on a loaded machine. (100 ms raced:
        // the impatient writer could leave before the test saw both queued, and the test spun forever.)
        let impatient = thread::spawn(move || q2.acquire(Some(Duration::from_secs(2))).map(|_| ()));
        until_waiting(&q, 1);
        let q3 = Arc::clone(&q);
        let patient = thread::spawn(move || q3.acquire(Some(Duration::from_secs(60))).map(|_| ()));
        until_waiting(&q, 2);
        assert_eq!(impatient.join().unwrap().unwrap_err(), TxnError::Busy);
        drop(holder);
        patient.join().unwrap().unwrap();
    }

    #[test]
    fn a_newcomer_does_not_jump_the_queue() {
        // The slot is free but a writer is already queued (it has not woken yet): a new zero-wait call must not take it.
        let q = WriterQueue::new();
        let holder = q.acquire(None).unwrap();
        let q2 = Arc::clone(&q);
        let queued = thread::spawn(move || q2.acquire(Some(Duration::from_secs(60))).map(|_| ()));
        until_waiting(&q, 1);
        {
            let mut s = q.lock();
            s.held = false; // free the slot without waking anyone, as if the holder just dropped it
            assert_eq!(s.waiting.len(), 1);
        }
        assert_eq!(q.acquire(Some(Duration::ZERO)).unwrap_err(), TxnError::Busy);
        std::mem::forget(holder); // its release was simulated above
        q.turn.notify_all();
        queued.join().unwrap().unwrap();
    }
}
