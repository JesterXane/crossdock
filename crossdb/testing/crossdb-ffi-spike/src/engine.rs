//! The simulated engine core: one thread, optionally pinned, that takes entries from a transport, executes them and
//! completes them.
//!
//! It models the loop of DB 3's thread-per-core executor (`crossdb-rt`): take work, run it, and when there is none,
//! either spin for a while or go to sleep until a caller rings the doorbell. The spike does not use `crossdb-rt`
//! itself, so that every transport is measured with the same, minimal loop and nothing else on the core.
//!
//! For the correctness tests the engine can also hold entries and complete them in a seeded random order after a
//! seeded random delay ([`EngineConfig::hold`], [`EngineConfig::max_delay_ns`]), so callers see out-of-order
//! completions (decision 7: completions may arrive in any order, matched by tag).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use crossdb_prims::rng::Xoshiro256StarStar;

/// How the engine is run. `#[repr(C)]`: the .NET benchmark passes it across the C interface.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineConfig {
    /// The logical processor to pin the engine thread to, or -1 to leave it unpinned.
    pub cpu: i32,
    /// When greater than 1, the engine holds up to this many entries and completes them in a seeded random order.
    pub hold: u32,
    /// When greater than 0, a seeded random busy delay of up to this many nanoseconds before each completion.
    pub max_delay_ns: u32,
    /// The longest the engine spins looking for work before it sleeps, in nanoseconds. 0: it sleeps at once (the
    /// "event" policy). The spin budget adapts below this cap (the "spin-then-park" policy, [`SpinBudget`]).
    pub max_spin_ns: u32,
    /// The seed of the hold order and the delays.
    pub seed: u64,
}

impl EngineConfig {
    /// No pinning, no reordering, no delay, no spinning.
    pub const PLAIN: EngineConfig = EngineConfig {
        cpu: -1,
        hold: 0,
        max_delay_ns: 0,
        max_spin_ns: 0,
        seed: 0,
    };
}

/// One entry taken from a transport: its tag, and its statements' results at `results[start..start + count]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryRef {
    pub tag: u64,
    pub start: u32,
    pub count: u32,
}

/// Reusable buffers for one take.
#[derive(Default)]
pub struct Taken {
    pub entries: Vec<EntryRef>,
    pub results: Vec<u64>,
}

impl Taken {
    pub fn clear(&mut self) {
        self.entries.clear();
        self.results.clear();
    }

    /// The results of `entry`.
    pub fn results_of(&self, entry: &EntryRef) -> &[u64] {
        &self.results[entry.start as usize..(entry.start + entry.count) as usize]
    }
}

/// The engine's side of a transport. The engine thread is its only user.
pub trait EngineSide: Send {
    /// Takes every complete entry that is available, executing each statement (computing its result) as it goes.
    /// Returns whether anything was taken.
    fn take(&mut self, into: &mut Taken) -> bool;

    /// Completes `entries`, whose results are in `results` at each entry's range, in the given order.
    fn complete(&mut self, entries: &[EntryRef], results: &[u64]);

    /// Whether an entry is waiting to be taken (a cheap check used while spinning).
    fn has_work(&mut self) -> bool;

    /// Announces that the engine is about to sleep, then checks for work once more. Returns `true` if the engine may
    /// sleep (no work arrived), `false` if it must keep going (the announcement is withdrawn).
    fn prepare_sleep(&mut self) -> bool;

    /// Withdraws the announcement after waking.
    fn finish_sleep(&self);

    /// Called once on the engine thread before the loop starts, before any caller can submit; a transport records
    /// `thread::current()` here so its doorbell can wake the engine.
    fn on_start(&mut self) {}
}

/// The adaptive spin budget of the spin-then-park policy.
///
/// It keeps an exponentially weighted mean of the idle gaps the engine has seen (from running out of work to the
/// next work arriving) and spins for twice that, capped at the configured maximum. A caller that answers quickly
/// keeps the engine spinning; one that pauses for long stops costing a spinning core.
pub struct SpinBudget {
    max: Duration,
    mean_gap_ns: f64,
}

impl SpinBudget {
    pub fn new(max_ns: u32) -> SpinBudget {
        SpinBudget {
            max: Duration::from_nanos(u64::from(max_ns)),
            mean_gap_ns: f64::from(max_ns) / 2.0,
        }
    }

    /// How long to spin now.
    pub fn budget(&self) -> Duration {
        Duration::from_nanos((self.mean_gap_ns * 2.0) as u64).min(self.max)
    }

    /// Records an idle gap. Gaps longer than the cap count as the cap, so one long pause cannot stop spinning for
    /// good.
    pub fn record(&mut self, gap: Duration) {
        let gap = gap.min(self.max).as_nanos() as f64;
        self.mean_gap_ns += (gap - self.mean_gap_ns) / 8.0;
    }
}

/// A running engine thread. Dropping it stops the thread and joins it.
pub struct Engine {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    handle: Thread,
}

impl Engine {
    /// Starts the engine thread over `side`. `pinned` reports whether pinning succeeded (always `true` when `cpu`
    /// is -1).
    pub fn start<S: EngineSide + 'static>(
        side: S,
        config: EngineConfig,
    ) -> std::io::Result<Engine> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
        let thread = thread::Builder::new()
            .name("crossdb-ffi-spike-engine".into())
            .spawn(move || {
                let mut side = side;
                if config.cpu >= 0
                    && let Err(e) = pin(config.cpu as usize)
                {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
                side.on_start();
                let _ = ready_tx.send(Ok(()));
                run(side, config, &stop2);
            })?;
        let started = ready_rx.recv().unwrap_or_else(|_| {
            Err(std::io::Error::other(
                "the engine thread ended before starting",
            ))
        });
        let handle = thread.thread().clone();
        let engine = Engine {
            stop,
            thread: Some(thread),
            handle,
        };
        started.map(|()| engine)
    }

    /// The engine thread, for doorbells (`Thread::unpark`).
    pub fn thread(&self) -> &Thread {
        &self.handle
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.handle.unpark();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(not(miri))]
fn pin(cpu: usize) -> std::io::Result<()> {
    crossdb_sys::thread::pin_current_thread(cpu)
}

#[cfg(miri)]
fn pin(_cpu: usize) -> std::io::Result<()> {
    // Miri cannot call the OS; pinning only changes speed, never results.
    Ok(())
}

fn run<S: EngineSide>(mut side: S, config: EngineConfig, stop: &AtomicBool) {
    let mut taken = Taken::default();
    let mut held = Taken::default();
    let mut order: Vec<usize> = Vec::new();
    let mut rng = Xoshiro256StarStar::seed_from_u64(config.seed);
    let mut spin = SpinBudget::new(config.max_spin_ns);
    let reorder = config.hold > 1;

    while !stop.load(Ordering::Acquire) {
        taken.clear();
        if side.take(&mut taken) {
            if !reorder && config.max_delay_ns == 0 {
                side.complete(&taken.entries, &taken.results);
                continue;
            }
            // Move the taken entries into the held set, rebasing their result ranges.
            for e in &taken.entries {
                let start = held.results.len() as u32;
                held.results.extend_from_slice(taken.results_of(e));
                held.entries.push(EntryRef {
                    tag: e.tag,
                    start,
                    count: e.count,
                });
            }
            if reorder && (held.entries.len() as u32) < config.hold && side.has_work() {
                continue;
            }
            flush_held(&mut side, &mut held, &mut order, &mut rng, config);
            continue;
        }
        if !held.entries.is_empty() {
            flush_held(&mut side, &mut held, &mut order, &mut rng, config);
            continue;
        }

        // Idle: spin (spin-then-park) or sleep at once (event).
        let idle_since = Instant::now();
        if config.max_spin_ns > 0 {
            let budget = spin.budget();
            let mut found = false;
            while idle_since.elapsed() < budget {
                if side.has_work() || stop.load(Ordering::Relaxed) {
                    found = true;
                    break;
                }
                std::hint::spin_loop();
            }
            if found {
                spin.record(idle_since.elapsed());
                continue;
            }
        }
        if side.prepare_sleep() {
            while !side.has_work() && !stop.load(Ordering::Acquire) {
                thread::park();
            }
            side.finish_sleep();
        }
        if config.max_spin_ns > 0 {
            spin.record(idle_since.elapsed());
        }
    }
    // Complete anything still held, so no caller waits forever on shutdown.
    if !held.entries.is_empty() {
        flush_held(&mut side, &mut held, &mut order, &mut rng, config);
    }
}

fn flush_held<S: EngineSide>(
    side: &mut S,
    held: &mut Taken,
    order: &mut Vec<usize>,
    rng: &mut Xoshiro256StarStar,
    config: EngineConfig,
) {
    order.clear();
    order.extend(0..held.entries.len());
    if config.hold > 1 {
        // Fisher-Yates with the seeded generator.
        for i in (1..order.len()).rev() {
            let j = rng.below(i as u64 + 1) as usize;
            order.swap(i, j);
        }
    }
    for &i in order.iter() {
        if config.max_delay_ns > 0 {
            let d = Duration::from_nanos(rng.below(u64::from(config.max_delay_ns) + 1));
            let t = Instant::now();
            while t.elapsed() < d {
                std::hint::spin_loop();
            }
        }
        let e = held.entries[i];
        side.complete(std::slice::from_ref(&e), &held.results);
    }
    held.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spin_budget_follows_the_gaps_and_stays_under_the_cap() {
        let mut s = SpinBudget::new(10_000);
        for _ in 0..100 {
            s.record(Duration::from_nanos(100));
        }
        assert!(s.budget() < Duration::from_nanos(400));
        for _ in 0..100 {
            s.record(Duration::from_secs(1));
        }
        assert_eq!(s.budget(), Duration::from_nanos(10_000));
    }
}
