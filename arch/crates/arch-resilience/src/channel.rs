//! [`ResilientChannel`]: an [`arch_wire::Channel`] that runs every call through one dependency's [`Pipeline`] (wiki
//! ARCH-Resilience-Policy-Format, "Where the pipeline runs"). A generated client takes it like any channel:
//!
//! ```text
//! let rpc = RpcChannel::connect(&rt, addr, "pim:7001", Options::default()).await?;
//! let pim = ResilientChannel::new(&rt, rpc, "pim", &policies::STANDARD, Metrics::register(setup.telemetry(), "pim"));
//! ```
//!
//! The sans-IO pipeline decides; this file only does what it says. Every call is treated as a possible stream: its first
//! received message ends the pipeline's part (the breaker records a success, the attempt timeout stops) and the
//! permit is held until the call ends. The messages a call sends are kept, up to the rpc/1 message size limit in
//! all, and sent again on a retry; a call that sent more is not retried. An attempt that the attempt timeout ends is
//! dropped, which resets its stream with CANCEL (wiki ARCH-RPC-Format).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::{pending, poll_fn};
use std::rc::Rc;
use std::task::{Poll, Waker};
use std::time::Duration;

use arch_chassis::telemetry::{Counter, Telemetry};
use arch_http::local::{Either, race};
use arch_wire::call::{Call, CallStart, Channel};
use arch_wire::frame::DEFAULT_MAX_MESSAGE_BYTES;
use arch_wire::{Failure, LocalBoxFuture, Status};
use crossdb_rt::Runtime;

use crate::pipeline::{BreakerState, CallId, Counts, Emit, Pipeline, Pushback, Reason};
use crate::policy::Policy;

/// The four counters of one dependency (wiki "Telemetry"), tagged `dependency`.
#[derive(Clone, Default)]
pub struct Metrics {
    pub calls: Counter,
    /// By [`Reason::ALL`]'s order.
    pub rejected: [Counter; 4],
    pub retried: Counter,
    /// By [`BreakerState::ALL`]'s order: open, half-open, closed.
    pub transitions: [Counter; 3],
}

impl Metrics {
    /// Registers the dependency's counters: `resilience.calls`, `resilience.rejected` (one per `reason`),
    /// `resilience.retried` and `resilience.breaker.transitions` (one per `to`).
    pub fn register(t: &mut Telemetry, dependency: &str) -> Result<Metrics, String> {
        let d = ("dependency", dependency);
        let mut m = Metrics {
            calls: t.counter_with("resilience.calls", &[d])?,
            retried: t.counter_with("resilience.retried", &[d])?,
            ..Metrics::default()
        };
        for (i, r) in Reason::ALL.iter().enumerate() {
            m.rejected[i] = t.counter_with("resilience.rejected", &[d, ("reason", r.as_str())])?;
        }
        for (i, s) in BreakerState::ALL.iter().enumerate() {
            m.transitions[i] =
                t.counter_with("resilience.breaker.transitions", &[d, ("to", s.as_str())])?;
        }
        Ok(m)
    }

    fn add(&self, now: &Counts, before: &Counts) {
        self.calls.add(now.calls - before.calls);
        self.retried.add(now.retried - before.retried);
        for i in 0..4 {
            self.rejected[i].add(now.rejected[i] - before.rejected[i]);
        }
        for i in 0..3 {
            self.transitions[i].add(now.transitions[i] - before.transitions[i]);
        }
    }
}

struct Shared {
    pipeline: Pipeline,
    next_id: CallId,
    inbox: BTreeMap<CallId, Vec<Emit>>,
    wakers: BTreeMap<CallId, Waker>,
    metrics: Metrics,
    reported: Counts,
}

impl Shared {
    /// Routes what the pipeline emitted to each call's inbox, wakes the calls, and updates the metrics.
    fn route(&mut self) {
        for e in self.pipeline.take() {
            if let Some(call) = e.call() {
                self.inbox.entry(call).or_default().push(e);
                if let Some(w) = self.wakers.remove(&call) {
                    w.wake();
                }
            }
        }
        let now = self.pipeline.counts().clone();
        self.metrics.add(&now, &self.reported);
        self.reported = now;
    }
}

/// A channel to one dependency, through its resilience pipeline.
pub struct ResilientChannel<R: Runtime, C: Channel> {
    rt: R,
    inner: C,
    dependency: String,
    shared: Rc<RefCell<Shared>>,
}

impl<R: Runtime, C: Channel> ResilientChannel<R, C> {
    /// A pipeline for `dependency`, its jitter generator seeded from the OS (`crossdb_sys::random_bytes`).
    pub fn new(rt: &R, inner: C, dependency: &str, policy: &Policy, metrics: Metrics) -> Self {
        let mut seed = [0u8; 8];
        crossdb_sys::random_bytes(&mut seed).expect("the OS random source");
        Self::with_seed(
            rt,
            inner,
            dependency,
            policy,
            metrics,
            u64::from_le_bytes(seed),
        )
    }

    /// The same, with a fixed seed: for tests and demos (wiki "Backoff and jitter").
    pub fn with_seed(
        rt: &R,
        inner: C,
        dependency: &str,
        policy: &Policy,
        metrics: Metrics,
        seed: u64,
    ) -> Self {
        ResilientChannel {
            rt: rt.clone(),
            inner,
            dependency: dependency.to_string(),
            shared: Rc::new(RefCell::new(Shared {
                pipeline: Pipeline::new(*policy, seed),
                next_id: 0,
                inbox: BTreeMap::new(),
                wakers: BTreeMap::new(),
                metrics,
                reported: Counts::default(),
            })),
        }
    }

    pub fn dependency(&self) -> &str {
        &self.dependency
    }

    /// The breaker's state now.
    pub fn breaker_state(&self) -> BreakerState {
        let mut s = self.shared.borrow_mut();
        let now = ms(self.rt.now());
        s.pipeline.advance(now);
        s.route();
        s.pipeline.breaker_state()
    }

    /// The counts behind the metrics so far.
    pub fn counts(&self) -> Counts {
        self.shared.borrow().pipeline.counts().clone()
    }

    fn now(&self) -> u64 {
        ms(self.rt.now())
    }

    fn with<T>(&self, f: impl FnOnce(&mut Pipeline, u64) -> T) -> T {
        let now = self.now();
        let mut s = self.shared.borrow_mut();
        let out = f(&mut s.pipeline, now);
        s.route();
        out
    }
}

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

impl<R: Runtime, C: Channel> Channel for ResilientChannel<R, C> {
    fn start<'a>(
        &'a self,
        start: CallStart<'a>,
    ) -> LocalBoxFuture<'a, Result<Box<dyn Call + 'a>, Failure>> {
        Box::pin(async move {
            let id = {
                let mut s = self.shared.borrow_mut();
                s.next_id += 1;
                s.next_id
            };
            let deadline = start.ctx.deadline().map(ms);
            self.with(|e, now| e.start(id, now, deadline, true));
            let mut call = ResilientCall {
                ch: self,
                start,
                id,
                attempt: 0,
                inner: None,
                sent: Vec::new(),
                sent_bytes: 0,
                replayable: true,
                closed: false,
                got_message: false,
                finished: false,
            };
            // A first attempt that is sent at once is opened now, so the caller's messages go straight out.
            if let Some(f) = call.handle_emits().await {
                return Err(f);
            }
            Ok(Box::new(call) as Box<dyn Call + 'a>)
        })
    }
}

/// One call through the pipeline.
struct ResilientCall<'a, R: Runtime, C: Channel> {
    ch: &'a ResilientChannel<R, C>,
    start: CallStart<'a>,
    id: CallId,
    attempt: u32,
    inner: Option<Box<dyn Call + 'a>>,
    sent: Vec<Vec<u8>>,
    sent_bytes: usize,
    replayable: bool,
    closed: bool,
    got_message: bool,
    finished: bool,
}

impl<R: Runtime, C: Channel> ResilientCall<'_, R, C> {
    /// Acts on this call's emitted lines. Returns how the call ended, if it did (`Some(Ok)` is never returned: an
    /// `OK` end is reported by `recv` as the end of messages).
    async fn handle_emits(&mut self) -> Option<Failure> {
        loop {
            let emits = self
                .ch
                .shared
                .borrow_mut()
                .inbox
                .remove(&self.id)
                .unwrap_or_default();
            if emits.is_empty() {
                return None;
            }
            for e in emits {
                match e {
                    Emit::Attempt { n, .. } => {
                        self.attempt = n;
                        self.open().await;
                    }
                    Emit::Timeout { .. } => self.inner = None,
                    Emit::Queued { .. } | Emit::Wait { .. } | Emit::Breaker(_) => {}
                    Emit::Reject { reason, .. } => {
                        self.finish();
                        return Some(Failure::new(
                            reason.status(),
                            format!(
                                "{}: the call to {} was not sent",
                                reason.as_str(),
                                self.ch.dependency
                            ),
                        ));
                    }
                    Emit::Done {
                        status,
                        budget_exhausted,
                        ..
                    } => {
                        self.finish();
                        if status == Status::OK {
                            return Some(Failure::new(Status::OK, ""));
                        }
                        let why = if budget_exhausted {
                            " (retry budget exhausted)"
                        } else {
                            ""
                        };
                        return Some(Failure::new(
                            status,
                            format!("the call to {} failed{why}", self.ch.dependency),
                        ));
                    }
                }
            }
        }
    }

    fn finish(&mut self) {
        self.finished = true;
        self.inner = None;
    }

    /// Opens the current attempt and sends it what the call has sent so far.
    async fn open(&mut self) {
        let start = CallStart {
            path: self.start.path,
            ctx: self.start.ctx,
            idempotency_key: self.start.idempotency_key,
            batch: self.start.batch,
        };
        let mut call = match self.ch.inner.start(start).await {
            Ok(c) => c,
            Err(f) => return self.attempt_failed(f),
        };
        for m in self.sent.clone() {
            if let Err(f) = call.send(m).await {
                return self.attempt_failed(f);
            }
        }
        if self.closed
            && let Err(f) = call.close().await
        {
            return self.attempt_failed(f);
        }
        self.inner = Some(call);
    }

    fn attempt_failed(&mut self, f: Failure) {
        self.inner = None;
        if self.start.ctx.cancel().is_cancelled() {
            let id = self.id;
            self.ch.with(|e, now| e.cancel(id, now));
            return;
        }
        let pushback = if self.replayable {
            f.pushback
        } else {
            Some(Pushback::NoRetry)
        };
        let (id, n) = (self.id, self.attempt);
        self.ch.with(|e, now| e.end(id, n, f.status, pushback, now));
    }

    /// Waits for whatever comes first: this call's next scheduled item, a line for it, or the caller's cancel.
    async fn wait(&self) {
        let due = self.ch.shared.borrow().pipeline.next_due_of(self.id);
        let sleep = async {
            match due {
                Some(d) => {
                    let left = Duration::from_millis(d).saturating_sub(self.ch.rt.now());
                    self.ch.rt.sleep(left).await
                }
                None => pending().await,
            }
        };
        let id = self.id;
        let shared = &self.ch.shared;
        let notified = poll_fn(|cx| {
            let mut s = shared.borrow_mut();
            if s.inbox.get(&id).is_some_and(|v| !v.is_empty()) {
                return Poll::Ready(());
            }
            s.wakers.insert(id, cx.waker().clone());
            Poll::Pending
        });
        let cancelled = self.start.ctx.cancel().cancelled();
        let _ = race(race(sleep, notified), cancelled).await;
    }

    fn after_wait(&self) {
        let id = self.id;
        if self.start.ctx.cancel().is_cancelled() {
            self.ch.with(|e, now| e.cancel(id, now));
        } else {
            self.ch.with(|e, now| e.advance(now));
        }
    }
}

impl<R: Runtime, C: Channel> Drop for ResilientCall<'_, R, C> {
    fn drop(&mut self) {
        if !self.finished {
            let id = self.id;
            if let Ok(mut s) = self.ch.shared.try_borrow_mut() {
                let now = ms(self.ch.rt.now());
                s.pipeline.cancel(id, now);
                s.route();
                s.inbox.remove(&id);
                s.wakers.remove(&id);
            }
        }
    }
}

impl<R: Runtime, C: Channel> Call for ResilientCall<'_, R, C> {
    fn send(&mut self, message: Vec<u8>) -> LocalBoxFuture<'_, Result<(), Failure>> {
        Box::pin(async move {
            if self.finished {
                return Err(Failure::new(Status::INTERNAL, "the call has ended"));
            }
            if self.replayable {
                if self.sent_bytes + message.len() > DEFAULT_MAX_MESSAGE_BYTES {
                    self.replayable = false;
                    self.sent.clear();
                } else {
                    self.sent_bytes += message.len();
                    self.sent.push(message.clone());
                }
            }
            if let Some(inner) = self.inner.as_mut()
                && let Err(f) = inner.send(message).await
            {
                // How the attempt ended is reported by `recv`.
                self.attempt_failed(f);
            }
            Ok(())
        })
    }

    fn close(&mut self) -> LocalBoxFuture<'_, Result<(), Failure>> {
        Box::pin(async move {
            self.closed = true;
            if let Some(inner) = self.inner.as_mut()
                && let Err(f) = inner.close().await
            {
                self.attempt_failed(f);
            }
            Ok(())
        })
    }

    fn recv(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, Failure>>> {
        Box::pin(async move {
            loop {
                if self.finished {
                    return None;
                }
                if let Some(f) = self.handle_emits().await {
                    return if f.status == Status::OK {
                        None
                    } else {
                        Some(Err(f))
                    };
                }
                if self.inner.is_none() {
                    self.wait().await;
                    self.after_wait();
                    continue;
                }
                let due = self.ch.shared.borrow().pipeline.next_due_of(self.id);
                let rt = &self.ch.rt;
                let timer = async {
                    match due {
                        Some(d) => {
                            rt.sleep(Duration::from_millis(d).saturating_sub(rt.now()))
                                .await
                        }
                        None => pending().await,
                    }
                };
                let inner = self.inner.as_mut().expect("an open attempt");
                match race(inner.recv(), timer).await {
                    Either::Left(Some(Ok(m))) => {
                        if !self.got_message {
                            self.got_message = true;
                            let (id, n) = (self.id, self.attempt);
                            self.ch.with(|e, now| e.message(id, n, now));
                        }
                        return Some(Ok(m));
                    }
                    Either::Left(Some(Err(f))) => self.attempt_failed(f),
                    Either::Left(None) => {
                        self.inner = None;
                        let (id, n) = (self.id, self.attempt);
                        self.ch.with(|e, now| e.end(id, n, Status::OK, None, now));
                    }
                    Either::Right(()) => self.after_wait(),
                }
            }
        })
    }
}
