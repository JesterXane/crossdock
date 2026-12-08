//! Epoch-based reclamation (DB 4, JAM-731), the scheme of Fraser's thesis, *Practical lock-freedom* (University of
//! Cambridge Technical Report UCAM-CL-TR-579, 2004, section 5.2.3).
//!
//! The problem: a lock-free structure unlinks a node while other threads may still be reading it, so the node
//! cannot be freed at once. The scheme:
//!
//! - a global epoch counter; every thread that touches shared nodes registers a participant ([`Handle`]);
//! - a thread *pins* itself ([`Handle::pin`]) before reading shared nodes, recording the global epoch it saw, and
//!   unpins when the [`Guard`] drops;
//! - an unlinked node is *retired* ([`Guard::retire`]) into a limbo bag tagged with the global epoch at that time;
//! - the global epoch advances from `e` to `e + 1` only when every pinned participant has recorded `e`;
//! - a bag tagged `t` is freed once the global epoch reaches `t + 2`.
//!
//! Why two epochs: a reader that could still hold a retired node was pinned when the node was unlinked, so it
//! recorded an epoch no later than the bag's tag `t`. While it stays pinned, the epoch cannot move past `t + 1`;
//! reaching `t + 2` therefore proves it has unpinned. Fraser keeps three limbo lists per epoch; tagging each bag
//! with its epoch is the same rule, written for per-thread bags. Epochs are `u64` and never wrap in practice (one
//! advance per nanosecond would take 584 years).
//!
//! Memory ordering: pinning stores the participant's epoch and then issues a `SeqCst` fence before any shared
//! read; advancing issues a `SeqCst` fence before reading the participants. Of two such fences, one is first in
//! the single total order of `SeqCst` operations, so either the advancing thread sees the pin, or the pinned thread
//! reads the structure after everything the advancing thread saw (`std::sync::atomic::fence` documentation).

use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Arc, Mutex};

/// Retire this many objects before a handle seals its bag and tries to advance and collect.
pub const BAG_SIZE: usize = 64;
/// A handle also tries to advance and collect on every this-many outermost unpins.
pub const COLLECT_EVERY: usize = 128;

const PINNED: u64 = 1;

/// A retired object: its address and how to free it.
struct Retired {
    ptr: *mut (),
    /// Frees the object at `ptr`.
    ///
    /// # Safety
    ///
    /// Called once, with `ptr`, when no thread can still read the object.
    free: unsafe fn(*mut ()),
}

// SAFETY: a `Retired` is created only from a `T: Send` (see `Guard::retire` and `Guard::retire_raw`), and freeing
// it is the one access left, so it may move to whichever thread collects it.
unsafe impl Send for Retired {}

/// # Safety
///
/// `p` came from `Box::<T>::into_raw` and is freed nowhere else.
unsafe fn free_box<T>(p: *mut ()) {
    // SAFETY: the caller's guarantee.
    drop(unsafe { Box::from_raw(p.cast::<T>()) });
}

impl Retired {
    fn free(self) {
        // SAFETY: each `Retired` is freed exactly once (it is consumed here), two epochs after retirement, when no
        // pinned reader can hold it (module docs).
        unsafe { (self.free)(self.ptr) }
    }
}

/// A participant's published state: `epoch << 1 | pinned`.
struct Slot {
    state: AtomicU64,
}

struct Global {
    epoch: AtomicU64,
    participants: Mutex<Vec<Arc<Slot>>>,
    /// Bags left by handles that were dropped, freed by whoever collects next.
    orphans: Mutex<Vec<(u64, Vec<Retired>)>>,
    retired: AtomicUsize,
    freed: AtomicUsize,
}

impl Global {
    /// Advances the epoch if every pinned participant has seen it; returns the epoch afterwards.
    fn try_advance(&self) -> u64 {
        fence(Ordering::SeqCst);
        let e = self.epoch.load(Ordering::Relaxed);
        let participants = self.participants.lock().unwrap_or_else(|p| p.into_inner());
        for s in participants.iter() {
            let st = s.state.load(Ordering::Relaxed);
            if st & PINNED != 0 && st >> 1 != e {
                return e;
            }
        }
        drop(participants);
        fence(Ordering::Acquire);
        match self
            .epoch
            .compare_exchange(e, e + 1, Ordering::Release, Ordering::Relaxed)
        {
            Ok(_) => e + 1,
            Err(now) => now,
        }
    }

    fn free_expired(&self, bags: &mut Vec<(u64, Vec<Retired>)>, epoch: u64) -> usize {
        let mut n = 0;
        let mut kept = Vec::with_capacity(bags.len());
        for (tag, bag) in bags.drain(..) {
            if tag + 2 <= epoch {
                n += bag.len();
                bag.into_iter().for_each(Retired::free);
            } else {
                kept.push((tag, bag));
            }
        }
        *bags = kept;
        self.freed.fetch_add(n, Ordering::Relaxed);
        n
    }
}

impl Drop for Global {
    fn drop(&mut self) {
        // No handle is left (each holds an `Arc<Global>`), so nothing is pinned and every orphan can be freed.
        let orphans = std::mem::take(self.orphans.get_mut().unwrap_or_else(|p| p.into_inner()));
        for (_, bag) in orphans {
            bag.into_iter().for_each(Retired::free);
        }
    }
}

/// The shared reclamation domain. Cloning shares it.
#[derive(Clone)]
pub struct Collector {
    global: Arc<Global>,
}

impl Default for Collector {
    fn default() -> Self {
        Self::new()
    }
}

/// Counters for reports and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EpochStats {
    pub epoch: u64,
    pub participants: usize,
    pub retired: usize,
    pub freed: usize,
}

impl Collector {
    pub fn new() -> Collector {
        Collector {
            global: Arc::new(Global {
                epoch: AtomicU64::new(0),
                participants: Mutex::new(Vec::new()),
                orphans: Mutex::new(Vec::new()),
                retired: AtomicUsize::new(0),
                freed: AtomicUsize::new(0),
            }),
        }
    }

    /// A new participant, for one thread.
    pub fn register(&self) -> Handle {
        let slot = Arc::new(Slot {
            state: AtomicU64::new(0),
        });
        self.global
            .participants
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(slot.clone());
        Handle {
            global: self.global.clone(),
            slot,
            depth: Cell::new(0),
            unpins: Cell::new(0),
            bag: RefCell::new(Vec::new()),
            sealed: RefCell::new(Vec::new()),
            _not_sync: PhantomData,
        }
    }

    pub fn stats(&self) -> EpochStats {
        EpochStats {
            epoch: self.global.epoch.load(Ordering::Relaxed),
            participants: self
                .global
                .participants
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .len(),
            retired: self.global.retired.load(Ordering::Relaxed),
            freed: self.global.freed.load(Ordering::Relaxed),
        }
    }
}

/// One thread's participant. It may move to another thread while not pinned, but is not shared between threads.
pub struct Handle {
    global: Arc<Global>,
    slot: Arc<Slot>,
    depth: Cell<usize>,
    unpins: Cell<usize>,
    /// Retired, not yet tagged.
    bag: RefCell<Vec<Retired>>,
    /// Tagged with the global epoch when sealed.
    sealed: RefCell<Vec<(u64, Vec<Retired>)>>,
    _not_sync: PhantomData<Cell<()>>,
}

impl Handle {
    /// Pins this thread: shared nodes read through the guard stay allocated until it drops. Pins nest.
    pub fn pin(&self) -> Guard<'_> {
        let d = self.depth.get();
        self.depth.set(d + 1);
        if d == 0 {
            let e = self.global.epoch.load(Ordering::Relaxed);
            self.slot.state.store(e << 1 | PINNED, Ordering::Relaxed);
            fence(Ordering::SeqCst);
        }
        Guard { handle: self }
    }

    /// Whether this handle is pinned.
    pub fn is_pinned(&self) -> bool {
        self.depth.get() > 0
    }

    fn unpin(&self) {
        let d = self.depth.get() - 1;
        self.depth.set(d);
        if d == 0 {
            let st = self.slot.state.load(Ordering::Relaxed);
            self.slot.state.store(st & !PINNED, Ordering::Release);
            let u = self.unpins.get() + 1;
            self.unpins.set(u);
            if u.is_multiple_of(COLLECT_EVERY) || self.bag.borrow().len() >= BAG_SIZE {
                self.collect();
            }
        }
    }

    /// Seals the current bag, tries to advance the epoch and frees every expired bag. Returns how many objects
    /// were freed. Called automatically; callers may call it to reclaim sooner.
    pub fn collect(&self) -> usize {
        self.seal();
        let e = self.global.try_advance();
        let mut n = self.global.free_expired(&mut self.sealed.borrow_mut(), e);
        if let Ok(mut orphans) = self.global.orphans.try_lock() {
            n += self.global.free_expired(&mut orphans, e);
        }
        n
    }

    fn seal(&self) {
        let bag = std::mem::take(&mut *self.bag.borrow_mut());
        if !bag.is_empty() {
            // The fence orders the tag after the unlinking of every object in the bag.
            fence(Ordering::SeqCst);
            let tag = self.global.epoch.load(Ordering::Relaxed);
            self.sealed.borrow_mut().push((tag, bag));
        }
    }

    /// The number of objects this handle has retired and not yet freed.
    pub fn pending(&self) -> usize {
        self.bag.borrow().len()
            + self
                .sealed
                .borrow()
                .iter()
                .map(|(_, b)| b.len())
                .sum::<usize>()
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.seal();
        let slot = self.slot.clone();
        self.global
            .participants
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|s| !Arc::ptr_eq(s, &slot));
        let sealed = std::mem::take(self.sealed.get_mut());
        if !sealed.is_empty() {
            self.global
                .orphans
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .extend(sealed);
        }
    }
}

/// Proof that the thread is pinned. Shared nodes loaded while it lives stay allocated until it drops.
pub struct Guard<'a> {
    handle: &'a Handle,
}

impl Guard<'_> {
    /// Retires `value`: it is dropped once no pinned thread can still be reading it.
    pub fn retire<T: Send + 'static>(&self, value: Box<T>) {
        // SAFETY: the pointer comes from `Box::into_raw` of a box this call owns, so nothing else frees it.
        unsafe { self.retire_raw(Box::into_raw(value)) }
    }

    /// Retires an object known only by its pointer, for example one just unlinked from an `AtomicPtr`.
    ///
    /// # Safety
    ///
    /// `ptr` came from `Box::<T>::into_raw`; it has been made unreachable for threads that pin from now on (it is
    /// unlinked); and it is retired exactly once and freed nowhere else.
    pub unsafe fn retire_raw<T: Send + 'static>(&self, ptr: *mut T) {
        self.handle.bag.borrow_mut().push(Retired {
            ptr: ptr.cast(),
            free: free_box::<T>,
        });
        self.handle.global.retired.fetch_add(1, Ordering::Relaxed);
    }

    /// The handle this guard pins.
    pub fn handle(&self) -> &Handle {
        self.handle
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.handle.unpin();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicPtr;

    struct Counted {
        canary: u64,
        drops: Arc<AtomicUsize>,
    }
    impl Drop for Counted {
        fn drop(&mut self) {
            assert_eq!(self.canary, 0xC0FFEE, "dropped twice or corrupted");
            self.canary = 0;
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn counted(drops: &Arc<AtomicUsize>) -> Box<Counted> {
        Box::new(Counted {
            canary: 0xC0FFEE,
            drops: drops.clone(),
        })
    }

    #[test]
    fn a_pinned_reader_blocks_reclamation_until_it_unpins() {
        let c = Collector::new();
        let reader = c.register();
        let writer = c.register();
        let drops = Arc::new(AtomicUsize::new(0));
        let r = reader.pin();
        let start = c.stats().epoch;
        writer.pin().retire(counted(&drops));
        for _ in 0..10 {
            writer.collect();
        }
        // The reader recorded `start`, so the epoch can move to `start + 1` and no further.
        assert_eq!(c.stats().epoch, start + 1);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(r);
        writer.collect();
        writer.collect();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(writer.pending(), 0);
    }

    #[test]
    fn pins_nest_and_bags_of_dropped_handles_are_freed() {
        let c = Collector::new();
        let drops = Arc::new(AtomicUsize::new(0));
        {
            let h = c.register();
            let g1 = h.pin();
            let g2 = h.pin();
            g2.retire(counted(&drops));
            drop(g2);
            assert!(h.is_pinned());
            drop(g1);
            assert!(!h.is_pinned());
        }
        assert_eq!(c.stats().participants, 0);
        let h = c.register();
        for _ in 0..3 {
            h.collect();
        }
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        // Objects still pending when the collector goes away are freed then.
        h.pin().retire(counted(&drops));
        drop(h);
        drop(c);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn concurrent_readers_and_writers_never_see_freed_memory() {
        let c = Collector::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let shared = Arc::new(AtomicPtr::new(Box::into_raw(counted(&drops))));
        let (writers, readers, rounds) = if cfg!(miri) {
            (2, 2, 50)
        } else {
            (4, 4, 20_000)
        };
        std::thread::scope(|s| {
            for _ in 0..writers {
                let (c, shared, drops) = (c.clone(), shared.clone(), drops.clone());
                s.spawn(move || {
                    let h = c.register();
                    for _ in 0..rounds {
                        let g = h.pin();
                        let old = shared.swap(Box::into_raw(counted(&drops)), Ordering::AcqRel);
                        // SAFETY: `old` came from `Box::into_raw`, the swap unlinked it, and only this thread got
                        // it from the swap, so it is retired once.
                        unsafe { g.retire_raw(old) };
                    }
                });
            }
            for _ in 0..readers {
                let (c, shared) = (c.clone(), shared.clone());
                s.spawn(move || {
                    let h = c.register();
                    for _ in 0..rounds {
                        let _g = h.pin();
                        let p = shared.load(Ordering::Acquire);
                        // SAFETY: the pointer was loaded while pinned, so it is not freed before `_g` drops.
                        assert_eq!(unsafe { (*p).canary }, 0xC0FFEE);
                    }
                });
            }
        });
        let total = writers * rounds;
        let stats = c.stats();
        assert_eq!(stats.retired, total);
        // Free the last value, then drop the collector; every object is freed exactly once.
        // SAFETY: all threads have finished; the pointer came from `Box::into_raw` and is no longer shared.
        drop(unsafe { Box::from_raw(shared.load(Ordering::Acquire)) });
        drop(c);
        assert_eq!(drops.load(Ordering::SeqCst), total + 1);
    }
}
