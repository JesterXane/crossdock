//! The multiplexed HTTP/2 client against the server, over crossdb-rt's simulated network (JAM-674 decisions 39 to
//! 41): streamed content both ways, trailers, concurrent streams within the server's limit, cancellation by
//! dropping (the server drops the handler), resets with their codes and GOAWAY.
#![forbid(unsafe_code)]

use arch_http::client::{ClientRequest, H1Client};
use arch_http::h2::{Client, ClientError, code};
use arch_http::local::{Either, race};
use arch_http::server::serve;
use arch_http::{
    Body, BodyError, BodyLimit, Handler, Headers, Limits, Request, Response, ServerConfig,
    Shutdown, Version,
};
use crossdb_rt::{Runtime, SimConfig, SimRuntime};
use std::cell::Cell;
use std::future::Future;
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::Duration;

/// Counts handlers that were dropped before they finished.
#[derive(Default)]
struct Dropped(Cell<u32>);

struct OnDrop(Rc<Dropped>, bool);

impl Drop for OnDrop {
    fn drop(&mut self) {
        if !self.1 {
            self.0.0.set(self.0.0.get() + 1);
        }
    }
}

fn trailers(pairs: &[(&str, &str)]) -> Headers {
    let mut h = Headers::new();
    for (n, v) in pairs {
        h.append(n, v.as_bytes().to_vec());
    }
    h
}

fn handler<R: Runtime>(rt: R, dropped: Rc<Dropped>) -> Handler {
    Rc::new(move |mut req: Request| {
        let rt = rt.clone();
        let dropped = Rc::clone(&dropped);
        Box::pin(async move {
            match req.path.as_str() {
                // The content back, with trailers: its length and the number of pieces it came in.
                "/echo" => {
                    let mut all = Vec::new();
                    let mut pieces = 0;
                    while let Some(p) = req.body.chunk().await {
                        all.extend_from_slice(&p.unwrap());
                        pieces += 1;
                    }
                    let n = all.len().to_string();
                    let p = pieces.to_string();
                    Response::with_body(200, "application/octet-stream", all)
                        .with_trailers_of(&[("x-length", &n), ("x-pieces", &p)])
                }
                // Streamed pieces, then trailers.
                "/stream" => {
                    let (tx, body) = Body::channel();
                    rt.spawn(async move {
                        for i in 0..3 {
                            if tx.send(format!("item {i};").into_bytes()).await.is_err() {
                                return;
                            }
                        }
                        tx.finish(trailers(&[("grpc-status", "0")]));
                    });
                    let mut r = Response::new(200);
                    r.body = body;
                    r
                }
                // No content, only trailers.
                "/only-trailers" => {
                    let mut r = Response::new(200);
                    r.body = Body::empty().with_trailers(trailers(&[("grpc-status", "5")]));
                    r
                }
                // A handler that never finishes; it counts itself if it is dropped.
                "/wait" => {
                    let mut guard = OnDrop(dropped, false);
                    rt.sleep(Duration::from_secs(3600)).await;
                    guard.1 = true;
                    Response::new(204)
                }
                // A response whose content fails part-way: the server resets the stream.
                "/fail" => {
                    let (tx, body) = Body::channel();
                    rt.spawn(async move {
                        let _ = tx.send(b"partial".to_vec()).await;
                        tx.fail(BodyError::Incomplete);
                    });
                    let mut r = Response::new(200);
                    r.body = body;
                    r
                }
                "/slow" => {
                    rt.sleep(Duration::from_millis(100)).await;
                    Response::with_body(200, "text/plain", "slow")
                }
                _ => Response::with_body(404, "text/plain", "no"),
            }
        })
    })
}

trait WithTrailers {
    fn with_trailers_of(self, pairs: &[(&str, &str)]) -> Response;
}

impl WithTrailers for Response {
    fn with_trailers_of(mut self, pairs: &[(&str, &str)]) -> Response {
        self.body = std::mem::take(&mut self.body).with_trailers(trailers(pairs));
        self
    }
}

async fn with_server<R, F, Fut>(rt: R, limits: Limits, f: F) -> (Fut::Output, Rc<Dropped>)
where
    R: Runtime,
    F: FnOnce(R, SocketAddr, Shutdown) -> Fut,
    Fut: Future,
{
    with_server_limited(rt, limits, None, f).await
}

async fn with_server_limited<R, F, Fut>(
    rt: R,
    limits: Limits,
    body_limit: Option<BodyLimit>,
    f: F,
) -> (Fut::Output, Rc<Dropped>)
where
    R: Runtime,
    F: FnOnce(R, SocketAddr, Shutdown) -> Fut,
    Fut: Future,
{
    let listener = rt.listen("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = rt.listener_addr(&listener).unwrap();
    let shutdown = Shutdown::new();
    let dropped = Rc::new(Dropped::default());
    let mut cfg = ServerConfig::new(
        handler(rt.clone(), Rc::clone(&dropped)),
        Rc::new(|| 784_111_777),
    );
    cfg.limits = limits;
    cfg.drain = Duration::from_secs(1);
    cfg.body_limit = body_limit;
    let server = {
        let rt = rt.clone();
        let s = shutdown.clone();
        rt.clone()
            .spawn(async move { serve(rt, &listener, cfg, s).await })
    };
    let out = f(rt.clone(), addr, shutdown.clone()).await;
    shutdown.trigger();
    server.await.unwrap().unwrap();
    (out, dropped)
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

fn request(method: &str, path: &str, body: Body) -> Request {
    Request {
        method: method.into(),
        path: path.into(),
        query: None,
        authority: Some("test".into()),
        version: Version::Http2,
        headers: Headers::new(),
        body,
    }
}

async fn read_all(body: &mut Body) -> Result<Vec<u8>, BodyError> {
    body.bytes(1 << 24).await
}

#[test]
fn content_both_ways_and_trailers() {
    sim(|rt| async move {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let c = Client::connect(&rt, addr, Limits::default()).await.unwrap();
            // 300 KB is several times the 64 KiB windows: both sides must reopen them as content is read.
            let big: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
            let mut r = c
                .send(request("POST", "/echo", Body::from(big.clone())))
                .await
                .unwrap();
            assert_eq!(r.status, 200);
            assert_eq!(
                r.headers.get_str("content-type"),
                Some("application/octet-stream")
            );
            assert_eq!(read_all(&mut r.body).await.unwrap(), big);
            let t = r.body.trailers().expect("trailers");
            assert_eq!(t.get_str("x-length"), Some("300000"));

            // Streamed request content: each piece is read as it comes.
            let (tx, body) = Body::channel();
            let sender = rt.spawn(async move {
                for i in 0..4u8 {
                    tx.send(vec![i; 10]).await.unwrap();
                }
            });
            let mut r = c.send(request("POST", "/echo", body)).await.unwrap();
            assert_eq!(read_all(&mut r.body).await.unwrap().len(), 40);
            let t = r.body.trailers().unwrap();
            assert_eq!(t.get_str("x-length"), Some("40"));
            sender.await.unwrap();

            // Streamed response content, then trailers.
            let mut r = c
                .send(request("GET", "/stream", Body::empty()))
                .await
                .unwrap();
            assert!(r.body.trailers().is_none(), "no trailers before the end");
            assert_eq!(
                read_all(&mut r.body).await.unwrap(),
                b"item 0;item 1;item 2;"
            );
            assert_eq!(r.body.trailers().unwrap().get_str("grpc-status"), Some("0"));

            // A response with no content and only trailers.
            let mut r = c
                .send(request("GET", "/only-trailers", Body::empty()))
                .await
                .unwrap();
            assert_eq!(read_all(&mut r.body).await.unwrap(), b"");
            assert_eq!(r.body.trailers().unwrap().get_str("grpc-status"), Some("5"));

            // HTTP/1.1 drops the trailers and serves the content as before.
            let mut h1 = H1Client::connect(&rt, addr).await.unwrap();
            let r = h1
                .send(&ClientRequest::get("/only-trailers", "test"))
                .await
                .unwrap();
            assert_eq!((r.status, r.body.len()), (200, 0));
            assert!(r.headers.get("grpc-status").is_none());
        })
        .await
    });
}

#[test]
fn streams_are_multiplexed_within_the_servers_limit() {
    sim(|rt| async move {
        let limits = Limits {
            h2_max_streams: 2,
            ..Limits::default()
        };
        with_server(rt, limits, |rt, addr, _| async move {
            let c = Client::connect(&rt, addr, Limits::default()).await.unwrap();
            let start = rt.now();
            let tasks: Vec<_> = (0..6)
                .map(|_| {
                    let c = c.clone();
                    rt.spawn(async move {
                        let mut r = c
                            .send(request("GET", "/slow", Body::empty()))
                            .await
                            .unwrap();
                        read_all(&mut r.body).await.unwrap()
                    })
                })
                .collect();
            for t in tasks {
                assert_eq!(t.await.unwrap(), b"slow");
            }
            // Six 100 ms calls, at most two at a time: three rounds, not one and not six.
            let took = rt.now() - start;
            assert!(
                took >= Duration::from_millis(300) && took < Duration::from_millis(600),
                "{took:?}"
            );
            assert_eq!(c.open_streams(), 0);
        })
        .await
    });
}

#[test]
fn dropping_a_call_resets_the_stream_and_drops_the_handler() {
    let (dropped_count, finished) = sim(|rt| async move {
        let (finished, dropped) = with_server(rt, Limits::default(), |rt, addr, _| async move {
            let c = Client::connect(&rt, addr, Limits::default()).await.unwrap();
            // Waiting for the response, then giving up: the future is dropped.
            let call = c.send(request("GET", "/wait", Body::empty()));
            match race(call, rt.sleep(Duration::from_millis(50))).await {
                Either::Left(_) => panic!("the handler never answers"),
                Either::Right(()) => {}
            }
            rt.sleep(Duration::from_millis(50)).await;
            // The connection is still usable.
            let mut r = c
                .send(request("GET", "/stream", Body::empty()))
                .await
                .unwrap();
            read_all(&mut r.body).await.unwrap() == b"item 0;item 1;item 2;"
        })
        .await;
        (dropped.0.get(), finished)
    });
    assert_eq!(dropped_count, 1, "the server dropped the handler");
    assert!(finished);
}

#[test]
fn a_server_reset_has_its_code() {
    sim(|rt| async move {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let c = Client::connect(&rt, addr, Limits::default()).await.unwrap();
            let mut r = c
                .send(request("GET", "/fail", Body::empty()))
                .await
                .unwrap();
            assert_eq!(r.status, 200);
            let mut got = Vec::new();
            let err = loop {
                match r.body.chunk().await {
                    Some(Ok(p)) => got.extend_from_slice(&p),
                    Some(Err(e)) => break e,
                    None => panic!("the content must fail"),
                }
            };
            assert_eq!(got, b"partial");
            assert_eq!(err, BodyError::Reset(code::INTERNAL_ERROR));
            assert!(r.body.trailers().is_none());
        })
        .await
    });
}

#[test]
fn goaway_refuses_new_streams_and_a_closed_connection_fails_calls() {
    sim(|rt| async move {
        let (c, _) = with_server(
            rt.clone(),
            Limits::default(),
            |rt, addr, shutdown| async move {
                let c = Client::connect(&rt, addr, Limits::default()).await.unwrap();
                let mut r = c
                    .send(request("GET", "/stream", Body::empty()))
                    .await
                    .unwrap();
                read_all(&mut r.body).await.unwrap();
                // Shutdown sends GOAWAY: the client stops starting streams.
                shutdown.trigger();
                rt.sleep(Duration::from_millis(10)).await;
                assert!(c.is_closed());
                // The server, with no stream open, may also have closed the connection already.
                let e = c
                    .send(request("GET", "/stream", Body::empty()))
                    .await
                    .unwrap_err();
                assert!(
                    matches!(
                        e,
                        ClientError::Reset(code::REFUSED_STREAM) | ClientError::Closed(_)
                    ),
                    "{e:?}"
                );
                c
            },
        )
        .await;
        // After the server has gone, calls fail too.
        let e = c
            .send(request("GET", "/stream", Body::empty()))
            .await
            .unwrap_err();
        assert!(
            matches!(
                e,
                ClientError::Reset(code::REFUSED_STREAM) | ClientError::Closed(_)
            ),
            "{e:?}"
        );
        assert!(matches!(
            c.send(request("BAD METHOD", "/x", Body::empty())).await,
            Err(ClientError::BadRequest(_))
                | Err(ClientError::Reset(_))
                | Err(ClientError::Closed(_))
        ));
    });
}

#[test]
fn invalid_request_fields_are_refused_before_sending() {
    sim(|rt| async move {
        with_server(rt, Limits::default(), |rt, addr, _| async move {
            let c = Client::connect(&rt, addr, Limits::default()).await.unwrap();
            let e = c
                .send(request("GE T", "/stream", Body::empty()))
                .await
                .unwrap_err();
            assert!(matches!(e, ClientError::BadRequest(_)), "{e:?}");
            let mut req = request("GET", "/stream", Body::empty());
            req.headers.append("x-bad", b"a\r\nb".to_vec());
            assert!(matches!(c.send(req).await, Err(ClientError::BadRequest(_))));
            let mut req = request("GET", "/stream", Body::empty());
            req.headers.append("te", b"gzip".to_vec());
            assert!(matches!(c.send(req).await, Err(ClientError::BadRequest(_))));
            assert_eq!(c.open_streams(), 0);
        })
        .await
    });
}

#[test]
fn each_request_can_have_its_own_content_limit() {
    sim(|rt| async move {
        // `/echo` with `x-unlimited` has no total limit; every other request keeps 1000 bytes.
        let hook: BodyLimit = Rc::new(|method: &str, path: &str, headers: &Headers| {
            if method == "POST" && path == "/echo" && headers.get("x-unlimited").is_some() {
                None
            } else {
                Some(1000)
            }
        });
        with_server_limited(
            rt,
            Limits::default(),
            Some(hook),
            |rt, addr, _| async move {
                let c = Client::connect(&rt, addr, Limits::default()).await.unwrap();
                let big = vec![7u8; 5000];
                let mut req = request("POST", "/echo", Body::from(big.clone()));
                req.headers.append("x-unlimited", b"1".to_vec());
                let mut r = c.send(req).await.unwrap();
                assert_eq!(read_all(&mut r.body).await.unwrap(), big);
                // Over the limit with a declared length: 413 before the handler runs.
                let r = c
                    .send(request("POST", "/echo", Body::from(big.clone())))
                    .await
                    .unwrap();
                assert_eq!(r.status, 413);
                // HTTP/1.1 follows the same hook.
                let mut h1 = H1Client::connect(&rt, addr).await.unwrap();
                let mut post = ClientRequest::get("/echo", "test");
                post.method = "POST".into();
                post.body = arch_http::client::ClientBody::Bytes(big);
                assert_eq!(h1.send(&post).await.unwrap().status, 413);
            },
        )
        .await
    });
}
