//! CrossDB's side of the gate: 4 KiB direct random reads, `depth` in flight, on one pinned core.
//!
//! [`RandReadDriver`] is the same job as a macro-benchmark driver (DB 9, decision 14's reference driver): the
//! harness's closed loop gives the peak, and its open loops the latency at 50% and 90% of it, measured from each
//! read's scheduled start (suite `randread`, `crate::suites::randread`).

use std::cell::{Cell, RefCell};
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossdb_prims::rng::Xoshiro256StarStar;
use crossdb_rt::yield_now;

use crate::harness::driver::{Driver, Keys, Plan, Recorder, Workload};
use crossdb_rt::metrics::{Histogram, HistogramSnapshot};
use crossdb_rt::{
    Buf, OpenOptions, ReactorChoice, ReactorKind, RealRuntime, Runtime, RuntimeConfig,
};

/// The benchmark job. The defaults match the approved fio job.
#[derive(Debug, Clone)]
pub struct RandRead {
    pub file: PathBuf,
    pub block: usize,
    pub depth: usize,
    pub ramp: Duration,
    pub runtime: Duration,
    pub reactor: ReactorChoice,
    pub seed: u64,
}

impl RandRead {
    pub fn new(file: PathBuf) -> RandRead {
        RandRead {
            file,
            block: 4096,
            depth: 32,
            ramp: Duration::from_secs(5),
            runtime: Duration::from_secs(30),
            reactor: ReactorChoice::Auto,
            seed: 1,
        }
    }
}

/// What one run measured (after the ramp).
#[derive(Debug, Clone)]
pub struct RandReadResult {
    pub reactor: ReactorKind,
    pub reads: u64,
    pub elapsed: Duration,
    pub iops: f64,
    /// Per-read latency in nanoseconds, from submit to the result back on the task.
    pub latency: HistogramSnapshot,
    /// Whether the reads used registered buffers (io_uring only).
    pub registered: bool,
}

pub fn run(job: &RandRead) -> io::Result<RandReadResult> {
    if job.block == 0 || job.depth == 0 || job.runtime.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "block, depth and runtime must be above zero",
        ));
    }
    let config = RuntimeConfig {
        cores: 1,
        pin_threads: true,
        reactor: job.reactor,
        registered_buffers: job.depth,
        registered_buffer_size: job.block,
        ..RuntimeConfig::default()
    };
    let job = job.clone();
    RealRuntime::block_on(config, move |rt| async move {
        let options = OpenOptions::read().direct(true);
        let file = Rc::new(rt.open(&job.file, &options)?);
        let blocks = rt.file_len(&file)? / job.block as u64;
        if blocks == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the file is smaller than one block",
            ));
        }
        let start = Instant::now();
        let measure_from = start + job.ramp;
        let stop_at = measure_from + job.runtime;
        let reads = Rc::new(Cell::new(0u64));
        let latency = Rc::new(Histogram::default());
        let rng = Rc::new(RefCell::new(Xoshiro256StarStar::seed_from_u64(job.seed)));
        let registered = Rc::new(Cell::new(false));
        let mut workers = Vec::new();
        for _ in 0..job.depth {
            let (rt2, file, reads, latency, rng, registered) = (
                rt.clone(),
                Rc::clone(&file),
                Rc::clone(&reads),
                Rc::clone(&latency),
                Rc::clone(&rng),
                Rc::clone(&registered),
            );
            let block = job.block;
            workers.push(rt.spawn(async move {
                let mut buf = match rt2.registered_buffer() {
                    Some(b) => {
                        registered.set(true);
                        b
                    }
                    None => Buf::aligned(block, 4096)?,
                };
                loop {
                    let issued = Instant::now();
                    if issued >= stop_at {
                        return Ok::<(), io::Error>(());
                    }
                    let at = rng.borrow_mut().below(blocks) * block as u64;
                    let (res, back) = rt2.read_at(&file, buf, at).await;
                    buf = back;
                    if res? != block {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short read"));
                    }
                    let done = Instant::now();
                    if issued >= measure_from && done <= stop_at {
                        reads.set(reads.get() + 1);
                        latency.record(done.duration_since(issued).as_nanos() as u64);
                    }
                }
            }));
        }
        for w in workers {
            w.await.map_err(|e| io::Error::other(e.to_string()))??;
        }
        let elapsed = job.runtime;
        Ok(RandReadResult {
            reactor: rt.reactor(),
            reads: reads.get(),
            elapsed,
            iops: reads.get() as f64 / elapsed.as_secs_f64(),
            latency: latency.snapshot(),
            registered: registered.get(),
        })
    })?
}

/// DB 3's random read as a [`Driver`]: the workload's keys are block numbers of the file.
#[derive(Debug, Clone)]
pub struct RandReadDriver {
    pub file: PathBuf,
    pub size: u64,
    pub block: usize,
    pub reactor: ReactorChoice,
}

impl RandReadDriver {
    /// The DB 3 job: a 1 GiB file of 4 KiB blocks in the system temporary directory.
    pub fn new() -> RandReadDriver {
        RandReadDriver {
            file: std::env::temp_dir().join("crossdb-bench-randread.dat"),
            size: 1 << 30,
            block: 4096,
            reactor: ReactorChoice::Auto,
        }
    }

    /// Uniform reads over every block of the file, as DB 3's job does.
    pub fn workload(&self, seed: u64) -> Workload {
        Workload {
            mix: vec![("read", 1)],
            keys: Keys::Uniform {
                n: self.size / self.block as u64,
            },
            seed,
        }
    }
}

impl Default for RandReadDriver {
    fn default() -> Self {
        RandReadDriver::new()
    }
}

impl Driver for RandReadDriver {
    fn setup(&mut self, _: &Workload) -> io::Result<()> {
        crate::prepare_file(&self.file, self.size).map(|_| ())
    }

    fn run(&mut self, workload: &Workload, plan: &Plan, rec: Arc<Recorder>) -> io::Result<()> {
        let depth = plan.in_flight();
        if depth == 0 || self.block == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "in-flight and block must be above zero",
            ));
        }
        let config = RuntimeConfig {
            cores: 1,
            pin_threads: true,
            reactor: self.reactor,
            registered_buffers: depth,
            registered_buffer_size: self.block,
            ..RuntimeConfig::default()
        };
        let (file, block, workload) = (self.file.clone(), self.block, workload.clone());
        RealRuntime::block_on(config, move |rt| async move {
            let options = OpenOptions::read().direct(true);
            let file = Rc::new(rt.open(&file, &options)?);
            let blocks = rt.file_len(&file)? / block as u64;
            if let Keys::Uniform { n } | Keys::Zipfian { n, .. } | Keys::ScrambledZipfian { n } =
                workload.keys
                && n > blocks
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("the workload has {n} keys, the file {blocks} blocks"),
                ));
            }
            let sampler = Rc::new(RefCell::new(workload.sampler()));
            let mut workers = Vec::new();
            for _ in 0..depth {
                let (rt2, file, sampler, rec) = (
                    rt.clone(),
                    Rc::clone(&file),
                    Rc::clone(&sampler),
                    Arc::clone(&rec),
                );
                workers.push(rt.spawn(async move {
                    let mut buf = match rt2.registered_buffer() {
                        Some(b) => b,
                        None => Buf::aligned(block, 4096)?,
                    };
                    while let Some(at) = rec.next() {
                        // Open loop: wait for the scheduled start by yielding, so completions keep being reaped
                        // and no timer's granularity is charged as latency.
                        while Instant::now() < at {
                            yield_now().await;
                        }
                        let offset = sampler.borrow_mut().key() * block as u64;
                        let (res, back) = rt2.read_at(&file, buf, offset).await;
                        buf = back;
                        if res? != block {
                            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short read"));
                        }
                        rec.done(at);
                    }
                    Ok::<(), io::Error>(())
                }));
            }
            for w in workers {
                w.await.map_err(|e| io::Error::other(e.to_string()))??;
            }
            Ok(())
        })?
    }

    fn teardown(&mut self) -> io::Result<()> {
        // The file is kept: `prepare_file` reuses it on the next run, as DB 3's gate does.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::harness::driver::MacroBenchmark;

    #[test]
    #[ignore = "direct I/O on a fresh file: no read completed in 1 s on the shared GitHub Windows runner (JAM-736); the nightly runs it alone (--ignored --test-threads=1)"]
    fn the_driver_runs_closed_and_open_loops_on_a_small_file() {
        let mut d = RandReadDriver::new();
        d.file = std::env::temp_dir().join(format!(
            "crossdb-bench-randread-driver-{}",
            std::process::id()
        ));
        d.size = 4 << 20;
        let w = d.workload(1);
        let file = d.file.clone();
        let mut m = MacroBenchmark {
            name: "randread".into(),
            elements: 1,
            bytes: 4096,
            driver: Box::new(d),
            workload: w,
            in_flight: 4,
            warmup: Duration::from_millis(100),
            duration: Duration::from_millis(500),
            open_fractions: vec![0.5],
        };
        let out = m.run("randread", 1, 0.0).unwrap();
        assert_eq!(out.len(), 2);
        assert!(
            out[0].refused.is_none() && out[0].median_ns > 0.0,
            "{:?}",
            out[0]
        );
        assert!(
            out[1].refused.is_none() && out[1].median_ns > 0.0,
            "{:?}",
            out[1]
        );
        std::fs::remove_file(&file).unwrap();
    }

    use super::*;

    #[test]
    #[ignore = "direct I/O on a fresh file: no read completed in 1 s on the shared GitHub Windows runner (JAM-736); the nightly runs it alone (--ignored --test-threads=1)"]
    fn a_short_run_reads_and_counts() {
        let path = std::env::temp_dir().join("crossdb-bench-randread");
        crate::prepare_file(&path, 4 << 20).unwrap();
        // No ramp and a whole second: on a cold cloud disk the first direct reads after the file is written can
        // take long enough to miss a short window (seen on the GitHub Windows runner).
        let job = RandRead {
            ramp: Duration::ZERO,
            runtime: Duration::from_secs(1),
            depth: 4,
            ..RandRead::new(path.clone())
        };
        let r = run(&job).unwrap();
        assert!(r.reads > 0, "{r:?}");
        assert!(r.iops > 0.0);
        assert_eq!(r.latency.count, r.reads);
        #[cfg(target_os = "linux")]
        if r.reactor == ReactorKind::IoUring {
            assert!(r.registered);
        }
        let bad = RandRead {
            depth: 0,
            ..job.clone()
        };
        assert!(run(&bad).is_err());
        let fallback = RandRead {
            reactor: ReactorChoice::Fallback,
            ..job
        };
        let f = run(&fallback).unwrap();
        assert_eq!(f.reactor, ReactorKind::Fallback);
        assert!(!f.registered);
        std::fs::remove_file(&path).unwrap();
    }
}
