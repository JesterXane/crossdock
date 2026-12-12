//! The chassis end to end on crossdb-rt's simulator (the `shutdown` readiness check is unit-tested in lib.rs): the startup checks, routing, problem details, health,
//! the clock, telemetry and shutdown, over HTTP/1.1 and HTTP/2.
#![forbid(unsafe_code)]

use arch_chassis::problem::{self, ProblemTable, ProblemType, Raised};
use arch_chassis::telemetry::MetricValue;
use arch_chassis::wire::{ProblemDetails, Readiness};
use arch_chassis::{
    CheckResult, Ctx, Descriptor, Json, LISTEN_ENV, Options, Running, ServiceModule, Setup,
    StoreDecl, check_descriptor, descriptor, start,
};
use arch_http::client::{ClientBody, ClientRequest, ClientResponse, H1Client, H2Client};
use arch_json::Value;
use crossdb_rt::{Runtime, SimConfig, SimRuntime};
use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};

const ITEM_MISSING: ProblemType = ProblemType {
    code: "catalog-item-missing",
    status: 404,
    title: "The item does not exist",
    description: "No item has this id.",
};
const CATALOG: ProblemTable = ProblemTable {
    module: "catalog",
    types: &[ITEM_MISSING],
};

/// A small module: an item lookup with a path parameter, a JSON echo, a readiness check the test flips, and a
/// route that reads the clock.
struct Catalog {
    descriptor: Descriptor,
    stores: Vec<StoreDecl>,
    warm: Rc<Cell<bool>>,
    extra: fn(&mut Setup),
}

impl Catalog {
    fn new() -> Catalog {
        Catalog {
            descriptor: descriptor!("data/catalog.cxd"),
            stores: vec![StoreDecl::relational("catalog")],
            warm: Rc::new(Cell::new(true)),
            extra: |_| {},
        }
    }
}

impl ServiceModule for Catalog {
    fn descriptor(&self) -> Descriptor {
        self.descriptor
    }

    fn stores(&self) -> Vec<StoreDecl> {
        self.stores.clone()
    }

    fn configure(&self, setup: &mut Setup) {
        let lookups = setup.counter("catalog-lookups");
        setup.route("GET", "/items/{id}", move |ctx: Ctx| {
            lookups.inc();
            let id = ctx.param("id").unwrap_or("").to_string();
            async move {
                if id == "missing" {
                    return Err(Raised::new(&ITEM_MISSING, format!("no item {id}")));
                }
                Ok(Json(
                    200,
                    Value::Object(vec![("id".into(), Value::String(id))]),
                ))
            }
        });
        setup.route("GET", "/boom", |_ctx: Ctx| async move {
            if true {
                panic!("the demo handler fails");
            }
            Json(200, Value::Null)
        });
        setup.route("POST", "/items", |mut ctx: Ctx| async move {
            ctx.json().await.map(|v| Json(201, v))
        });
        setup.route("GET", "/time", |ctx: Ctx| async move {
            ctx.clock.sleep(Duration::from_secs(90)).await;
            Json(
                200,
                Value::Object(vec![
                    (
                        "elapsed".into(),
                        Value::String(ctx.clock.elapsed().as_secs().to_string()),
                    ),
                    (
                        "unix".into(),
                        Value::String(ctx.clock.unix_secs().to_string()),
                    ),
                ]),
            )
        });
        let warm = Rc::clone(&self.warm);
        setup.readiness("warm-up", move || -> CheckResult {
            if warm.get() {
                Ok(())
            } else {
                Err(Some("cache is loading".into()))
            }
        });
        (self.extra)(setup);
    }
}

const START: u64 = 1_800_000_000;

fn options(listen: Option<&str>) -> Options {
    let listen = listen.map(str::to_string);
    Options {
        wall_start: UNIX_EPOCH + Duration::from_secs(START),
        env: Rc::new(move |k| (k == LISTEN_ENV).then(|| listen.clone()).flatten()),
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
            seed: 11,
            cores: 1,
            ..Default::default()
        },
        f,
    )
    .output
    .unwrap()
}

fn running(rt: &SimRuntime, module: Catalog) -> Running {
    start(rt, module, options(Some("127.0.0.1:0"))).unwrap()
}

fn problem_of(r: &ClientResponse) -> ProblemDetails {
    assert_eq!(
        r.headers.get_str("content-type"),
        Some("application/problem+json")
    );
    ProblemDetails::parse(&r.body).unwrap()
}

fn post_json(target: &str, content_type: &str, body: &[u8]) -> ClientRequest {
    let mut r = ClientRequest::get(target, "test");
    r.method = "POST".into();
    r.headers.push(("content-type".into(), content_type.into()));
    r.body = ClientBody::Bytes(body.to_vec());
    r
}

#[test]
fn descriptor_decides_the_listen_address() {
    let m = Catalog::new();
    assert_eq!(
        check_descriptor(&m, &|_| None).unwrap(),
        "0.0.0.0:8080".parse().unwrap()
    );
    let env = |k: &str| (k == LISTEN_ENV).then(|| "127.0.0.1:9000".to_string());
    assert_eq!(
        check_descriptor(&m, &env).unwrap(),
        "127.0.0.1:9000".parse().unwrap()
    );
    let bad = |k: &str| (k == LISTEN_ENV).then(|| "localhost".to_string());
    let e = check_descriptor(&m, &bad).unwrap_err();
    assert!(
        e.0[0].contains("CROSSDOCK_LISTEN=\"localhost\" is not an IP address"),
        "{e}"
    );

    let mut two = Catalog::new();
    two.descriptor = descriptor!("data/two-ports.cxd");
    let e = check_descriptor(&two, &|_| None).unwrap_err();
    assert!(e.0[0].contains("declares 2 tcp ports"), "{e}");
    assert!(check_descriptor(&two, &env).is_ok());

    let mut none = Catalog::new();
    none.descriptor = descriptor!("data/no-port.cxd");
    let e = check_descriptor(&none, &|_| None).unwrap_err();
    assert!(e.0[0].contains("declares no tcp port"), "{e}");
}

#[test]
fn stores_in_code_must_equal_the_descriptor() {
    let mut m = Catalog::new();
    m.stores = vec![StoreDecl::relational("catalog"), StoreDecl::log("audit")];
    let e = check_descriptor(&m, &|_| None).unwrap_err();
    assert_eq!(
        e.0,
        ["the code uses store 'log: audit', which data/catalog.cxd does not declare under stores:"]
    );
    m.stores = vec![];
    let e = check_descriptor(&m, &|_| None).unwrap_err();
    assert_eq!(
        e.0,
        ["data/catalog.cxd declares store 'relational: catalog', which the code does not use"]
    );
}

#[test]
fn only_services_start() {
    let mut m = Catalog::new();
    m.descriptor = descriptor!("data/library.cxd");
    m.stores = vec![];
    let e = check_descriptor(&m, &|_| None).unwrap_err();
    assert!(e.0[0].contains("kind is library, not service"), "{e}");
    m.descriptor = Descriptor {
        path: "inline.cxd",
        text: "format: 3\nkind: wat\n",
    };
    let e = check_descriptor(&m, &|_| None).unwrap_err();
    assert!(e.0[0].starts_with("inline.cxd:"), "{e}");
}

#[test]
fn configuration_errors_refuse_to_start() {
    sim(|rt| async move {
        let mut m = Catalog::new();
        m.extra = |s| {
            s.route("GET", "/health/extra", |_c: Ctx| async {
                Json(200, Value::Null)
            });
            s.route("get", "/x", |_c: Ctx| async { Json(200, Value::Null) });
            s.route("GET", "/items/{id}", |_c: Ctx| async {
                Json(200, Value::Null)
            });
            s.readiness("startup", || Ok(()));
            s.readiness("Bad Name", || Ok(()));
        };
        let e = start(&rt, m, options(Some("127.0.0.1:0"))).err().unwrap();
        let text = e.to_string();
        for want in [
            "/health/ is reserved for the chassis",
            "the method must be uppercase letters",
            "route GET /items/{id} is registered twice",
            "the readiness check startup is the chassis's own",
            "\"Bad Name\" is not a readiness check name",
        ] {
            assert!(text.contains(want), "missing {want:?} in {text}");
        }
    });
}

#[test]
fn routes_params_and_problems_over_h1() {
    sim(|rt| async move {
        let svc = running(&rt, Catalog::new());
        let mut c = H1Client::connect(&rt, svc.addr).await.unwrap();
        let r = c
            .send(&ClientRequest::get("/items/caf%C3%A9", "test"))
            .await
            .unwrap();
        assert_eq!(
            (r.status, r.body.as_slice()),
            (200, "{\"id\":\"café\"}".as_bytes())
        );
        assert_eq!(r.headers.get_str("content-type"), Some("application/json"));

        let r = c
            .send(&ClientRequest::get("/items/missing", "test"))
            .await
            .unwrap();
        assert_eq!(r.status, 404);
        let p = problem_of(&r);
        assert_eq!(
            (p.code.as_str(), p.detail.as_deref()),
            ("catalog-item-missing", Some("no item missing"))
        );

        let r = c
            .send(&ClientRequest::get("/nothing", "test"))
            .await
            .unwrap();
        assert_eq!(
            (r.status, problem_of(&r).code.as_str()),
            (404, "chassis-not-found")
        );

        let mut del = ClientRequest::get("/items/1", "test");
        del.method = "DELETE".into();
        let r = c.send(&del).await.unwrap();
        assert_eq!(
            (r.status, problem_of(&r).code.as_str()),
            (405, "chassis-method-not-allowed")
        );
        assert_eq!(r.headers.get_str("allow"), Some("GET, HEAD"));

        let mut head = ClientRequest::get("/items/1", "test");
        head.method = "HEAD".into();
        let r = c.send(&head).await.unwrap();
        assert_eq!((r.status, r.body.len()), (200, 0));
        assert_eq!(r.headers.get_str("content-length"), Some("10"));

        let r = c
            .send(&ClientRequest::get("/items/%FF", "test"))
            .await
            .unwrap();
        assert_eq!(
            (r.status, problem_of(&r).code.as_str()),
            (400, "chassis-bad-request")
        );
        drop(c);

        let t = svc.telemetry();
        // The GET route answered the café, missing and HEAD requests; 405 and 400 never reach it.
        assert_eq!(t["catalog-lookups"], MetricValue::Counter(3));
        assert_eq!(t["http-requests"], MetricValue::Counter(6));
        assert_eq!(t["http-responses-2xx"], MetricValue::Counter(2));
        assert_eq!(t["http-responses-4xx"], MetricValue::Counter(4));
        assert_eq!(t["http-in-flight"], MetricValue::Gauge(0));
        svc.stop().await.unwrap();
    });
}

#[test]
fn json_content_over_h2() {
    sim(|rt| async move {
        let svc = running(&rt, Catalog::new());
        let mut c = H2Client::connect(&rt, svc.addr).await.unwrap();
        let r = c
            .send(&post_json(
                "/items",
                "application/json; charset=utf-8",
                b"{ \"a\" : [1, true] }",
            ))
            .await
            .unwrap();
        assert_eq!(
            (r.status, r.body.as_slice()),
            (201, &b"{\"a\":[1,true]}"[..])
        );

        let r = c
            .send(&post_json("/items", "text/plain", b"{}"))
            .await
            .unwrap();
        assert_eq!(
            (r.status, problem_of(&r).code.as_str()),
            (415, "chassis-unsupported-media-type")
        );

        let r = c
            .send(&post_json(
                "/items",
                "application/json",
                b"{\"a\":1,\"a\":2}",
            ))
            .await
            .unwrap();
        let p = problem_of(&r);
        assert_eq!((r.status, p.code.as_str()), (400, "chassis-invalid-json"));
        assert_eq!(p.detail.as_deref(), Some("duplicate member name at byte 7"));

        let big = vec![b' '; (1 << 20) + 1];
        let r = c
            .send(&post_json("/items", "application/json", &big))
            .await
            .unwrap();
        assert_eq!(
            (r.status, problem_of(&r).code.as_str()),
            (413, "chassis-payload-too-large")
        );
        svc.stop().await.unwrap();
    });
}

#[test]
fn readiness_follows_checks_and_shutdown() {
    sim(|rt| async move {
        let m = Catalog::new();
        let warm = Rc::clone(&m.warm);
        warm.set(false);
        let svc = running(&rt, m);
        let mut c = H1Client::connect(&rt, svc.addr).await.unwrap();

        let r = c
            .send(&ClientRequest::get("/health/live", "test"))
            .await
            .unwrap();
        assert_eq!(
            (r.status, r.body.as_slice()),
            (200, &b"{\"status\":\"live\"}"[..])
        );

        let r = c
            .send(&ClientRequest::get("/health/ready", "test"))
            .await
            .unwrap();
        assert_eq!(r.status, 503);
        let ready = Readiness::parse(&r.body).unwrap();
        let names: Vec<_> = ready
            .checks
            .iter()
            .map(|c| (c.name.as_str(), c.ready))
            .collect();
        assert_eq!(
            names,
            [("startup", true), ("shutdown", true), ("warm-up", false)]
        );
        assert_eq!(ready.checks[2].detail.as_deref(), Some("cache is loading"));

        warm.set(true);
        let r = c
            .send(&ClientRequest::get("/health/ready", "test"))
            .await
            .unwrap();
        assert_eq!(r.status, 200);

        let mut post = ClientRequest::get("/health/ready", "test");
        post.method = "POST".into();
        let r = c.send(&post).await.unwrap();
        assert_eq!(
            (r.status, r.headers.get_str("allow")),
            (405, Some("GET, HEAD"))
        );

        let r = c
            .send(&ClientRequest::get("/service/descriptor", "test"))
            .await
            .unwrap();
        assert_eq!(r.body, include_bytes!("data/catalog.cxd"));

        // While draining, an in-flight request still completes and readiness reports shutdown.
        let mut slow = H1Client::connect(&rt, svc.addr).await.unwrap();
        let pending = rt.spawn(async move {
            slow.send(&ClientRequest::get("/time", "test"))
                .await
                .unwrap()
        });
        rt.sleep(Duration::from_secs(1)).await;
        svc.shutdown.trigger();
        // Idle connections are closed when the drain starts (wiki ARCH-Chassis-HTTP-Format, "Shutdown").
        assert!(
            c.send(&ClientRequest::get("/health/ready", "test"))
                .await
                .is_err()
        );
        let r = pending.await.unwrap();
        assert_eq!(r.status, 200);
        svc.wait().await.unwrap();
    });
}

#[test]
fn the_clock_is_simulated() {
    sim(|rt| async move {
        let svc = running(&rt, Catalog::new());
        let mut c = H2Client::connect(&rt, svc.addr).await.unwrap();
        let before = rt.now();
        let r = c.send(&ClientRequest::get("/time", "test")).await.unwrap();
        assert!(rt.now() - before >= Duration::from_secs(90));
        let v = arch_json::parse(&r.body, &arch_json::Limits::default()).unwrap();
        let Value::Object(fields) = v else {
            panic!("not an object")
        };
        assert_eq!(fields[0].1, Value::String("90".into()));
        assert_eq!(fields[1].1, Value::String((START + 90).to_string()));
        assert_eq!(
            r.headers.get_str("date"),
            Some("Fri, 15 Jan 2027 08:01:30 GMT")
        );
        svc.stop().await.unwrap();
    });
}

#[test]
fn protocol_errors_are_problem_details() {
    sim(|rt| async move {
        let svc = running(&rt, Catalog::new());
        let mut c = H1Client::connect(&rt, svc.addr).await.unwrap();
        c.send_raw(b"GET /items/1 HTTP/2.0\r\nhost: x\r\n\r\n")
            .await
            .unwrap();
        let r = c.receive().await.unwrap();
        assert_eq!(
            (r.status, problem_of(&r).code.as_str()),
            (505, "chassis-version-not-supported")
        );
        // Refused before routing, and still counted.
        assert_eq!(svc.telemetry()["http-requests"], MetricValue::Counter(1));
        assert_eq!(
            svc.telemetry()["http-responses-5xx"],
            MetricValue::Counter(1)
        );
        svc.stop().await.unwrap();
    });
}

#[test]
fn a_panicking_handler_gets_500_and_the_service_carries_on() {
    sim(|rt| async move {
        let svc = running(&rt, Catalog::new());
        let mut c = H1Client::connect(&rt, svc.addr).await.unwrap();
        let r = c.send(&ClientRequest::get("/boom", "test")).await.unwrap();
        let p = problem_of(&r);
        assert_eq!((r.status, p.code.as_str()), (500, "chassis-internal"));
        assert_eq!(
            p.detail.as_deref(),
            Some("the handler of GET /boom panicked")
        );
        // The same connection serves the next request.
        let r = c
            .send(&ClientRequest::get("/items/1", "test"))
            .await
            .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(svc.telemetry()["http-in-flight"], MetricValue::Gauge(0));
        svc.stop().await.unwrap();
    });
}

#[test]
fn chassis_problem_table_is_valid() {
    problem::CHASSIS.check().unwrap();
    CATALOG.check().unwrap();
}
