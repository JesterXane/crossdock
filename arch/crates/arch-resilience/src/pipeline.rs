//! The pipeline's decisions for one dependency, with no I/O (wiki ARCH-Resilience-Policy-Format, "Pipeline
//! semantics"): a clock in milliseconds that the caller supplies, calls that start, attempts that end, and the lines
//! the pipeline emits. [`crate::ResilientChannel`] drives it with real time and a real channel; the shared vectors
//! (`golden/resilience-vectors/v1/`) drive it with a simulated clock, and so does the C# twin
//! (`src/Crossdock.Resilience/Pipeline.cs`), which must emit the same lines.
//!
//! Every method first handles what falls due at or before its `now`, in time order (ties in the order they were
//! scheduled), then its own event. What each one emits is read with [`Pipeline::take`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use arch_wire::Status;
use crossdb_prims::rng::Xoshiro256StarStar;

use crate::policy::{Policy, Window, backoff_ms};

/// A call's id, chosen by the caller and unique while the call lives.
pub type CallId = u64;

/// Why a call failed locally (wiki "Local rejections"), the `reason` tag of `resilience.rejected`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    BreakerOpen,
    BulkheadFull,
    BudgetExhausted,
    Deadline,
}

impl Reason {
    pub const ALL: [Reason; 4] = [
        Reason::BreakerOpen,
        Reason::BulkheadFull,
        Reason::BudgetExhausted,
        Reason::Deadline,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Reason::BreakerOpen => "breaker-open",
            Reason::BulkheadFull => "bulkhead-full",
            Reason::BudgetExhausted => "budget-exhausted",
            Reason::Deadline => "deadline",
        }
    }

    /// The status the caller gets.
    pub fn status(self) -> Status {
        match self {
            Reason::BreakerOpen => Status::UNAVAILABLE,
            Reason::BulkheadFull => Status::RESOURCE_EXHAUSTED,
            Reason::BudgetExhausted => Status::UNAVAILABLE,
            Reason::Deadline => Status::DEADLINE_EXCEEDED,
        }
    }
}

/// The breaker's states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    Closed,
    Open,
    HalfOpen,
}

impl BreakerState {
    pub const ALL: [BreakerState; 3] = [
        BreakerState::Open,
        BreakerState::HalfOpen,
        BreakerState::Closed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            BreakerState::Closed => "closed",
            BreakerState::Open => "open",
            BreakerState::HalfOpen => "half-open",
        }
    }
}

/// A server's retry pushback (rpc/1 revision 1.2), as the client read it. The channel also gives
/// [`Pushback::NoRetry`] for an attempt it cannot replay.
pub use arch_wire::RetryPushback as Pushback;

/// One emitted line (wiki "Shared vectors", "Emitted lines").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Emit {
    Attempt {
        call: CallId,
        n: u32,
    },
    Queued {
        call: CallId,
        n: u32,
    },
    Timeout {
        call: CallId,
        n: u32,
    },
    Wait {
        call: CallId,
        ms: u64,
    },
    Reject {
        call: CallId,
        reason: Reason,
    },
    Done {
        call: CallId,
        status: Status,
        budget_exhausted: bool,
    },
    Breaker(BreakerState),
}

impl Emit {
    /// The call the line is about; `None` for a breaker line.
    pub fn call(&self) -> Option<CallId> {
        match *self {
            Emit::Attempt { call, .. }
            | Emit::Queued { call, .. }
            | Emit::Timeout { call, .. }
            | Emit::Wait { call, .. }
            | Emit::Reject { call, .. }
            | Emit::Done { call, .. } => Some(call),
            Emit::Breaker(_) => None,
        }
    }
}

/// The counts behind the four metrics (wiki "Telemetry").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    pub calls: u64,
    /// By [`Reason::ALL`]'s order.
    pub rejected: [u64; 4],
    pub retried: u64,
    /// By [`BreakerState::ALL`]'s order: open, half-open, closed.
    pub transitions: [u64; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TimerKind {
    Retry,
    QueueExpire,
    AttemptTimeout,
    Deadline,
}

/// A scheduled item: due time, then scheduling order.
type TimerKey = (u64, u64, CallId, TimerKind);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Between attempts: the backoff or pushback wait.
    Waiting,
    Queued,
    InFlight {
        started: u64,
    },
    /// A streaming call past its first message: outside the pipeline, holding its permit until it ends.
    Streaming,
}

/// The breaker's admission of one attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ticket {
    epoch: u64,
}

struct CallState {
    deadline: Option<u64>,
    stream: bool,
    /// The current attempt's number.
    attempt: u32,
    phase: Phase,
    /// k of the next backoff (wiki "Backoff and jitter").
    backoff_step: u32,
    ticket: Option<Ticket>,
    timers: Vec<TimerKey>,
}

enum BState {
    Closed,
    Open {
        since: u64,
    },
    HalfOpen {
        started: u32,
        recorded: u32,
        failures: u32,
        slow: u32,
    },
}

struct BreakerCore {
    state: BState,
    epoch: u64,
    /// Count window: one entry per outcome (failure, slow).
    outcomes: VecDeque<(bool, bool)>,
    /// Time window: (second, outcomes, failures, slow).
    buckets: VecDeque<(u64, u64, u64, u64)>,
}

struct BudgetCore {
    /// (second, first attempts, retries).
    buckets: VecDeque<(u64, u64, u64)>,
}

/// The pipeline state of one dependency.
pub struct Pipeline {
    policy: Policy,
    rng: Xoshiro256StarStar,
    calls: BTreeMap<CallId, CallState>,
    timers: BTreeSet<TimerKey>,
    seq: u64,
    breaker: BreakerCore,
    in_use: u32,
    queue: VecDeque<CallId>,
    budget: BudgetCore,
    counts: Counts,
    out: Vec<Emit>,
}

/// Whether a status is a dependency fault the breaker records as a failure (decision 26).
pub fn is_failure(status: Status) -> bool {
    matches!(
        status,
        Status::UNAVAILABLE
            | Status::DEADLINE_EXCEEDED
            | Status::INTERNAL
            | Status::UNKNOWN
            | Status::RESOURCE_EXHAUSTED
    )
}

impl Pipeline {
    /// A dependency's pipeline, its jitter generator seeded with `seed` (SplitMix64, then Xoshiro256**).
    pub fn new(policy: Policy, seed: u64) -> Pipeline {
        Pipeline {
            policy,
            rng: Xoshiro256StarStar::seed_from_u64(seed),
            calls: BTreeMap::new(),
            timers: BTreeSet::new(),
            seq: 0,
            breaker: BreakerCore {
                state: BState::Closed,
                epoch: 0,
                outcomes: VecDeque::new(),
                buckets: VecDeque::new(),
            },
            in_use: 0,
            queue: VecDeque::new(),
            budget: BudgetCore {
                buckets: VecDeque::new(),
            },
            counts: Counts::default(),
            out: Vec::new(),
        }
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// The metric counts so far.
    pub fn counts(&self) -> &Counts {
        &self.counts
    }

    /// The breaker's state, as of the last event.
    pub fn breaker_state(&self) -> BreakerState {
        match self.breaker.state {
            BState::Closed => BreakerState::Closed,
            BState::Open { .. } => BreakerState::Open,
            BState::HalfOpen { .. } => BreakerState::HalfOpen,
        }
    }

    /// The emitted lines since the last `take`.
    pub fn take(&mut self) -> Vec<Emit> {
        std::mem::take(&mut self.out)
    }

    /// When the next scheduled item falls due, if any.
    pub fn next_due(&self) -> Option<u64> {
        self.timers.first().map(|t| t.0)
    }

    /// When the next scheduled item of `call` falls due, if any.
    pub fn next_due_of(&self, call: CallId) -> Option<u64> {
        self.calls
            .get(&call)
            .and_then(|c| c.timers.iter().map(|t| t.0).min())
    }

    /// Whether `call` is still in the pipeline.
    pub fn is_live(&self, call: CallId) -> bool {
        self.calls.contains_key(&call)
    }

    /// Handles what falls due at or before `now`.
    pub fn advance(&mut self, now: u64) {
        while let Some(&key) = self.timers.first() {
            if key.0 > now {
                break;
            }
            self.timers.remove(&key);
            let (due, _, call, kind) = key;
            if let Some(c) = self.calls.get_mut(&call) {
                c.timers.retain(|t| *t != key);
            }
            match kind {
                TimerKind::Retry => self.try_attempt(call, due),
                TimerKind::QueueExpire => self.queue_expired(call),
                TimerKind::AttemptTimeout => {
                    let n = self.calls.get(&call).map_or(0, |c| c.attempt);
                    self.out.push(Emit::Timeout { call, n });
                    self.attempt_ended(call, n, Status::DEADLINE_EXCEEDED, None, due);
                }
                TimerKind::Deadline => self.stop(call, Status::DEADLINE_EXCEEDED, due),
            }
        }
    }

    /// A call starts. `deadline` is absolute, on the same clock as `now`.
    pub fn start(&mut self, call: CallId, now: u64, deadline: Option<u64>, stream: bool) {
        self.advance(now);
        assert!(
            !self.calls.contains_key(&call),
            "call {call} is already live"
        );
        self.counts.calls += 1;
        if deadline.is_some_and(|d| d <= now) {
            self.reject(call, Reason::Deadline);
            return;
        }
        if self.policy.budget.is_some() {
            self.budget_bucket(now).1 += 1;
        }
        self.calls.insert(
            call,
            CallState {
                deadline,
                stream,
                attempt: 1,
                phase: Phase::Waiting,
                backoff_step: 0,
                ticket: None,
                timers: Vec::new(),
            },
        );
        if let Some(d) = deadline {
            self.schedule(call, d, TimerKind::Deadline);
        }
        self.try_attempt(call, now);
    }

    /// Attempt `n` of `call` ended with `status`. An end for an attempt that is not in flight (it timed out, or the
    /// call ended) is ignored.
    pub fn end(
        &mut self,
        call: CallId,
        n: u32,
        status: Status,
        pushback: Option<Pushback>,
        now: u64,
    ) {
        self.advance(now);
        self.attempt_ended(call, n, status, pushback, now);
    }

    /// Attempt `n` of a streaming call received its first message: a success for the breaker, and the end of retries.
    pub fn message(&mut self, call: CallId, n: u32, now: u64) {
        self.advance(now);
        let Some(c) = self.calls.get(&call) else {
            return;
        };
        let Phase::InFlight { started } = c.phase else {
            return;
        };
        if !c.stream || c.attempt != n {
            return;
        }
        self.cancel_timer(call, TimerKind::AttemptTimeout);
        let ticket = self.calls.get_mut(&call).and_then(|c| c.ticket.take());
        if let Some(t) = ticket {
            self.record(t, false, self.is_slow(now - started), now);
        }
        if let Some(c) = self.calls.get_mut(&call) {
            c.phase = Phase::Streaming;
        }
    }

    /// The caller cancels the call.
    pub fn cancel(&mut self, call: CallId, now: u64) {
        self.advance(now);
        self.stop(call, Status::CANCELLED, now);
    }

    // -----------------------------------------------------------------------------------------------------------

    fn schedule(&mut self, call: CallId, due: u64, kind: TimerKind) {
        self.seq += 1;
        let key = (due, self.seq, call, kind);
        self.timers.insert(key);
        if let Some(c) = self.calls.get_mut(&call) {
            c.timers.push(key);
        }
    }

    fn cancel_timer(&mut self, call: CallId, kind: TimerKind) {
        if let Some(c) = self.calls.get_mut(&call) {
            let mut i = 0;
            while i < c.timers.len() {
                if c.timers[i].3 == kind {
                    self.timers.remove(&c.timers[i]);
                    c.timers.swap_remove(i);
                } else {
                    i += 1;
                }
            }
        }
    }

    fn remove_call(&mut self, call: CallId) {
        if let Some(c) = self.calls.remove(&call) {
            for t in c.timers {
                self.timers.remove(&t);
            }
        }
    }

    fn reject(&mut self, call: CallId, reason: Reason) {
        self.counts.rejected[reason as usize] += 1;
        self.out.push(Emit::Reject { call, reason });
        self.remove_call(call);
    }

    fn done(&mut self, call: CallId, status: Status, budget_exhausted: bool) {
        if budget_exhausted {
            self.counts.rejected[Reason::BudgetExhausted as usize] += 1;
        }
        self.out.push(Emit::Done {
            call,
            status,
            budget_exhausted,
        });
        self.remove_call(call);
    }

    /// Runs attempt `calls[call].attempt` through the breaker and the bulkhead.
    fn try_attempt(&mut self, call: CallId, now: u64) {
        let Some(c) = self.calls.get(&call) else {
            return;
        };
        let (deadline, n) = (c.deadline, c.attempt);
        if deadline.is_some_and(|d| d <= now) {
            self.reject(call, Reason::Deadline);
            return;
        }
        let Some(ticket) = self.admit(now) else {
            self.reject(call, Reason::BreakerOpen);
            return;
        };
        self.calls.get_mut(&call).expect("live").ticket = Some(ticket);
        match self.policy.bulkhead {
            Some(b) if self.in_use >= b.max_concurrent => {
                if b.max_wait_ms == 0 {
                    self.release(ticket);
                    self.reject(call, Reason::BulkheadFull);
                } else {
                    self.queue.push_back(call);
                    self.calls.get_mut(&call).expect("live").phase = Phase::Queued;
                    self.out.push(Emit::Queued { call, n });
                    self.schedule(call, now + b.max_wait_ms, TimerKind::QueueExpire);
                }
            }
            _ => self.send(call, now),
        }
    }

    /// The attempt takes a permit and is sent.
    fn send(&mut self, call: CallId, now: u64) {
        if self.policy.bulkhead.is_some() {
            self.in_use += 1;
        }
        let c = self.calls.get_mut(&call).expect("live");
        c.phase = Phase::InFlight { started: now };
        let n = c.attempt;
        if n > 1 {
            self.counts.retried += 1;
        }
        self.out.push(Emit::Attempt { call, n });
        if let Some(t) = self.policy.attempt_timeout_ms {
            self.schedule(call, now + t, TimerKind::AttemptTimeout);
        }
    }

    /// Gives a permit back and lets the first queued attempt take it.
    fn give_back_permit(&mut self, now: u64) {
        if self.policy.bulkhead.is_none() {
            return;
        }
        self.in_use -= 1;
        if let Some(next) = self.queue.pop_front() {
            self.cancel_timer(next, TimerKind::QueueExpire);
            self.send(next, now);
        }
    }

    fn queue_expired(&mut self, call: CallId) {
        self.queue.retain(|&q| q != call);
        if let Some(t) = self.calls.get_mut(&call).and_then(|c| c.ticket.take()) {
            self.release(t);
        }
        self.reject(call, Reason::BulkheadFull);
    }

    fn is_slow(&self, took: u64) -> bool {
        self.policy
            .breaker
            .is_some_and(|b| took > b.slow_call_duration_ms)
    }

    fn attempt_ended(
        &mut self,
        call: CallId,
        n: u32,
        status: Status,
        pushback: Option<Pushback>,
        now: u64,
    ) {
        let Some(c) = self.calls.get(&call) else {
            return;
        };
        if c.attempt != n {
            return;
        }
        match c.phase {
            Phase::Streaming => {
                self.done(call, status, false);
                self.give_back_permit(now);
                return;
            }
            Phase::InFlight { .. } => {}
            Phase::Waiting | Phase::Queued => return,
        }
        let Phase::InFlight { started } = c.phase else {
            unreachable!()
        };
        self.cancel_timer(call, TimerKind::AttemptTimeout);
        let ticket = self.calls.get_mut(&call).and_then(|c| c.ticket.take());
        if let Some(t) = ticket {
            self.record(t, is_failure(status), self.is_slow(now - started), now);
        }
        self.decide_retry(call, n, status, pushback, now);
        self.give_back_permit(now);
    }

    fn decide_retry(
        &mut self,
        call: CallId,
        n: u32,
        status: Status,
        pushback: Option<Pushback>,
        now: u64,
    ) {
        let (Some(retry), true) = (self.policy.retry, status == Status::UNAVAILABLE) else {
            self.done(call, status, false);
            return;
        };
        if pushback == Some(Pushback::NoRetry) || n >= retry.max_attempts {
            self.done(call, status, false);
            return;
        }
        let c = self.calls.get_mut(&call).expect("live");
        let wait = match pushback {
            Some(Pushback::Wait(ms)) => {
                c.backoff_step = 0;
                u64::from(ms)
            }
            _ => {
                let b = backoff_ms(&retry, c.backoff_step);
                c.backoff_step += 1;
                self.rng.in_range(0, b)
            }
        };
        let c = self.calls.get(&call).expect("live");
        if c.deadline.is_some_and(|d| now + wait >= d) {
            self.done(call, status, false);
            return;
        }
        if !self.try_retry(now) {
            self.done(call, status, true);
            return;
        }
        let c = self.calls.get_mut(&call).expect("live");
        c.attempt = n + 1;
        c.phase = Phase::Waiting;
        self.out.push(Emit::Wait { call, ms: wait });
        self.schedule(call, now + wait, TimerKind::Retry);
    }

    /// Ends a call that is in the pipeline (caller cancel or deadline): nothing is recorded.
    fn stop(&mut self, call: CallId, status: Status, now: u64) {
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        let phase = c.phase;
        let ticket = c.ticket.take();
        if let Some(t) = ticket {
            self.release(t);
        }
        match phase {
            Phase::Queued => self.queue.retain(|&q| q != call),
            Phase::InFlight { .. } | Phase::Streaming => {
                self.done(call, status, false);
                self.give_back_permit(now);
                return;
            }
            Phase::Waiting => {}
        }
        self.done(call, status, false);
    }

    // -- breaker ------------------------------------------------------------------------------------------------

    fn transition(&mut self, to: BreakerState, now: u64) {
        self.breaker.epoch += 1;
        self.breaker.outcomes.clear();
        self.breaker.buckets.clear();
        self.breaker.state = match to {
            BreakerState::Closed => BState::Closed,
            BreakerState::Open => BState::Open { since: now },
            BreakerState::HalfOpen => BState::HalfOpen {
                started: 0,
                recorded: 0,
                failures: 0,
                slow: 0,
            },
        };
        let i = BreakerState::ALL
            .iter()
            .position(|s| *s == to)
            .expect("a state");
        self.counts.transitions[i] += 1;
        self.out.push(Emit::Breaker(to));
    }

    fn admit(&mut self, now: u64) -> Option<Ticket> {
        let Some(b) = self.policy.breaker else {
            return Some(Ticket { epoch: 0 });
        };
        if let BState::Open { since } = self.breaker.state {
            if now < since + b.open_wait_ms {
                return None;
            }
            self.transition(BreakerState::HalfOpen, now);
        }
        if let BState::HalfOpen { started, .. } = &mut self.breaker.state {
            if *started >= b.half_open_calls {
                return None;
            }
            *started += 1;
        }
        Some(Ticket {
            epoch: self.breaker.epoch,
        })
    }

    /// An admitted attempt whose outcome is not recorded gives back its half-open place.
    fn release(&mut self, t: Ticket) {
        if t.epoch != self.breaker.epoch {
            return;
        }
        if let BState::HalfOpen { started, .. } = &mut self.breaker.state {
            *started = started.saturating_sub(1);
        }
    }

    fn record(&mut self, t: Ticket, failure: bool, slow: bool, now: u64) {
        let Some(b) = self.policy.breaker else {
            return;
        };
        if t.epoch != self.breaker.epoch {
            return;
        }
        let over = |failures: u64, slow_n: u64, n: u64| {
            failures * 100 >= u64::from(b.failure_rate) * n
                || slow_n * 100 >= u64::from(b.slow_call_rate) * n
        };
        match &mut self.breaker.state {
            BState::Open { .. } => {}
            BState::HalfOpen {
                recorded,
                failures,
                slow: s,
                ..
            } => {
                *recorded += 1;
                *failures += u32::from(failure);
                *s += u32::from(slow);
                if *recorded >= b.half_open_calls {
                    let to = if over(u64::from(*failures), u64::from(*s), u64::from(*recorded)) {
                        BreakerState::Open
                    } else {
                        BreakerState::Closed
                    };
                    self.transition(to, now);
                }
            }
            BState::Closed => {
                let (n, f, sl) = match b.window {
                    Window::Count(size) => {
                        let w = &mut self.breaker.outcomes;
                        w.push_back((failure, slow));
                        while w.len() > size as usize {
                            w.pop_front();
                        }
                        let f = w.iter().filter(|o| o.0).count() as u64;
                        let sl = w.iter().filter(|o| o.1).count() as u64;
                        (w.len() as u64, f, sl)
                    }
                    Window::TimeSeconds(secs) => {
                        let second = now / 1_000;
                        let w = &mut self.breaker.buckets;
                        while w.front().is_some_and(|x| x.0 + u64::from(secs) <= second) {
                            w.pop_front();
                        }
                        if w.back().is_none_or(|x| x.0 != second) {
                            w.push_back((second, 0, 0, 0));
                        }
                        let last = w.back_mut().expect("a bucket");
                        last.1 += 1;
                        last.2 += u64::from(failure);
                        last.3 += u64::from(slow);
                        w.iter()
                            .fold((0, 0, 0), |a, x| (a.0 + x.1, a.1 + x.2, a.2 + x.3))
                    }
                };
                if n >= u64::from(b.minimum_calls) && over(f, sl, n) {
                    self.transition(BreakerState::Open, now);
                }
            }
        }
    }

    // -- budget -------------------------------------------------------------------------------------------------

    fn budget_bucket(&mut self, now: u64) -> &mut (u64, u64, u64) {
        let window = u64::from(self.policy.budget.map_or(1, |b| b.window_seconds));
        let second = now / 1_000;
        let w = &mut self.budget.buckets;
        while w.front().is_some_and(|x| x.0 + window <= second) {
            w.pop_front();
        }
        if w.back().is_none_or(|x| x.0 != second) {
            w.push_back((second, 0, 0));
        }
        w.back_mut().expect("a bucket")
    }

    fn try_retry(&mut self, now: u64) -> bool {
        let Some(b) = self.policy.budget else {
            return true;
        };
        self.budget_bucket(now);
        let (first, retries) = self
            .budget
            .buckets
            .iter()
            .fold((0u64, 0u64), |a, x| (a.0 + x.1, a.1 + x.2));
        let allowed = first * u64::from(b.percent) / 100
            + u64::from(b.min_per_second) * u64::from(b.window_seconds);
        if retries >= allowed {
            return false;
        }
        self.budget_bucket(now).2 += 1;
        true
    }
}
