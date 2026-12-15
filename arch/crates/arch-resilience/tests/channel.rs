//! [`ResilientChannel`] around a real `arch-rpc` channel to a chassis-served module, on the simulated runtime
//! (ARCH 13, JAM-680): retries on UNAVAILABLE, the server's retry pushback, the attempt timeout, the breaker's
//! rejections without a request, a client stream sent again on a retry, a caller's mistake that is never retried,
//! and the tagged counters. The pipeline's every rule is pinned by the shared vectors (`tests/vectors.rs`); these
//! tests pin what the channel does with the pipeline's lines.
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use arch_chassis::telemetry::{MetricValue, Telemetry};
use arch_chassis::{Descriptor, LISTEN_ENV, Options, ServiceModule, Setup, StoreDecl, descriptor};
use arch_resilience::policy::{Breaker, Jitter, Retry, Window};
use arch_resilience::{BreakerState, Metrics, Policy, Pushback, ResilientChannel};
use arch_rpc::RpcChannel;
use arch_wire::{CallContext, CallError, Failure, ItemSink, ItemStream, Status};
use arch_wire_compile::{CatalogClient, CatalogServer, CatalogService};
use contract_kernel::{IdempotencyKey, Money};
use contract_sample::{CatalogError, Empty, Kind};
use crossdb_rt::{Runtime, SimConfig, SimRuntime};
use crossdb_types::num::Decimal;
use crossdb_types::uuid::Uuid;

/// What the server does with the next call to `find` or `upload`.
#[derive(Clone, Copy)]
enum Next {
    Fail(Status, Option<Pushback>),
    /// Answers after this many milliseconds.
    Slow(u64),
}

/// The server's script and what it saw: the time of each call in milliseconds, and each upload's item count.
#[derive(Default)]
struct Script {
    next: VecDeque<Next>,
    arrivals: Vec<u64>,
    uploads: Vec<i64>,
}

struct Shop {
    rt: SimRuntime,
    script: Rc<RefCell<Script>>,
}

fn money(amount: &str) -> Money {
    Money {
        amount: Decimal::parse(amount).unwrap(),
        currency_code: "EUR".into(),
    }
}

impl Shop {
    /// Records the call and plays the script's next step; an empty script answers at once.
    async fn play(&self) -> Result<(), Failure> {
        let next = {
            let mut s = self.script.borrow_mut();
            s.arrivals.push(self.rt.now().as_millis() as u64);
            s.next.pop_front()
        };
        match next {
            Some(Next::Fail(status, pushback)) => {
                let mut f = Failure::new(status, "scripted");
                if let Some(p) = pushback {
                    f = f.with_pushback(p);
                }
                Err(f)
            }
            Some(Next::Slow(ms)) => {
                self.rt.sleep(Duration::from_millis(ms)).await;
                Ok(())
            }
            None => Ok(()),
        }
    }
}

impl CatalogServer for Shop {
    async fn get(&self, _ctx: &CallContext, _id: Uuid) -> Result<Money, CallError<CatalogError>> {
        Ok(money("1"))
    }

    async fn find(
        &self,
        _ctx: &CallContext,
        _name: String,
        _limit: Option<i32>,
    ) -> Result<Option<Money>, Failure> {
        self.play().await?;
        Ok(Some(money("2")))
    }

    async fn names(&self, _ctx: &CallContext) -> Result<Vec<String>, CallError<Kind>> {
        Ok(Vec::new())
    }

    async fn count(&self, _ctx: &CallContext, tags: Vec<String>) -> Result<i64, Failure> {
        Ok(tags.len() as i64)
    }

    async fn put(
        &self,
        _ctx: &CallContext,
        _key: IdempotencyKey,
        money: Money,
    ) -> Result<Money, CallError<CatalogError>> {
        Ok(money)
    }

    async fn watch(
        &self,
        _ctx: &CallContext,
        _name: String,
        _items: &mut ItemSink<'_, Money>,
    ) -> Result<(), Failure> {
        Ok(())
    }

    async fn follow(
        &self,
        _ctx: &CallContext,
        _name: String,
        _items: &mut ItemSink<'_, Money>,
    ) -> Result<(), CallError<CatalogError>> {
        Ok(())
    }

    async fn upload(
        &self,
        _ctx: &CallContext,
        mut items: ItemStream<'_, Money>,
    ) -> Result<i64, Failure> {
        let mut n = 0;
        while let Some(m) = items.next().await {
            m?;
            n += 1;
        }
        self.script.borrow_mut().uploads.push(n);
        self.play().await?;
        Ok(n)
    }

    async fn ping(&self, _ctx: &CallContext) -> Result<Empty, Failure> {
        Ok(Empty {})
    }
}

struct Module {
    rt: SimRuntime,
    script: Rc<RefCell<Script>>,
}

impl ServiceModule for Module {
    fn descriptor(&self) -> Descriptor {
        descriptor!("data/catalog.cxd")
    }

    fn stores(&self) -> Vec<StoreDecl> {
        vec![StoreDecl::relational("catalog")]
    }

    fn configure(&self, setup: &mut Setup) {
        setup.rpc(Rc::new(CatalogService(Shop {
            rt: self.rt.clone(),
            script: self.script.clone(),
        })));
    }
}

const RETRY: Retry = Retry {
    max_attempts: 3,
    initial_backoff_ms: 100,
    max_backoff_ms: 1_000,
    multiplier_hundredths: 200,
    jitter: Jitter::Full,
};

/// Retries and an attempt timeout; no breaker, bulkhead or budget.
const RETRIES: Policy = Policy {
    name: "retries",
    attempt_timeout_ms: Some(500),
    bulkhead: None,
    breaker: None,
    retry: Some(RETRY),
    budget: None,
};

/// A breaker that opens after two failures in two calls, for 10 s; no retries.
const BREAKER: Policy = Policy {
    name: "breaker",
    attempt_timeout_ms: None,
    bulkhead: None,
    breaker: Some(Breaker {
        window: Window::Count(2),
        minimum_calls: 2,
        failure_rate: 50,
        slow_call_rate: 100,
        slow_call_duration_ms: 60_000,
        open_wait_ms: 10_000,
        half_open_calls: 1,
    }),
    retry: None,
    budget: None,
};

/// Runs `f` with a module served on the simulated runtime and a resilient client to it.
fn with_client<F, Fut>(policy: Policy, f: F)
where
    F: FnOnce(
            SimRuntime,
            Rc<RefCell<Script>>,
            CatalogClient<ResilientChannel<SimRuntime, RpcChannel<SimRuntime>>>,
            Telemetry,
        ) -> Fut
        + 'static,
    Fut: Future<Output = ()> + 'static,
{
    SimRuntime::run(
        SimConfig {
            seed: 5,
            cores: 1,
            ..Default::default()
        },
        move |rt| async move {
            let script = Rc::new(RefCell::new(Script::default()));
            let options = Options {
                env: Rc::new(|k| (k == LISTEN_ENV).then(|| "127.0.0.1:0".to_string())),
                ..Options::default()
            };
            let module = Module {
                rt: rt.clone(),
                script: script.clone(),
            };
            let running = arch_chassis::start(&rt, module, options).unwrap();
            let rpc = RpcChannel::connect(&rt, running.addr, "test", arch_rpc::Options::default())
                .await
                .unwrap();
            let mut telemetry = Telemetry::default();
            let metrics = Metrics::register(&mut telemetry, "catalog").unwrap();
            let ch = ResilientChannel::with_seed(&rt, rpc, "catalog", &policy, metrics, 7);
            f(rt, script, CatalogClient::new(ch), telemetry).await;
            running.stop().await.unwrap();
        },
    )
    .output
    .unwrap();
}

fn script(s: &Rc<RefCell<Script>>, steps: &[Next]) {
    s.borrow_mut().next.extend(steps.iter().copied());
}

fn counter(t: &Telemetry, key: &str) -> u64 {
    match t.snapshot().get(key) {
        Some(MetricValue::Counter(n)) => *n,
        other => panic!("{key}: {other:?}"),
    }
}

const UNAVAILABLE: Next = Next::Fail(Status::UNAVAILABLE, None);

#[test]
fn unavailable_is_retried_with_backoff_until_it_succeeds() {
    with_client(RETRIES, |_rt, s, client, t| async move {
        script(&s, &[UNAVAILABLE, UNAVAILABLE]);
        let got = client
            .find(&CallContext::new(), "a".into(), None)
            .await
            .unwrap();
        assert_eq!(got, Some(money("2")));
        let arrivals = s.borrow().arrivals.clone();
        assert_eq!(arrivals.len(), 3, "{arrivals:?}");
        // Full jitter: each wait is at most the backoff, 100 ms and then 200 ms.
        assert!(arrivals[1] - arrivals[0] <= 100, "{arrivals:?}");
        assert!(arrivals[2] - arrivals[1] <= 200, "{arrivals:?}");
        assert_eq!(counter(&t, "resilience.calls{dependency=catalog}"), 1);
        assert_eq!(counter(&t, "resilience.retried{dependency=catalog}"), 2);
    });
}

#[test]
fn attempts_run_out_and_the_last_status_is_returned() {
    with_client(RETRIES, |_rt, s, client, _t| async move {
        script(&s, &[UNAVAILABLE, UNAVAILABLE, UNAVAILABLE]);
        let f = client
            .find(&CallContext::new(), "a".into(), None)
            .await
            .unwrap_err();
        assert_eq!(f.status, Status::UNAVAILABLE);
        assert_eq!(s.borrow().arrivals.len(), 3);
    });
}

#[test]
fn other_statuses_are_not_retried() {
    with_client(RETRIES, |_rt, s, client, _t| async move {
        for status in [
            Status::RESOURCE_EXHAUSTED,
            Status::NOT_FOUND,
            Status::INTERNAL,
        ] {
            s.borrow_mut().arrivals.clear();
            script(&s, &[Next::Fail(status, None)]);
            let f = client
                .find(&CallContext::new(), "a".into(), None)
                .await
                .unwrap_err();
            assert_eq!(f.status, status);
            assert_eq!(s.borrow().arrivals.len(), 1);
        }
    });
}

#[test]
fn the_servers_pushback_sets_the_wait_or_stops_retries() {
    with_client(RETRIES, |_rt, s, client, _t| async move {
        script(
            &s,
            &[Next::Fail(Status::UNAVAILABLE, Some(Pushback::Wait(750)))],
        );
        client
            .find(&CallContext::new(), "a".into(), None)
            .await
            .unwrap();
        let arrivals = s.borrow().arrivals.clone();
        assert_eq!(arrivals.len(), 2, "{arrivals:?}");
        assert_eq!(arrivals[1] - arrivals[0], 750, "{arrivals:?}");

        s.borrow_mut().arrivals.clear();
        script(
            &s,
            &[Next::Fail(Status::UNAVAILABLE, Some(Pushback::NoRetry))],
        );
        let f = client
            .find(&CallContext::new(), "a".into(), None)
            .await
            .unwrap_err();
        assert_eq!(f.status, Status::UNAVAILABLE);
        assert_eq!(s.borrow().arrivals.len(), 1);
    });
}

#[test]
fn the_attempt_timeout_ends_a_slow_attempt_and_the_overall_deadline_wins() {
    with_client(RETRIES, |rt, s, client, _t| async move {
        // DEADLINE_EXCEEDED from the attempt timeout is not retried (only UNAVAILABLE is).
        script(&s, &[Next::Slow(2_000)]);
        let t0 = rt.now();
        let f = client
            .find(&CallContext::new(), "a".into(), None)
            .await
            .unwrap_err();
        assert_eq!(f.status, Status::DEADLINE_EXCEEDED);
        // The pipeline counts whole milliseconds from the runtime's clock, floored, so the timeout ends within a
        // millisecond of 500 ms.
        let took = rt.now() - t0;
        assert!(
            took > Duration::from_millis(499) && took <= Duration::from_millis(500),
            "{took:?}"
        );

        // A call whose deadline is near is not retried past it.
        s.borrow_mut().arrivals.clear();
        script(
            &s,
            &[Next::Fail(Status::UNAVAILABLE, Some(Pushback::Wait(900)))],
        );
        let ctx = CallContext::new().with_deadline(rt.now() + Duration::from_millis(400));
        let f = client.find(&ctx, "a".into(), None).await.unwrap_err();
        assert_eq!(f.status, Status::UNAVAILABLE);
        assert_eq!(s.borrow().arrivals.len(), 1);
    });
}

#[test]
fn an_open_breaker_rejects_without_a_request_and_closes_after_a_good_probe() {
    with_client(BREAKER, |rt, s, client, t| async move {
        let ch = client.channel();
        script(&s, &[UNAVAILABLE, UNAVAILABLE]);
        for _ in 0..2 {
            let f = client
                .find(&CallContext::new(), "a".into(), None)
                .await
                .unwrap_err();
            assert_eq!(f.status, Status::UNAVAILABLE);
        }
        assert_eq!(ch.breaker_state(), BreakerState::Open);
        let f = client
            .find(&CallContext::new(), "a".into(), None)
            .await
            .unwrap_err();
        assert_eq!(f.status, Status::UNAVAILABLE);
        assert!(f.message.starts_with("breaker-open"), "{}", f.message);
        assert_eq!(
            s.borrow().arrivals.len(),
            2,
            "the rejected call sent nothing"
        );
        assert_eq!(
            counter(
                &t,
                "resilience.rejected{dependency=catalog,reason=breaker-open}"
            ),
            1
        );

        // Once `open-wait` has passed, the next attempt moves it to half-open (no timer runs while it is open)
        // and is its probe.
        rt.sleep(Duration::from_millis(10_000)).await;
        assert_eq!(ch.breaker_state(), BreakerState::Open);
        client
            .find(&CallContext::new(), "a".into(), None)
            .await
            .unwrap();
        assert_eq!(ch.breaker_state(), BreakerState::Closed);
        assert_eq!(
            counter(
                &t,
                "resilience.breaker.transitions{dependency=catalog,to=open}"
            ),
            1
        );
        for to in ["half-open", "closed"] {
            assert_eq!(
                counter(
                    &t,
                    &format!("resilience.breaker.transitions{{dependency=catalog,to={to}}}")
                ),
                1
            );
        }
    });
}

#[test]
fn a_client_stream_is_sent_again_on_a_retry() {
    with_client(RETRIES, |_rt, s, client, _t| async move {
        script(&s, &[UNAVAILABLE]);
        let ctx = CallContext::new();
        let mut up = client.upload(&ctx).await.unwrap();
        for a in ["1", "2", "3"] {
            up.items().send(money(a)).await.unwrap();
        }
        assert_eq!(up.finish().await.unwrap(), 3);
        assert_eq!(s.borrow().uploads, [3, 3]);
    });
}
