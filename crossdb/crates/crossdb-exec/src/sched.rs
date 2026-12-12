//! Morsel-driven scheduling (DB 41 decision 6, HyPer's design): a pipeline runs as one task per worker, each
//! pulling morsels from a shared [`Dispenser`] until none are left, so a worker that finishes early takes the next
//! morsel and the load balances itself.
//!
//! [`Workers`] runs those tasks: [`RtWorkers`] puts one on each core of DB 3's runtime through
//! [`Runtime::submit_to`]; [`ThreadWorkers`] runs them on scoped threads, for callers outside a runtime (tests,
//! tools). NUMA placement is deferred (decision 16).

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use crossdb_rt::Runtime;

use crate::error::{ExecError, Result};

/// What one worker's task returns: the state it built (a sink's per-worker part), boxed.
pub type WorkerOut = Box<dyn Any + Send>;
/// One task, run once per worker with the worker's number.
pub type Task = Arc<dyn Fn(usize) -> Result<WorkerOut> + Send + Sync>;
/// The future of a parallel run.
pub type RunFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<WorkerOut>>> + 'a>>;

/// Runs a task once on each worker, in parallel.
pub trait Workers {
    /// The number of workers.
    fn count(&self) -> usize;
    /// Runs `task(w)` for each worker `w` and returns their outputs in worker order. The first error wins.
    fn run(&self, task: Task) -> RunFuture<'_>;
}

/// Workers on scoped threads; [`Workers::run`] returns a future that is already complete.
#[derive(Clone, Copy, Debug)]
pub struct ThreadWorkers(pub usize);

impl ThreadWorkers {
    /// One worker per available CPU.
    pub fn available() -> ThreadWorkers {
        ThreadWorkers(
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1),
        )
    }
}

impl Workers for ThreadWorkers {
    fn count(&self) -> usize {
        self.0.max(1)
    }

    fn run(&self, task: Task) -> RunFuture<'_> {
        let n = self.count();
        let out = if n == 1 {
            vec![task(0)]
        } else {
            std::thread::scope(|s| {
                let handles: Vec<_> = (0..n)
                    .map(|w| {
                        let t = Arc::clone(&task);
                        std::thread::Builder::new()
                            .name(format!("crossdb-exec-{w}"))
                            // The expression evaluator recurses; give workers the stack the parser's callers use.
                            .stack_size(8 << 20)
                            .spawn_scoped(s, move || t(w))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| match h {
                        Ok(h) => h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
                        Err(e) => Err(ExecError::internal(format!(
                            "starting a worker thread: {e}"
                        ))),
                    })
                    .collect()
            })
        };
        Box::pin(std::future::ready(out.into_iter().collect()))
    }
}

/// Workers on the cores of DB 3's runtime: worker `w` runs on core `w` through [`Runtime::submit_to`].
#[derive(Clone)]
pub struct RtWorkers<R: Runtime>(pub R);

impl<R: Runtime> Workers for RtWorkers<R> {
    fn count(&self) -> usize {
        self.0.cores()
    }

    fn run(&self, task: Task) -> RunFuture<'_> {
        let handles: Vec<_> = (0..self.0.cores())
            .map(|w| {
                let t = Arc::clone(&task);
                self.0.submit_to(w, move |_rt| async move { t(w) })
            })
            .collect();
        Box::pin(async move {
            let mut out = Vec::with_capacity(handles.len());
            for h in handles {
                out.push(h.await.map_err(|e| ExecError::internal(e.to_string()))??);
            }
            Ok(out)
        })
    }
}

/// Runs a future that completes without waiting on anything outside it (a [`ThreadWorkers`] run) to its end.
pub fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::yield_now();
    }
}

/// Hands out a pipeline's morsels: `0..total`, each to exactly one worker.
#[derive(Debug)]
pub struct Dispenser {
    next: AtomicUsize,
    total: usize,
    /// Set when the pipeline needs no more input (a satisfied `LIMIT`).
    stop: AtomicBool,
    done: AtomicU64,
}

impl Dispenser {
    pub fn new(total: usize) -> Arc<Dispenser> {
        Arc::new(Dispenser {
            next: AtomicUsize::new(0),
            total,
            stop: AtomicBool::new(false),
            done: AtomicU64::new(0),
        })
    }

    /// The next morsel, or `None` when all are taken or the pipeline stopped.
    pub fn take(&self) -> Option<usize> {
        if self.stop.load(Ordering::Relaxed) {
            return None;
        }
        let m = self.next.fetch_add(1, Ordering::Relaxed);
        (m < self.total).then_some(m)
    }

    /// Records a morsel as finished (progress).
    pub fn finished(&self) {
        self.done.fetch_add(1, Ordering::Relaxed);
    }

    /// Stops handing out morsels.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_morsel_once_across_workers() {
        let d = Dispenser::new(1000);
        let w = ThreadWorkers(4);
        let d2 = Arc::clone(&d);
        let outs = block_on(w.run(Arc::new(move |_| {
            let mut mine = Vec::new();
            while let Some(m) = d2.take() {
                mine.push(m);
                d2.finished();
            }
            Ok(Box::new(mine) as WorkerOut)
        })))
        .unwrap();
        let mut all: Vec<usize> = outs
            .into_iter()
            .flat_map(|o| *o.downcast::<Vec<usize>>().unwrap())
            .collect();
        all.sort_unstable();
        assert_eq!(all, (0..1000).collect::<Vec<_>>());
        assert_eq!(d.done(), 1000);
    }

    #[test]
    fn runtime_workers_use_every_core() {
        let config = crossdb_rt::RuntimeConfig {
            cores: 3,
            pin_threads: false,
            ..crossdb_rt::RuntimeConfig::default()
        };
        let cores = crossdb_rt::RealRuntime::block_on(config, |rt| async move {
            let w = RtWorkers(rt);
            let outs = w
                .run(Arc::new(|w| Ok(Box::new(w) as WorkerOut)))
                .await
                .unwrap();
            outs.into_iter()
                .map(|o| *o.downcast::<usize>().unwrap())
                .collect::<Vec<_>>()
        })
        .unwrap();
        assert_eq!(cores, vec![0, 1, 2]);
    }
}
