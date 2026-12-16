//! `arch-chassis`: the service chassis (ARCH 4, JAM-671). Everything a Rust service would otherwise wire itself
//! lives here once, so a module holds only its domain:
//!
//! - HTTP/1.1 and HTTP/2 on one port, through `arch-http` on crossdb-rt (decisions 4, 5 and 9);
//! - routes from `(method, template, handler)` (decision 10), with 404 and 405 answered for the module;
//! - errors as problem details ([`problem`], decision 14), with JSON from `arch-json` (decision 11);
//! - `/health/live`, `/health/ready` with the module's readiness checks (decision 12) and `/service/descriptor`;
//! - the module's `service.cxd`, parsed at startup: the stores it declares must equal the stores the code names, and
//!   its single `tcp` port is where the service listens unless `CROSSDOCK_LISTEN` says otherwise (decisions 15, 23);
//! - one clock ([`clock`], decisions 6 and 13);
//! - a telemetry registration point ([`telemetry`], decision 7);
//! - graceful shutdown on SIGTERM, SIGINT or Ctrl+C (decision 20).
//!
//! The wire format is on the wiki page ARCH-Chassis-HTTP-Format (format `chassis-http/1`, [`wire`]).
//!
//! A service is a type that implements [`ServiceModule`]; [`run`] serves it until the process is asked to stop, and
//! [`start`] starts it on a runtime the caller owns (tests, the simulator, the demo). Opening the declared stores
//! through the ORM is ARCH 4b (JAM-1065).
#![forbid(unsafe_code)]

pub mod clock;
pub mod problem;
mod router;
/// The telemetry registration point, in its own crate since ARCH 11 (JAM-678 decision 53).
pub use arch_telemetry as telemetry;
pub mod wire;

use arch_catalog_model::{PortProtocol, Role, StoreKind};
use arch_http::{BodyError, Handler, LocalBoxFuture, Request, Response, ServerConfig, Shutdown};
use arch_json::Value;
use clock::{Clock, RuntimeClock};
use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig};
use problem::{Problem, Raised};
use router::Segment;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};
use telemetry::{Counter, Gauge, Telemetry};
use wire::{CheckState, Readiness};

pub use arch_http::{Headers, Limits, Version};

/// The environment variable that overrides the listen address (decision 23).
pub const LISTEN_ENV: &str = "CROSSDOCK_LISTEN";

/// A module's `service.cxd`, built into the binary with [`descriptor!`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Descriptor {
    /// The path given to [`descriptor!`], for error messages.
    pub path: &'static str,
    pub text: &'static str,
}

/// Builds a [`Descriptor`] from a path relative to the calling source file, like `include_str!`.
#[macro_export]
macro_rules! descriptor {
    ($path:literal) => {
        $crate::Descriptor {
            path: $path,
            text: include_str!($path),
        }
    };
}

/// A store the code uses, as the descriptor's `stores:` names it (wiki ARCH-Service-Descriptor-Format).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct StoreDecl {
    pub kind: StoreKind,
    pub name: &'static str,
}

impl StoreDecl {
    pub const fn relational(name: &'static str) -> StoreDecl {
        StoreDecl {
            kind: StoreKind::Relational,
            name,
        }
    }
    pub const fn log(name: &'static str) -> StoreDecl {
        StoreDecl {
            kind: StoreKind::Log,
            name,
        }
    }
    pub const fn files(name: &'static str) -> StoreDecl {
        StoreDecl {
            kind: StoreKind::Files,
            name,
        }
    }
}

/// A service built on the chassis.
pub trait ServiceModule: 'static {
    /// The module's `service.cxd` (decision 15).
    fn descriptor(&self) -> Descriptor;

    /// The stores the code uses. They must equal the descriptor's `stores:`, or the service refuses to start.
    fn stores(&self) -> Vec<StoreDecl> {
        Vec::new()
    }

    /// Registers the module's routes, readiness checks and metrics.
    fn configure(&self, setup: &mut Setup);
}

/// What a readiness check reports: ready, or not ready with an optional reason.
pub type CheckResult = Result<(), Option<String>>;

/// What [`ServiceModule::configure`] registers into.
pub struct Setup {
    routes: Vec<Route>,
    rpc: Vec<Rc<dyn arch_wire::Service>>,
    checks: Vec<(String, Rc<dyn Fn() -> CheckResult>)>,
    telemetry: Telemetry,
    clock: Rc<dyn Clock>,
    errors: Vec<String>,
}

/// A request as a chassis handler sees it.
pub struct Ctx {
    pub request: Request,
    params: Vec<(String, String)>,
    pub clock: Rc<dyn Clock>,
}

impl Ctx {
    /// The decoded value of a path parameter, such as `id` in `/items/{id}`.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// The whole request content, within the body limit (1 MiB by default).
    pub async fn body_bytes(&mut self) -> Result<Vec<u8>, Raised> {
        self.request
            .body
            .bytes(Limits::default().body_bytes)
            .await
            .map_err(body_problem)
    }

    /// The request content as JSON. The `Content-Type` must be `application/json` (415 otherwise), and the content
    /// valid under `arch-json`'s strict parser (400 `chassis-invalid-json` otherwise).
    pub async fn json(&mut self) -> Result<Value, Raised> {
        let ct = self.request.headers.get_str("content-type").unwrap_or("");
        let media = ct.split(';').next().unwrap_or("").trim();
        if !media.eq_ignore_ascii_case(wire::JSON) {
            return Err(Raised::new(
                &problem::UNSUPPORTED_MEDIA_TYPE,
                format!("expected application/json, got {ct:?}"),
            ));
        }
        let bytes = self.body_bytes().await?;
        arch_json::parse(&bytes, &arch_json::Limits::default())
            .map_err(|e| Raised::new(&problem::INVALID_JSON, e.to_string()))
    }
}

fn body_problem(e: BodyError) -> Raised {
    match e {
        BodyError::TooLarge { .. } => Raised::new(&problem::PAYLOAD_TOO_LARGE, e.to_string()),
        _ => Raised::new(&problem::BAD_REQUEST, e.to_string()),
    }
}

/// What a handler may return.
pub trait IntoResponse {
    fn into_response(self) -> Response;
}

impl IntoResponse for Response {
    fn into_response(self) -> Response {
        self
    }
}

impl<T: IntoResponse, E: Problem> IntoResponse for Result<T, E> {
    fn into_response(self) -> Response {
        match self {
            Ok(t) => t.into_response(),
            Err(e) => problem::response(&e),
        }
    }
}

/// A JSON response with a canonical body.
pub struct Json(pub u16, pub Value);

impl IntoResponse for Json {
    fn into_response(self) -> Response {
        Response::with_body(self.0, wire::JSON, self.1.to_text())
    }
}

type RouteHandler = Rc<dyn Fn(Ctx) -> LocalBoxFuture<'static, Response>>;

struct Route {
    method: String,
    template: String,
    segments: Vec<Segment>,
    handler: RouteHandler,
}

impl Setup {
    /// Registers a route. `template` is a path such as `/items/{id}`; paths under `/health/` and `/service/` belong
    /// to the chassis.
    pub fn route<F, Fut, T>(&mut self, method: &str, template: &str, handler: F)
    where
        F: Fn(Ctx) -> Fut + 'static,
        Fut: Future<Output = T> + 'static,
        T: IntoResponse,
    {
        let segments = match router::parse_template(template) {
            Ok(s) => s,
            Err(e) => {
                self.errors.push(e);
                return;
            }
        };
        if !method.bytes().all(|b| b.is_ascii_uppercase()) || method.is_empty() {
            self.errors.push(format!(
                "route {method} {template}: the method must be uppercase letters"
            ));
        }
        if let Some(Segment::Lit(first)) = segments.first()
            && (first == "health" || first == "service")
        {
            self.errors.push(format!(
                "route {method} {template}: /{first}/ is reserved for the chassis"
            ));
        }
        if self
            .routes
            .iter()
            .any(|r| r.method == method && r.segments == segments)
        {
            self.errors
                .push(format!("route {method} {template} is registered twice"));
        }
        let handler = Rc::new(handler);
        self.routes.push(Route {
            method: method.into(),
            template: template.into(),
            segments,
            handler: Rc::new(move |ctx| {
                let fut = handler(ctx);
                Box::pin(async move { fut.await.into_response() })
            }),
        });
    }

    /// Serves an RPC service: a generated `<Service>Service` dispatch (wiki ARCH-RPC-Format; JAM-674 decision 42).
    /// Its calls are answered on the service's port, in the binary mode over HTTP/2 and in the JSON debug mode on both
    /// versions, before the module's routes are matched. A path served twice, or one a route also matches, refuses
    /// to start.
    pub fn rpc(&mut self, service: Rc<dyn arch_wire::Service>) {
        self.rpc.push(service);
    }

    /// Registers a readiness check (decision 12). `startup` and `shutdown` are the chassis's own.
    pub fn readiness(&mut self, name: &str, check: impl Fn() -> CheckResult + 'static) {
        if !wire::valid_name(name) {
            self.errors.push(format!("{name:?} is not a readiness check name: use 1 to 64 lowercase letters, digits and '-'"));
        } else if self.checks.iter().any(|(n, _)| n == name) {
            self.errors
                .push(format!("the readiness check {name} is registered twice"));
        }
        self.checks.push((name.into(), Rc::new(check)));
    }

    pub fn counter(&mut self, name: &str) -> Counter {
        self.telemetry.counter(name).unwrap_or_else(|e| {
            self.errors.push(e);
            Counter::default()
        })
    }

    /// A counter with tags (ARCH 13, decision 28): `name{key=value,...}` in the snapshot.
    pub fn counter_with(&mut self, name: &str, tags: &[(&str, &str)]) -> Counter {
        self.telemetry.counter_with(name, tags).unwrap_or_else(|e| {
            self.errors.push(e);
            Counter::default()
        })
    }

    pub fn gauge(&mut self, name: &str) -> Gauge {
        self.telemetry.gauge(name).unwrap_or_else(|e| {
            self.errors.push(e);
            Gauge::default()
        })
    }

    /// A gauge with tags (JAM-678 decision 44): `name{key=value,...}` in the snapshot.
    pub fn gauge_with(&mut self, name: &str, tags: &[(&str, &str)]) -> Gauge {
        self.telemetry.gauge_with(name, tags).unwrap_or_else(|e| {
            self.errors.push(e);
            Gauge::default()
        })
    }

    /// The service's clock, for handlers that need time.
    pub fn clock(&self) -> Rc<dyn Clock> {
        Rc::clone(&self.clock)
    }
}

/// Why a service refused to start. Each message names what to fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartError(pub Vec<String>);

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the service refused to start:")?;
        for e in &self.0 {
            write!(f, "\n  - {e}")?;
        }
        Ok(())
    }
}

impl std::error::Error for StartError {}

/// The startup checks that need no runtime: the descriptor parses, its stores equal the code's, and the listen
/// address is decided (decisions 15 and 23). `env` reads an environment variable.
pub fn check_descriptor(
    module: &dyn ServiceModule,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<SocketAddr, StartError> {
    let d = module.descriptor();
    let desc = arch_descriptor::parse(d.text.as_bytes())
        .map_err(|e| StartError(vec![format!("{}:{e}", d.path)]))?;
    let mut errors = Vec::new();
    let declared: BTreeSet<(StoreKind, String)> = match &desc.role {
        Role::Service(s) => s.stores.iter().map(|s| (s.kind, s.name.clone())).collect(),
        _ => BTreeSet::new(),
    };
    if !matches!(desc.role, Role::Service(_)) {
        errors.push(format!("{}: kind is {}, not service", d.path, desc.kind()));
    }
    let code: BTreeSet<(StoreKind, String)> = module
        .stores()
        .iter()
        .map(|s| (s.kind, s.name.to_string()))
        .collect();
    for (k, n) in code.difference(&declared) {
        errors.push(format!(
            "the code uses store '{}: {n}', which {} does not declare under stores:",
            k.as_str(),
            d.path
        ));
    }
    for (k, n) in declared.difference(&code) {
        errors.push(format!(
            "{} declares store '{}: {n}', which the code does not use",
            d.path,
            k.as_str()
        ));
    }
    let addr = match env(LISTEN_ENV) {
        Some(v) => match v.parse::<SocketAddr>() {
            Ok(a) => Some(a),
            Err(_) => {
                errors.push(format!(
                    "{LISTEN_ENV}={v:?} is not an IP address and port such as 127.0.0.1:8080"
                ));
                None
            }
        },
        None => {
            let tcp: Vec<u16> = desc.run.as_ref().map_or(Vec::new(), |r| {
                r.ports
                    .iter()
                    .filter(|(p, _)| *p == PortProtocol::Tcp)
                    .map(|(_, n)| *n)
                    .collect()
            });
            match tcp.as_slice() {
                [port] => Some(SocketAddr::from(([0, 0, 0, 0], *port))),
                [] => {
                    errors.push(format!(
                        "{} declares no tcp port under run: ports, and {LISTEN_ENV} is not set",
                        d.path
                    ));
                    None
                }
                _ => {
                    errors.push(format!(
                        "{} declares {} tcp ports under run: ports; the chassis serves one, so set {LISTEN_ENV}",
                        d.path,
                        tcp.len()
                    ));
                    None
                }
            }
        }
    };
    match addr {
        Some(a) if errors.is_empty() => Ok(a),
        _ => Err(StartError(errors)),
    }
}

/// Options for [`start`].
#[derive(Clone)]
pub struct Options {
    pub limits: Limits,
    /// How long shutdown waits for connections (decision 20: 30 s).
    pub drain: Duration,
    /// The clock's wall time at start: `SystemTime::now()` for real services, a seeded time under the simulator.
    pub wall_start: SystemTime,
    /// Reads an environment variable (`std::env::var` for real services).
    pub env: EnvFn,
}

/// Reads an environment variable.
pub type EnvFn = Rc<dyn Fn(&str) -> Option<String>>;

impl Default for Options {
    fn default() -> Options {
        Options {
            limits: Limits::default(),
            drain: Duration::from_secs(30),
            wall_start: SystemTime::now(),
            env: Rc::new(|k| std::env::var(k).ok()),
        }
    }
}

struct Health {
    listening: std::cell::Cell<bool>,
    checks: Vec<(String, Rc<dyn Fn() -> CheckResult>)>,
}

impl Health {
    fn readiness(&self, stopping: bool) -> Readiness {
        let mut checks = vec![
            CheckState {
                name: "startup".into(),
                ready: self.listening.get(),
                detail: (!self.listening.get()).then(|| "the service is starting".to_string()),
            },
            CheckState {
                name: "shutdown".into(),
                ready: !stopping,
                detail: stopping.then(|| "the service is stopping".to_string()),
            },
        ];
        for (name, check) in &self.checks {
            let r = check();
            checks.push(CheckState {
                name: name.clone(),
                ready: r.is_ok(),
                detail: r.err().flatten(),
            });
        }
        Readiness { checks }
    }
}

/// A running service.
pub struct Running {
    pub addr: SocketAddr,
    pub shutdown: Shutdown,
    telemetry: Rc<RefCell<Telemetry>>,
    done: crossdb_rt::JoinHandle<std::io::Result<()>>,
}

impl Running {
    /// Every metric's current value.
    pub fn telemetry(&self) -> BTreeMap<String, telemetry::MetricValue> {
        self.telemetry.borrow().snapshot()
    }

    /// Asks the service to stop and waits until it has drained (decision 20).
    pub async fn stop(self) -> std::io::Result<()> {
        self.shutdown.trigger();
        self.wait().await
    }

    /// Waits until the service has stopped.
    pub async fn wait(self) -> std::io::Result<()> {
        match self.done.await {
            Ok(r) => r,
            Err(_) => Err(std::io::Error::other("the server task was aborted")),
        }
    }
}

/// Starts `module` on `rt` (decisions 15, 20, 23): runs the startup checks, listens, and serves on this core until
/// [`Running::stop`] or the returned [`Shutdown`] is triggered.
pub fn start<R: Runtime, M: ServiceModule>(
    rt: &R,
    module: M,
    options: Options,
) -> Result<Running, StartError> {
    let addr = check_descriptor(&module, &*options.env)?;
    let clock: Rc<dyn Clock> = Rc::new(RuntimeClock::new(rt.clone(), options.wall_start));
    let mut setup = Setup {
        routes: Vec::new(),
        rpc: Vec::new(),
        checks: Vec::new(),
        telemetry: Telemetry::default(),
        clock: Rc::clone(&clock),
        errors: Vec::new(),
    };
    let requests = setup.counter("http-requests");
    let by_class: Vec<Counter> = (1..=5)
        .map(|c| setup.counter(&format!("http-responses-{c}xx")))
        .collect();
    let in_flight = setup.gauge("http-in-flight");
    module.configure(&mut setup);
    for (n, _) in &setup.checks {
        if n == "startup" || n == "shutdown" {
            setup
                .errors
                .push(format!("the readiness check {n} is the chassis's own"));
        }
    }
    let mut rpc = arch_rpc::RpcServer::new(
        rt.clone(),
        arch_rpc::Options::default(),
        Rc::new(problem::rpc_response),
    );
    for service in std::mem::take(&mut setup.rpc) {
        if let Err(e) = rpc.add(service) {
            setup.errors.push(e);
        }
    }
    for m in rpc.methods() {
        let segs = router::path_segments(m.path).unwrap_or_default();
        for r in &setup.routes {
            if router::matches(&r.segments, &segs).is_some() {
                setup.errors.push(format!(
                    "route {} {} matches the RPC method {}, which is answered first",
                    r.method, r.template, m.path
                ));
            }
        }
    }
    if !setup.errors.is_empty() {
        return Err(StartError(setup.errors));
    }
    let rpc = Rc::new(rpc);
    let listener = rt
        .listen(addr)
        .map_err(|e| StartError(vec![format!("cannot listen on {addr}: {e}")]))?;
    let addr = rt
        .listener_addr(&listener)
        .map_err(|e| StartError(vec![format!("cannot read the listen address: {e}")]))?;
    let shutdown = Shutdown::new();
    let health = Rc::new(Health {
        listening: std::cell::Cell::new(true),
        checks: setup.checks,
    });
    let descriptor_text = module.descriptor().text;
    let routes = Rc::new(setup.routes);
    // Requests the protocol layer refuses before routing (wiki ARCH-Chassis-HTTP-Format, "Protocol errors") are
    // counted too.
    let errors: arch_http::ErrorRenderer = {
        let requests = requests.clone();
        let by_class = by_class.clone();
        Rc::new(move |e| {
            let resp = problem::response(&problem::protocol_problem(e));
            requests.inc();
            count_class(&by_class, resp.status);
            resp
        })
    };
    let handler: Handler = {
        let shutdown = shutdown.clone();
        let clock = Rc::clone(&clock);
        let rpc = Rc::clone(&rpc);
        Rc::new(move |req: Request| {
            requests.inc();
            in_flight.add(1);
            if rpc.claims(&req.path, &req.headers) {
                let call = rpc.handle(req);
                let by_class = by_class.clone();
                let in_flight = in_flight.clone();
                return Box::pin(async move {
                    let resp = call.await;
                    in_flight.add(-1);
                    count_class(&by_class, resp.status);
                    resp
                });
            }
            let routes = Rc::clone(&routes);
            let health = Rc::clone(&health);
            let shutdown = shutdown.clone();
            let clock = Rc::clone(&clock);
            let by_class = by_class.clone();
            let in_flight = in_flight.clone();
            Box::pin(async move {
                let resp = dispatch(req, &routes, &health, &shutdown, descriptor_text, clock).await;
                in_flight.add(-1);
                count_class(&by_class, resp.status);
                resp
            })
        })
    };
    let wall: Rc<dyn Fn() -> u64> = {
        let clock = Rc::clone(&clock);
        Rc::new(move || clock.unix_secs())
    };
    let mut config = ServerConfig::new(handler, wall);
    config.limits = options.limits.clone();
    config.drain = options.drain;
    config.errors = errors;
    // RPC calls have no total content limit: the framing limits each message (decision 43).
    config.body_limit = {
        let body_bytes = options.limits.body_bytes;
        Some(Rc::new(move |_: &str, path: &str, headers: &Headers| {
            if rpc.claims(path, headers) {
                None
            } else {
                Some(body_bytes)
            }
        }))
    };
    let done = {
        let rt2 = rt.clone();
        let s = shutdown.clone();
        rt.spawn(async move { arch_http::server::serve(rt2, &listener, config, s).await })
    };
    Ok(Running {
        addr,
        shutdown,
        telemetry: Rc::new(RefCell::new(setup.telemetry)),
        done,
    })
}

/// Counts a response in `http-responses-1xx` to `-5xx`.
fn count_class(by_class: &[Counter], status: u16) {
    if let Some(c) = by_class.get(usize::from(status / 100).wrapping_sub(1)) {
        c.inc();
    }
}

async fn dispatch(
    req: Request,
    routes: &[Route],
    health: &Health,
    shutdown: &Shutdown,
    descriptor: &'static str,
    clock: Rc<dyn Clock>,
) -> Response {
    let segs = match router::path_segments(&req.path) {
        Some(s) => s,
        None if req.path == "*" => {
            return problem::response(&Raised::new(&problem::NOT_FOUND, "no route for *"));
        }
        None => {
            return problem::response(&Raised::new(
                &problem::BAD_REQUEST,
                "the path is not valid percent-encoded UTF-8",
            ));
        }
    };
    let method = req.method.as_str();
    let get_like = method == "GET" || method == "HEAD";
    // The chassis's own endpoints.
    let builtin: Option<fn(&Health, bool, &'static str) -> Response> =
        match segs.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["health", "live"] => {
                Some(|_, _, _| Response::with_body(200, wire::JSON, wire::liveness()))
            }
            ["health", "ready"] => Some(|h, stopping, _| {
                let r = h.readiness(stopping);
                Response::with_body(r.status_code(), wire::JSON, r.to_text())
            }),
            ["service", "descriptor"] => {
                Some(|_, _, d| Response::with_body(200, "text/plain; charset=utf-8", d))
            }
            _ => None,
        };
    if let Some(f) = builtin {
        if get_like {
            return f(health, shutdown.is_stopping(), descriptor);
        }
        return not_allowed(&req.path, &["GET".to_string()]);
    }
    let mut allowed = Vec::new();
    let mut found = None;
    for r in routes {
        if let Some(params) = router::matches(&r.segments, &segs) {
            if r.method == method {
                found = Some((r, params));
                break;
            }
            allowed.push(r.method.clone());
        }
    }
    if found.is_none() && method == "HEAD" {
        // HEAD is answered by the GET route (RFC 9110 §9.3.2); the server sends no content.
        found = routes.iter().find_map(|r| {
            (r.method == "GET")
                .then(|| router::matches(&r.segments, &segs).map(|p| (r, p)))
                .flatten()
        });
    }
    match found {
        Some((r, params)) => {
            let fut = (r.handler)(Ctx {
                request: req,
                params,
                clock,
            });
            match CatchPanic(fut).await {
                Some(resp) => resp,
                None => problem::response(&Raised::new(
                    &problem::INTERNAL,
                    format!("the handler of {} {} panicked", r.method, r.template),
                )),
            }
        }
        None if allowed.is_empty() => problem::response(&Raised::new(
            &problem::NOT_FOUND,
            format!("no route for {}", req.path),
        )),
        None => not_allowed(&req.path, &allowed),
    }
}

/// Polls a handler's future and turns a panic into `None`, so the client gets 500 `chassis-internal` and the
/// connection and the service carry on. The handler's state is dropped with the panic; nothing else is shared with it
/// mutably, which is why asserting unwind safety is sound here.
struct CatchPanic(LocalBoxFuture<'static, Response>);

impl Future for CatchPanic {
    type Output = Option<Response>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Response>> {
        let fut = &mut self.0;
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
            Ok(std::task::Poll::Ready(r)) => std::task::Poll::Ready(Some(r)),
            Ok(std::task::Poll::Pending) => std::task::Poll::Pending,
            Err(_) => std::task::Poll::Ready(None),
        }
    }
}

fn not_allowed(path: &str, methods: &[String]) -> Response {
    let mut set: BTreeSet<&str> = methods.iter().map(String::as_str).collect();
    if set.contains("GET") {
        set.insert("HEAD");
    }
    let allow = set.into_iter().collect::<Vec<_>>().join(", ");
    let mut r = problem::response(&Raised::new(
        &problem::METHOD_NOT_ALLOWED,
        format!("{path} allows {allow}"),
    ));
    r.headers.set("allow", allow);
    r
}

/// Serves `module` on a real runtime until SIGTERM, SIGINT or Ctrl+C, then drains and returns (decision 20). The
/// runtime has one core: connections are served on the core that accepted them (spreading them over cores is
/// performance work, JAM-1068).
pub fn run<M: ServiceModule + Send>(module: M) -> Result<(), String> {
    run_with(move |_| (module, Options::default()))
}

/// [`run`], with the module and its options built on the runtime's core from its handle (JAM-678 decision 43): for a
/// service that spawns its own tasks or opens its own channels, such as a registry node, or that reads its listen
/// address from somewhere other than the environment.
pub fn run_with<M, F>(make: F) -> Result<(), String>
where
    M: ServiceModule,
    F: FnOnce(RealRuntime) -> (M, Options) + Send + 'static,
{
    let stop =
        crossdb_sys::stop::install().map_err(|e| format!("cannot watch for stop signals: {e}"))?;
    let config = RuntimeConfig {
        cores: 1,
        ..RuntimeConfig::default()
    };
    RealRuntime::block_on(config, move |rt| async move {
        let (module, options) = make(rt.clone());
        let running = start(&rt, module, options).map_err(|e| e.to_string())?;
        eprintln!("listening on {}", running.addr);
        let shutdown = running.shutdown.clone();
        let watcher = rt.spawn({
            let rt = rt.clone();
            async move {
                while !stop.load(Ordering::SeqCst) {
                    rt.sleep(Duration::from_millis(100)).await;
                }
                shutdown.trigger();
            }
        });
        let r = running.wait().await;
        watcher.abort();
        r.map_err(|e| e.to_string())
    })
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_reports_startup_shutdown_and_module_checks() {
        let health = Health {
            listening: std::cell::Cell::new(true),
            checks: vec![(
                "warm-up".into(),
                Rc::new(|| Err(Some("cache is loading".into()))),
            )],
        };
        let r = health.readiness(true);
        assert_eq!(r.status_code(), 503);
        let states: Vec<_> = r
            .checks
            .iter()
            .map(|c| (c.name.as_str(), c.ready, c.detail.as_deref()))
            .collect();
        assert_eq!(
            states,
            [
                ("startup", true, None),
                ("shutdown", false, Some("the service is stopping")),
                ("warm-up", false, Some("cache is loading")),
            ]
        );
        health.listening.set(false);
        assert_eq!(
            health.readiness(false).checks[0].detail.as_deref(),
            Some("the service is starting")
        );
    }
}
