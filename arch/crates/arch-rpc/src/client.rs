//! The client side (wiki ARCH-RPC-Format, "Request", "Response", "Status codes" and "Deadlines and cancellation"):
//! [`RpcChannel`], an [`arch_wire::Channel`] over one multiplexed HTTP/2 connection.
//!
//! Each call is one HTTP/2 stream. Its request is started on its own task, so the client can send messages while the
//! response's header section has not arrived (a client-streaming call is answered only at its end). The call's
//! deadline and cancellation are enforced here: when either comes first, the stream is dropped, which sends
//! RST_STREAM CANCEL, and the call ends with `DEADLINE_EXCEEDED` or `CANCELLED` without waiting for the server.

use std::io;
use std::net::SocketAddr;

use arch_http::h2::{Client, ClientError};
use arch_http::local::{Either, race};
use arch_http::{
    Body, BodyError, BodySender, Headers, Limits, LocalBoxFuture, Request, Response, Version,
};
use arch_wire::call::{Call, CallContext, CallStart, Channel};
use arch_wire::frame::{Deframer, format_timeout, write_message};
use arch_wire::meta::idempotency_key_text;
use arch_wire::{Failure, Status};
use crossdb_rt::{JoinHandle, Runtime};

use crate::{GRPC_CXW, Options, http_to_status, percent_decode, reset_status};

/// A channel to one peer over HTTP/2 (decision 44). Clones share the connection.
pub struct RpcChannel<R: Runtime> {
    rt: R,
    client: Client<R>,
    authority: String,
    options: Options,
}

impl<R: Runtime> Clone for RpcChannel<R> {
    fn clone(&self) -> RpcChannel<R> {
        RpcChannel {
            rt: self.rt.clone(),
            client: self.client.clone(),
            authority: self.authority.clone(),
            options: self.options.clone(),
        }
    }
}

impl<R: Runtime> RpcChannel<R> {
    /// Connects to `addr` with the default HTTP/2 limits. `authority` is sent as `:authority`, the peer's host and
    /// port.
    pub async fn connect(
        rt: &R,
        addr: SocketAddr,
        authority: &str,
        options: Options,
    ) -> io::Result<RpcChannel<R>> {
        let client = Client::connect(rt, addr, Limits::default()).await?;
        Ok(RpcChannel::new(rt, client, authority, options))
    }

    /// A channel on a connection the caller opened.
    pub fn new(rt: &R, client: Client<R>, authority: &str, options: Options) -> RpcChannel<R> {
        RpcChannel {
            rt: rt.clone(),
            client,
            authority: authority.to_string(),
            options,
        }
    }

    /// The HTTP/2 connection.
    pub fn client(&self) -> &Client<R> {
        &self.client
    }
}

/// The status of a failure before or instead of the response.
fn client_failure(e: &ClientError) -> Failure {
    match e {
        ClientError::Reset(code) => Failure::new(
            reset_status(*code),
            format!("the server reset the stream with error code {code}"),
        ),
        ClientError::Closed(m) => Failure::new(Status::UNAVAILABLE, m.clone()),
        ClientError::BadRequest(m) => Failure::new(Status::INTERNAL, m.clone()),
        ClientError::Malformed(m) => Failure::new(Status::INTERNAL, m.clone()),
    }
}

/// The status of a failure while the response's content is read.
fn body_failure(e: &BodyError) -> Failure {
    match e {
        BodyError::Reset(code) => Failure::new(
            reset_status(*code),
            format!("the server reset the stream with error code {code}"),
        ),
        BodyError::Incomplete => Failure::new(
            Status::UNAVAILABLE,
            "the connection closed before the call ended",
        ),
        BodyError::TooLarge { limit } => Failure::new(
            Status::RESOURCE_EXHAUSTED,
            format!("the reply is over {limit} bytes"),
        ),
        BodyError::Malformed(m) => Failure::new(Status::INTERNAL, m.clone()),
    }
}

/// The status in a header section or trailers: `None` if there is no `grpc-status`.
fn status_in(h: &Headers) -> Option<Result<(), Failure>> {
    let raw = h.get("grpc-status")?;
    let code = std::str::from_utf8(raw)
        .ok()
        .filter(|s| !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u32>().ok());
    Some(match code {
        None => Err(Failure::new(
            Status::INTERNAL,
            format!(
                "grpc-status {:?} is not a number",
                String::from_utf8_lossy(raw)
            ),
        )),
        Some(0) => Ok(()),
        Some(c) => Err(Failure::new(
            Status(c),
            h.get("grpc-message")
                .map(percent_decode)
                .unwrap_or_default(),
        )),
    })
}

impl<R: Runtime> Channel for RpcChannel<R> {
    fn start<'a>(
        &'a self,
        start: CallStart<'a>,
    ) -> LocalBoxFuture<'a, Result<Box<dyn Call + 'a>, Failure>> {
        Box::pin(async move {
            let ctx = start.ctx;
            if ctx.cancel().is_cancelled() {
                return Err(Failure::new(Status::CANCELLED, "the call was cancelled"));
            }
            let mut headers = Headers::new();
            headers.set("te", "trailers");
            headers.set("content-type", GRPC_CXW);
            if let Some(d) = ctx.deadline() {
                let left = d.saturating_sub(self.rt.now());
                if left.is_zero() {
                    return Err(Failure::new(
                        Status::DEADLINE_EXCEEDED,
                        "the deadline passed before the call started",
                    ));
                }
                headers.set("grpc-timeout", format_timeout(left));
            }
            let m = ctx.metadata();
            if let Some(t) = &m.traceparent {
                headers.set("traceparent", t.text());
            }
            if let Some(id) = &m.identity {
                headers.set("crossdock-identity", id.clone());
            }
            if let Some(key) = &start.idempotency_key {
                headers.set("idempotency-key", idempotency_key_text(key));
            }
            if let Some(p) = m.priority.text() {
                headers.set("priority", p);
            }
            let (tx, body) = Body::channel();
            let req = Request {
                method: "POST".into(),
                path: start.path.to_string(),
                query: None,
                authority: Some(self.authority.clone()),
                version: Version::Http2,
                headers,
                body,
            };
            let client = self.client.clone();
            let pending = self.rt.spawn(async move { client.send(req).await });
            let call: Box<dyn Call + 'a> = Box::new(ClientCall {
                rt: self.rt.clone(),
                ctx: ctx.clone(),
                tx: Some(tx),
                pending: Some(pending),
                response: None,
                deframer: Deframer::new(self.options.max_message_bytes),
                max: self.options.max_message_bytes,
                finished: false,
            });
            Ok(call)
        })
    }
}

/// The client's end of a call.
struct ClientCall<R: Runtime> {
    rt: R,
    ctx: CallContext,
    /// The request's content, until the client closes its side.
    tx: Option<BodySender>,
    /// The request, started on its own task, until its response's header section has arrived.
    pending: Option<JoinHandle<Result<Response, ClientError>>>,
    response: Option<Response>,
    deframer: Deframer,
    max: usize,
    /// The call has ended and its end was reported.
    finished: bool,
}

impl<R: Runtime> Drop for ClientCall<R> {
    fn drop(&mut self) {
        // Dropping the request's task or the response resets the stream with CANCEL if it is still open.
        if let Some(p) = self.pending.take() {
            p.abort();
        }
    }
}

/// What ended a wait first.
enum Stop {
    Deadline,
    Cancelled,
}

impl<R: Runtime> ClientCall<R> {
    /// Completes when the call's deadline passes or it is cancelled.
    async fn stopped(rt: &R, ctx: &CallContext) -> Stop {
        let cancelled = ctx.cancel().cancelled();
        match ctx.deadline() {
            None => {
                cancelled.await;
                Stop::Cancelled
            }
            Some(d) => {
                let left = d.saturating_sub(rt.now());
                match race(cancelled, rt.sleep(left)).await {
                    Either::Left(()) => Stop::Cancelled,
                    Either::Right(()) => Stop::Deadline,
                }
            }
        }
    }

    /// Ends the call locally: the stream is dropped (RST_STREAM CANCEL) and the failure is reported.
    fn stop(&mut self, why: Stop) -> Failure {
        self.finished = true;
        self.tx = None;
        if let Some(p) = self.pending.take() {
            p.abort();
        }
        self.response = None;
        match why {
            Stop::Deadline => Failure::new(Status::DEADLINE_EXCEEDED, "the deadline passed"),
            Stop::Cancelled => Failure::new(Status::CANCELLED, "the call was cancelled"),
        }
    }

    /// Waits for the response's header section; `Err` is how the call ended without one.
    async fn head(&mut self) -> Result<(), Failure> {
        if self.response.is_some() {
            return Ok(());
        }
        let Some(pending) = self.pending.as_mut() else {
            return Err(Failure::new(Status::INTERNAL, "the call has ended"));
        };
        let got = match race(pending, Self::stopped(&self.rt, &self.ctx)).await {
            Either::Left(r) => r,
            Either::Right(why) => return Err(self.stop(why)),
        };
        self.pending = None;
        let resp = match got {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => return Err(client_failure(&e)),
            Err(_) => return Err(Failure::new(Status::INTERNAL, "the call's task stopped")),
        };
        if resp.status != 200 {
            return Err(Failure::new(
                http_to_status(resp.status),
                format!("the server answered HTTP {}", resp.status),
            ));
        }
        let ct = resp.headers.get_str("content-type").map(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        });
        if ct.as_deref() != Some(GRPC_CXW) {
            return Err(Failure::new(
                Status::UNKNOWN,
                format!("the reply's content type is {ct:?}, not {GRPC_CXW}"),
            ));
        }
        self.response = Some(resp);
        Ok(())
    }
}

impl<R: Runtime> Call for ClientCall<R> {
    fn send(&mut self, message: Vec<u8>) -> LocalBoxFuture<'_, Result<(), Failure>> {
        Box::pin(async move {
            if message.len() > self.max {
                return Err(Failure::new(
                    Status::RESOURCE_EXHAUSTED,
                    format!(
                        "a message of {} bytes is over the limit of {}",
                        message.len(),
                        self.max
                    ),
                ));
            }
            let mut framed = Vec::with_capacity(message.len() + 5);
            write_message(&mut framed, &message);
            let Some(tx) = self.tx.as_ref() else {
                return Err(Failure::new(Status::INTERNAL, "the request side is closed"));
            };
            let sent = race(tx.send(framed), Self::stopped(&self.rt, &self.ctx)).await;
            match sent {
                Either::Left(Ok(())) => Ok(()),
                Either::Right(why) => Err(self.stop(why)),
                // The stream is gone: the server ended the call. Its status says why.
                Either::Left(Err(_)) => {
                    self.tx = None;
                    match self.recv().await {
                        Some(Err(f)) => Err(f),
                        _ => Err(Failure::new(
                            Status::INTERNAL,
                            "the server ended the call before the request",
                        )),
                    }
                }
            }
        })
    }

    fn close(&mut self) -> LocalBoxFuture<'_, Result<(), Failure>> {
        // Dropping the sender ends the request's content with END_STREAM.
        self.tx = None;
        Box::pin(async { Ok(()) })
    }

    fn recv(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, Failure>>> {
        Box::pin(async move {
            if self.finished {
                return None;
            }
            if let Err(f) = self.head().await {
                self.finished = true;
                return Some(Err(f));
            }
            // Trailers-Only: the status is in the header section and there is no content.
            let only = self.response.as_ref().and_then(|r| status_in(&r.headers));
            if let Some(end) = only {
                self.finished = true;
                self.response = None;
                return end.err().map(Err);
            }
            loop {
                match self.deframer.next_message() {
                    Ok(Some(m)) => return Some(Ok(m)),
                    Ok(None) => {}
                    Err(f) => {
                        self.finished = true;
                        self.response = None;
                        return Some(Err(f));
                    }
                }
                let Some(resp) = self.response.as_mut() else {
                    self.finished = true;
                    return None;
                };
                let piece = match race(resp.body.chunk(), Self::stopped(&self.rt, &self.ctx)).await
                {
                    Either::Left(p) => p,
                    Either::Right(why) => return Some(Err(self.stop(why))),
                };
                match piece {
                    Some(Ok(p)) => self.deframer.push(&p),
                    Some(Err(e)) => {
                        self.finished = true;
                        self.response = None;
                        return Some(Err(body_failure(&e)));
                    }
                    None => {
                        self.finished = true;
                        let trailers = resp.body.trailers();
                        self.response = None;
                        if let Err(f) = self.deframer.finish() {
                            return Some(Err(f));
                        }
                        return match trailers.as_ref().and_then(status_in) {
                            Some(Ok(())) => None,
                            Some(Err(f)) => Some(Err(f)),
                            None => Some(Err(Failure::new(
                                Status::INTERNAL,
                                "the reply ended without grpc-status",
                            ))),
                        };
                    }
                }
            }
        })
    }
}
