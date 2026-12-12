//! Prefetch (DB 18 decision 30 and decision 74): reads pages into the pool ahead of a scan without making the scan
//! wait.
//!
//! [`BufferPool::prefetch`] marks each frame as loading, reserves its room in the budget and queues it, then returns.
//! A thread named `crossdb-prefetch` runs a one-core `crossdb-rt` runtime (DB 3): io_uring on Linux, I/O completion
//! ports on Windows, or the runtime's blocking fallback. It keeps every queued read in flight at once, checks each
//! page as a normal read does, and installs it as an unpinned frame. A reader that asks for the page meanwhile
//! waits for that read, as it waits for another thread's load.
//!
//! A prefetch never fails a reader. A read that comes back short, fails its checks, or is cancelled when the
//! prefetcher stops gives the frame back as it was (counted as failed), and the next normal read loads the page
//! itself, repairing it from the doublewrite file or quarantining it as usual (DB 13).

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll, Waker};
use std::thread::JoinHandle;

use crossdb_page::data_file;
use crossdb_page::{PageId, check_page};
use crossdb_rt::{Buf, OpenOptions, ReactorChoice, RealRuntime, Runtime, RuntimeConfig};

type RealFile = <RealRuntime as Runtime>::File;

use crate::error::BufferError;
use crate::pool::{BufferPool, Key, lock};

/// How the prefetcher runs.
#[derive(Debug, Clone, Copy)]
pub struct PrefetchOptions {
    /// The I/O interface: `Auto` picks io_uring on Linux, IOCP on Windows, else the fallback.
    pub reactor: ReactorChoice,
    /// io_uring submission queue entries: how many reads the ring holds at once. Default 64.
    pub ring_entries: u32,
}

impl Default for PrefetchOptions {
    fn default() -> PrefetchOptions {
        PrefetchOptions {
            reactor: ReactorChoice::Auto,
            ring_entries: 64,
        }
    }
}

/// One read to do: frame `key`, whose room is reserved.
pub(crate) struct Request {
    pub(crate) key: Key,
}

#[derive(Default)]
struct InboxState {
    queue: VecDeque<Request>,
    waker: Option<Waker>,
    stop: bool,
}

/// Where other threads leave requests for the prefetch core. A push wakes the core's waiting task through its
/// waker, which `crossdb-rt` accepts from any thread.
#[derive(Default)]
pub(crate) struct Inbox {
    state: Mutex<InboxState>,
}

impl Inbox {
    /// Queues `requests`. Once the prefetcher is stopping they are handed back instead, for the caller to give back.
    pub(crate) fn push(&self, requests: Vec<Request>) -> Result<(), Vec<Request>> {
        let waker = {
            let mut s = lock(&self.state);
            if s.stop {
                return Err(requests);
            }
            s.queue.extend(requests);
            s.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
        Ok(())
    }

    /// The requests never taken, once the prefetcher has stopped.
    fn drain(&self) -> Vec<Request> {
        lock(&self.state).queue.drain(..).collect()
    }

    fn stop(&self) {
        let waker = {
            let mut s = lock(&self.state);
            s.stop = true;
            s.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    /// The requests queued so far, waiting until there is one; `None` once the prefetcher is stopping.
    fn next(&self) -> NextBatch<'_> {
        NextBatch { inbox: self }
    }
}

struct NextBatch<'a> {
    inbox: &'a Inbox,
}

impl Future for NextBatch<'_> {
    type Output = Option<Vec<Request>>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut s = lock(&self.inbox.state);
        if s.stop {
            return Poll::Ready(None);
        }
        if s.queue.is_empty() {
            s.waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        Poll::Ready(Some(s.queue.drain(..).collect()))
    }
}

/// The running prefetcher: its inbox and its thread.
pub(crate) struct Prefetcher {
    pub(crate) inbox: Arc<Inbox>,
    thread: Option<JoinHandle<()>>,
}

impl Prefetcher {
    /// Starts the prefetch thread for `pool`. Returns once the runtime is up, or with its error.
    pub(crate) fn start(
        pool: &Arc<BufferPool>,
        options: PrefetchOptions,
    ) -> Result<Prefetcher, BufferError> {
        let inbox = Arc::new(Inbox::default());
        let weak = Arc::downgrade(pool);
        let dir = pool.store().storage().dir().to_path_buf();
        let events = pool.store().storage().events_arc();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread_inbox = Arc::clone(&inbox);
        let drain_inbox = Arc::clone(&inbox);
        let drain_pool = Arc::downgrade(pool);
        let thread = std::thread::Builder::new()
            .name("crossdb-prefetch".to_string())
            .spawn(move || {
                let config = RuntimeConfig {
                    cores: 1,
                    pin_threads: false,
                    reactor: options.reactor,
                    ring_entries: options.ring_entries,
                    events,
                    ..RuntimeConfig::default()
                };
                let started = ready_tx.clone();
                let result = RealRuntime::block_on(config, move |rt| async move {
                    let _ = started.send(Ok(()));
                    let files: Rc<RefCell<HashMap<u8, Rc<RealFile>>>> = Rc::default();
                    while let Some(batch) = thread_inbox.next().await {
                        for req in batch {
                            let guard = Loading {
                                pool: weak.clone(),
                                key: req.key,
                                done: false,
                            };
                            let file = match open(&rt, &files, &dir, req.key.page) {
                                Ok(f) => f,
                                Err(()) => continue, // The guard gives the frame back.
                            };
                            rt.spawn(read_one(rt.clone(), file, guard));
                        }
                    }
                });
                if let Err(e) = result {
                    let _ = ready_tx.send(Err(e.to_string()));
                }
                // Requests queued but never taken still hold their frames as loading: give them back.
                if let Some(pool) = drain_pool.upgrade() {
                    for req in drain_inbox.drain() {
                        pool.finish_prefetch(req.key, None);
                    }
                }
            })
            .map_err(BufferError::from)?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Prefetcher {
                inbox,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(BufferError::invalid(format!(
                    "the prefetcher could not start: {e}"
                )))
            }
            Err(_) => {
                let _ = thread.join();
                Err(BufferError::invalid(
                    "the prefetcher stopped while starting",
                ))
            }
        }
    }

    /// Stops the prefetch thread and waits for it. Reads still in flight are cancelled, and their frames given back.
    pub(crate) fn stop(mut self) {
        self.inbox.stop();
        if let Some(t) = self.thread.take()
            && t.thread().id() != std::thread::current().id()
        {
            let _ = t.join();
        }
    }
}

/// The data file of page `page`'s size class, opened read-only on the prefetch core once and kept.
fn open(
    rt: &RealRuntime,
    files: &RefCell<HashMap<u8, Rc<RealFile>>>,
    dir: &std::path::Path,
    page: PageId,
) -> Result<Rc<RealFile>, ()> {
    let class = page.class();
    if let Some(f) = files.borrow().get(&class) {
        return Ok(Rc::clone(f));
    }
    let file = rt
        .open(&dir.join(data_file::file_name(class)), &OpenOptions::read())
        .map_err(|_| ())?;
    let file = Rc::new(file);
    files.borrow_mut().insert(class, Rc::clone(&file));
    Ok(file)
}

/// Reads one page and hands it to the pool.
async fn read_one(rt: RealRuntime, file: Rc<RealFile>, mut guard: Loading) {
    let id = guard.key.page;
    let Some(at) = id.offset() else {
        return;
    };
    let (result, buf) = rt.read_at(&file, Buf::zeroed(id.size()), at).await;
    match result {
        Ok(n) if n == id.size() => {}
        _ => return, // Short (never written) or failed: the guard gives the frame back.
    }
    let mut bytes = buf.into_vec();
    bytes.truncate(id.size());
    if check_page(&bytes[..], id, 0).is_err() {
        return;
    }
    let Some(pool) = guard.pool.upgrade() else {
        return;
    };
    guard.done = true;
    pool.finish_prefetch(guard.key, Some(crate::pool::clear_hints(bytes)));
}

/// A frame this prefetcher marked as loading. Dropped without a page (a failed read, or a cancelled one when the
/// prefetcher stops), it gives the frame back so the next normal read loads it.
struct Loading {
    pool: Weak<BufferPool>,
    key: Key,
    done: bool,
}

impl Drop for Loading {
    fn drop(&mut self) {
        if !self.done
            && let Some(pool) = self.pool.upgrade()
        {
            pool.finish_prefetch(self.key, None);
        }
    }
}
