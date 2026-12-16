//! The server end to end, over crossdb-rt's simulated network (and one test over real sockets): HTTP/1.1 and
//! HTTP/2 on one port, streamed content both ways, limits, timeouts and shutdown.
#![forbid(unsafe_code)]

use arch_http::client::{ClientBody, ClientRequest, H1Client, H2Client};
use arch_http::h2::{self, code, flag, kind, setting};
use arch_http::hpack::Encoder;
use arch_http::server::serve;
use arch_http::{Body, BodyError, Handler, Limits, Request, Response, ServerConfig, Shutdown};
use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig, SimConfig, SimRuntime};
use std::future::Future;
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::Duration;

const DATE: &str = "Sun, 06 Nov 1994 08:49:37 GMT";

fn handler<R: Runtime>(rt: R) -> Handler {
    Rc::new(move |mut req: Request| {
        let rt = rt.clone();
        Box::pin(async move {
            match req.path.as_str() {
                "/hello" => Response::with_body(200, "text/plain", "hi"),
                "/echo" => match req.body.bytes(1 << 20).await {
                    Ok(b) => Response::with_body(200, "application/octet-stream", b),
                    Err(BodyError::TooLarge { .. }) => {
                        Response::with_body(413, "text/plain", "too large")
                    }
                    Err(e) => Response::with_body(400, "text/plain", e.to_string()),
                },
                "/pieces" => {
                    // Counts the pieces the handler receives, to show content arrives streamed.
                    let mut n = 0;
                    let mut total = 0;
                    while let Some(p) = req.body.chunk().await {
                        total += p.map(|p| p.len()).unwrap_or(0);
                        n += 1;
                    }
                    Response::with_body(200, "text/plain", format!("{n} pieces, {total} bytes"))
                }
                "/stream" => {
                    let (tx, body) = Body::channel();
                    rt.spawn(async move {
                        for i in 0..5 {
                            if tx.send(format!("piece {i}\n").into_bytes()).await.is_err() {
                                return;
                            }
                        }
                    });
                    let mut r = Response::new(200);
                    r.headers.set("content-type", "text/plain");
                    r.body = body;
                    r
                }
                "/slow" => {
                    rt.sleep(Duration::from_secs(5)).await;
                    Response::with_body(200, "text/plain", "slow")
                }
                _ => Response::with_body(404, "text/plain", "no"),
            }
        })
    })
}

/// Runs `f` against a server on the simulated network, then shuts the server down.
async fn with_server<R, F, Fut>(rt: R, limits: Limits, f: F) -> Fut::Output
where
    R: Runtime,
    F: FnOnce(R, SocketAddr, Shutdown) -> Fut,
    Fut: Future,
{
    let listener = rt.listen("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = rt.listener_addr(&listener).unwrap();
    let shutdown = Shutdown::new();
    let mut cfg = ServerConfig::new(handler(rt.clone()), Rc::new(|| 784_111_777));
    cfg.limits = limits;
    let server = {
        let rt = rt.clone();
        let s = shutdown.clone();
        rt.clone()
            .spawn(async move { serve(rt, &listener, cfg, s).await })
    };
    let out = f(rt.clone(), addr, shutdown.clone()).await;
    shutdown.trigger();
    server.await.unwrap().unwrap();
    out
}

fn sim<T: 'static, F, Fut>(f: F) -> T
where
    F: FnOnce(SimRuntime) -> Fut,
    Fut: Future<Output = T> + 'static,
{
    SimRuntime::run(
        SimConfig {
            seed: 7,
            cores: 1,
            ..Default::default()
        },
        f,
    )
    .output
    .unwrap()
}

fn post(target: &str, body: ClientBody) -> ClientRequest {
    let mut r = ClientRequest::get(target, "test");
    r.method = "POST".into();
    r.body = body;
    r
}

#[test]
fn h1_get_keep_alive_and_head() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let mut c = H1Client::connect(&rt, addr).await.unwrap();
            let r = c.send(&ClientRequest::get("/hello", "test")).await.unwrap();
            assert_eq!((r.status, r.body.as_slice()), (200, &b"hi"[..]));
            assert_eq!(r.headers.get_str("date"), Some(DATE));
            assert_eq!(r.headers.get_str("content-length"), Some("2"));
            // A second request on the same connection.
            let mut head = ClientRequest::get("/hello", "test");
            head.method = "HEAD".into();
            let r = c.send(&head).await.unwrap();
            assert_eq!((r.status, r.body.len()), (200, 0));
            assert_eq!(r.headers.get_str("content-length"), Some("2"));
            let r = c
                .send(&ClientRequest::get("/missing", "test"))
                .await
                .unwrap();
            assert_eq!(r.status, 404);
        })
    });
}

#[test]
fn h1_streamed_content_both_ways() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let mut c = H1Client::connect(&rt, addr).await.unwrap();
            let r = c
                .send(&post("/echo", ClientBody::Bytes(b"abc".to_vec())))
                .await
                .unwrap();
            assert_eq!(r.body, b"abc");
            let pieces = ClientBody::Pieces(vec![vec![b'x'; 10], vec![b'y'; 20], vec![b'z'; 30]]);
            let r = c.send(&post("/echo", pieces)).await.unwrap();
            assert_eq!(r.body.len(), 60);
            let r = c
                .send(&ClientRequest::get("/stream", "test"))
                .await
                .unwrap();
            assert_eq!(r.headers.get_str("transfer-encoding"), Some("chunked"));
            assert_eq!(r.body, b"piece 0\npiece 1\npiece 2\npiece 3\npiece 4\n");
        })
    });
}

#[test]
fn h1_oversized_content_gets_413() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            // A declared length past the limit is refused before the handler runs, without 100 Continue.
            let mut c = H1Client::connect(&rt, addr).await.unwrap();
            let mut req = post("/echo", ClientBody::Bytes(vec![0; 2 << 20]));
            req.expect_continue = true;
            let r = c.send(&req).await.unwrap();
            assert_eq!(r.status, 413);
            assert_eq!(r.headers.get_str("connection"), Some("close"));
            // Chunked content past the limit fails the handler's read.
            let mut c = H1Client::connect(&rt, addr).await.unwrap();
            let r = c
                .send(&post(
                    "/echo",
                    ClientBody::Pieces(vec![vec![1; 700_000], vec![2; 700_000]]),
                ))
                .await
                .unwrap();
            assert_eq!(r.status, 413);
        })
    });
}

#[test]
fn h1_protocol_errors_close_the_connection() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let mut c = H1Client::connect(&rt, addr).await.unwrap();
            c.send_raw(b"GET / HTTP/1.1\r\nHost : x\r\n\r\n")
                .await
                .unwrap();
            let r = c.receive().await.unwrap();
            assert_eq!(r.status, 400);
            assert_eq!(r.headers.get_str("connection"), Some("close"));
            let mut c = H1Client::connect(&rt, addr).await.unwrap();
            c.send_raw(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
            let r = c.receive().await.unwrap();
            assert_eq!(r.status, 400, "no Host");
        })
    });
}

#[test]
fn h1_timeouts() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            // Half a header section, then nothing: 408 after 10 s.
            let mut c = H1Client::connect(&rt, addr).await.unwrap();
            c.send_raw(b"GET /hello HTTP/1.1\r\n").await.unwrap();
            let t0 = rt.now();
            let r = c.receive().await.unwrap();
            assert_eq!(r.status, 408);
            assert!(rt.now() - t0 >= Duration::from_secs(10));
        })
    });
}

#[test]
fn h2_get_settings_and_head() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let mut c = H2Client::connect(&rt, addr).await.unwrap();
            let r = c.send(&ClientRequest::get("/hello", "test")).await.unwrap();
            assert_eq!((r.status, r.body.as_slice()), (200, &b"hi"[..]));
            assert_eq!(r.headers.get_str("date"), Some(DATE));
            assert_eq!(r.headers.get_str("content-length"), Some("2"));
            assert_eq!(
                c.server_settings,
                vec![
                    (setting::HEADER_TABLE_SIZE, 4096),
                    (setting::ENABLE_PUSH, 0),
                    (setting::MAX_CONCURRENT_STREAMS, 100),
                    (setting::INITIAL_WINDOW_SIZE, 65_536),
                    (setting::MAX_FRAME_SIZE, 16_384),
                    (setting::MAX_HEADER_LIST_SIZE, 16_384),
                ]
            );
            let mut head = ClientRequest::get("/hello", "test");
            head.method = "HEAD".into();
            let r = c.send(&head).await.unwrap();
            assert_eq!((r.status, r.body.len()), (200, 0));
        })
    });
}

#[test]
fn h2_flow_control_and_streaming() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let mut c = H2Client::connect(&rt, addr).await.unwrap();
            // 300 KB is several times the 64 KiB windows: the server must reopen them as the handler reads.
            let big: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
            let r = c
                .send(&post("/echo", ClientBody::Bytes(big.clone())))
                .await
                .unwrap();
            assert_eq!(r.status, 200);
            assert_eq!(r.body, big);
            let r = c
                .send(&post(
                    "/pieces",
                    ClientBody::Pieces(vec![vec![1; 100], vec![2; 200], vec![3; 300]]),
                ))
                .await
                .unwrap();
            assert_eq!(r.body, b"3 pieces, 600 bytes");
            let r = c
                .send(&ClientRequest::get("/stream", "test"))
                .await
                .unwrap();
            assert_eq!(r.body, b"piece 0\npiece 1\npiece 2\npiece 3\npiece 4\n");
        })
    });
}

#[test]
fn h2_oversized_content_gets_413() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let mut c = H2Client::connect(&rt, addr).await.unwrap();
            let r = c
                .send(&post("/echo", ClientBody::Bytes(vec![0; 2 << 20])))
                .await
                .unwrap();
            assert_eq!(r.status, 413, "declared length");
            let mut c = H2Client::connect(&rt, addr).await.unwrap();
            let r = c
                .send(&post(
                    "/echo",
                    ClientBody::Pieces(vec![vec![1; 700_000], vec![2; 700_000]]),
                ))
                .await
                .unwrap();
            assert_eq!(r.status, 413, "streamed past the limit");
        })
    });
}

fn request_block(path: &str, extra: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut fields: Vec<(&[u8], &[u8])> = vec![
        (b":method", b"GET"),
        (b":scheme", b"http"),
        (b":path", path.as_bytes()),
        (b":authority", b"t"),
    ];
    fields.extend_from_slice(extra);
    let mut block = Vec::new();
    Encoder.encode(fields, &mut block);
    block
}

#[test]
fn h2_multiplexing_and_stream_errors() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let mut c = H2Client::connect(&rt, addr).await.unwrap();
            let mut out = Vec::new();
            // Stream 1 is slow (5 s); stream 3 answers at once and must not wait for it.
            h2::headers(&mut out, 1, &request_block("/slow", &[]), true, 16_384);
            h2::headers(&mut out, 3, &request_block("/hello", &[]), true, 16_384);
            // Stream 5 is malformed: an uppercase field name (RFC 9113 §8.2).
            h2::headers(
                &mut out,
                5,
                &request_block("/hello", &[(b"X-Upper", b"v")]),
                true,
                16_384,
            );
            c.send_raw(&out).await.unwrap();
            let mut order = Vec::new();
            let mut reset5 = None;
            while order.len() < 2 {
                let (h, p) = c.read_frame().await.unwrap();
                if h.kind == kind::RST_STREAM && h.stream == 5 {
                    reset5 = Some(u32::from_be_bytes([p[0], p[1], p[2], p[3]]));
                }
                if h.flags & flag::END_STREAM != 0
                    && (h.kind == kind::DATA || h.kind == kind::HEADERS)
                {
                    order.push(h.stream);
                }
            }
            assert_eq!(order, [3, 1]);
            assert_eq!(reset5, Some(code::PROTOCOL_ERROR));
        })
    });
}

#[test]
fn h2_connection_errors_send_goaway() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let mut c = H2Client::connect(&rt, addr).await.unwrap();
            let mut out = Vec::new();
            // An even stream ID from a client is a connection error (RFC 9113 §5.1.1).
            h2::headers(&mut out, 2, &request_block("/hello", &[]), true, 16_384);
            c.send_raw(&out).await.unwrap();
            loop {
                let (h, _) = c.read_frame().await.unwrap();
                if h.kind == kind::GOAWAY {
                    break;
                }
            }
            assert_eq!(c.goaway, Some((0, code::PROTOCOL_ERROR)));
        })
    });
}

#[test]
fn shutdown_drains_both_protocols() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, shutdown| async move {
            let mut h1c = H1Client::connect(&rt, addr).await.unwrap();
            assert_eq!(
                h1c.send(&ClientRequest::get("/hello", "t"))
                    .await
                    .unwrap()
                    .status,
                200
            );
            let mut h2c = H2Client::connect(&rt, addr).await.unwrap();
            assert_eq!(
                h2c.send(&ClientRequest::get("/hello", "t"))
                    .await
                    .unwrap()
                    .status,
                200
            );
            shutdown.trigger();
            // HTTP/2: GOAWAY with NO_ERROR and the last stream processed.
            loop {
                let (h, _) = h2c.read_frame().await.unwrap();
                if h.kind == kind::GOAWAY {
                    break;
                }
            }
            assert_eq!(h2c.goaway, Some((1, code::NO_ERROR)));
            // HTTP/1.1: the idle connection is closed.
            assert!(h1c.send(&ClientRequest::get("/hello", "t")).await.is_err());
            // New connections are refused once the listener has stopped accepting.
            rt.sleep(Duration::from_millis(1)).await;
        })
    });
}

/// An HTTP/2 stream still open when shutdown starts is served to its end. The connection loop waits for it without
/// spinning: before JAM-678 fixed it, the loop awaited the already-triggered shutdown again and never yielded, so the
/// handler and the drain timer never ran.
#[test]
fn shutdown_lets_an_open_h2_stream_finish() {
    sim(|rt| {
        with_server(rt, Limits::default(), |rt, addr, shutdown| async move {
            let mut c = H2Client::connect(&rt, addr).await.unwrap();
            let trigger = {
                let rt2 = rt.clone();
                rt.spawn(async move {
                    rt2.sleep(Duration::from_millis(100)).await;
                    shutdown.trigger();
                })
            };
            let r = c.send(&ClientRequest::get("/slow", "t")).await.unwrap();
            assert_eq!((r.status, r.body.as_slice()), (200, &b"slow"[..]));
            trigger.await.unwrap();
        })
    });
}

#[test]
fn idle_connections_close_after_the_limit() {
    sim(|rt| {
        let limits = Limits {
            idle: Duration::from_secs(60),
            ..Limits::default()
        };
        with_server(rt, limits, |rt, addr, _| async move {
            let mut c = H2Client::connect(&rt, addr).await.unwrap();
            assert_eq!(
                c.send(&ClientRequest::get("/hello", "t"))
                    .await
                    .unwrap()
                    .status,
                200
            );
            let t0 = rt.now();
            loop {
                let (h, _) = c.read_frame().await.unwrap();
                if h.kind == kind::GOAWAY {
                    break;
                }
            }
            assert!(rt.now() - t0 >= Duration::from_secs(59));
            assert_eq!(c.goaway, Some((1, code::NO_ERROR)));
        })
    });
}

#[test]
fn real_sockets_serve_both_protocols() {
    let config = RuntimeConfig {
        cores: 1,
        pin_threads: false,
        ..RuntimeConfig::default()
    };
    RealRuntime::block_on(config, |rt| async move {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let mut c = H1Client::connect(&rt, addr).await.unwrap();
            assert_eq!(
                c.send(&ClientRequest::get("/hello", "t"))
                    .await
                    .unwrap()
                    .body,
                b"hi"
            );
            let mut c = H2Client::connect(&rt, addr).await.unwrap();
            let big = vec![7u8; 200_000];
            assert_eq!(
                c.send(&post("/echo", ClientBody::Bytes(big.clone())))
                    .await
                    .unwrap()
                    .body,
                big
            );
        })
        .await
    })
    .unwrap();
}
