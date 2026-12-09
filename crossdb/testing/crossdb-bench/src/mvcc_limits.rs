//! The hardware limits of the MVCC spike (JAM-954, decision 11), measured on the same machine as the designs:
//!
//! - **DRAM pointer chase**: the latency of one dependent load that misses every cache, over a 1 GiB random cycle.
//!   It bounds a version-chain walk, where each hop is a dependent load.
//! - **Contended `fetch_add`**: increments of one shared 64-bit counter from 1 to 6 threads, each on its own P-core.
//!   It bounds the commit-timestamp counter every writing transaction increments.
//! - **Allocator cost**: a 4,096-deep FIFO of allocations per thread (allocate one, free the oldest), from 1 to 6
//!   threads, at version-record sizes. It bounds a design that allocates a version per update.
//!
//! DB 9's read bandwidth and cache-line ping-pong limits are reused as they are; the single-version YCSB A ceiling
//! is a design of its own ([`crate::mvcc::Design::Single`]).

use std::hint::black_box;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossdb_prims::rng::Xoshiro256StarStar;

use crate::harness::driver::{MacroRun, Shape, summarize};
use crate::harness::runner::{Benchmark, Kind, Measured, Role};
use crate::mvcc::performance_cores;

/// The pointer-chase buffer: 1 GiB of `u64` indices, far past the last-level cache.
pub const CHASE_BYTES: usize = 1 << 30;
/// Thread counts for the scaling limits.
pub const THREADS: [usize; 6] = [1, 2, 3, 4, 5, 6];
/// Allocation sizes: a one-field version record (header plus 100 bytes), and a whole 1,000-byte row.
pub const ALLOC_SIZES: [usize; 2] = [160, 1024];
const FIFO: usize = 4096;
const RUNS: usize = 8;
const WARMUP: Duration = Duration::from_secs(1);
const DURATION: Duration = Duration::from_secs(5);

/// A single random cycle over `n` slots (Sattolo's algorithm), so every load depends on the one before.
fn cycle(n: usize, seed: u64) -> Vec<u64> {
    let mut next: Vec<u64> = (0..n as u64).collect();
    let mut rng = Xoshiro256StarStar::seed_from_u64(seed);
    for i in (1..n).rev() {
        let j = rng.below(i as u64) as usize;
        next.swap(i, j);
    }
    next
}

/// The DRAM pointer-chase limit: nanoseconds per dependent load.
pub fn pointer_chase() -> Benchmark {
    // Built on the first call, which falls in the runner's warm-up, so listing the suite allocates nothing.
    let mut next: Vec<u64> = Vec::new();
    let mut p = 0u64;
    Benchmark::throughput("DRAM pointer chase (1 GiB)", 1, 8, move |n| {
        if next.is_empty() {
            next = cycle(CHASE_BYTES / 8, 0x5EED);
        }
        for _ in 0..n {
            p = next[p as usize];
        }
        black_box(p);
    })
    .as_limit()
}

/// What a scaling limit does on each thread: run until `stop`, return the operations done.
type Body = Arc<dyn Fn(usize, &AtomicBool) -> u64 + Send + Sync>;

/// A limit measured by `threads` pinned threads running `body` together: one sample per run, the nanoseconds per
/// operation of all threads combined.
pub struct Scaling {
    pub name: String,
    pub threads: usize,
    body: Body,
}

impl MacroRun for Scaling {
    fn run_all(
        &mut self,
        suite: &str,
        _seed: u64,
        _plant: f64,
        warmup: Option<Duration>,
        duration: Option<Duration>,
    ) -> io::Result<Vec<Measured>> {
        let quick = warmup.is_some() || duration.is_some();
        let warmup = warmup.unwrap_or(WARMUP);
        let duration = duration.unwrap_or(DURATION);
        let cores = performance_cores()?;
        let shape = Shape {
            suite,
            elements: 1,
            bytes: 0,
            warmup,
            planted: 0.0,
        };
        if cores.len() < self.threads {
            let mut m = summarize(
                &shape,
                self.name.clone(),
                Kind::Throughput,
                vec![],
                0,
                false,
            );
            m.refused = Some(format!(
                "needs {} P-cores, the machine has {}",
                self.threads,
                cores.len()
            ));
            return Ok(vec![m]);
        }
        let mut samples = Vec::new();
        let mut total = 0;
        for _ in 0..if quick { 2 } else { RUNS } {
            let ops = self.once(&cores, warmup, duration)?;
            total += ops;
            samples.push(duration.as_nanos() as f64 / ops.max(1) as f64);
        }
        let mut m = summarize(
            &shape,
            self.name.clone(),
            Kind::Throughput,
            samples,
            total,
            true,
        );
        m.role = Role::Limit;
        Ok(vec![m])
    }
}

impl Scaling {
    /// Runs the threads for `warmup`, then counts their operations over `duration`.
    fn once(&self, cores: &[usize], warmup: Duration, duration: Duration) -> io::Result<u64> {
        let warm = AtomicBool::new(false);
        let stop = AtomicBool::new(false);
        let counted = AtomicU64::new(0);
        std::thread::scope(|s| -> io::Result<u64> {
            let handles: Vec<_> = cores[..self.threads]
                .iter()
                .enumerate()
                .map(|(i, &cpu)| {
                    let (body, warm, stop, counted) = (self.body.clone(), &warm, &stop, &counted);
                    s.spawn(move || -> io::Result<()> {
                        crossdb_sys::thread::pin_current_thread(cpu)?;
                        body(i, warm);
                        let n = body(i, stop);
                        counted.fetch_add(n, Ordering::Relaxed);
                        Ok(())
                    })
                })
                .collect();
            std::thread::sleep(warmup);
            warm.store(true, Ordering::Relaxed);
            let from = Instant::now();
            while from.elapsed() < duration {
                std::thread::sleep(Duration::from_millis(1));
            }
            stop.store(true, Ordering::Relaxed);
            for h in handles {
                h.join().expect("a limit thread panicked")?;
            }
            Ok(counted.load(Ordering::Relaxed))
        })
    }
}

/// Contended increments of one shared counter by `threads` threads.
pub fn fetch_add(threads: usize) -> Benchmark {
    let counter = Arc::new(AtomicU64::new(0));
    let body: Body = Arc::new(move |_, stop| {
        let mut n = 0;
        while !stop.load(Ordering::Relaxed) {
            for _ in 0..64 {
                counter.fetch_add(1, Ordering::SeqCst);
            }
            n += 64;
        }
        n
    });
    let name = format!("contended fetch_add {threads}t");
    Benchmark::composite(
        name.clone(),
        1,
        0,
        Scaling {
            name,
            threads,
            body,
        },
    )
}

/// Allocations of `size` bytes in a per-thread FIFO of 4,096 by `threads` threads.
pub fn allocator(size: usize, threads: usize) -> Benchmark {
    let body: Body = Arc::new(move |_, stop| {
        let mut fifo: Vec<Option<Box<[u8]>>> = (0..FIFO).map(|_| None).collect();
        let (mut n, mut at) = (0u64, 0usize);
        while !stop.load(Ordering::Relaxed) {
            for _ in 0..64 {
                // Dropping the oldest frees it; the new block is written once, as a version record would be.
                fifo[at] = Some(black_box(vec![n as u8; size].into_boxed_slice()));
                at = (at + 1) % FIFO;
            }
            n += 64;
        }
        n
    });
    let name = format!("allocate+free {size}B {threads}t");
    Benchmark::composite(
        name.clone(),
        1,
        size as u64,
        Scaling {
            name,
            threads,
            body,
        },
    )
}

/// Every limit of decision 11.
pub fn all() -> Vec<Benchmark> {
    let mut out = vec![pointer_chase()];
    out.extend(THREADS.into_iter().map(fetch_add));
    for size in ALLOC_SIZES {
        out.extend(THREADS.into_iter().map(|t| allocator(size, t)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chase_is_one_cycle_through_every_slot() {
        let next = cycle(1000, 3);
        let (mut p, mut seen) = (0u64, vec![false; 1000]);
        for _ in 0..1000 {
            assert!(!seen[p as usize], "revisited {p} early");
            seen[p as usize] = true;
            p = next[p as usize];
        }
        assert_eq!(p, 0);
        assert!(seen.iter().all(|&s| s));
    }

    #[test]
    fn every_scaling_limit_is_named_once() {
        // `all()` would build the 1 GiB chase buffer; the scaling limits are cheap to build.
        let mut names: Vec<_> = THREADS
            .into_iter()
            .map(fetch_add)
            .chain(
                ALLOC_SIZES
                    .into_iter()
                    .flat_map(|s| THREADS.into_iter().map(move |t| allocator(s, t))),
            )
            .map(|b| b.name.clone())
            .collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!((names.len(), n), (6 + 2 * 6, 6 + 2 * 6));
    }
}
