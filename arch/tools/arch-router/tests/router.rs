//! The router end to end: a fake h2c unit, the router in front of it, and HTTP/1.1 and h2c clients.
#![forbid(unsafe_code)]

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::rc::Rc;

use arch_http::client::{ClientRequest, H1Client, H2Client};
use arch_http::local::Shutdown;
use arch_http::{Body, Headers, Request, Response, ServerConfig};
use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig};

/// A unit that answers with what it received: the method, path, query, authority and `forwarded` field.
fn echo(req: Request) -> Response {
    let text = format!(
        "{} {} {} {} forwarded={} te={} x-hop={}",
        req.method,
        req.path,
        req.query.as_deref().unwrap_or("-"),
        req.authority.as_deref().unwrap_or("-"),
        req.headers.get_str("forwarded").unwrap_or("-"),
        req.headers.get_str("te").unwrap_or("-"),
        req.headers.get_str("x-hop").unwrap_or("-"),
    );
    let mut headers = Headers::new();
    headers.append("content-type", b"text/plain".to_vec());
    headers.append("keep-alive", b"timeout=5".to_vec());
    Response {
        status: 200,
        headers,
        body: Body::full(text.into_bytes()),
    }
}

fn dead_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

type Scenario = fn(RealRuntime, SocketAddr) -> Pin<Box<dyn Future<Output = ()>>>;

fn run(scenario: Scenario) {
    let config = RuntimeConfig {
        cores: 1,
        ..RuntimeConfig::default()
    };
    RealRuntime::block_on(config, move |rt| async move {
        let shutdown = Shutdown::new();
        let upstream = rt.listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let up_addr = rt.listener_addr(&upstream).unwrap();
        let handler: arch_http::Handler = Rc::new(|req| Box::pin(async move { echo(req) }));
        let up_config = ServerConfig::new(handler, Rc::new(|| 0));
        let up = rt.spawn({
            let rt = rt.clone();
            let shutdown = shutdown.clone();
            async move { arch_http::server::serve(rt, &upstream, up_config, shutdown).await }
        });
        let manifest = format!(
            "format: 1\nname: test\n\nrouter:\n  listen: 127.0.0.1:1\n\nunits:\n  - service: pim\n    listen: {up_addr}\n    routes:\n      - /api/pim\n  - service: orders\n    listen: 127.0.0.1:{}\n    routes:\n      - /api/orders\n",
            dead_port()
        );
        let topology = arch_topology::parse(manifest.as_bytes()).unwrap();
        let listener = rt.listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = rt.listener_addr(&listener).unwrap();
        let router = arch_router::Router::new(rt.clone(), topology);
        let config = router.config();
        let server = rt.spawn({
            let rt = rt.clone();
            let shutdown = shutdown.clone();
            async move { arch_http::server::serve(rt, &listener, config, shutdown).await }
        });
        scenario(rt.clone(), addr).await;
        shutdown.trigger();
        server.await.unwrap().unwrap();
        up.await.unwrap().unwrap();
    })
    .unwrap();
}

#[test]
fn http1_request_is_forwarded_with_forwarded_and_without_hop_by_hop_fields() {
    run(|rt, addr| {
        Box::pin(async move {
            let mut c = H1Client::connect(&rt, addr).await.unwrap();
            let mut req = ClientRequest::get("/api/pim/items?sku=A1", "shop.example");
            req.headers.push(("connection".into(), "x-hop".into()));
            req.headers.push(("x-hop".into(), "1".into()));
            req.headers.push(("te".into(), "gzip".into()));
            let resp = c.send(&req).await.unwrap();
            assert_eq!(resp.status, 200);
            assert_eq!(
                String::from_utf8(resp.body).unwrap(),
                "GET /api/pim/items sku=A1 shop.example forwarded=for=unknown;proto=http;host=\"shop.example\" te=- x-hop=-"
            );
            assert!(resp.headers.get("keep-alive").is_none());
            assert_eq!(resp.headers.get_str("content-type"), Some("text/plain"));
        })
    });
}

#[test]
fn h2_request_is_forwarded_and_an_earlier_forwarded_is_kept() {
    run(|rt, addr| {
        Box::pin(async move {
            let mut c = H2Client::connect(&rt, addr).await.unwrap();
            let mut req = ClientRequest::get("/api/pim", "shop.example");
            req.headers
                .push(("forwarded".into(), "for=192.0.2.1".into()));
            req.headers.push(("te".into(), "trailers".into()));
            let resp = c.send(&req).await.unwrap();
            assert_eq!(resp.status, 200);
            assert_eq!(
                String::from_utf8(resp.body).unwrap(),
                "GET /api/pim - shop.example forwarded=for=192.0.2.1, for=unknown;proto=http;host=\"shop.example\" te=trailers x-hop=-"
            );
        })
    });
}

#[test]
fn no_route_is_404_problem_details() {
    run(|rt, addr| {
        Box::pin(async move {
            let mut c = H1Client::connect(&rt, addr).await.unwrap();
            let resp = c
                .send(&ClientRequest::get("/api/pimx", "shop.example"))
                .await
                .unwrap();
            assert_eq!(resp.status, 404);
            assert_eq!(
                resp.headers.get_str("content-type"),
                Some("application/problem+json")
            );
            let body = String::from_utf8(resp.body).unwrap();
            assert!(body.contains("router-no-route"), "{body}");
        })
    });
}

#[test]
fn unit_down_is_502_problem_details() {
    run(|rt, addr| {
        Box::pin(async move {
            let mut c = H1Client::connect(&rt, addr).await.unwrap();
            let resp = c
                .send(&ClientRequest::get("/api/orders/1", "shop.example"))
                .await
                .unwrap();
            assert_eq!(resp.status, 502);
            let body = String::from_utf8(resp.body).unwrap();
            assert!(body.contains("router-unit-unavailable"), "{body}");
            assert!(body.contains("orders"), "{body}");
        })
    });
}

#[test]
fn forwardable_drops_hop_by_hop_fields() {
    let mut h = Headers::new();
    h.append("connection", b"close, X-Named".to_vec());
    h.append("x-named", b"1".to_vec());
    h.append("transfer-encoding", b"chunked".to_vec());
    h.append("upgrade", b"h2c".to_vec());
    h.append("host", b"a".to_vec());
    h.append("accept", b"*/*".to_vec());
    let out = arch_router::forwardable(&h);
    let names: Vec<&str> = out.iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["accept"]);
}
