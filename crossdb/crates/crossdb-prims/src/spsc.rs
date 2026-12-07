//! A bounded, lock-free, single-producer single-consumer ring (DB 3, JAM-730).
//!
//! `crossdb-rt` gives every ordered pair of cores one of these rings for cross-core messages (the thread-per-core
//! design of Seastar's `smp` queues). One thread owns the [`Producer`], one thread owns the [`Consumer`]; neither
//! side ever takes a lock.
//!
//! The algorithm is the classic Lamport ring with two monotonically increasing counters:
//!
//! - the producer owns `tail` and only reads `head`; the consumer owns `head` and only reads `tail`;
//! - the producer writes a slot, then publishes it with a `Release` store of `tail + 1`; the consumer's `Acquire`
//!   load of `tail` therefore sees the slot's contents ("happens-before", see the `std::sync::atomic` docs on
//!   `Release` and `Acquire`);
//! - symmetrically, the consumer reads a slot, then frees it with a `Release` store of `head + 1`, and the
//!   producer's `Acquire` load of `head` orders its next write of that slot after the read.
//!
//! The counters wrap at `usize::MAX`; `tail - head` (wrapping) is the number of items, which never exceeds the
//! capacity, a power of two, so `index & (capacity - 1)` maps a counter to its slot.

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Keeps `head` and `tail` on separate cache lines, so the two threads do not invalidate each other's line on
/// every operation (false sharing). 128 bytes covers the 64-byte lines of x86_64 and the adjacent-line prefetcher,
/// and the 128-byte lines of some aarch64 cores.
#[repr(align(128))]
struct Padded(AtomicUsize);

struct Ring<T> {
    head: Padded,
    tail: Padded,
    mask: usize,
    slots: Box<[UnsafeCell<MaybeUninit<T>>]>,
}

// SAFETY: a `Ring<T>` is shared by exactly one producer and one consumer. A slot is written only by the producer
// while it is free and read only by the consumer while it is full, and the Release/Acquire pairs on `head` and
// `tail` order those accesses (module docs), so no slot is accessed by both threads at once. Moving `T` values
// between threads requires `T: Send`.
unsafe impl<T: Send> Sync for Ring<T> {}
// SAFETY: as above; the ring owns its `T` values, which may be dropped on either thread, so `T: Send` suffices.
unsafe impl<T: Send> Send for Ring<T> {}

impl<T> Drop for Ring<T> {
    fn drop(&mut self) {
        // Both ends are gone (this is the last `Arc`), so plain loads see the final counters.
        let head = self.head.0.load(Ordering::Acquire);
        let tail = self.tail.0.load(Ordering::Acquire);
        let mut i = head;
        while i != tail {
            let slot = &self.slots[i & self.mask];
            // SAFETY: slots in `head..tail` hold values the producer wrote and the consumer never read, and nothing
            // else can access them now; each is dropped exactly once.
            unsafe { (*slot.get()).assume_init_drop() };
            i = i.wrapping_add(1);
        }
    }
}

/// The sending end. Not `Clone`: there is only one producer.
pub struct Producer<T> {
    ring: Arc<Ring<T>>,
    /// The producer's own copy of `tail` (only it writes `tail`).
    tail: usize,
    /// The last `head` it read; refreshed only when the ring looks full.
    cached_head: usize,
}

/// The receiving end. Not `Clone`: there is only one consumer.
pub struct Consumer<T> {
    ring: Arc<Ring<T>>,
    head: usize,
    cached_tail: usize,
}

/// A ring holding up to `capacity` items, rounded up to a power of two (at least 1).
pub fn channel<T>(capacity: usize) -> (Producer<T>, Consumer<T>) {
    let capacity = capacity.max(1).next_power_of_two();
    let slots: Box<[UnsafeCell<MaybeUninit<T>>]> = (0..capacity)
        .map(|_| UnsafeCell::new(MaybeUninit::uninit()))
        .collect();
    let ring = Arc::new(Ring {
        head: Padded(AtomicUsize::new(0)),
        tail: Padded(AtomicUsize::new(0)),
        mask: capacity - 1,
        slots,
    });
    (
        Producer {
            ring: Arc::clone(&ring),
            tail: 0,
            cached_head: 0,
        },
        Consumer {
            ring,
            head: 0,
            cached_tail: 0,
        },
    )
}

impl<T> Producer<T> {
    pub fn capacity(&self) -> usize {
        self.ring.mask + 1
    }

    /// Appends `value`, or gives it back when the ring is full.
    pub fn push(&mut self, value: T) -> Result<(), T> {
        let capacity = self.ring.mask + 1;
        if self.tail.wrapping_sub(self.cached_head) == capacity {
            self.cached_head = self.ring.head.0.load(Ordering::Acquire);
            if self.tail.wrapping_sub(self.cached_head) == capacity {
                return Err(value);
            }
        }
        let slot = &self.ring.slots[self.tail & self.ring.mask];
        // SAFETY: `tail - head < capacity`, so this slot is free: the consumer finished reading it (its Release store
        // of `head` past it happened-before our Acquire load) or never held it. Only this producer writes slots.
        unsafe { (*slot.get()).write(value) };
        self.tail = self.tail.wrapping_add(1);
        self.ring.tail.0.store(self.tail, Ordering::Release);
        Ok(())
    }

    /// Whether a [`Producer::push`] would succeed now (a snapshot: the consumer may free more room right after).
    pub fn has_room(&mut self) -> bool {
        self.cached_head = self.ring.head.0.load(Ordering::Acquire);
        self.tail.wrapping_sub(self.cached_head) < self.ring.mask + 1
    }

    /// Whether the consumer has been dropped.
    pub fn is_closed(&self) -> bool {
        Arc::strong_count(&self.ring) == 1
    }
}

impl<T> Consumer<T> {
    pub fn capacity(&self) -> usize {
        self.ring.mask + 1
    }

    /// Takes the oldest item, if any.
    pub fn pop(&mut self) -> Option<T> {
        if self.head == self.cached_tail {
            self.cached_tail = self.ring.tail.0.load(Ordering::Acquire);
            if self.head == self.cached_tail {
                return None;
            }
        }
        let slot = &self.ring.slots[self.head & self.ring.mask];
        // SAFETY: `head != tail`, so this slot is full: the producer's Release store of `tail` past it
        // happened-before our Acquire load. Only this consumer reads slots, and it reads each full slot once.
        let value = unsafe { (*slot.get()).assume_init_read() };
        self.head = self.head.wrapping_add(1);
        self.ring.head.0.store(self.head, Ordering::Release);
        Some(value)
    }

    /// Whether no item is waiting (a snapshot: the producer may push right after).
    pub fn is_empty(&mut self) -> bool {
        self.cached_tail = self.ring.tail.0.load(Ordering::Acquire);
        self.head == self.cached_tail
    }

    /// Whether the producer has been dropped. Items it pushed before can still be popped.
    pub fn is_closed(&self) -> bool {
        Arc::strong_count(&self.ring) == 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;
    use std::sync::atomic::AtomicUsize as Counter;

    #[test]
    fn capacity_rounds_up_and_full_rings_refuse() {
        let (mut tx, mut rx) = channel::<u32>(3);
        assert_eq!(tx.capacity(), 4);
        assert_eq!(rx.capacity(), 4);
        for i in 0..4 {
            tx.push(i).unwrap();
        }
        assert_eq!(tx.push(9), Err(9));
        assert!(!tx.has_room());
        assert_eq!(rx.pop(), Some(0));
        assert!(tx.has_room());
        tx.push(4).unwrap();
        let rest: Vec<u32> = std::iter::from_fn(|| rx.pop()).collect();
        assert_eq!(rest, vec![1, 2, 3, 4]);
        assert!(rx.is_empty());
        assert_eq!(channel::<u8>(0).0.capacity(), 1);
    }

    #[test]
    fn counters_wrap_without_losing_items() {
        let (mut tx, mut rx) = channel::<usize>(2);
        // Start both counters just below the wrap point.
        tx.tail = usize::MAX - 2;
        tx.cached_head = usize::MAX - 2;
        rx.head = usize::MAX - 2;
        rx.cached_tail = usize::MAX - 2;
        tx.ring.head.0.store(usize::MAX - 2, Ordering::Relaxed);
        tx.ring.tail.0.store(usize::MAX - 2, Ordering::Relaxed);
        for i in 0..10 {
            tx.push(i).unwrap();
            tx.push(i + 100).unwrap();
            assert!(tx.push(0).is_err());
            assert_eq!(rx.pop(), Some(i));
            assert_eq!(rx.pop(), Some(i + 100));
            assert_eq!(rx.pop(), None);
        }
    }

    struct Tracked(Rc<Counter>);
    impl Drop for Tracked {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn unread_items_are_dropped_exactly_once() {
        let drops = Rc::new(Counter::new(0));
        // Rc is not Send, but nothing here crosses a thread; the ring's own code is what is under test.
        let (mut tx, mut rx) = channel::<Tracked>(4);
        for _ in 0..3 {
            assert!(tx.push(Tracked(Rc::clone(&drops))).is_ok());
        }
        drop(rx.pop());
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(!tx.is_closed());
        drop(rx);
        assert!(tx.is_closed());
        drop(tx);
        assert_eq!(drops.load(Ordering::Relaxed), 3);
    }

    /// Two real threads hammer the ring; every value arrives once, in order. Under Miri this explores thread
    /// interleavings and weak-memory behaviours of the Release/Acquire pairs (run it with several
    /// `-Zmiri-seed`s or `-Zmiri-many-seeds`).
    #[test]
    fn values_cross_threads_in_order() {
        let count: usize = if cfg!(miri) { 200 } else { 200_000 };
        let (mut tx, mut rx) = channel::<usize>(8);
        let producer = std::thread::spawn(move || {
            for i in 0..count {
                let mut v = i;
                loop {
                    match tx.push(v) {
                        Ok(()) => break,
                        Err(back) => {
                            v = back;
                            std::thread::yield_now();
                        }
                    }
                }
            }
        });
        let mut expected = 0;
        while expected < count {
            match rx.pop() {
                Some(v) => {
                    assert_eq!(v, expected);
                    expected += 1;
                }
                None => std::thread::yield_now(),
            }
        }
        producer.join().unwrap();
        assert!(rx.is_closed());
        assert_eq!(rx.pop(), None);
    }

    /// Heap values (boxes) cross threads; a lost or doubled ordering would show up as a use-after-free or leak
    /// under Miri.
    #[test]
    fn boxed_values_cross_threads() {
        let count: usize = if cfg!(miri) { 64 } else { 20_000 };
        let (mut tx, mut rx) = channel::<Box<usize>>(4);
        let producer = std::thread::spawn(move || {
            for i in 0..count {
                let mut v = Box::new(i);
                while let Err(back) = tx.push(v) {
                    v = back;
                    std::thread::yield_now();
                }
            }
        });
        let mut sum = 0;
        let mut n = 0;
        while n < count {
            if let Some(v) = rx.pop() {
                sum += *v;
                n += 1;
            } else {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();
        assert_eq!(sum, count * (count - 1) / 2);
    }
}
