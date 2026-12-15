//! `arch-router`: Crossdock's front router (ARCH 9, JAM-676, decisions 8, 9 and 19).
//!
//! It listens on the topology's `router.listen` address and serves HTTP/1.1 and HTTP/2 with prior knowledge on one
//! port (`arch-http`). Each request goes to the unit whose route is the longest prefix of the path (wiki
//! ARCH-Topology-Format, "Routing"), over one multiplexed h2c connection per unit, since every host serves h2c
//! (decision 26). The path and query are never rewritten, and content streams both ways.
//!
//! - Hop-by-hop header fields (RFC 9110 §7.6.1: `connection` and the fields it names, `keep-alive`,
//!   `proxy-connection`, `transfer-encoding`, `upgrade`, and `te` other than `trailers`) and `host` (sent as
//!   `:authority`) are not forwarded.
//! - A `Forwarded` field (RFC 7239) is added: `for=unknown;proto=http;host="<authority>"`. `arch-http` gives a
//!   handler no peer address, so `for` is the `unknown` identifier of RFC 7239 §6.
//! - No route: 404 `router-no-route`. A unit that cannot be reached or closes before responding: 502
//!   `router-unit-unavailable`. Both are problem details (RFC 9457).
//!
//! It has no TLS, no load balancing (ARCH 12) and no retries (ARCH 13). Rule 19's fuzzing, conformance and review
//! of this code are on ARCH 9m (JAM-1088), deferred until the MVP ships (CLAUDE.md rule 22).
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::rc::Rc;
use std::time::Duration;

use arch_chassis::problem::{self, Raised};
use arch_http::h2::client::Client;
use arch_http::local::Shutdown;
use arch_http::{Headers, Limits, Request, Response, ServerConfig, Version};
use arch_topology::Topology;
use crossdb_rt::Runtime;

include!(concat!(env!("OUT_DIR"), "/problems.rs"));

/// The header fields never forwarded in either direction, besides those `connection` names.
const HOP_BY_HOP: [&str; 6] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "upgrade",
    "host",
];

/// The router's state: the routes, and one h2c connection per unit, opened on first use and again after it closes.
pub struct Router<R: Runtime> {
    rt: R,
    topology: Topology,
    upstreams: RefCell<HashMap<String, Client<R>>>,
}

impl<R: Runtime> Router<R> {
    pub fn new(rt: R, topology: Topology) -> Rc<Router<R>> {
        Rc::new(Router {
            rt,
            topology,
            upstreams: RefCell::new(HashMap::new()),
        })
    }

    /// The server configuration: this router as the handler, problem details for protocol errors, and no total
    /// content limit (the unit enforces its own).
    pub fn config(self: &Rc<Self>) -> ServerConfig {
        let me = Rc::clone(self);
        let handler: arch_http::Handler = Rc::new(move |req: Request| {
            let me = Rc::clone(&me);
            Box::pin(async move { me.forward(req).await })
        });
        let mut config = ServerConfig::new(
            handler,
            Rc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs())
            }),
        );
        config.errors = Rc::new(|e| problem::response(&problem::protocol_problem(e)));
        config.body_limit = Some(Rc::new(|_, _, _| None));
        config
    }

    /// Answers one request: routes it and forwards it to its unit.
    pub async fn forward(self: &Rc<Self>, req: Request) -> Response {
        let Some(unit) = self.topology.route(&req.path) else {
            return problem::response(&Raised::new(
                &ROUTER_NO_ROUTE,
                format!("no route for {}", req.path),
            ));
        };
        let service = unit.service.clone();
        let listen = unit.listen().to_string();
        let client = match self.client(&service, &listen).await {
            Ok(c) => c,
            Err(e) => {
                return problem::response(&Raised::new(
                    &ROUTER_UNIT_UNAVAILABLE,
                    format!("cannot connect to {service} at {listen}: {e}"),
                ));
            }
        };
        let authority = req
            .authority
            .clone()
            .unwrap_or_else(|| self.topology.router.clone());
        let mut headers = forwardable(&req.headers);
        let forwarded = format!("for=unknown;proto=http;host=\"{}\"", quoted(&authority));
        match req.headers.get_str("forwarded") {
            Some(prev) => headers.set("forwarded", format!("{prev}, {forwarded}")),
            None => headers.append("forwarded", forwarded),
        }
        let upstream = Request {
            method: req.method,
            path: req.path,
            query: req.query,
            authority: Some(authority),
            version: Version::Http2,
            headers,
            body: req.body,
        };
        match client.send(upstream).await {
            Ok(resp) => Response {
                status: resp.status,
                headers: forwardable(&resp.headers),
                body: resp.body,
            },
            Err(e) => {
                self.upstreams.borrow_mut().remove(&service);
                problem::response(&Raised::new(
                    &ROUTER_UNIT_UNAVAILABLE,
                    format!("{service} at {listen} did not respond: {e}"),
                ))
            }
        }
    }

    async fn client(&self, service: &str, listen: &str) -> io::Result<Client<R>> {
        if let Some(c) = self.upstreams.borrow().get(service)
            && !c.is_closed()
        {
            return Ok(c.clone());
        }
        let addr = resolve(listen)?;
        let connect = Client::connect(&self.rt, addr, Limits::default());
        let c = match arch_http::local::race(connect, self.rt.sleep(Duration::from_secs(5))).await {
            arch_http::local::Either::Left(r) => r?,
            arch_http::local::Either::Right(()) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the connection timed out",
                ));
            }
        };
        self.upstreams
            .borrow_mut()
            .insert(service.to_string(), c.clone());
        Ok(c)
    }
}

/// The first address `listen` resolves to.
pub fn resolve(listen: &str) -> io::Result<SocketAddr> {
    listen.to_socket_addrs()?.next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{listen} resolves to no address"),
        )
    })
}

/// `headers` without the hop-by-hop fields, the fields `connection` names, and `te` unless it is `trailers`.
pub fn forwardable(headers: &Headers) -> Headers {
    let named: Vec<String> = headers
        .get_all("connection")
        .flat_map(|v| {
            String::from_utf8_lossy(v)
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .collect::<Vec<_>>()
        })
        .filter(|s| !s.is_empty())
        .collect();
    let mut out = Headers::new();
    for (name, value) in headers.iter() {
        let drop = HOP_BY_HOP.contains(&name)
            || named.iter().any(|n| n == name)
            || (name == "te" && !value.eq_ignore_ascii_case(b"trailers"));
        if !drop {
            out.append(name, value.to_vec());
        }
    }
    out
}

/// `s` as the content of an RFC 9110 quoted-string: `"` and `\` escaped.
fn quoted(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Serves `topology` on its router address until `shutdown` is triggered. `on_listening` gets the bound address.
pub async fn serve<R: Runtime>(
    rt: R,
    topology: Topology,
    shutdown: Shutdown,
    on_listening: impl FnOnce(SocketAddr),
) -> io::Result<()> {
    let addr = resolve(&topology.router)?;
    let listener = rt.listen(addr)?;
    on_listening(rt.listener_addr(&listener)?);
    let router = Router::new(rt.clone(), topology);
    let config = router.config();
    arch_http::server::serve(rt, &listener, config, shutdown).await
}
