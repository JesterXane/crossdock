//! [`Checkpointer`]: fuzzy checkpoints (DB 17 decisions 3 to 5). A checkpoint notes the begin LSN (the open batch),
//! captures the active transactions and dirty pages from its [`CheckpointSource`] while work goes on, writes them as
//! one checkpoint record, flushes it, and only then has the control file name it ([`Wal::write_checkpoint`]).
//!
//! A background thread takes one whenever 5 minutes have passed since the last, or 1 GiB of log has been written
//! since its begin LSN, whichever comes first (both set by [`CheckpointOptions`]). [`Checkpointer::take`] takes one
//! at once: at clean shutdown, at the end of recovery, or on request.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossdb_diag::Telemetry;
use crossdb_page::CheckpointSource;
use crossdb_sys::events::Event;
use crossdb_wal::{Checkpoint, CheckpointTxn, DirtyPage, Wal};

use crate::error::RecoveryError;
use crate::stats::{Stats, stats};

/// What made a checkpoint happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// [`CheckpointOptions::interval`] passed since the last checkpoint.
    Time = 0,
    /// [`CheckpointOptions::log_bytes`] of log were written since the last checkpoint's begin LSN.
    Log = 1,
    /// A clean shutdown.
    Shutdown = 2,
    /// The end of crash recovery.
    Recovery = 3,
    /// An explicit request.
    Request = 4,
}

impl Trigger {
    pub const ALL: [Trigger; 5] = [
        Trigger::Time,
        Trigger::Log,
        Trigger::Shutdown,
        Trigger::Recovery,
        Trigger::Request,
    ];

    /// The value of the `trigger` attribute and event field.
    pub fn label(self) -> &'static str {
        match self {
            Trigger::Time => "time",
            Trigger::Log => "log",
            Trigger::Shutdown => "shutdown",
            Trigger::Recovery => "recovery",
            Trigger::Request => "request",
        }
    }
}

/// When the background thread takes a checkpoint (decision 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointOptions {
    /// The longest time between checkpoints. Default 5 minutes (PostgreSQL's `checkpoint_timeout`).
    pub interval: Duration,
    /// The most log written since the last checkpoint's begin LSN. Default 1 GiB (PostgreSQL's `max_wal_size`).
    pub log_bytes: u64,
}

impl Default for CheckpointOptions {
    fn default() -> CheckpointOptions {
        CheckpointOptions {
            interval: Duration::from_secs(300),
            log_bytes: 1 << 30,
        }
    }
}

/// A checkpoint just written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    /// The checkpoint record's LSN.
    pub lsn: u64,
    pub checkpoint: Checkpoint,
    pub trigger: Trigger,
    pub duration: Duration,
}

/// Takes one checkpoint of `source` into `wal` now. `Ok(None)` when the log's end is still in a `wal-segment/1`
/// segment, where none is allowed (decision 17).
pub(crate) fn take(
    wal: &Wal,
    source: &dyn CheckpointSource,
    trigger: Trigger,
    stats: Option<&Stats>,
) -> Result<Option<Taken>, RecoveryError> {
    let started = Instant::now();
    let Some(begin_lsn) = wal.checkpoint_begin() else {
        return Ok(None);
    };
    let capture = source.capture();
    let checkpoint = Checkpoint {
        begin_lsn,
        txns: capture
            .txns
            .iter()
            .map(|t| CheckpointTxn {
                txn: t.txn,
                first_lsn: t.first_lsn,
                last_lsn: t.last_lsn,
                undo_next: t.undo_next,
            })
            .collect(),
        pages: capture
            .pages
            .iter()
            .map(|&(page, rec_lsn)| DirtyPage { page, rec_lsn })
            .collect(),
    };
    let lsn = wal.write_checkpoint(&checkpoint)?;
    let duration = started.elapsed();
    if let Some(s) = stats {
        s.checkpoint(trigger, lsn, duration.as_nanos() as u64);
    }
    wal.storage().events().emit(&Event::CheckpointTaken {
        lsn,
        begin: begin_lsn,
        trigger: trigger.label(),
        txns: checkpoint.txns.len() as u64,
        pages: checkpoint.pages.len() as u64,
    });
    Ok(Some(Taken {
        lsn,
        checkpoint,
        trigger,
        duration,
    }))
}

struct State {
    /// When the last checkpoint was taken (or the checkpointer started).
    last: Instant,
    /// The last checkpoint's begin LSN (or the log's end when the checkpointer started).
    last_begin: u64,
    stop: bool,
    /// The last background checkpoint's error, kept for [`Checkpointer::last_error`].
    error: Option<String>,
}

struct Shared {
    wal: Arc<Wal>,
    source: Arc<dyn CheckpointSource>,
    options: CheckpointOptions,
    stats: Option<Arc<Stats>>,
    state: Mutex<State>,
    cv: Condvar,
    /// Serializes checkpoints: one at a time.
    taking: Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Shared {
    fn take(&self, trigger: Trigger) -> Result<Option<Taken>, RecoveryError> {
        let _one = lock(&self.taking);
        let taken = take(&self.wal, &*self.source, trigger, self.stats.as_deref())?;
        if let Some(t) = &taken {
            let mut st = lock(&self.state);
            st.last = Instant::now();
            st.last_begin = t.checkpoint.begin_lsn;
        }
        Ok(taken)
    }

    /// The background thread: wakes at least once a second to check both triggers.
    fn run(&self) {
        let tick = Duration::from_secs(1).min(self.options.interval);
        loop {
            let trigger = {
                let mut st = lock(&self.state);
                loop {
                    if st.stop {
                        return;
                    }
                    let elapsed = st.last.elapsed();
                    if elapsed >= self.options.interval {
                        break Trigger::Time;
                    }
                    if self.wal.next_lsn().saturating_sub(st.last_begin) >= self.options.log_bytes {
                        break Trigger::Log;
                    }
                    let wait = tick.min(self.options.interval - elapsed);
                    st = self
                        .cv
                        .wait_timeout(st, wait)
                        .unwrap_or_else(|p| p.into_inner())
                        .0;
                }
            };
            match self.take(trigger) {
                Ok(Some(_)) => lock(&self.state).error = None,
                // Deferred (decision 17): try again at the next interval.
                Ok(None) => lock(&self.state).last = Instant::now(),
                Err(e) => {
                    let mut st = lock(&self.state);
                    st.error = Some(e.to_string());
                    st.last = Instant::now();
                }
            }
        }
    }
}

/// Takes checkpoints of one data directory: in the background by time and log size, and on request.
pub struct Checkpointer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Checkpointer {
    /// Starts the background thread for `wal` and `source`. With `telemetry`, checkpoints are counted in its
    /// registry. The first background checkpoint comes `interval` from now, or sooner by log size.
    pub fn start(
        wal: Arc<Wal>,
        source: Arc<dyn CheckpointSource>,
        options: CheckpointOptions,
        telemetry: Option<&Arc<Telemetry>>,
    ) -> Result<Checkpointer, RecoveryError> {
        if options.interval.is_zero() || options.log_bytes == 0 {
            return Err(RecoveryError::invalid(
                "the checkpoint interval and log size must be above zero",
            ));
        }
        let last_begin = wal.next_lsn();
        let shared = Arc::new(Shared {
            wal,
            source,
            options,
            stats: telemetry.map(stats),
            state: Mutex::new(State {
                last: Instant::now(),
                last_begin,
                stop: false,
                error: None,
            }),
            cv: Condvar::new(),
            taking: Mutex::new(()),
        });
        let thread = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("crossdb-checkpointer".into())
                .spawn(move || shared.run())
                .map_err(|e| RecoveryError::Wal(e.into()))?
        };
        Ok(Checkpointer {
            shared,
            thread: Some(thread),
        })
    }

    /// Takes a checkpoint now. `Ok(None)` when it must wait for the log's end to reach a `wal-segment/2` segment.
    pub fn take(&self, trigger: Trigger) -> Result<Option<Taken>, RecoveryError> {
        self.shared.take(trigger)
    }

    /// The error of the last background checkpoint, if it failed.
    pub fn last_error(&self) -> Option<String> {
        lock(&self.shared.state).error.clone()
    }
}

impl Drop for Checkpointer {
    /// Stops the background thread. It takes no checkpoint: a clean shutdown calls [`Checkpointer::take`] with
    /// [`Trigger::Shutdown`] first.
    fn drop(&mut self) {
        lock(&self.shared.state).stop = true;
        self.shared.cv.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
