//! The ARCH 4 visual demo (JAM-671 decision 16): a small service on the chassis, and its own client.
//!
//! ```text
//! cd arch && cargo build -q -p arch-chassis-demo
//! target/debug/arch-chassis-demo --scene N      # N = 1 to 5, or `all`
//! target/debug/arch-chassis-demo serve          # serves on the descriptor's port 8080 until Ctrl+C
//! target/debug/arch-chassis-demo request [--h2] [--addr 127.0.0.1:8080] METHOD PATH [JSON]
//! ```
//!
//! 1. A path parameter, over HTTP/1.1 and HTTP/2 on the same port.
//! 2. Errors as problem details: the module's own problem type, and the chassis's 404 and 405.
//! 3. A request over the body limit gets 413 `chassis-payload-too-large`.
//! 4. Readiness: 503 while the module's `warm-up` check is not ready, then 200.
//! 5. The simulated clock: a day passes in the simulator in milliseconds, and the service's wall time and `Date`
//!    follow it.
//!
//! Scenes 1 to 4 start the service in this process on a real runtime, on `127.0.0.1` with a port the system picks
//! (through `CROSSDOCK_LISTEN`), and send real requests over TCP. Scene 5 runs on crossdb-rt's simulator. A scene
//! exits 0 only when every response is the one the scene expects, so a recording's exit code proves it.
#![forbid(unsafe_code)]

use arch_chassis::problem::{ProblemTable, ProblemType, Raised};
use arch_chassis::telemetry::MetricValue;
use arch_chassis::{
    CheckResult, Ctx, Descriptor, Json, LISTEN_ENV, Options, ServiceModule, Setup, descriptor,
    start,
};
use arch_http::client::{ClientBody, ClientRequest, ClientResponse, H1Client, H2Client};
use arch_json::Value;
use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig, SimConfig, SimRuntime};
use std::net::SocketAddr;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::{Duration, Instant, UNIX_EPOCH};

/// The demo module's own problem type.
pub const ITEM_MISSING: ProblemType = ProblemType {
    code: "demo-item-missing",
    status: 404,
    title: "The item does not exist",
    description: "No item has this id. The demo service has every id except `missing`.",
};
pub const DEMO: ProblemTable = ProblemTable {
    module: "demo",
    types: &[ITEM_MISSING],
};

/// How long the `warm-up` readiness check stays not ready after start.
const WARM_UP: Duration = Duration::from_secs(3);

/// The demo service: items by id, a JSON echo, the clock, and a warm-up readiness check.
struct DemoCatalog;

impl ServiceModule for DemoCatalog {
    fn descriptor(&self) -> Descriptor {
        descriptor!("../demo-service.cxd")
    }

    fn configure(&self, setup: &mut Setup) {
        let lookups = setup.counter("demo-lookups");
        setup.route("GET", "/items/{id}", move |ctx: Ctx| {
            lookups.inc();
            let id = ctx.param("id").unwrap_or_default().to_string();
            async move {
                if id == "missing" {
                    return Err(Raised::new(&ITEM_MISSING, "no item has the id missing"));
                }
                Ok(Json(
                    200,
                    Value::Object(vec![("id".into(), Value::String(id))]),
                ))
            }
        });
        setup.route("POST", "/items", |mut ctx: Ctx| async move {
            ctx.json().await.map(|v| Json(201, v))
        });
        setup.route("GET", "/clock", |ctx: Ctx| async move {
            Json(
                200,
                Value::Object(vec![
                    (
                        "elapsed-seconds".into(),
                        Value::String(ctx.clock.elapsed().as_secs().to_string()),
                    ),
                    (
                        "unix-seconds".into(),
                        Value::String(ctx.clock.unix_secs().to_string()),
                    ),
                ]),
            )
        });
        let clock = setup.clock();
        setup.readiness("warm-up", move || -> CheckResult {
            if clock.elapsed() >= WARM_UP {
                Ok(())
            } else {
                Err(Some("the cache is loading".into()))
            }
        });
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("serve") => serve(),
        Some("request") => request(&args[1..]),
        Some("--scene") => match args.get(1).map(String::as_str) {
            Some("all") => (1..=5).try_for_each(scene),
            Some(n) => match n.parse::<usize>() {
                Ok(n @ 1..=5) => scene(n),
                _ => Err(format!("unknown scene {n}: use 1 to 5 or all")),
            },
            None => Err("--scene needs a number or all".into()),
        },
        _ => Err(USAGE.into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("arch-chassis-demo: {e}");
            ExitCode::FAILURE
        }
    }
}

const USAGE: &str = "usage: arch-chassis-demo --scene <1-5|all> | serve | request [--h2] [--addr <ip:port>] <METHOD> <PATH> [<JSON>]";

fn serve() -> Result<(), String> {
    println!("demo-catalog: serving HTTP/1.1 and HTTP/2 on one port (Ctrl+C drains and stops)");
    arch_chassis::run(DemoCatalog)?;
    println!("demo-catalog: stopped");
    Ok(())
}

fn request(args: &[String]) -> Result<(), String> {
    let mut h2 = false;
    let mut addr: SocketAddr = "127.0.0.1:8080".parse().expect("a valid address");
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--h2" => h2 = true,
            "--addr" => {
                i += 1;
                let v = args.get(i).ok_or("--addr needs an address")?;
                addr = v
                    .parse()
                    .map_err(|_| format!("{v} is not an IP address and port"))?;
            }
            a => rest.push(a.to_string()),
        }
        i += 1;
    }
    let [method, path, body @ ..] = rest.as_slice() else {
        return Err(USAGE.into());
    };
    let req = build(method, path, body.first().map(|b| b.as_bytes().to_vec()));
    let r = RealRuntime::block_on(
        RuntimeConfig {
            cores: 1,
            ..RuntimeConfig::default()
        },
        move |rt| async move { send(&rt, addr, h2, &req).await },
    )
    .map_err(|e| e.to_string())??;
    print_response(&r);
    Ok(())
}

fn build(method: &str, path: &str, json: Option<Vec<u8>>) -> ClientRequest {
    let mut r = ClientRequest::get(path, "demo-catalog");
    r.method = method.to_string();
    if let Some(b) = json {
        r.headers
            .push(("content-type".into(), "application/json".into()));
        r.body = ClientBody::Bytes(b);
    }
    r
}

async fn send<R: Runtime>(
    rt: &R,
    addr: SocketAddr,
    h2: bool,
    req: &ClientRequest,
) -> Result<ClientResponse, String> {
    let r = if h2 {
        H2Client::connect(rt, addr)
            .await
            .map_err(|e| format!("cannot connect to {addr}: {e}"))?
            .send(req)
            .await
    } else {
        H1Client::connect(rt, addr)
            .await
            .map_err(|e| format!("cannot connect to {addr}: {e}"))?
            .send(req)
            .await
    };
    r.map_err(|e| format!("the request failed: {e}"))
}

fn print_request(req: &ClientRequest, h2: bool) {
    let size = match &req.body {
        ClientBody::Bytes(b) if b.len() > 200 => format!("  [{} bytes of content]", b.len()),
        ClientBody::Bytes(b) => format!("  {}", String::from_utf8_lossy(b)),
        _ => String::new(),
    };
    println!(
        "> {} {} ({}){size}",
        req.method,
        req.target,
        if h2 { "HTTP/2" } else { "HTTP/1.1" }
    );
}

fn print_response(r: &ClientResponse) {
    println!(
        "< {} {} {}",
        r.version.as_str(),
        r.status,
        arch_http::reason(r.status)
    );
    for (name, value) in r.headers.iter() {
        println!("< {name}: {}", String::from_utf8_lossy(value));
    }
    if !r.body.is_empty() {
        println!("< {}", String::from_utf8_lossy(&r.body));
    }
}

/// Sends `req`, prints both, and checks the status and, when given, a piece of the content.
async fn exchange<R: Runtime>(
    rt: &R,
    addr: SocketAddr,
    h2: bool,
    req: ClientRequest,
    status: u16,
    contains: &str,
) -> Result<ClientResponse, String> {
    print_request(&req, h2);
    let r = send(rt, addr, h2, &req).await?;
    print_response(&r);
    println!();
    let body = String::from_utf8_lossy(&r.body);
    if r.status != status || !body.contains(contains) {
        return Err(format!(
            "expected {status} with {contains:?}, got {} {body}",
            r.status
        ));
    }
    Ok(r)
}

fn heading(n: usize, title: &str) {
    println!("=== Scene {n}: {title}");
    println!();
}

fn local_options() -> Options {
    Options {
        env: Rc::new(|k| (k == LISTEN_ENV).then(|| "127.0.0.1:0".to_string())),
        ..Options::default()
    }
}

fn scene(n: usize) -> Result<(), String> {
    if n == 5 {
        return clock_scene();
    }
    RealRuntime::block_on(
        RuntimeConfig {
            cores: 1,
            ..RuntimeConfig::default()
        },
        move |rt| async move {
            let svc = start(&rt, DemoCatalog, local_options()).map_err(|e| e.to_string())?;
            let a = svc.addr;
            println!("demo-catalog is listening on {a} (one port for HTTP/1.1 and HTTP/2)");
            println!();
            let get = |p: &str| build("GET", p, None);
            match n {
                1 => {
                    heading(
                        1,
                        "a path parameter, over HTTP/1.1 and HTTP/2 on the same port",
                    );
                    exchange(
                        &rt,
                        a,
                        false,
                        get("/items/caf%C3%A9"),
                        200,
                        "\"id\":\"café\"",
                    )
                    .await?;
                    exchange(
                        &rt,
                        a,
                        true,
                        get("/items/caf%C3%A9"),
                        200,
                        "\"id\":\"café\"",
                    )
                    .await?;
                }
                2 => {
                    heading(2, "errors are problem details (RFC 9457)");
                    exchange(
                        &rt,
                        a,
                        false,
                        get("/items/missing"),
                        404,
                        "\"code\":\"demo-item-missing\"",
                    )
                    .await?;
                    exchange(
                        &rt,
                        a,
                        true,
                        get("/orders/7"),
                        404,
                        "\"code\":\"chassis-not-found\"",
                    )
                    .await?;
                    let r = exchange(
                        &rt,
                        a,
                        false,
                        build("DELETE", "/items/7", None),
                        405,
                        "chassis-method-not-allowed",
                    )
                    .await?;
                    if r.headers.get_str("allow") != Some("GET, HEAD") {
                        return Err("405 without Allow: GET, HEAD".into());
                    }
                }
                3 => {
                    heading(3, "content over the 1 MiB body limit is refused with 413");
                    exchange(
                        &rt,
                        a,
                        false,
                        build("POST", "/items", Some(b"{\"name\":\"bolt\"}".to_vec())),
                        201,
                        "bolt",
                    )
                    .await?;
                    let mut big = b"{\"name\":\"".to_vec();
                    big.resize(2 << 20, b'x');
                    big.extend_from_slice(b"\"}");
                    exchange(
                        &rt,
                        a,
                        false,
                        build("POST", "/items", Some(big.clone())),
                        413,
                        "chassis-payload-too-large",
                    )
                    .await?;
                    exchange(
                        &rt,
                        a,
                        true,
                        build("POST", "/items", Some(big)),
                        413,
                        "chassis-payload-too-large",
                    )
                    .await?;
                }
                4 => {
                    heading(
                        4,
                        "readiness: 503 until the module's warm-up check is ready, then 200",
                    );
                    exchange(&rt, a, false, get("/health/live"), 200, "live").await?;
                    exchange(
                        &rt,
                        a,
                        false,
                        get("/health/ready"),
                        503,
                        "the cache is loading",
                    )
                    .await?;
                    println!(
                        "(waiting {} s of real time for the warm-up check)",
                        WARM_UP.as_secs()
                    );
                    println!();
                    rt.sleep(WARM_UP).await;
                    exchange(
                        &rt,
                        a,
                        false,
                        get("/health/ready"),
                        200,
                        "\"status\":\"ready\"",
                    )
                    .await?;
                }
                _ => unreachable!("scenes are 1 to 5"),
            }
            let metrics: Vec<String> = svc
                .telemetry()
                .into_iter()
                .filter_map(|(name, v)| match v {
                    MetricValue::Counter(0) | MetricValue::Gauge(0) => None,
                    MetricValue::Counter(n) => Some(format!("{name}={n}")),
                    MetricValue::Gauge(n) => Some(format!("{name}={n}")),
                })
                .collect();
            println!("telemetry (non-zero): {}", metrics.join(" "));
            svc.stop().await.map_err(|e| e.to_string())?;
            println!("demo-catalog stopped after draining its connections");
            println!();
            Ok(())
        },
    )
    .map_err(|e| e.to_string())?
}

fn clock_scene() -> Result<(), String> {
    heading(
        5,
        "the simulated clock: a day passes in milliseconds, and the service follows it",
    );
    let real = Instant::now();
    let out = SimRuntime::run(
        SimConfig {
            seed: 5,
            cores: 1,
            ..Default::default()
        },
        |rt| async move {
            let options = Options {
                // 2027-01-15T08:00:00Z, the seeded start time.
                wall_start: UNIX_EPOCH + Duration::from_secs(1_800_000_000),
                ..local_options()
            };
            let svc = start(&rt, DemoCatalog, options).map_err(|e| e.to_string())?;
            println!(
                "demo-catalog is listening on the simulator's network at {}",
                svc.addr
            );
            println!();
            let get = |p: &str| build("GET", p, None);
            let r = exchange(
                &rt,
                svc.addr,
                false,
                get("/clock"),
                200,
                "\"elapsed-seconds\":\"0\"",
            )
            .await?;
            let first = r.headers.get_str("date").unwrap_or("").to_string();
            println!("(the simulator sleeps 24 hours)");
            println!();
            rt.sleep(Duration::from_secs(86_400)).await;
            let r = exchange(
                &rt,
                svc.addr,
                true,
                get("/clock"),
                200,
                "\"elapsed-seconds\":\"86400\"",
            )
            .await?;
            let second = r.headers.get_str("date").unwrap_or("").to_string();
            svc.stop().await.map_err(|e| e.to_string())?;
            Ok::<_, String>((first, second))
        },
    )
    .output
    .map_err(|e| format!("the simulation failed: {e:?}"))??;
    if out
        != (
            "Fri, 15 Jan 2027 08:00:00 GMT".to_string(),
            "Sat, 16 Jan 2027 08:00:00 GMT".to_string(),
        )
    {
        return Err(format!("unexpected Date fields {out:?}"));
    }
    println!(
        "Date went from {} to {} in {} ms of real time",
        out.0,
        out.1,
        real.elapsed().as_millis()
    );
    println!();
    Ok(())
}
