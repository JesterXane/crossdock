//! The server side (wiki ARCH-RPC-Format, "Transport", "Deadlines and cancellation" and "JSON debug mode").
//!
//! A binary call runs its handler (the service's generated dispatch) inside the response: the request's header
//! section is answered once the handler has sent its first message or ended. A call that fails before any message is
//! answered Trailers-Only; otherwise the messages stream as the response's content and the status follows in the
//! trailers. The handler is a future owned by the response, so when `arch-http` drops the response (the client reset
//! the stream, or the connection died; decision 40), the handler is dropped and the call's [`Cancel`] fires.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::{Future, poll_fn};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use arch_http::local::{Either, race};
use arch_http::{Body, BodyError, BodySource, Headers, LocalBoxFuture, Request, Response, Version};
use arch_wire::call::{Call, CallContext, Cancel, JsonOutcome, MethodInfo, MethodKind, Service};
use arch_wire::frame::{Deframer, parse_timeout, write_message};
use arch_wire::meta::{Metadata, Priority, TraceParent, parse_idempotency_key, parse_identity};
use arch_wire::{Failure, Status};
use crossdb_rt::Runtime;

use crate::{GRPC_CXW, JSON, Options, ProblemRenderer, RpcProblem, percent_encode};

/// Routes RPC calls to services by path (decision 44).
pub struct RpcServer<R: Runtime> {
    rt: R,
    options: Options,
    problems: ProblemRenderer,
    routes: HashMap<&'static str, (Rc<dyn Service>, usize)>,
}

/// The media type of `content-type`, lowercased, without parameters.
fn media_type(headers: &Headers) -> String {
    headers
        .get_str("content-type")
        .map(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default()
}

impl<R: Runtime> RpcServer<R> {
    /// A server with no services. `problems` renders the JSON debug mode's problems and the HTTP-level refusals.
    pub fn new(rt: R, options: Options, problems: ProblemRenderer) -> RpcServer<R> {
        RpcServer {
            rt,
            options,
            problems,
            routes: HashMap::new(),
        }
    }

    /// Adds a service. Fails if one of its paths is already served.
    pub fn add(&mut self, service: Rc<dyn Service>) -> Result<(), String> {
        let methods = service.methods();
        if let Some(m) = methods.iter().find(|m| self.routes.contains_key(m.path)) {
            return Err(format!("the RPC method {} is served twice", m.path));
        }
        for (i, m) in methods.iter().enumerate() {
            self.routes.insert(m.path, (Rc::clone(&service), i));
        }
        Ok(())
    }

    /// Every method served, by path.
    pub fn methods(&self) -> Vec<MethodInfo> {
        let mut v: Vec<MethodInfo> = self.routes.values().map(|(s, i)| s.methods()[*i]).collect();
        v.sort_by_key(|m| m.path);
        v
    }

    /// Whether this server answers a request: one whose content type is `application/grpc` with any subtype, or
    /// one whose path is a method served here. The chassis routes other requests to the module's routes.
    pub fn claims(&self, path: &str, headers: &Headers) -> bool {
        media_type(headers).starts_with("application/grpc") || self.routes.contains_key(path)
    }

    /// Answers a request this server [claims](RpcServer::claims).
    pub fn handle(&self, req: Request) -> LocalBoxFuture<'static, Response> {
        let ct = media_type(&req.headers);
        let route = self.routes.get(req.path.as_str()).cloned();
        let grpc = ct.starts_with("application/grpc");
        let problems = Rc::clone(&self.problems);
        let refused = move |status: u16, detail: String| {
            let mut r = problems(RpcProblem::Refused { status, detail });
            if status == 405 {
                r.headers.set("allow", "POST");
            }
            r
        };
        if req.method != "POST" {
            let r = refused(
                405,
                format!("RPC methods are called with POST, not {}", req.method),
            );
            return Box::pin(async move { r });
        }
        if grpc && ct != GRPC_CXW {
            let r = refused(
                415,
                format!("the content type {ct} is not served: use {GRPC_CXW} or {JSON}"),
            );
            return Box::pin(async move { r });
        }
        if grpc && req.version != Version::Http2 {
            let r = refused(
                505,
                format!(
                    "{GRPC_CXW} calls need HTTP/2; {} serves only the JSON debug mode",
                    req.version.as_str()
                ),
            );
            return Box::pin(async move { r });
        }
        if grpc {
            return match route {
                None => {
                    let f = Failure::new(Status::UNIMPLEMENTED, format!("no method {}", req.path));
                    Box::pin(async move { trailers_only(&f) })
                }
                Some((service, index)) => Box::pin(binary(
                    self.rt.clone(),
                    self.options.clone(),
                    service,
                    index,
                    req,
                )),
            };
        }
        match route {
            Some((service, index)) if ct == JSON => Box::pin(json(
                self.rt.clone(),
                self.options.clone(),
                Rc::clone(&self.problems),
                service,
                index,
                req,
            )),
            _ => {
                let r = refused(
                    415,
                    format!("the content type {ct:?} is not served: use {GRPC_CXW} or {JSON}"),
                );
                Box::pin(async move { r })
            }
        }
    }
}

/// The call's context from its header fields and the time it started: the deadline from `grpc-timeout` (on the
/// runtime's monotonic clock), and the metadata. `Err` for a `grpc-timeout` that is not valid.
fn context(now: Duration, headers: &Headers, cancel: Cancel) -> Result<CallContext, Failure> {
    let mut ctx = CallContext::new().with_cancel(cancel);
    if let Some(v) = headers.get("grpc-timeout") {
        let t = std::str::from_utf8(v)
            .ok()
            .and_then(parse_timeout)
            .ok_or_else(|| {
                Failure::new(
                    Status::INVALID_ARGUMENT,
                    format!("grpc-timeout {:?} is not valid", String::from_utf8_lossy(v)),
                )
            })?;
        ctx = ctx.with_deadline(now.saturating_add(t));
    }
    let metadata = Metadata {
        traceparent: headers.get_str("traceparent").and_then(TraceParent::parse),
        identity: headers.get("crossdock-identity").and_then(parse_identity),
        idempotency_key: headers
            .get_str("idempotency-key")
            .and_then(parse_idempotency_key),
        priority: headers
            .get_str("priority")
            .map(Priority::parse)
            .unwrap_or_default(),
    };
    Ok(ctx.with_metadata(metadata))
}

/// The trailer fields for how a call ended.
fn status_fields(headers: &mut Headers, end: &Result<(), Failure>) {
    match end {
        Ok(()) => headers.set("grpc-status", "0"),
        Err(f) => {
            headers.set("grpc-status", f.status.0.to_string());
            headers.set("grpc-message", percent_encode(&f.message));
        }
    }
}

/// A Trailers-Only response: one header section with the status, and no content.
fn trailers_only(f: &Failure) -> Response {
    let mut r = Response::new(200);
    r.headers.set("content-type", GRPC_CXW);
    status_fields(&mut r.headers, &Err(f.clone()));
    r
}

/// What a request body's failure means for the call.
fn body_failure(e: BodyError) -> Failure {
    match e {
        BodyError::Reset(_) | BodyError::Incomplete => {
            Failure::new(Status::CANCELLED, "the client ended the call")
        }
        BodyError::TooLarge { limit } => Failure::new(
            Status::RESOURCE_EXHAUSTED,
            format!("the request is over {limit} bytes"),
        ),
        BodyError::Malformed(m) => Failure::new(Status::INTERNAL, m),
    }
}

/// A handler's future: a panic becomes `Err(())`, so a handler that panics ends its call with `INTERNAL`; and if it is
/// dropped before it ends, the call's [`Cancel`] fires first, then the handler is dropped, so whatever the handler's
/// drop does (its own calls, guards) sees the call as cancelled (decision 40).
struct Handler<F> {
    work: Option<Pin<Box<F>>>,
    cancel: Cancel,
}

impl<F> Drop for Handler<F> {
    fn drop(&mut self) {
        if self.work.is_some() {
            self.cancel.fire();
        }
        self.work = None;
    }
}

impl<F: Future> Future for Handler<F> {
    type Output = Result<F::Output, ()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let Some(work) = self.work.as_mut() else {
            return Poll::Pending;
        };
        let out = match catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(cx))) {
            Ok(Poll::Ready(v)) => Ok(v),
            Ok(Poll::Pending) => return Poll::Pending,
            Err(_) => Err(()),
        };
        // Ended: dropping it now is not a cancellation.
        self.work = None;
        Poll::Ready(out)
    }
}

/// Runs `work` until the deadline, converting a panic into `INTERNAL`. `ctx`'s cancel fires if the handler is dropped
/// before it ends: this future was dropped, or the deadline passed.
async fn guarded<R: Runtime, T>(
    rt: &R,
    ctx: &CallContext,
    work: impl Future<Output = T>,
    on_failure: impl Fn(Failure) -> T,
) -> T {
    let work = Handler {
        work: Some(Box::pin(work)),
        cancel: ctx.cancel().clone(),
    };
    let out = match ctx.deadline() {
        None => work.await,
        Some(d) => {
            let left = d.saturating_sub(rt.now());
            match race(work, rt.sleep(left)).await {
                Either::Left(r) => r,
                Either::Right(()) => {
                    return on_failure(Failure::new(
                        Status::DEADLINE_EXCEEDED,
                        "the deadline passed before the handler finished",
                    ));
                }
            }
        }
    };
    match out {
        Ok(v) => v,
        Err(()) => on_failure(Failure::new(Status::INTERNAL, "the handler panicked")),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The binary mode

/// The messages a handler has sent and the response has not taken yet. It holds one: a handler's `send` waits until
/// the response has taken the previous message, which waits on HTTP/2 flow control.
#[derive(Default)]
struct Outbox {
    queue: VecDeque<Vec<u8>>,
    waker: Option<Waker>,
}

/// The server's end of a binary call.
struct ServerCall {
    body: Body,
    deframer: Deframer,
    ended: bool,
    failed: bool,
    max: usize,
    outbox: Rc<RefCell<Outbox>>,
}

impl Call for ServerCall {
    fn send(&mut self, message: Vec<u8>) -> LocalBoxFuture<'_, Result<(), Failure>> {
        Box::pin(async move {
            if message.len() > self.max {
                return Err(Failure::new(
                    Status::RESOURCE_EXHAUSTED,
                    format!(
                        "a reply of {} bytes is over the limit of {}",
                        message.len(),
                        self.max
                    ),
                ));
            }
            let mut framed = Vec::with_capacity(message.len() + 5);
            write_message(&mut framed, &message);
            let mut framed = Some(framed);
            poll_fn(|cx| {
                let mut o = self.outbox.borrow_mut();
                if o.queue.is_empty() {
                    o.queue.extend(framed.take());
                    Poll::Ready(Ok(()))
                } else {
                    o.waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            })
            .await
        })
    }

    fn close(&mut self) -> LocalBoxFuture<'_, Result<(), Failure>> {
        Box::pin(async { Ok(()) })
    }

    fn recv(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, Failure>>> {
        Box::pin(async move {
            if self.failed {
                return None;
            }
            loop {
                match self.deframer.next_message() {
                    Ok(Some(m)) => return Some(Ok(m)),
                    Ok(None) => {}
                    Err(f) => {
                        self.failed = true;
                        return Some(Err(f));
                    }
                }
                if self.ended {
                    return None;
                }
                match self.body.chunk().await {
                    Some(Ok(p)) => self.deframer.push(&p),
                    Some(Err(e)) => {
                        self.failed = true;
                        return Some(Err(body_failure(e)));
                    }
                    None => {
                        self.ended = true;
                        if let Err(f) = self.deframer.finish() {
                            self.failed = true;
                            return Some(Err(f));
                        }
                    }
                }
            }
        })
    }
}

/// Drives a binary call's handler and hands out its messages.
struct Driver {
    work: Option<LocalBoxFuture<'static, Result<(), Failure>>>,
    outbox: Rc<RefCell<Outbox>>,
    end: Option<Result<(), Failure>>,
}

impl Driver {
    fn poll_work(&mut self, cx: &mut Context<'_>) {
        if let Some(w) = self.work.as_mut()
            && let Poll::Ready(r) = w.as_mut().poll(cx)
        {
            self.end = Some(r);
            self.work = None;
        }
    }

    /// Ready once the handler has a message waiting or has ended.
    fn poll_first(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        if !self.outbox.borrow().queue.is_empty() || self.end.is_some() {
            return Poll::Ready(());
        }
        self.poll_work(cx);
        if !self.outbox.borrow().queue.is_empty() || self.end.is_some() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }

    /// The next framed message, or `None` once the handler has ended and every message is taken.
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Vec<u8>>> {
        let take = |d: &mut Driver| {
            let mut o = d.outbox.borrow_mut();
            let m = o.queue.pop_front();
            if m.is_some()
                && let Some(w) = o.waker.take()
            {
                w.wake();
            }
            m
        };
        if let Some(m) = take(self) {
            return Poll::Ready(Some(m));
        }
        if self.end.is_some() {
            return Poll::Ready(None);
        }
        self.poll_work(cx);
        if let Some(m) = take(self) {
            return Poll::Ready(Some(m));
        }
        if self.end.is_some() {
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    }
}

/// A binary call's response content: its messages, then the status as trailers.
struct CallBody {
    driver: Driver,
    trailers: Option<Headers>,
}

impl BodySource for CallBody {
    fn next(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, BodyError>>> {
        Box::pin(async move {
            match poll_fn(|cx| self.driver.poll_next(cx)).await {
                Some(m) => Some(Ok(m)),
                None => {
                    let mut t = Headers::new();
                    let end = self.driver.end.take().unwrap_or(Ok(()));
                    status_fields(&mut t, &end);
                    self.trailers = Some(t);
                    None
                }
            }
        })
    }

    fn trailers(&mut self) -> Option<Headers> {
        self.trailers.take()
    }
}

async fn binary<R: Runtime>(
    rt: R,
    options: Options,
    service: Rc<dyn Service>,
    index: usize,
    req: Request,
) -> Response {
    let cancel = Cancel::new();
    let ctx = match context(rt.now(), &req.headers, cancel) {
        Ok(c) => c,
        Err(f) => return trailers_only(&f),
    };
    let outbox = Rc::new(RefCell::new(Outbox::default()));
    let call = ServerCall {
        body: req.body,
        deframer: Deframer::new(options.max_message_bytes),
        ended: false,
        failed: false,
        max: options.max_message_bytes,
        outbox: Rc::clone(&outbox),
    };
    let work: LocalBoxFuture<'static, Result<(), Failure>> = {
        let rt = rt.clone();
        Box::pin(async move {
            let mut call = call;
            let work = service.call(index, &ctx, &mut call);
            guarded(&rt, &ctx, work, Err).await
        })
    };
    let mut driver = Driver {
        work: Some(work),
        outbox,
        end: None,
    };
    poll_fn(|cx| driver.poll_first(cx)).await;
    if let (true, Some(Err(f))) = (driver.outbox.borrow().queue.is_empty(), &driver.end) {
        return trailers_only(f);
    }
    let mut r = Response::new(200);
    r.headers.set("content-type", GRPC_CXW);
    r.body = Body::stream(CallBody {
        driver,
        trailers: None,
    });
    r
}

// ---------------------------------------------------------------------------------------------------------------
// The JSON debug mode

async fn json<R: Runtime>(
    rt: R,
    options: Options,
    problems: ProblemRenderer,
    service: Rc<dyn Service>,
    index: usize,
    mut req: Request,
) -> Response {
    let info = service.methods()[index];
    if info.kind != MethodKind::Unary {
        return problems(RpcProblem::Refused {
            status: 415,
            detail: format!(
                "{} is a streaming method; the JSON debug mode serves unary methods only",
                info.path
            ),
        });
    }
    let started = rt.now();
    let ctx = match context(started, &req.headers, Cancel::new()) {
        Ok(c) => c,
        Err(f) => return problems(RpcProblem::Failed(f)),
    };
    let body = match req.body.bytes(options.max_message_bytes as u64).await {
        Ok(b) => b,
        Err(e) => return problems(RpcProblem::Failed(body_failure(e))),
    };
    let outcome = guarded(
        &rt,
        &ctx,
        service.call_json(index, &ctx, &body),
        JsonOutcome::Failed,
    )
    .await;
    match outcome {
        JsonOutcome::Value(v) => Response::with_body(200, JSON, v.to_text()),
        JsonOutcome::ContractError(e) => problems(RpcProblem::Contract(e)),
        JsonOutcome::Failed(f) => problems(RpcProblem::Failed(f)),
    }
}
