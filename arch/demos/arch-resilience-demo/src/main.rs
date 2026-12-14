//! The ARCH 13 visual demo (JAM-680, decision 12).
//!
//! ```text
//! cd arch && cargo build -q -p arch-resilience-demo
//! target/debug/arch-resilience-demo --scene N      # N = 1 to 5, or `all`
//! ```
//!
//! Scenes 1 to 4 serve the golden sample `Catalog` from the chassis on localhost and call it over rpc/1 (HTTP/2)
//! through `arch_resilience::ResilientChannel`, on the real runtime and the real clock. Their policies are small
//! copies of the catalog's shapes, so each scene takes seconds (`standard` opens after 100 calls and waits 60 s):
//!
//! 1. A dependency that is down opens the breaker; after that, calls fail fast without a request, in under 1 ms.
//! 2. After the open wait, half-open probes reach the healed dependency and close the breaker.
//! 3. Retries never exceed the retry budget: 1,000 failing calls get at most `floor(1000 × 10%) + 10 × 10 = 200`
//!    retries, the budget of `standard`.
//! 4. A slow dependency fills only its own bulkhead; calls to another dependency go on at full speed.
//! 5. The C# twin (`tests/Crossdock.Resilience.Tests`) replays the shared vectors, and MSG 5's retry tests pass on
//!    the shared backoff and jitter (needs `dotnet`).
//!
//! A scene exits 0 only when every check holds, so a recording's exit code proves it.
#![forbid(unsafe_code)]

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::rc::Rc;
use std::time::{Duration, Instant};

use arch_chassis::telemetry::Telemetry;
use arch_chassis::{Descriptor, LISTEN_ENV, Options, ServiceModule, Setup, StoreDecl, descriptor};
use arch_resilience::policy::{Breaker, Budget, Bulkhead, Jitter, Retry, Window};
use arch_resilience::{BreakerState, Metrics, Policy, Reason, ResilientChannel};
use arch_rpc::RpcChannel;
use arch_wire::{CallContext, CallError, Failure, ItemSink, ItemStream, Status};
use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig};
use crossdb_types::num::Decimal;
use crossdb_types::uuid::Uuid;
use sample::{CatalogError, Empty, Kind};
use sample_kernel::{IdempotencyKey, Money};
use sample_wire::{CatalogClient, CatalogServer, CatalogService};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const RESET: &str = "\x1b[0m";

fn title(t: &str) {
    println!("\n{BOLD}== {t}{RESET}");
}

fn note(t: &str) {
    println!("{DIM}{t}{RESET}");
}

fn check(ok: bool, what: &str) -> bool {
    if ok {
        println!("{GREEN}✓ {what}{RESET}");
    } else {
        println!("{RED}✗ {what}{RESET}");
    }
    ok
}

fn repo() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    std::fs::canonicalize(&root).unwrap_or(root)
}

// ---- The served dependency ----

/// What the served catalog does with each `find`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Healthy,
    /// Fails every call with UNAVAILABLE.
    Down,
    /// Answers after this many milliseconds.
    Slow(u64),
}

/// The dependency's switch and how many requests reached it.
#[derive(Clone)]
struct Health {
    mode: Rc<Cell<Mode>>,
    requests: Rc<Cell<u64>>,
}

impl Health {
    fn new(mode: Mode) -> Self {
        Health {
            mode: Rc::new(Cell::new(mode)),
            requests: Rc::new(Cell::new(0)),
        }
    }
}

struct Shop {
    rt: RealRuntime,
    health: Health,
}

fn money(amount: &str) -> Money {
    Money {
        amount: Decimal::parse(amount).expect("a decimal"),
        currency_code: "EUR".into(),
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
        self.health.requests.set(self.health.requests.get() + 1);
        match self.health.mode.get() {
            Mode::Healthy => {}
            Mode::Down => return Err(Failure::new(Status::UNAVAILABLE, "down")),
            Mode::Slow(ms) => self.rt.sleep(Duration::from_millis(ms)).await,
        }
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
        Ok(n)
    }

    async fn ping(&self, _ctx: &CallContext) -> Result<Empty, Failure> {
        Ok(Empty {})
    }
}

struct Module {
    rt: RealRuntime,
    health: Health,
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
            health: self.health.clone(),
        })));
    }
}

type Client = CatalogClient<ResilientChannel<RealRuntime, RpcChannel<RealRuntime>>>;

/// A served catalog and a resilient client to it, named `dependency`.
struct Dependency {
    health: Health,
    client: Rc<Client>,
    running: arch_chassis::Running,
}

impl Dependency {
    async fn start(
        rt: &RealRuntime,
        dependency: &str,
        policy: &Policy,
        mode: Mode,
    ) -> std::io::Result<Self> {
        let health = Health::new(mode);
        let options = Options {
            env: Rc::new(|k| (k == LISTEN_ENV).then(|| "127.0.0.1:0".to_string())),
            ..Options::default()
        };
        let module = Module {
            rt: rt.clone(),
            health: health.clone(),
        };
        let running = arch_chassis::start(rt, module, options).map_err(std::io::Error::other)?;
        let rpc = RpcChannel::connect(rt, running.addr, "demo", arch_rpc::Options::default())
            .await
            .map_err(std::io::Error::other)?;
        let mut telemetry = Telemetry::default();
        let metrics =
            Metrics::register(&mut telemetry, dependency).map_err(std::io::Error::other)?;
        let ch = ResilientChannel::with_seed(rt, rpc, dependency, policy, metrics, 13);
        Ok(Dependency {
            health,
            client: Rc::new(CatalogClient::new(ch)),
            running,
        })
    }

    fn channel(&self) -> &ResilientChannel<RealRuntime, RpcChannel<RealRuntime>> {
        self.client.channel()
    }

    async fn stop(self) -> std::io::Result<()> {
        drop(self.client);
        self.running.stop().await.map_err(std::io::Error::other)
    }
}

async fn find(client: &Client) -> Result<Option<Money>, Failure> {
    client
        .find(&CallContext::new(), "widget".into(), None)
        .await
}

fn block(f: impl AsyncFnOnce(RealRuntime) -> std::io::Result<bool> + Send + 'static) -> bool {
    let config = RuntimeConfig {
        cores: 1,
        ..RuntimeConfig::default()
    };
    match RealRuntime::block_on(config, move |rt| async move { f(rt).await }) {
        Ok(Ok(ok)) => ok,
        Ok(Err(e)) | Err(e) => check(false, &format!("the scene ran: {e}")),
    }
}

// ---- The scenes' policies ----

/// A breaker that opens when half of 10 calls failed, waits 2 s, and closes after 3 good probes; no retries.
const BREAKER: Policy = Policy {
    name: "demo-breaker",
    attempt_timeout_ms: Some(1_000),
    bulkhead: None,
    breaker: Some(Breaker {
        window: Window::Count(10),
        minimum_calls: 10,
        failure_rate: 50,
        slow_call_rate: 100,
        slow_call_duration_ms: 60_000,
        open_wait_ms: 2_000,
        half_open_calls: 3,
    }),
    retry: None,
    budget: None,
};

/// Up to 3 attempts with a short backoff, under `standard`'s budget: 10%, 10 per second, 10 s.
const BUDGETED: Policy = Policy {
    name: "demo-budgeted",
    attempt_timeout_ms: Some(1_000),
    bulkhead: None,
    breaker: None,
    retry: Some(Retry {
        max_attempts: 3,
        initial_backoff_ms: 1,
        max_backoff_ms: 10,
        multiplier_hundredths: 200,
        jitter: Jitter::Full,
    }),
    budget: Some(Budget {
        percent: 10,
        min_per_second: 10,
        window_seconds: 10,
    }),
};

/// A bulkhead of 5 that never queues (`standard`'s `max-wait: 0ms`).
const BULKHEAD: Policy = Policy {
    name: "demo-bulkhead",
    attempt_timeout_ms: Some(5_000),
    bulkhead: Some(Bulkhead {
        max_concurrent: 5,
        max_wait_ms: 0,
    }),
    breaker: None,
    retry: None,
    budget: None,
};

fn rejected(ch: &ResilientChannel<RealRuntime, RpcChannel<RealRuntime>>, reason: Reason) -> u64 {
    let i = Reason::ALL
        .iter()
        .position(|r| *r == reason)
        .expect("a reason");
    ch.counts().rejected[i]
}

fn transitions(ch: &ResilientChannel<RealRuntime, RpcChannel<RealRuntime>>) -> String {
    let t = ch.counts().transitions;
    format!("open {}, half-open {}, closed {}", t[0], t[1], t[2])
}

/// Opens the breaker of `d` with 10 failed calls; true when it is open.
async fn open_breaker(d: &Dependency) -> bool {
    d.health.mode.set(Mode::Down);
    let mut statuses = Vec::new();
    // arch-chatty: allow the demo makes ten separate calls on purpose, to fill the breaker's window
    for _ in 0..10 {
        statuses.push(
            find(&d.client)
                .await
                .map(|_| Status::OK)
                .unwrap_or_else(|f| f.status),
        );
    }
    note(&format!(
        "10 calls to a dependency that is down: {} UNAVAILABLE",
        statuses
            .iter()
            .filter(|s| **s == Status::UNAVAILABLE)
            .count()
    ));
    d.channel().breaker_state() == BreakerState::Open
}

// ---- Scene 1 ----

fn scene1() -> bool {
    title("Scene 1: the breaker opens, then calls fail fast in under 1 ms");
    note("policy: count window 10, minimum 10 calls, failure rate 50%, open wait 2 s");
    block(async |rt| {
        let d = Dependency::start(&rt, "catalog", &BREAKER, Mode::Down).await?;
        let mut ok = check(open_breaker(&d).await, "the breaker is open");
        let before = d.health.requests.get();
        let mut micros = Vec::new();
        let mut all_rejected = true;
        // arch-chatty: allow the demo times 1,000 separate calls on purpose
        for _ in 0..1_000 {
            let started = Instant::now();
            let r = find(&d.client).await;
            micros.push(started.elapsed().as_micros() as u64);
            all_rejected &= matches!(&r, Err(f) if f.status == Status::UNAVAILABLE && f.message.starts_with("breaker-open"));
        }
        micros.sort_unstable();
        let (p50, p99, max) = (micros[499], micros[989], micros[999]);
        note(&format!(
            "1,000 calls while open: p50 {p50} µs, p99 {p99} µs, max {max} µs"
        ));
        ok &= check(
            all_rejected,
            "every call is rejected with UNAVAILABLE (breaker-open)",
        );
        ok &= check(
            d.health.requests.get() == before,
            "no request reached the dependency",
        );
        ok &= check(p99 < 1_000, "99% of the rejections take under 1 ms");
        ok &= check(
            rejected(d.channel(), Reason::BreakerOpen) == 1_000,
            "resilience.rejected{reason=breaker-open} counts 1,000",
        );
        d.stop().await?;
        Ok(ok)
    })
}

// ---- Scene 2 ----

fn scene2() -> bool {
    title("Scene 2: half-open probes close the breaker");
    note("policy: open wait 2 s, then 3 half-open probes");
    block(async |rt| {
        let d = Dependency::start(&rt, "catalog", &BREAKER, Mode::Down).await?;
        let mut ok = check(open_breaker(&d).await, "the breaker is open");
        d.health.mode.set(Mode::Healthy);
        note("the dependency heals; the breaker waits out its 2 s");
        let early = find(&d.client).await;
        ok &= check(
            matches!(&early, Err(f) if f.message.starts_with("breaker-open")),
            "before the wait, a call still fails fast",
        );
        rt.sleep(Duration::from_millis(2_100)).await;
        let before = d.health.requests.get();
        let mut probes = 0;
        // arch-chatty: allow the demo makes three separate probe calls on purpose
        for _ in 0..3 {
            probes += u64::from(find(&d.client).await.is_ok());
        }
        note(&format!(
            "3 probes after the wait: {probes} succeeded; transitions: {}",
            transitions(d.channel())
        ));
        ok &= check(
            probes == 3 && d.health.requests.get() == before + 3,
            "the 3 probes reach the dependency and succeed",
        );
        ok &= check(
            d.channel().breaker_state() == BreakerState::Closed,
            "the breaker is closed again",
        );
        ok &= check(
            d.channel().counts().transitions == [1, 1, 1],
            "it went open, half-open, closed once each",
        );
        ok &= check(find(&d.client).await.is_ok(), "the next call goes through");
        d.stop().await?;
        Ok(ok)
    })
}

// ---- Scene 3 ----

fn scene3() -> bool {
    title("Scene 3: retries never exceed the retry budget");
    note(
        "policy: 3 attempts, backoff 1 ms doubling to 10 ms; budget 10% + 10 per second over 10 s (standard's)",
    );
    block(async |rt| {
        let d = Dependency::start(&rt, "catalog", &BUDGETED, Mode::Down).await?;
        let started = Instant::now();
        let mut failed = 0u64;
        // 1,000 calls, 50 at a time, all failing: without a budget they would make 2,000 retries.
        for _wave in 0..20 {
            let handles: Vec<_> = (0..50)
                .map(|_| {
                    let client = d.client.clone();
                    rt.spawn(async move { find(&client).await.is_err() })
                })
                .collect();
            for h in handles {
                failed += u64::from(h.await.unwrap_or(false));
            }
        }
        let elapsed = started.elapsed();
        let counts = d.channel().counts();
        let limit = 1_000 * 10 / 100 + 10 * 10;
        note(&format!(
            "1,000 calls in {} ms: {} requests reached the dependency, {} of them retries (budget {limit})",
            elapsed.as_millis(),
            d.health.requests.get(),
            counts.retried
        ));
        let mut ok = check(
            failed == 1_000,
            "all 1,000 calls fail (the dependency is down)",
        );
        ok &= check(
            elapsed < Duration::from_secs(10),
            "they all ran inside one 10 s budget window",
        );
        ok &= check(
            counts.retried <= limit,
            "retries ≤ floor(1000 × 10 / 100) + 10 × 10 = 200",
        );
        ok &= check(
            d.health.requests.get() == 1_000 + counts.retried,
            "the dependency saw each first attempt and each allowed retry, nothing more",
        );
        d.stop().await?;
        Ok(ok)
    })
}

// ---- Scene 4 ----

fn scene4() -> bool {
    title("Scene 4: a slow dependency fills only its own bulkhead");
    note("policy: a bulkhead of 5 per dependency, no queue; `slow` answers in 1 s, `fast` at once");
    block(async |rt| {
        let slow = Dependency::start(&rt, "slow", &BULKHEAD, Mode::Slow(1_000)).await?;
        let fast = Dependency::start(&rt, "fast", &BULKHEAD, Mode::Healthy).await?;
        let slow_calls: Vec<_> = (0..10)
            .map(|_| {
                let client = slow.client.clone();
                rt.spawn(async move { find(&client).await.map(|_| ()).map_err(|f| f.message) })
            })
            .collect();
        rt.sleep(Duration::from_millis(100)).await;
        let full = rejected(slow.channel(), Reason::BulkheadFull);
        let started = Instant::now();
        let fast_calls: Vec<_> = (0..5)
            .map(|_| {
                let client = fast.client.clone();
                rt.spawn(async move { find(&client).await.is_ok() })
            })
            .collect();
        let mut fast_ok = 0;
        for h in fast_calls {
            fast_ok += u32::from(h.await.unwrap_or(false));
        }
        let fast_ms = started.elapsed().as_millis();
        let mut slow_ok = 0;
        let mut slow_full = 0;
        for h in slow_calls {
            match h.await {
                Ok(Ok(())) => slow_ok += 1,
                Ok(Err(m)) if m.starts_with("bulkhead-full") => slow_full += 1,
                _ => {}
            }
        }
        note(&format!(
            "slow: {slow_ok} answered after 1 s, {slow_full} rejected at once (bulkhead-full)"
        ));
        note(&format!(
            "fast, while slow's bulkhead was full: {fast_ok} of 5 answered in {fast_ms} ms"
        ));
        let mut ok = check(
            full == 5 && slow_full == 5 && slow_ok == 5,
            "slow's bulkhead admits 5 and rejects the other 5 at once",
        );
        ok &= check(fast_ok == 5, "every call to fast succeeds");
        ok &= check(fast_ms < 500, "fast answers well inside slow's 1 s");
        ok &= check(
            rejected(fast.channel(), Reason::BulkheadFull) == 0,
            "fast's bulkhead rejected nothing",
        );
        slow.stop().await?;
        fast.stop().await?;
        Ok(ok)
    })
}

// ---- Scene 5 ----

fn dotnet_test(args: &[&str]) -> bool {
    let shown = format!("dotnet test {}", args.join(" "));
    note(&format!("$ {shown}"));
    let out = Command::new("dotnet")
        .arg("test")
        .args(args)
        .current_dir(repo())
        .env("DOTNET_NOLOGO", "1")
        .output();
    match out {
        Ok(o) => {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                if line.contains("Passed!") || line.contains("Failed!") || line.contains("[FAIL]") {
                    println!("  {}", line.trim());
                }
            }
            o.status.success()
        }
        Err(e) => {
            println!("  {e}");
            false
        }
    }
}

fn scene5() -> bool {
    title("Scene 5: the C# twin replays the shared vectors, and MSG 5's tests pass");
    note(
        "the vectors: arch/crates/arch-resilience/golden/resilience-vectors/v1, the same files the Rust tests replay",
    );
    let mut ok = check(
        dotnet_test(&["tests/Crossdock.Resilience.Tests"]),
        "Crossdock.Resilience.Tests: every vector, the generator and the backoff",
    );
    ok &= check(
        dotnet_test(&[
            "tests/Crossdock.Messaging.Tests",
            "--filter",
            "FullyQualifiedName~Crossdock.Messaging.Tests.Groups.RetryTests",
        ]),
        "MSG 5's retry tests, on the shared backoff and jitter",
    );
    ok
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let scene = match args.as_slice() {
        [flag, s] if flag == "--scene" => s.clone(),
        _ => {
            eprintln!("usage: arch-resilience-demo --scene <1-5|all>");
            return ExitCode::from(2);
        }
    };
    let scenes: [fn() -> bool; 5] = [scene1, scene2, scene3, scene4, scene5];
    let ok = match scene.as_str() {
        "all" => {
            // Every scene runs, even after one fails.
            let mut ok = true;
            for s in scenes {
                ok &= s();
            }
            ok
        }
        n => match n.parse::<usize>() {
            Ok(i @ 1..=5) => scenes[i - 1](),
            _ => {
                eprintln!("unknown scene {n}");
                return ExitCode::from(2);
            }
        },
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
