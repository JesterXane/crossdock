//! `arch-rpc` end to end (JAM-674, decisions 39 to 44): the generated `Catalog` client calls the generated dispatch
//! through `RpcChannel`, one multiplexed HTTP/2 connection, and `RpcServer` on `arch-http`'s server, over
//! crossdb-rt's simulated network. It covers every method form, contract errors, the idempotency key, deadlines and
//! cancellation on both ends, Trailers-Only, panics, oversized messages, the JSON debug mode and the HTTP-level
//! refusals (wiki ARCH-RPC-Format).
#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::Duration;

use arch_http::client::{ClientBody, ClientRequest, H1Client};
use arch_http::h2::Client;
use arch_http::server::serve;
use arch_http::{Body, Headers, Limits, Request, Response, ServerConfig, Shutdown, Version};
use arch_rpc::{
    GRPC_CXW, JSON, Options, RpcChannel, RpcProblem, RpcServer, http_status, problem_code,
};
use arch_wire::frame::{read_messages, write_message};
use arch_wire::{
    CallContext, CallError, Cancel, Failure, ItemSink, ItemStream, Metadata, Status, TraceParent,
};
use arch_wire_compile::{CatalogClient, CatalogServer, CatalogService};
use contract_kernel::{IdempotencyKey, Money};
use contract_sample::{CatalogError, Empty, Kind};
use crossdb_rt::{Runtime, SimConfig, SimRuntime};
use crossdb_types::num::Decimal;
use crossdb_types::uuid::Uuid;

const MISSING: &str = "00000000-0000-0000-0000-000000000001";
const ITEM: &str = "0190f1b2-0000-7000-8000-000000000002";

fn money(amount: &str, currency: &str) -> Money {
    Money {
        amount: Decimal::parse(amount).unwrap(),
        currency_code: currency.into(),
    }
}

/// What the handlers saw.
#[derive(Default)]
struct Seen {
    /// Handlers dropped before they finished.
    dropped: Cell<u32>,
    /// Handlers whose cancellation signal had fired when they were dropped.
    cancelled: Cell<u32>,
    /// The idempotency key in the metadata and in parameter 1 of `put`.
    keys: RefCell<Vec<(Option<Uuid>, Uuid)>>,
    /// Whether a handler saw a deadline.
    deadline: Cell<bool>,
    /// The metadata `ping` saw, and whether its context was strict (ARCH 8).
    pings: RefCell<Vec<(Metadata, bool)>>,
}

struct OnDrop<'a> {
    seen: &'a Seen,
    ctx: &'a CallContext,
    done: bool,
}

impl Drop for OnDrop<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.seen.dropped.set(self.seen.dropped.get() + 1);
            if self.ctx.cancel().is_cancelled() {
                self.seen.cancelled.set(self.seen.cancelled.get() + 1);
            }
        }
    }
}

struct Shop {
    rt: SimRuntime,
    seen: Rc<Seen>,
}

impl CatalogServer for Shop {
    async fn get(&self, _ctx: &CallContext, id: Uuid) -> Result<Money, CallError<CatalogError>> {
        if id == Uuid::parse(MISSING).unwrap() {
            return Err(CallError::Contract(CatalogError {
                reason: "no such item".into(),
            }));
        }
        Ok(money("12.5", "EUR"))
    }

    async fn find(
        &self,
        ctx: &CallContext,
        name: String,
        limit: Option<i32>,
    ) -> Result<Option<Money>, Failure> {
        self.seen.deadline.set(ctx.deadline().is_some());
        match name.as_str() {
            "none" => Ok(None),
            "panic" => panic!("the handler gave up"),
            "slow" => {
                let mut guard = OnDrop {
                    seen: &self.seen,
                    ctx,
                    done: false,
                };
                self.rt.sleep(Duration::from_secs(3600)).await;
                guard.done = true;
                Ok(None)
            }
            "fail" => Err(Failure::new(Status::NOT_FOUND, "no 100% match: é")),
            _ => Ok(Some(money(&limit.unwrap_or(0).to_string(), "USD"))),
        }
    }

    async fn names(&self, _ctx: &CallContext) -> Result<Vec<String>, CallError<Kind>> {
        Err(CallError::Contract(Kind::Labor))
    }

    async fn count(&self, _ctx: &CallContext, tags: Vec<String>) -> Result<i64, Failure> {
        Ok(tags.len() as i64)
    }

    async fn put(
        &self,
        ctx: &CallContext,
        key: IdempotencyKey,
        money: Money,
    ) -> Result<Money, CallError<CatalogError>> {
        self.seen
            .keys
            .borrow_mut()
            .push((ctx.metadata().idempotency_key, key.value));
        Ok(money)
    }

    async fn watch(
        &self,
        _ctx: &CallContext,
        name: String,
        items: &mut ItemSink<'_, Money>,
    ) -> Result<(), Failure> {
        for i in 1..=3 {
            items.send(money(&i.to_string(), &name)).await?;
        }
        Ok(())
    }

    async fn follow(
        &self,
        _ctx: &CallContext,
        name: String,
        items: &mut ItemSink<'_, Money>,
    ) -> Result<(), CallError<CatalogError>> {
        if name == "missing" {
            return Err(CallError::Contract(CatalogError {
                reason: "no such list".into(),
            }));
        }
        items.send(money("1", &name)).await?;
        items.send(money("2", &name)).await?;
        if name == "broken" {
            return Err(CallError::Status(Failure::new(
                Status::UNAVAILABLE,
                "the list went away",
            )));
        }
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

    async fn ping(&self, ctx: &CallContext) -> Result<Empty, Failure> {
        self.seen
            .pings
            .borrow_mut()
            .push((ctx.metadata().clone(), ctx.is_strict()));
        Ok(Empty {})
    }
}

/// Problems as a short text: the status and the problem's code, or the contract error's JSON.
fn problems() -> arch_rpc::ProblemRenderer {
    Rc::new(|p: RpcProblem| match p {
        RpcProblem::Contract(e) => {
            Response::with_body(422, "text/plain", format!("contract {}", e.to_text()))
        }
        RpcProblem::Failed(f) => Response::with_body(
            http_status(f.status),
            "text/plain",
            format!("{} {}", problem_code(f.status), f.message),
        ),
        RpcProblem::Refused { status, detail } => Response::with_body(status, "text/plain", detail),
    })
}

struct Ends {
    rt: SimRuntime,
    addr: SocketAddr,
    seen: Rc<Seen>,
}

impl Ends {
    async fn channel(&self) -> RpcChannel<SimRuntime> {
        self.channel_with(Options::default()).await
    }

    async fn channel_with(&self, options: Options) -> RpcChannel<SimRuntime> {
        RpcChannel::connect(&self.rt, self.addr, "catalog:80", options)
            .await
            .unwrap()
    }

    async fn h2(&self) -> Client<SimRuntime> {
        Client::connect(&self.rt, self.addr, Limits::default())
            .await
            .unwrap()
    }

    async fn h1(&self) -> H1Client<SimRuntime> {
        H1Client::connect(&self.rt, self.addr).await.unwrap()
    }
}

/// Runs `f` against a server for the `Catalog` service whose messages are at most `max_message_bytes`.
fn with_server<T: 'static, F, Fut>(max_message_bytes: usize, f: F) -> T
where
    F: FnOnce(Rc<Ends>) -> Fut + 'static,
    Fut: Future<Output = T> + 'static,
{
    with_server_options(
        Options {
            max_message_bytes,
            ..Options::default()
        },
        f,
    )
}

/// [`with_server`] with the server's options.
fn with_server_options<T: 'static, F, Fut>(options: Options, f: F) -> T
where
    F: FnOnce(Rc<Ends>) -> Fut + 'static,
    Fut: Future<Output = T> + 'static,
{
    SimRuntime::run(
        SimConfig {
            seed: 7,
            cores: 1,
            ..Default::default()
        },
        move |rt| async move {
            let seen = Rc::new(Seen::default());
            let mut rpc = RpcServer::new(rt.clone(), options, problems());
            rpc.add(Rc::new(CatalogService(Shop {
                rt: rt.clone(),
                seen: Rc::clone(&seen),
            })))
            .unwrap();
            let rpc = Rc::new(rpc);
            let listener = rt.listen("127.0.0.1:0".parse().unwrap()).unwrap();
            let addr = rt.listener_addr(&listener).unwrap();
            let shutdown = Shutdown::new();
            let handler = {
                let rpc = Rc::clone(&rpc);
                Rc::new(move |req: Request| {
                    if rpc.claims(&req.path, &req.headers) {
                        rpc.handle(req)
                    } else {
                        Box::pin(async { Response::with_body(404, "text/plain", "no route") })
                            as arch_http::LocalBoxFuture<'static, Response>
                    }
                })
            };
            let mut cfg = ServerConfig::new(handler, Rc::new(|| 784_111_777));
            cfg.drain = Duration::from_secs(1);
            let claims = Rc::clone(&rpc);
            cfg.body_limit = Some(Rc::new(move |_m: &str, path: &str, headers: &Headers| {
                if claims.claims(path, headers) {
                    None
                } else {
                    Some(1 << 20)
                }
            }));
            let server = {
                let rt2 = rt.clone();
                let s = shutdown.clone();
                rt.spawn(async move { serve(rt2, &listener, cfg, s).await })
            };
            let ends = Rc::new(Ends {
                rt: rt.clone(),
                addr,
                seen,
            });
            let out = f(ends).await;
            shutdown.trigger();
            server.await.unwrap().unwrap();
            out
        },
    )
    .output
    .unwrap()
}

fn rpc_request(path: &str, content_type: &str, extra: &[(&str, &str)], body: Vec<u8>) -> Request {
    let mut headers = Headers::new();
    headers.set("content-type", content_type);
    headers.set("te", "trailers");
    for (n, v) in extra {
        headers.set(n, *v);
    }
    Request {
        method: "POST".into(),
        path: path.into(),
        query: None,
        authority: Some("catalog:80".into()),
        version: Version::Http2,
        headers,
        body: Body::from(body),
    }
}

fn framed(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    write_message(&mut out, message);
    out
}

fn h1_post(path: &str, content_type: &str, body: &[u8]) -> ClientRequest {
    let mut r = ClientRequest::get(path, "catalog:80");
    r.method = "POST".into();
    r.headers.push(("content-type".into(), content_type.into()));
    r.body = ClientBody::Bytes(body.to_vec());
    r
}

fn status_of<T: std::fmt::Debug>(r: Result<T, Failure>) -> Status {
    r.unwrap_err().status
}

#[test]
fn unary_calls_return_values_and_contract_errors() {
    with_server(1 << 22, |ends| async move {
        let ch = ends.channel().await;
        let client = CatalogClient::new(ch);
        let ctx = CallContext::new();
        assert_eq!(
            client.get(&ctx, Uuid::parse(ITEM).unwrap()).await.unwrap(),
            money("12.5", "EUR")
        );
        assert_eq!(
            client.get(&ctx, Uuid::parse(MISSING).unwrap()).await,
            Err(CallError::Contract(CatalogError {
                reason: "no such item".into()
            }))
        );
        assert_eq!(
            client.names(&ctx).await,
            Err(CallError::Contract(Kind::Labor))
        );
        assert_eq!(
            client.find(&ctx, "x".into(), Some(7)).await.unwrap(),
            Some(money("7", "USD"))
        );
        assert_eq!(client.find(&ctx, "none".into(), None).await.unwrap(), None);
        assert_eq!(
            client
                .count(&ctx, vec!["a".into(), "b".into()])
                .await
                .unwrap(),
            2
        );
        assert_eq!(client.ping(&ctx).await.unwrap(), Empty {});
        // A status with a message that needs percent-encoding.
        let f = client.find(&ctx, "fail".into(), None).await.unwrap_err();
        assert_eq!(f, Failure::new(Status::NOT_FOUND, "no 100% match: é"));
        // The calls shared one connection.
        assert!(!client.channel().client().is_closed());
    });
}

#[test]
fn a_command_carries_its_idempotency_key() {
    with_server(1 << 22, |ends| async move {
        let client = CatalogClient::new(ends.channel().await);
        let key = Uuid::parse(ITEM).unwrap();
        let m = money("3", "GBP");
        let got = client
            .put(
                &CallContext::new(),
                IdempotencyKey { value: key },
                m.clone(),
            )
            .await
            .unwrap();
        assert_eq!(got, m);
        assert_eq!(*ends.seen.keys.borrow(), vec![(Some(key), key)]);
    });
}

#[test]
fn calls_run_concurrently_on_one_connection() {
    with_server(1 << 22, |ends| async move {
        let client = Rc::new(CatalogClient::new(ends.channel().await));
        let mut tasks = Vec::new();
        for i in 0..20 {
            let c = Rc::clone(&client);
            tasks.push(ends.rt.spawn(async move {
                c.find(&CallContext::new(), "x".into(), Some(i))
                    .await
                    .unwrap()
            }));
        }
        for (i, t) in tasks.into_iter().enumerate() {
            assert_eq!(t.await.unwrap(), Some(money(&i.to_string(), "USD")));
        }
    });
}

#[test]
fn items_stream_both_ways() {
    with_server(1 << 22, |ends| async move {
        let client = CatalogClient::new(ends.channel().await);
        let ctx = CallContext::new();
        let mut items = client.watch(&ctx, "EUR".into()).await.unwrap();
        let mut got = Vec::new();
        while let Some(m) = items.next().await {
            got.push(m.unwrap());
        }
        assert_eq!(
            got,
            vec![money("1", "EUR"), money("2", "EUR"), money("3", "EUR")]
        );
        drop(items);

        // With `! E`: the head, then the items; or the contract error instead of the head.
        let mut items = client.follow(&ctx, "CHF".into()).await.unwrap();
        assert_eq!(items.next().await.unwrap().unwrap(), money("1", "CHF"));
        assert_eq!(items.next().await.unwrap().unwrap(), money("2", "CHF"));
        assert!(items.next().await.is_none());
        drop(items);
        assert_eq!(
            client.follow(&ctx, "missing".into()).await.err(),
            Some(CallError::Contract(CatalogError {
                reason: "no such list".into()
            }))
        );
        // A status after some items ends the stream with that status.
        let mut items = client.follow(&ctx, "broken".into()).await.unwrap();
        assert!(items.next().await.unwrap().is_ok());
        assert!(items.next().await.unwrap().is_ok());
        let f = items.next().await.unwrap().unwrap_err();
        assert_eq!(f, Failure::new(Status::UNAVAILABLE, "the list went away"));
        assert!(items.next().await.is_none());
        drop(items);

        // Client streaming.
        let mut up = client.upload(&ctx).await.unwrap();
        for i in 0..5 {
            up.items().send(money(&i.to_string(), "EUR")).await.unwrap();
        }
        assert_eq!(up.finish().await.unwrap(), 5);
        let up = client.upload(&ctx).await.unwrap();
        assert_eq!(up.finish().await.unwrap(), 0);
    });
}

#[test]
fn deadlines_end_calls_on_both_ends() {
    with_server(1 << 22, |ends| async move {
        let client = CatalogClient::new(ends.channel().await);
        // The client's deadline: the call ends with DEADLINE_EXCEEDED, the stream is reset and the handler dropped.
        let ctx = CallContext::new().with_deadline(ends.rt.now() + Duration::from_millis(50));
        let started = ends.rt.now();
        assert_eq!(
            status_of(client.find(&ctx, "slow".into(), None).await),
            Status::DEADLINE_EXCEEDED
        );
        assert!(ends.rt.now() - started < Duration::from_secs(1));
        assert!(ends.seen.deadline.get());
        ends.rt.sleep(Duration::from_millis(10)).await;
        assert_eq!(ends.seen.dropped.get(), 1);
        assert_eq!(ends.seen.cancelled.get(), 1);

        // A deadline already past fails before the call is sent.
        let past = CallContext::new().with_deadline(ends.rt.now());
        assert_eq!(
            status_of(client.ping(&past).await),
            Status::DEADLINE_EXCEEDED
        );

        // The server's own deadline, from grpc-timeout, for a client that doesn't enforce one.
        let h2 = ends.h2().await;
        let req = rpc_request(
            "/sample.Catalog/find",
            GRPC_CXW,
            &[("grpc-timeout", "20m")],
            framed(&[0x0a, 0x04, b's', b'l', b'o', b'w']),
        );
        let mut resp = h2.send(req).await.unwrap();
        assert_eq!(resp.status, 200);
        let body = resp.body.bytes(1 << 20).await.unwrap();
        assert!(body.is_empty());
        let status = resp
            .headers
            .get_str("grpc-status")
            .map(str::to_string)
            .or_else(|| {
                resp.body
                    .trailers()
                    .and_then(|t| t.get_str("grpc-status").map(str::to_string))
            });
        assert_eq!(status.as_deref(), Some("4"));
        assert_eq!(ends.seen.dropped.get(), 2);

        // A grpc-timeout that is not valid.
        let req = rpc_request(
            "/sample.Catalog/ping",
            GRPC_CXW,
            &[("grpc-timeout", "soon")],
            framed(&[]),
        );
        let resp = h2.send(req).await.unwrap();
        assert_eq!(resp.headers.get_str("grpc-status"), Some("3"));
    });
}

#[test]
fn cancelling_a_call_drops_the_handler() {
    with_server(1 << 22, |ends| async move {
        let client = Rc::new(CatalogClient::new(ends.channel().await));
        let cancel = Cancel::new();
        let call = {
            let c = Rc::clone(&client);
            let cancel = cancel.clone();
            ends.rt.spawn(async move {
                let ctx = CallContext::new().with_cancel(cancel);
                c.find(&ctx, "slow".into(), None).await
            })
        };
        ends.rt.sleep(Duration::from_millis(20)).await;
        assert_eq!(ends.seen.dropped.get(), 0);
        cancel.fire();
        assert_eq!(status_of(call.await.unwrap()), Status::CANCELLED);
        ends.rt.sleep(Duration::from_millis(10)).await;
        assert_eq!(ends.seen.dropped.get(), 1);
        assert_eq!(ends.seen.cancelled.get(), 1);

        // Dropping the call's future does the same.
        let c = Rc::clone(&client);
        let call = ends.rt.spawn(async move {
            let _ = c.find(&CallContext::new(), "slow".into(), None).await;
        });
        ends.rt.sleep(Duration::from_millis(20)).await;
        call.abort();
        ends.rt.sleep(Duration::from_millis(10)).await;
        assert_eq!(ends.seen.dropped.get(), 2);

        // The connection still serves calls.
        assert_eq!(client.ping(&CallContext::new()).await.unwrap(), Empty {});
    });
}

#[test]
fn failures_before_a_reply_are_trailers_only() {
    with_server(64, |ends| async move {
        let client = CatalogClient::new(ends.channel().await);
        let ctx = CallContext::new();
        // A panic is INTERNAL, and the server keeps serving.
        let f = client.find(&ctx, "panic".into(), None).await.unwrap_err();
        assert_eq!(f, Failure::new(Status::INTERNAL, "the handler panicked"));
        assert_eq!(client.ping(&ctx).await.unwrap(), Empty {});
        // A request message over the server's limit is RESOURCE_EXHAUSTED.
        let big = vec!["x".repeat(100)];
        assert_eq!(
            status_of(client.count(&ctx, big).await),
            Status::RESOURCE_EXHAUSTED
        );

        // An unknown method: Trailers-Only UNIMPLEMENTED.
        let h2 = ends.h2().await;
        let mut resp = h2
            .send(rpc_request(
                "/sample.Catalog/nope",
                GRPC_CXW,
                &[],
                framed(&[]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.headers.get_str("content-type"), Some(GRPC_CXW));
        assert_eq!(resp.headers.get_str("grpc-status"), Some("12"));
        assert_eq!(
            resp.headers.get_str("grpc-message"),
            Some("no method /sample.Catalog/nope")
        );
        assert!(resp.body.bytes(1 << 20).await.unwrap().is_empty());

        // A success streams the reply, then the status in trailers.
        let mut resp = h2
            .send(rpc_request(
                "/sample.Catalog/ping",
                GRPC_CXW,
                &[],
                framed(&[]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.headers.get("grpc-status"), None);
        let body = resp.body.bytes(1 << 20).await.unwrap();
        // The reply record of `ping`: field 1, the empty `Empty` record.
        assert_eq!(read_messages(&body, 64).unwrap(), vec![vec![0x0a, 0x00]]);
        assert_eq!(
            resp.body.trailers().unwrap().get_str("grpc-status"),
            Some("0")
        );
    });
}

#[test]
fn the_json_debug_mode_answers_unary_calls() {
    with_server(1 << 22, |ends| async move {
        let mut h1 = ends.h1().await;
        let r = h1
            .send(&h1_post(
                "/sample.Catalog/get",
                JSON,
                format!("{{\"id\":\"{ITEM}\"}}").as_bytes(),
            ))
            .await
            .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.headers.get_str("content-type"), Some(JSON));
        assert_eq!(
            String::from_utf8(r.body).unwrap(),
            "{\"amount\":\"12.5000\",\"currency_code\":\"EUR\"}"
        );

        let r = h1
            .send(&h1_post(
                "/sample.Catalog/get",
                JSON,
                format!("{{\"id\":\"{MISSING}\"}}").as_bytes(),
            ))
            .await
            .unwrap();
        assert_eq!(r.status, 422);
        assert_eq!(
            String::from_utf8(r.body).unwrap(),
            "contract {\"reason\":\"no such item\"}"
        );

        let r = h1
            .send(&h1_post(
                "/sample.Catalog/find",
                JSON,
                b"{\"name\":\"none\"}",
            ))
            .await
            .unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, b"null".as_slice()));

        // A request that is not the record's JSON.
        let r = h1
            .send(&h1_post("/sample.Catalog/get", JSON, b"{\"id\":1}"))
            .await
            .unwrap();
        assert_eq!(r.status, 400);
        assert!(
            String::from_utf8(r.body)
                .unwrap()
                .starts_with("rpc-invalid-argument ")
        );

        // Streaming methods are binary only.
        let r = h1
            .send(&h1_post("/sample.Catalog/watch", JSON, b"{\"name\":\"x\"}"))
            .await
            .unwrap();
        assert_eq!(r.status, 415);

        // The JSON mode also works on HTTP/2.
        let h2 = ends.h2().await;
        let mut resp = h2
            .send(rpc_request(
                "/sample.Catalog/ping",
                JSON,
                &[],
                b"{}".to_vec(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body.bytes(1 << 20).await.unwrap(), b"{}");
    });
}

#[test]
fn requests_that_are_not_calls_are_refused_over_http() {
    with_server(1 << 22, |ends| async move {
        let mut h1 = ends.h1().await;
        // Binary calls need HTTP/2.
        let r = h1
            .send(&h1_post("/sample.Catalog/ping", GRPC_CXW, &framed(&[])))
            .await
            .unwrap();
        assert_eq!(r.status, 505);
        // RPC methods are called with POST.
        let r = h1
            .send(&ClientRequest::get("/sample.Catalog/ping", "catalog:80"))
            .await
            .unwrap();
        assert_eq!(r.status, 405);
        assert_eq!(r.headers.get_str("allow"), Some("POST"));
        // Another gRPC subtype, or another content type on an RPC path.
        let h2 = ends.h2().await;
        let resp = h2
            .send(rpc_request(
                "/sample.Catalog/ping",
                "application/grpc+proto",
                &[],
                framed(&[]),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status, 415);
        let resp = h2
            .send(rpc_request(
                "/sample.Catalog/ping",
                "text/plain",
                &[],
                Vec::new(),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status, 415);
        // Other paths are not the RPC server's.
        let r = h1
            .send(&ClientRequest::get("/health", "catalog:80"))
            .await
            .unwrap();
        assert_eq!(r.status, 404);
    });
}

/// Revision 1.1 (ARCH 8): the context fields cross the wire, and malformed ones are dropped.
#[test]
fn the_revision_1_1_context_fields_reach_the_handler() {
    with_server(1 << 22, |ends| async move {
        let client = CatalogClient::new(ends.channel().await);
        let sent = Metadata {
            traceparent: TraceParent::parse(
                "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            ),
            baggage: Some("tenantTier=gold, region=eu;p".into()),
            actor: Some("ops@example \"night\"".into()),
            correlation_id: Some("req-42".into()),
            tenant: Some("t-1".into()),
            cell: Some("cell-a".into()),
            ..Metadata::default()
        };
        client
            .ping(&CallContext::new().with_metadata(sent.clone()))
            .await
            .unwrap();
        // Raw headers a client didn't check: the bad ones are dropped, the call still succeeds.
        let h2 = ends.h2().await;
        let req = rpc_request(
            "/sample.Catalog/ping",
            GRPC_CXW,
            &[
                ("baggage", "k=v,"),
                ("crossdock-actor", "ops"),
                ("crossdock-correlation-id", "\"\""),
                ("crossdock-tenant", "\"t-2\""),
            ],
            framed(&[]),
        );
        let resp = h2.send(req).await.unwrap();
        assert_eq!(resp.status, 200);
        let pings = ends.seen.pings.borrow();
        assert_eq!(pings[0], (sent, false));
        let raw = &pings[1].0;
        assert_eq!(
            (&raw.baggage, &raw.actor, &raw.correlation_id),
            (&None, &None, &None)
        );
        assert_eq!(raw.tenant.as_deref(), Some("t-2"));
    });
}

/// The minimum budget (ARCH 8, decisions 6 and 20): a call with less time left than the channel's budget fails with
/// DEADLINE_EXCEEDED, and the server never sees it.
#[test]
fn a_call_with_less_than_the_minimum_budget_is_not_sent() {
    with_server(1 << 22, |ends| async move {
        let client = CatalogClient::new(
            ends.channel_with(Options {
                min_budget: Duration::from_millis(10),
                ..Options::default()
            })
            .await,
        );
        let short = CallContext::new().with_deadline(ends.rt.now() + Duration::from_millis(5));
        let e = client.ping(&short).await.unwrap_err();
        assert_eq!(e.status, Status::DEADLINE_EXCEEDED);
        assert!(
            e.message.contains("minimum budget of 10 ms"),
            "{}",
            e.message
        );
        assert!(ends.seen.pings.borrow().is_empty());
        let enough = CallContext::new().with_deadline(ends.rt.now() + Duration::from_millis(50));
        client.ping(&enough).await.unwrap();
        client.ping(&CallContext::new()).await.unwrap();
        assert_eq!(ends.seen.pings.borrow().len(), 2);
    });
}

/// Strict mode (ARCH 8, decisions 9, 21, 24 and 25): a strict server gives each handler its own count, and a strict
/// context refuses a second call to a method that is not `@batch` before it is sent.
#[test]
fn strict_mode_refuses_a_chatty_call_before_it_is_sent() {
    with_server_options(
        Options {
            strict: true,
            ..Options::default()
        },
        |ends| async move {
            let client = CatalogClient::new(ends.channel().await);
            let ctx = CallContext::new().with_strict_scope();
            client.ping(&ctx).await.unwrap();
            let e = client.ping(&ctx).await.unwrap_err();
            assert_eq!(e.status, Status::FAILED_PRECONDITION);
            assert_eq!(
                e.message,
                "chatty call: /sample.Catalog/ping called twice in one call context"
            );
            assert_eq!(ends.seen.pings.borrow().len(), 1);
            // The handler's context was strict, with its own count.
            assert!(ends.seen.pings.borrow()[0].1);
            // Another method, and a fresh context, are not chatty.
            assert_eq!(client.count(&ctx, vec![]).await.unwrap(), 0);
            client
                .ping(&CallContext::new().with_strict_scope())
                .await
                .unwrap();
        },
    );
}
