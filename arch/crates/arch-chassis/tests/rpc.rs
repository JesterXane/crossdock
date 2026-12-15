//! RPC on the chassis (JAM-674, decisions 42, 43, 45 and 46): a module serves a generated dispatch with
//! `Setup::rpc` beside its routes, on one port. Binary calls work over HTTP/2, the JSON debug mode renders problem
//! details with the `rpc-` types, HTTP-level refusals use the chassis's types, RPC requests have no total content
//! limit, and a path served twice or shadowed by a route refuses to start.
#![forbid(unsafe_code)]

use arch_chassis::problem::{self, RPC};
use arch_chassis::wire::ProblemDetails;
use arch_chassis::{
    Ctx, Descriptor, Json, LISTEN_ENV, Options, ServiceModule, Setup, StoreDecl, descriptor, start,
};
use arch_http::client::{ClientBody, ClientRequest, ClientResponse, H1Client, H2Client};
use arch_json::Value;
use arch_rpc::{GRPC_CXW, JSON, RpcChannel};
use arch_wire::{CallContext, CallError, Failure, ItemSink, ItemStream, Status};
use arch_wire_compile::{CatalogClient, CatalogServer, CatalogService};
use contract_kernel::{IdempotencyKey, Money};
use contract_sample::{CatalogError, Empty, Kind};
use crossdb_rt::{SimConfig, SimRuntime};
use crossdb_types::num::Decimal;
use crossdb_types::uuid::Uuid;
use std::future::Future;
use std::rc::Rc;

const MISSING: &str = "00000000-0000-0000-0000-000000000001";

fn money(amount: &str) -> Money {
    Money {
        amount: Decimal::parse(amount).unwrap(),
        currency_code: "EUR".into(),
    }
}

struct Shop;

impl CatalogServer for Shop {
    async fn get(&self, _ctx: &CallContext, id: Uuid) -> Result<Money, CallError<CatalogError>> {
        if id == Uuid::parse(MISSING).unwrap() {
            return Err(CallError::Contract(CatalogError {
                reason: "no such item".into(),
            }));
        }
        Ok(money("1"))
    }

    async fn find(
        &self,
        _ctx: &CallContext,
        name: String,
        _limit: Option<i32>,
    ) -> Result<Option<Money>, Failure> {
        match name.as_str() {
            "gone" => Err(Failure::new(Status::NOT_FOUND, "no list gone")),
            "odd" => Err(Failure::new(Status(42), "an odd code")),
            "busy" => Err(Failure::new(Status::UNAVAILABLE, "busy")
                .with_pushback(arch_wire::RetryPushback::Wait(250))),
            "stop" => Err(Failure::new(Status::UNAVAILABLE, "stop")
                .with_pushback(arch_wire::RetryPushback::NoRetry)),
            _ => Ok(None),
        }
    }

    async fn names(&self, _ctx: &CallContext) -> Result<Vec<String>, CallError<Kind>> {
        Ok(vec!["a".into()])
    }

    async fn count(&self, _ctx: &CallContext, tags: Vec<String>) -> Result<i64, Failure> {
        Ok(tags.iter().map(|t| t.len() as i64).sum())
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
        items: &mut ItemSink<'_, Money>,
    ) -> Result<(), Failure> {
        items.send(money("1")).await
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
    extra: fn(&mut Setup),
}

impl ServiceModule for Module {
    fn descriptor(&self) -> Descriptor {
        descriptor!("data/catalog.cxd")
    }

    fn stores(&self) -> Vec<StoreDecl> {
        vec![StoreDecl::relational("catalog")]
    }

    fn configure(&self, setup: &mut Setup) {
        setup.rpc(Rc::new(CatalogService(Shop)));
        setup.route("GET", "/items", |_c: Ctx| async { Json(200, Value::Null) });
        (self.extra)(setup);
    }
}

fn options() -> Options {
    Options {
        env: Rc::new(|k| (k == LISTEN_ENV).then(|| "127.0.0.1:0".to_string())),
        ..Options::default()
    }
}

fn sim<T: 'static, F, Fut>(f: F) -> T
where
    F: FnOnce(SimRuntime) -> Fut,
    Fut: Future<Output = T> + 'static,
{
    SimRuntime::run(
        SimConfig {
            seed: 3,
            cores: 1,
            ..Default::default()
        },
        f,
    )
    .output
    .unwrap()
}

fn post(target: &str, content_type: &str, body: &[u8]) -> ClientRequest {
    let mut r = ClientRequest::get(target, "test");
    r.method = "POST".into();
    r.headers.push(("content-type".into(), content_type.into()));
    r.body = ClientBody::Bytes(body.to_vec());
    r
}

fn problem_of(r: &ClientResponse) -> (ProblemDetails, Value) {
    assert_eq!(
        r.headers.get_str("content-type"),
        Some("application/problem+json")
    );
    let v = arch_json::parse(&r.body, &arch_json::Limits::default()).unwrap();
    (ProblemDetails::parse(&r.body).unwrap(), v)
}

#[test]
fn calls_and_routes_share_the_port() {
    sim(|rt| async move {
        let running = start(&rt, Module { extra: |_| {} }, options()).unwrap();
        let ch = RpcChannel::connect(&rt, running.addr, "test", arch_rpc::Options::default())
            .await
            .unwrap();
        let client = CatalogClient::new(ch);
        let ctx = CallContext::new();
        assert_eq!(client.ping(&ctx).await.unwrap(), Empty {});
        assert_eq!(client.names(&ctx).await.unwrap(), vec!["a".to_string()]);
        let mut up = client.upload(&ctx).await.unwrap();
        up.items().send(money("2")).await.unwrap();
        assert_eq!(up.finish().await.unwrap(), 1);
        // An RPC request has no total content limit (decision 43): 3 MiB in messages of under 4 MiB, while the
        // module's routes keep their 1 MiB.
        let tags: Vec<String> = (0..3).map(|_| "x".repeat(1 << 20)).collect();
        assert_eq!(client.count(&ctx, tags).await.unwrap(), 3 << 20);
        // A failure's retry pushback reaches the client (rpc/1 revision 1.2, ARCH 13); a failure without one has
        // none.
        let f = client.find(&ctx, "busy".into(), None).await.unwrap_err();
        assert_eq!(
            (f.status, f.pushback),
            (
                Status::UNAVAILABLE,
                Some(arch_wire::RetryPushback::Wait(250))
            )
        );
        let f = client.find(&ctx, "stop".into(), None).await.unwrap_err();
        assert_eq!(f.pushback, Some(arch_wire::RetryPushback::NoRetry));
        let f = client.find(&ctx, "gone".into(), None).await.unwrap_err();
        assert_eq!((f.status, f.pushback), (Status::NOT_FOUND, None));
        // The module's route, and a path that is neither.
        let mut h1 = H1Client::connect(&rt, running.addr).await.unwrap();
        let r = h1
            .send(&ClientRequest::get("/items", "test"))
            .await
            .unwrap();
        assert_eq!(r.status, 200);
        let r = h1
            .send(&post("/items", "application/json", &vec![b' '; 2 << 20]))
            .await
            .unwrap();
        assert_eq!(r.status, 413);
        // Every call and request was counted.
        let t = running.telemetry();
        assert!(matches!(
            t.get("http-requests"),
            Some(arch_chassis::telemetry::MetricValue::Counter(n)) if *n >= 6
        ));
        running.stop().await.unwrap();
    });
}

#[test]
fn the_json_debug_mode_answers_with_rpc_problem_types() {
    sim(|rt| async move {
        let running = start(&rt, Module { extra: |_| {} }, options()).unwrap();
        let mut h1 = H1Client::connect(&rt, running.addr).await.unwrap();
        let r = h1
            .send(&post(
                "/sample.Catalog/get",
                JSON,
                format!("{{\"id\":\"{MISSING}\"}}").as_bytes(),
            ))
            .await
            .unwrap();
        assert_eq!(r.status, 422);
        let (p, v) = problem_of(&r);
        assert_eq!(p.code, "rpc-contract-error");
        assert_eq!(p.title, "Contract error");
        assert_eq!(
            v.get("error").unwrap().to_text(),
            "{\"reason\":\"no such item\"}"
        );
        assert_eq!(
            String::from_utf8(r.body).unwrap(),
            "{\"type\":\"https://github.com/JesterXane/crossdock/wiki/Problem-Types#rpc-contract-error\",\"title\":\"Contract error\",\"status\":422,\"code\":\"rpc-contract-error\",\"error\":{\"reason\":\"no such item\"}}"
        );

        for (body, status, code, detail) in [
            (
                &b"{\"name\":\"gone\"}"[..],
                404,
                "rpc-not-found",
                "no list gone",
            ),
            (
                &b"{\"name\":\"odd\"}"[..],
                500,
                "rpc-unknown",
                "status 42: an odd code",
            ),
        ] {
            let r = h1
                .send(&post("/sample.Catalog/find", JSON, body))
                .await
                .unwrap();
            assert_eq!(r.status, status);
            let (p, _) = problem_of(&r);
            assert_eq!((p.code.as_str(), p.detail.as_deref()), (code, Some(detail)));
        }
        let r = h1
            .send(&post("/sample.Catalog/find", JSON, b"{\"nope\":1}"))
            .await
            .unwrap();
        assert_eq!(r.status, 400);
        assert_eq!(problem_of(&r).0.code, "rpc-invalid-argument");
        running.stop().await.unwrap();
    });
}

#[test]
fn refusals_use_the_chassis_problem_types() {
    sim(|rt| async move {
        let running = start(&rt, Module { extra: |_| {} }, options()).unwrap();
        let mut h1 = H1Client::connect(&rt, running.addr).await.unwrap();
        let r = h1
            .send(&ClientRequest::get("/sample.Catalog/ping", "test"))
            .await
            .unwrap();
        assert_eq!(r.status, 405);
        assert_eq!(r.headers.get_str("allow"), Some("POST"));
        assert_eq!(problem_of(&r).0.code, "chassis-method-not-allowed");
        let r = h1
            .send(&post("/sample.Catalog/watch", JSON, b"{\"name\":\"x\"}"))
            .await
            .unwrap();
        assert_eq!(problem_of(&r).0.code, "chassis-unsupported-media-type");
        let r = h1
            .send(&post("/sample.Catalog/ping", GRPC_CXW, &[0, 0, 0, 0, 0]))
            .await
            .unwrap();
        assert_eq!(r.status, 505);
        assert_eq!(problem_of(&r).0.code, "chassis-version-not-supported");
        let mut h2 = H2Client::connect(&rt, running.addr).await.unwrap();
        let r = h2
            .send(&post("/sample.Catalog/ping", "text/plain", b""))
            .await
            .unwrap();
        assert_eq!(r.status, 415);
        assert_eq!(problem_of(&r).0.code, "chassis-unsupported-media-type");
        // A gRPC call to a path no service serves: Trailers-Only UNIMPLEMENTED, not the module's 404.
        let r = h2
            .send(&post("/other.Svc/m", GRPC_CXW, &[0, 0, 0, 0, 0]))
            .await
            .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.headers.get_str("grpc-status"), Some("12"));
        running.stop().await.unwrap();
    });
}

#[test]
fn rpc_configuration_errors_refuse_to_start() {
    sim(|rt| async move {
        let m = Module {
            extra: |s| {
                s.rpc(Rc::new(CatalogService(Shop)));
                s.route("POST", "/sample.Catalog/{method}", |_c: Ctx| async {
                    Json(200, Value::Null)
                });
            },
        };
        let text = start(&rt, m, options()).err().unwrap().to_string();
        for want in [
            "is served twice",
            "route POST /sample.Catalog/{method} matches the RPC method /sample.Catalog/",
        ] {
            assert!(text.contains(want), "missing {want:?} in {text}");
        }
    });
}

#[test]
fn the_rpc_problem_types_are_on_the_page() {
    RPC.check().unwrap();
    let page = problem::problem_types_page(&[(&problem::CHASSIS).into(), (&RPC).into()]);
    for code in ["rpc-contract-error", "rpc-deadline-exceeded", "rpc-unknown"] {
        assert!(page.contains(&format!("\n### {code}\n")), "{code}");
    }
}
