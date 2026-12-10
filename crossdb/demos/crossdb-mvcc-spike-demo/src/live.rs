//! Part 1 (proof decisions 15, D1 and D4): the designs run live, in turn, on the same P-cores. Each runs YCSB A
//! (50% reads, 50% one-field updates, YCSB's scrambled Zipfian keys) with its writers and one long reader that
//! keeps its snapshot open for the whole run, and reports once per tick: committed transactions per second, the
//! version-store bytes and the longest chain walked so far. Nothing here is a measurement for the report: there is
//! no warm-up and no repetition; the numbers come from the nightly (part 2).

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossdb_bench::harness::driver::{Keys, Workload};
use crossdb_bench::mvcc::{Design, PIN_AFTER};
use crossdb_mvcc_spike::arrays::Arrays;
use crossdb_mvcc_spike::hyper::Hyper;
use crossdb_mvcc_spike::inrow::InRow;
use crossdb_mvcc_spike::{Config, Schema, TxnError, VersionStore};
use crossdb_prims::rng::Xoshiro256StarStar;

/// Decision D1: 100K records, 2 writers plus the long reader, 20 s per design.
pub const RECORDS: u64 = 100_000;
pub const WRITERS: usize = 2;
pub const SECONDS: u64 = 20;

/// The designs part 1 runs, in order: the proven design, its no-EPO ablation, then the three candidates.
pub const DESIGNS: [Design; 5] = Design::CANDIDATES;

/// One tick of a live run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tick {
    /// Time since the writers started.
    pub at: Duration,
    /// Committed transactions per second over this tick.
    pub tps: f64,
    /// Version records plus copy-on-pin side maps, as the benchmark counts them.
    pub version_bytes: u64,
    /// The longest chain any read or update has walked so far.
    pub longest_chain: u64,
}

/// What one live run did, for the side-by-side table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    pub design: Design,
    /// Committed transactions per second over the whole run.
    pub tps: f64,
    pub aborts: u64,
    pub peak_bytes: u64,
    pub longest_chain: u64,
    /// Point reads the long reader made at its snapshot.
    pub old_reads: u64,
}

/// One live run: which design, its size, how long, and where its threads run.
#[derive(Debug, Clone, Copy)]
pub struct Live<'a> {
    pub design: Design,
    pub records: u64,
    pub writers: usize,
    pub duration: Duration,
    /// How often `on_tick` is called.
    pub tick: Duration,
    /// The writers' CPUs, then the reader's (`writers + 1`); `None` leaves the threads unpinned (the tests).
    pub cores: Option<&'a [usize]>,
    pub seed: u64,
}

/// Runs `a.design` for `a.duration`, calling `on_tick` every `a.tick`.
pub fn run(a: &Live<'_>, on_tick: &mut dyn FnMut(&Tick)) -> io::Result<Summary> {
    if let Some(c) = a.cores
        && c.len() < a.writers + 1
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("needs {} P-cores, {} given", a.writers + 1, c.len()),
        ));
    }
    let schema = Schema::ycsb(a.records);
    let workers = a.writers + 1;
    let config = || Config {
        pin_after: Some(PIN_AFTER),
        ..Config::new()
    };
    match a.design {
        Design::Proven => drive(Hyper::proven(schema, workers, config()), a, on_tick),
        Design::NoEpo => drive(Hyper::no_epo(schema, workers, config()), a, on_tick),
        Design::CopyOnPin => drive(Hyper::copy_on_pin(schema, workers, config()), a, on_tick),
        Design::InRow => drive(InRow::new(schema, workers, config()), a, on_tick),
        Design::Arrays => drive(Arrays::new(schema, workers, config()), a, on_tick),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a version-store design", other.label()),
        )),
    }
}

fn pin(cores: Option<&[usize]>, i: usize) -> io::Result<()> {
    match cores {
        Some(c) => crossdb_sys::thread::pin_current_thread(c[i]),
        None => Ok(()),
    }
}

fn fatal(e: TxnError) -> io::Error {
    io::Error::other(e)
}

fn drive<S: VersionStore + 'static>(
    store: S,
    a: &Live<'_>,
    on_tick: &mut dyn FnMut(&Tick),
) -> io::Result<Summary> {
    let store = Arc::new(store);
    let workload = Workload {
        mix: vec![("read", 50), ("update", 50)],
        keys: Keys::ScrambledZipfian { n: a.records },
        seed: a.seed,
    };
    let stop = AtomicBool::new(false);
    let reader_open = AtomicBool::new(false);
    // One counter per writer, so no two writers share a counter's cache line.
    let committed: Vec<crossdb_mvcc_spike::core::Padded<AtomicU64>> = (0..a.writers)
        .map(|_| crossdb_mvcc_spike::core::Padded(AtomicU64::new(0)))
        .collect();
    let aborts = AtomicU64::new(0);
    let old_reads = AtomicU64::new(0);
    let (mut peak, mut ticks_total, mut elapsed) = (0u64, 0u64, Duration::ZERO);
    std::thread::scope(|s| -> io::Result<()> {
        let reader = {
            let (store, stop, open, old_reads) = (&store, &stop, &reader_open, &old_reads);
            let mut keys = Workload {
                seed: a.seed ^ 2,
                ..workload.clone()
            }
            .sampler();
            let w = a.writers;
            let cores = a.cores;
            s.spawn(move || -> io::Result<()> {
                let pinned = pin(cores, w);
                let mut t = store.begin(w);
                open.store(true, Ordering::Release);
                pinned?;
                let mut buf = vec![0u8; store.schema().row_len()];
                while !stop.load(Ordering::Relaxed) {
                    store.read(&mut t, keys.key(), &mut buf).map_err(fatal)?;
                    old_reads.fetch_add(1, Ordering::Relaxed);
                }
                store.commit(t);
                Ok(())
            })
        };
        while !reader_open.load(Ordering::Acquire) {
            std::hint::spin_loop();
        }
        let mut handles = Vec::new();
        for (w, mine) in committed.iter().enumerate() {
            let (store, stop, mine, aborts) = (&store, &stop, &mine.0, &aborts);
            let mut ops = Workload {
                seed: a.seed ^ (0x100 + w as u64),
                ..workload.clone()
            }
            .sampler();
            let cores = a.cores;
            let seed = a.seed;
            handles.push(s.spawn(move || -> io::Result<()> {
                pin(cores, w)?;
                let schema = *store.schema();
                let mut buf = vec![0u8; schema.row_len()];
                let mut value = vec![0u8; schema.field_len];
                let mut rng = Xoshiro256StarStar::seed_from_u64(seed ^ (0x200 + w as u64));
                while !stop.load(Ordering::Relaxed) {
                    let (op, key) = ops.draw();
                    let field = rng.below(schema.fields as u64) as usize;
                    rng.fill_bytes(&mut value);
                    loop {
                        let mut t = store.begin(w);
                        let r = if op == 0 {
                            store.read(&mut t, key, &mut buf)
                        } else {
                            store.update(&mut t, key, field, &value)
                        };
                        match r {
                            Ok(()) => {
                                store.commit(t);
                                break;
                            }
                            Err(TxnError::WriteConflict) => {
                                store.abort(t);
                                aborts.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(e) => return Err(fatal(e)),
                        }
                    }
                    mine.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }));
        }
        let started = Instant::now();
        let mut last = 0u64;
        let mut next = a.tick;
        while next <= a.duration {
            std::thread::sleep(next.saturating_sub(started.elapsed()));
            let now = started.elapsed();
            let total: u64 = committed.iter().map(|c| c.0.load(Ordering::Relaxed)).sum();
            let st = store.stats();
            let bytes = st.version_bytes + st.pinned_bytes;
            peak = peak.max(bytes);
            let span = (now - elapsed).as_secs_f64();
            on_tick(&Tick {
                at: now,
                tps: (total - last) as f64 / span,
                version_bytes: bytes,
                longest_chain: st.longest_chain,
            });
            (last, elapsed) = (total, now);
            next += a.tick;
            if handles.iter().any(|h| h.is_finished()) {
                break;
            }
        }
        stop.store(true, Ordering::Relaxed);
        let mut result = Ok(());
        for h in handles {
            if let Err(e) = h.join().expect("a writer panicked") {
                result = Err(e);
            }
        }
        reader.join().expect("the long reader panicked")?;
        ticks_total = last;
        result
    })?;
    let st = store.stats();
    Ok(Summary {
        design: a.design,
        tps: ticks_total as f64 / elapsed.as_secs_f64().max(f64::MIN_POSITIVE),
        aborts: aborts.load(Ordering::Relaxed),
        peak_bytes: peak,
        longest_chain: st.longest_chain,
        old_reads: old_reads.load(Ordering::Relaxed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(design: Design, cores: Option<&[usize]>) -> Live<'_> {
        Live {
            design,
            records: 1_000,
            writers: 2,
            duration: Duration::from_millis(200),
            tick: Duration::from_millis(100),
            cores,
            seed: 7,
        }
    }

    #[test]
    fn every_design_runs_and_ticks_unpinned() {
        for d in DESIGNS {
            let mut ticks = Vec::new();
            let s = run(&short(d, None), &mut |t| ticks.push(*t)).unwrap();
            assert_eq!(ticks.len(), 2, "{}", d.label());
            assert!(ticks[1].at >= Duration::from_millis(200));
            assert!(s.tps > 0.0 && s.old_reads > 0, "{}: {s:?}", d.label());
            assert!(s.peak_bytes >= ticks.iter().map(|t| t.version_bytes).max().unwrap());
        }
    }

    #[test]
    fn too_few_cores_and_non_designs_are_refused() {
        let mut none = |_: &Tick| {};
        let e = run(&short(Design::Proven, Some(&[0, 1])), &mut none).unwrap_err();
        assert!(e.to_string().contains("needs 3 P-cores"), "{e}");
        let e = run(&short(Design::Single, None), &mut none).unwrap_err();
        assert!(e.to_string().contains("not a version-store design"), "{e}");
    }
}
