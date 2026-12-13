//! The completion queue (wiki CrossDB-C-ABI, "The completion queue"): libpq's asynchronous model, the proven design
//! (decisions 2 and 3). A connection submits work; the database's engine threads run it and push one completion per
//! submission; the connection polls, waits, or waits on an operating-system signal that is set while the queue is
//! not empty.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossdb_diag::{Code, TraceContext};
use crossdb_sys::signal::Signal;

use crate::abi::{CROSSDB_OK, CROSSDB_PANIC, CROSSDB_WAIT_FOREVER};
use crate::batch::BatchData;
use crate::error::{Failure, panic_message};
use crate::handles::ConnShared;
use crate::metrics::METRICS;
use crate::statement::{self, Prepared};
use crate::value::Param;

/// One statement's result in a completion.
pub struct StmtDone {
    pub status: i32,
    pub failure: Option<Failure>,
    pub batches: Vec<Arc<BatchData>>,
}

/// A finished submission.
pub struct Done {
    pub tag: u64,
    pub status: i32,
    pub results: Vec<StmtDone>,
    /// The statements' ids, to mark them free again when the completion is polled.
    pub stmts: Vec<u64>,
}

struct Inner {
    ready: VecDeque<Done>,
    signalled: bool,
}

/// A connection's queue of finished submissions.
pub struct CompletionQueue {
    inner: Mutex<Inner>,
    ready: Condvar,
    signal: Signal,
}

impl CompletionQueue {
    pub fn new() -> std::io::Result<CompletionQueue> {
        Ok(CompletionQueue {
            inner: Mutex::new(Inner {
                ready: VecDeque::new(),
                signalled: false,
            }),
            ready: Condvar::new(),
            signal: Signal::new()?,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Adds a completion and sets the signal.
    pub fn push(&self, done: Done) {
        let mut inner = self.lock();
        inner.ready.push_back(done);
        METRICS.queue_depth.fetch_add(1, Relaxed);
        if !inner.signalled {
            // A failure to signal leaves the eventfd or event clear; crossdb_poll and crossdb_wait still see the
            // completion, so nothing is lost.
            inner.signalled = self.signal.set().is_ok();
        }
        self.ready.notify_all();
    }

    /// Takes up to `capacity` completions, oldest first, and clears the signal when the queue is left empty.
    pub fn take(&self, capacity: usize) -> Vec<Done> {
        let mut inner = self.lock();
        let n = capacity.min(inner.ready.len());
        let out: Vec<Done> = inner.ready.drain(..n).collect();
        METRICS.queue_depth.fetch_sub(n as i64, Relaxed);
        if inner.ready.is_empty() && inner.signalled {
            inner.signalled = self.signal.reset().is_err();
        }
        out
    }

    /// Waits until the queue is not empty (true) or `timeout_ms` passes (false). `CROSSDB_WAIT_FOREVER` has no
    /// limit.
    pub fn wait(&self, timeout_ms: u32) -> bool {
        let mut inner = self.lock();
        if !inner.ready.is_empty() {
            return true;
        }
        METRICS.queue_waits.fetch_add(1, Relaxed);
        let deadline = (timeout_ms != CROSSDB_WAIT_FOREVER)
            .then(|| Instant::now() + Duration::from_millis(timeout_ms.into()));
        while inner.ready.is_empty() {
            inner = match deadline {
                None => self.ready.wait(inner).unwrap_or_else(|p| p.into_inner()),
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        return false;
                    }
                    self.ready
                        .wait_timeout(inner, d - now)
                        .unwrap_or_else(|p| p.into_inner())
                        .0
                }
            };
        }
        true
    }

    /// The signal's raw object for `crossdb_wait_handle`.
    pub fn raw(&self) -> u64 {
        self.signal.raw()
    }
}

type Job = Box<dyn FnOnce() + Send>;

/// A database's engine threads.
pub struct Workers {
    sender: Mutex<Option<Sender<Job>>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Workers {
    /// Starts between 2 and 4 threads, one per available CPU.
    pub fn start() -> Workers {
        let n = std::thread::available_parallelism()
            .map_or(2, |n| n.get())
            .clamp(2, 4);
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let threads = (0..n)
            .map(|i| {
                let rx = rx.clone();
                std::thread::Builder::new()
                    .name(format!("crossdb-ffi-{i}"))
                    .spawn(move || {
                        loop {
                            let job = rx.lock().unwrap_or_else(|p| p.into_inner()).recv();
                            match job {
                                Ok(job) => job(),
                                Err(_) => return,
                            }
                        }
                    })
                    .expect("an engine thread starts")
            })
            .collect();
        Workers {
            sender: Mutex::new(Some(tx)),
            threads: Mutex::new(threads),
        }
    }

    /// Hands `job` to an engine thread. False once the threads are stopped.
    pub fn submit(&self, job: Job) -> bool {
        match &*self.sender.lock().unwrap_or_else(|p| p.into_inner()) {
            Some(tx) => tx.send(job).is_ok(),
            None => false,
        }
    }

    /// Stops the threads once their queue is empty, and joins them.
    pub fn stop(&self) {
        drop(self.sender.lock().unwrap_or_else(|p| p.into_inner()).take());
        let threads = std::mem::take(&mut *self.threads.lock().unwrap_or_else(|p| p.into_inner()));
        for t in threads {
            let _ = t.join();
        }
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The failure of a call whose engine code panicked.
pub fn panic_failure(database: bool, message: &str) -> Failure {
    let (code, what) = if database {
        (Code::DatabasePoisoned, "database")
    } else {
        (Code::ConnectionPoisoned, "connection")
    };
    Failure::new(
        CROSSDB_PANIC,
        code,
        format!("engine code panicked: {message}; the {what} is now poisoned"),
    )
}

/// Runs one statement under `catch_unwind`, poisoning the connection or the database on a panic.
pub fn run_caught(
    p: &Prepared,
    params: &[Option<Param>],
    conn: &ConnShared,
) -> Result<Vec<Arc<BatchData>>, Failure> {
    match catch_unwind(AssertUnwindSafe(|| {
        statement::run(p, params, conn).and_then(|e| e.output.all(&conn.pool))
    })) {
        Ok(r) => r,
        Err(payload) => {
            let message = panic_message(&*payload);
            let database = conn.db.poison.reason().is_some();
            if !database {
                conn.poison(&message);
            }
            conn.db
                .panicked(&message, if database { "database" } else { "connection" });
            Err(panic_failure(database, &message))
        }
    }
}

/// A submission: its statements, each with its parameters copied at submit time.
pub struct Submission {
    pub tag: u64,
    pub statements: Vec<(u64, Arc<Prepared>, Vec<Option<Param>>)>,
    pub trace: Option<TraceContext>,
}

/// Runs a submission on an engine thread and pushes its completion. In a batch, the statements after a failed one
/// are not run.
pub fn run_submission(conn: &ConnShared, s: Submission) {
    let mut results = Vec::with_capacity(s.statements.len());
    let mut failed: Option<usize> = None;
    let mut status = CROSSDB_OK;
    for (i, (_, p, params)) in s.statements.iter().enumerate() {
        let r = match failed {
            Some(n) => Err(Failure::refused(format!("not run: statement {n} failed"))),
            None => match conn.poisoned(false, false) {
                Some(f) => Err(f),
                None => run_caught(p, params, conn),
            },
        };
        let done = match r {
            Ok(batches) => StmtDone {
                status: CROSSDB_OK,
                failure: None,
                batches,
            },
            Err(f) => {
                if failed.is_none() {
                    failed = Some(i + 1);
                    status = f.status;
                }
                StmtDone {
                    status: f.status,
                    failure: Some(f.traced(s.trace)),
                    batches: Vec::new(),
                }
            }
        };
        results.push(done);
    }
    conn.queue.push(Done {
        tag: s.tag,
        status,
        results,
        stmts: s.statements.iter().map(|(id, _, _)| *id).collect(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(tag: u64) -> Done {
        Done {
            tag,
            status: CROSSDB_OK,
            results: Vec::new(),
            stmts: Vec::new(),
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "calls the OS: the wait handle is an OS signal")]
    fn take_returns_oldest_first_and_wait_times_out_on_empty() {
        let q = CompletionQueue::new().expect("queue");
        assert!(!q.wait(10));
        q.push(done(1));
        q.push(done(2));
        q.push(done(3));
        assert!(q.wait(0));
        let tags: Vec<u64> = q.take(2).iter().map(|d| d.tag).collect();
        assert_eq!(tags, [1, 2]);
        assert_eq!(q.take(10).len(), 1);
        assert!(q.take(10).is_empty());
    }

    #[test]
    #[cfg_attr(miri, ignore = "calls the OS: the wait handle is an OS signal")]
    fn wait_wakes_when_another_thread_pushes() {
        let q = Arc::new(CompletionQueue::new().expect("queue"));
        let q2 = q.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            q2.push(done(9));
        });
        assert!(q.wait(CROSSDB_WAIT_FOREVER));
        t.join().expect("joins");
        assert_eq!(q.take(1)[0].tag, 9);
    }

    #[test]
    fn workers_run_jobs_and_stop() {
        let w = Workers::start();
        let (tx, rx) = channel();
        for i in 0..8 {
            let tx = tx.clone();
            assert!(w.submit(Box::new(move || tx.send(i).expect("sends"))));
        }
        let mut got: Vec<i32> = (0..8).map(|_| rx.recv().expect("receives")).collect();
        got.sort();
        assert_eq!(got, (0..8).collect::<Vec<_>>());
        w.stop();
        assert!(!w.submit(Box::new(|| {})));
    }
}
