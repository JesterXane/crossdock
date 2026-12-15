//! Calls (decisions 33 to 38; wiki ARCH-Contract-IDL-Format, "Rust wire API"): the call context, the `Channel` and
//! `Call` traits a transport implements, item sinks and streams, and the `Service` trait `arch-rpc` routes to. The
//! helpers below are what generated clients and dispatch call, so the rules of wiki ARCH-RPC-Format live here once.
//!
//! Futures are not `Send`: crossdb-rt runs each core's tasks on that core (decision 33).

use std::cell::{Cell, RefCell};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use arch_json::Value;
use crossdb_types::uuid::Uuid;

use crate::codec::{
    Codec, Field, RecordCodec, ResultReply, decode, decode_json, encode, json_limits,
};
use crate::frame::{Failure, Status};
use crate::meta::Metadata;

/// A boxed future that stays on its core.
pub type LocalBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// The failure of a method with `! E` (decision 34): the contract error, or a transport status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError<E> {
    Contract(E),
    Status(Failure),
}

impl<E> From<Failure> for CallError<E> {
    fn from(f: Failure) -> CallError<E> {
        CallError::Status(f)
    }
}

impl<E: fmt::Debug> fmt::Display for CallError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CallError::Contract(e) => write!(f, "contract error: {e:?}"),
            CallError::Status(s) => write!(f, "{s}"),
        }
    }
}

impl<E: fmt::Debug> std::error::Error for CallError<E> {}

// ---------------------------------------------------------------------------------------------------------------
// The call context

#[derive(Default)]
struct CancelInner {
    fired: Cell<bool>,
    wakers: RefCell<Vec<Waker>>,
}

/// A one-shot cancellation signal, shared by its clones.
#[derive(Clone, Default)]
pub struct Cancel(Rc<CancelInner>);

impl fmt::Debug for Cancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Cancel({})", self.is_cancelled())
    }
}

impl Cancel {
    pub fn new() -> Cancel {
        Cancel::default()
    }

    /// Fires the signal: every [`Cancel::cancelled`] future completes. The transport calls it.
    pub fn fire(&self) {
        self.0.fired.set(true);
        for w in self.0.wakers.borrow_mut().drain(..) {
            w.wake();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.fired.get()
    }

    /// Completes once the signal has fired.
    pub fn cancelled(&self) -> Cancelled {
        Cancelled(self.clone())
    }
}

/// The future of [`Cancel::cancelled`].
pub struct Cancelled(Cancel);

impl Future for Cancelled {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0.is_cancelled() {
            return Poll::Ready(());
        }
        let mut w = self.0.0.wakers.borrow_mut();
        if !w.iter().any(|x| x.will_wake(cx.waker())) {
            w.push(cx.waker().clone());
        }
        Poll::Pending
    }
}

/// What a call carries: its deadline, its cancellation signal and its metadata (wiki ARCH-RPC-Format, "Deadlines and
/// cancellation" and "Metadata"). A handler passes its own context to the calls it makes, so its deadline and
/// cancellation carry on to them.
#[derive(Debug, Clone, Default)]
pub struct CallContext {
    deadline: Option<Duration>,
    cancel: Cancel,
    metadata: Metadata,
    /// Strict mode's call counter (ARCH 8, decisions 9, 21 and 25); `None` when strict mode is off.
    scope: Option<Rc<CallScope>>,
}

/// Strict mode's count of the calls made within one call context (ARCH 8, decision 25): one inbound call, or a scope a
/// test opens. Shared by the clones of the context the handler passes on.
#[derive(Debug, Default)]
pub struct CallScope {
    calls: RefCell<Vec<&'static str>>,
}

impl CallScope {
    /// Counts one call to `path`. A method that is not `@batch`, called a second time in the same scope, is a chatty
    /// call: `FAILED_PRECONDITION` (decision 24), and the call is not made.
    pub fn count(&self, path: &'static str, batch: bool) -> Result<(), Failure> {
        let mut calls = self.calls.borrow_mut();
        if !batch && calls.contains(&path) {
            return Err(Failure::new(
                Status::FAILED_PRECONDITION,
                format!("chatty call: {path} called twice in one call context"),
            ));
        }
        if !calls.contains(&path) {
            calls.push(path);
        }
        Ok(())
    }
}

impl CallContext {
    /// No deadline, a fresh signal and no metadata.
    pub fn new() -> CallContext {
        CallContext::default()
    }

    /// The deadline, on the runtime's monotonic clock: the time since the runtime started (`Runtime::now`).
    pub fn with_deadline(mut self, deadline: Duration) -> CallContext {
        self.deadline = Some(deadline);
        self
    }

    pub fn with_cancel(mut self, cancel: Cancel) -> CallContext {
        self.cancel = cancel;
        self
    }

    pub fn with_metadata(mut self, metadata: Metadata) -> CallContext {
        self.metadata = metadata;
        self
    }

    pub fn deadline(&self) -> Option<Duration> {
        self.deadline
    }

    pub fn cancel(&self) -> &Cancel {
        &self.cancel
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    /// Turns strict mode's call counter on, with a fresh count: what a strict server gives each handler, the strict
    /// in-process adapter gives each callee, and a test opens (decision 25).
    pub fn with_strict_scope(mut self) -> CallContext {
        self.scope = Some(Rc::new(CallScope::default()));
        self
    }

    /// The same context with strict mode's counter off.
    pub fn without_strict_scope(mut self) -> CallContext {
        self.scope = None;
        self
    }

    /// Whether strict mode's call counter is on.
    pub fn is_strict(&self) -> bool {
        self.scope.is_some()
    }

    /// Counts a call made with this context, when strict mode is on ([`CallScope::count`]).
    pub fn count_call(&self, path: &'static str, batch: bool) -> Result<(), Failure> {
        match &self.scope {
            Some(s) => s.count(path, batch),
            None => Ok(()),
        }
    }
}

/// A monotonic clock: the time since the runtime started, the clock call deadlines are on (`Runtime::now`).
pub trait Clock {
    fn now(&self) -> Duration;
}

/// The minimum budget (wiki ARCH-RPC-Format, "Deadlines and cancellation", revision 1.1): a call whose deadline has
/// passed, or whose time left is less than `min_budget`, fails with `DEADLINE_EXCEEDED` before anything is sent. A
/// call with no deadline always passes. Returns the time left, when there is a deadline.
pub fn check_budget(
    ctx: &CallContext,
    now: Duration,
    min_budget: Duration,
) -> Result<Option<Duration>, Failure> {
    let Some(d) = ctx.deadline() else {
        return Ok(None);
    };
    let left = d.saturating_sub(now);
    if left.is_zero() {
        return Err(Failure::new(
            Status::DEADLINE_EXCEEDED,
            "the deadline passed before the call started",
        ));
    }
    if left < min_budget {
        return Err(Failure::new(
            Status::DEADLINE_EXCEEDED,
            format!(
                "{} ms left, less than the minimum budget of {} ms; the call was not sent",
                left.as_millis(),
                min_budget.as_millis()
            ),
        ));
    }
    Ok(Some(left))
}

// ---------------------------------------------------------------------------------------------------------------
// Transports

/// What a client asks a channel to open.
#[derive(Debug, Clone, Copy)]
pub struct CallStart<'a> {
    /// `/<package>.<Service>/<method>`.
    pub path: &'static str,
    pub ctx: &'a CallContext,
    /// For an `@command` method, its parameter 1, sent as `idempotency-key`; `None` otherwise.
    pub idempotency_key: Option<Uuid>,
    /// Whether the method is `@batch` (IDL format 3): strict mode's chatty-call counter allows it more than once.
    pub batch: bool,
}

/// One open call, at either end. Messages are cxw records; the transport frames them.
pub trait Call {
    /// Sends one message, waiting for flow control.
    fn send(&mut self, message: Vec<u8>) -> LocalBoxFuture<'_, Result<(), Failure>>;
    /// Ends this side's messages.
    fn close(&mut self) -> LocalBoxFuture<'_, Result<(), Failure>>;
    /// The peer's next message; `None` at the end of its messages; or the failure the call ended with.
    fn recv(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, Failure>>>;
}

/// The client side of a transport.
pub trait Channel {
    fn start<'a>(
        &'a self,
        call: CallStart<'a>,
    ) -> LocalBoxFuture<'a, Result<Box<dyn Call + 'a>, Failure>>;
}

impl<C: Channel + ?Sized> Channel for &C {
    fn start<'a>(
        &'a self,
        call: CallStart<'a>,
    ) -> LocalBoxFuture<'a, Result<Box<dyn Call + 'a>, Failure>> {
        (**self).start(call)
    }
}

impl<C: Channel + ?Sized> Channel for Rc<C> {
    fn start<'a>(
        &'a self,
        call: CallStart<'a>,
    ) -> LocalBoxFuture<'a, Result<Box<dyn Call + 'a>, Failure>> {
        (**self).start(call)
    }
}

enum Held<'c> {
    Borrowed(&'c mut (dyn Call + 'c)),
    Owned(Box<dyn Call + 'c>),
}

impl<'c> Held<'c> {
    fn get(&mut self) -> &mut (dyn Call + 'c) {
        match self {
            Held::Borrowed(c) => &mut **c,
            Held::Owned(c) => &mut **c,
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Items

/// Sends items (decision 35). For a `! E` method it sends the success head before the first item (decision 36).
pub struct ItemSink<'c, T> {
    call: Held<'c>,
    codec: &'c dyn RecordCodec<T>,
    head_pending: bool,
    sent: u64,
    /// The status of an item this end can't write: `INTERNAL` on a server, `INVALID_ARGUMENT` on a client.
    refused: Status,
}

impl<'c, T> ItemSink<'c, T> {
    fn new(
        call: Held<'c>,
        codec: &'c dyn RecordCodec<T>,
        head: bool,
        refused: Status,
    ) -> ItemSink<'c, T> {
        ItemSink {
            call,
            codec,
            head_pending: head,
            sent: 0,
            refused,
        }
    }

    /// Sends one item.
    pub async fn send(&mut self, item: T) -> Result<(), Failure> {
        let bytes = encode(self.codec, &item)
            .map_err(|e| Failure::new(self.refused, format!("an item: {e}")))?;
        if self.head_pending {
            self.head_pending = false;
            self.call.get().send(Vec::new()).await?;
        }
        self.call.get().send(bytes).await?;
        self.sent += 1;
        Ok(())
    }

    /// The number of items sent.
    pub fn sent(&self) -> u64 {
        self.sent
    }
}

/// Reads items (decision 35).
pub struct ItemStream<'c, T> {
    call: Held<'c>,
    codec: &'c dyn RecordCodec<T>,
    done: bool,
    /// The status of an item this end can't read: `INVALID_ARGUMENT` on a server, `INTERNAL` on a client.
    refused: Status,
}

impl<'c, T> ItemStream<'c, T> {
    fn new(call: Held<'c>, codec: &'c dyn RecordCodec<T>, refused: Status) -> ItemStream<'c, T> {
        ItemStream {
            call,
            codec,
            done: false,
            refused,
        }
    }

    /// The next item; `None` once the items have ended or after a failure.
    pub async fn next(&mut self) -> Option<Result<T, Failure>> {
        if self.done {
            return None;
        }
        let r = match self.call.get().recv().await {
            None => None,
            Some(Err(f)) => Some(Err(f)),
            Some(Ok(m)) => Some(
                decode(self.codec, &m)
                    .map_err(|e| Failure::new(self.refused, format!("an item: {e}"))),
            ),
        };
        if !matches!(r, Some(Ok(_))) {
            self.done = true;
        }
        r
    }
}

/// A client-streaming call, as its client sees it: send the items, then finish.
pub struct ClientStream<'c, T, R> {
    items: ItemSink<'c, T>,
    reply: &'c dyn RecordCodec<R>,
}

impl<'c, T, R> ClientStream<'c, T, R> {
    /// The sink the items go to.
    pub fn items(&mut self) -> &mut ItemSink<'c, T> {
        &mut self.items
    }

    /// Ends the items and reads the reply.
    pub async fn finish(mut self) -> Result<R, Failure> {
        let call = self.items.call.get();
        call.close().await?;
        read_reply(call, self.reply).await
    }
}

impl<'c, T, V, E> ClientStream<'c, T, Result<V, E>> {
    /// [`ClientStream::finish`] for a `! E` method.
    pub async fn finish_checked(self) -> Result<V, CallError<E>> {
        checked(self.finish().await)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Client helpers, for generated clients

/// A `! E` result: `Result<Result<V, E>, Failure>` as `Result<V, CallError<E>>`.
pub fn checked<V, E>(r: Result<Result<V, E>, Failure>) -> Result<V, CallError<E>> {
    match r {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(CallError::Contract(e)),
        Err(f) => Err(CallError::Status(f)),
    }
}

fn request_bytes<Q>(codec: &dyn RecordCodec<Q>, request: &Q) -> Result<Vec<u8>, Failure> {
    encode(codec, request)
        .map_err(|e| Failure::new(Status::INVALID_ARGUMENT, format!("the request: {e}")))
}

/// Reads exactly one reply message, then the end; a reply this client can't decode is `INTERNAL`.
async fn read_reply<R>(
    call: &mut (dyn Call + '_),
    codec: &dyn RecordCodec<R>,
) -> Result<R, Failure> {
    let m = match call.recv().await {
        None => {
            return Err(Failure::new(
                Status::INTERNAL,
                "the call ended with no reply",
            ));
        }
        Some(r) => r?,
    };
    let v =
        decode(codec, &m).map_err(|e| Failure::new(Status::INTERNAL, format!("the reply: {e}")))?;
    match call.recv().await {
        None => Ok(v),
        Some(Err(f)) => Err(f),
        Some(Ok(_)) => Err(Failure::new(
            Status::INTERNAL,
            "more than one reply message",
        )),
    }
}

/// Opens a call and sends its one request message.
async fn open<'c, Q>(
    channel: &'c (impl Channel + ?Sized),
    start: CallStart<'c>,
    codec: &dyn RecordCodec<Q>,
    request: &Q,
) -> Result<Box<dyn Call + 'c>, Failure> {
    start.ctx.count_call(start.path, start.batch)?;
    let bytes = request_bytes(codec, request)?;
    let mut call = channel.start(start).await?;
    call.send(bytes).await?;
    call.close().await?;
    Ok(call)
}

/// A unary call.
pub async fn unary<Q, R>(
    channel: &(impl Channel + ?Sized),
    start: CallStart<'_>,
    request_codec: &dyn RecordCodec<Q>,
    request: &Q,
    reply_codec: &dyn RecordCodec<R>,
) -> Result<R, Failure> {
    let mut call = open(channel, start, request_codec, request).await?;
    read_reply(&mut *call, reply_codec).await
}

/// A server-streaming call of a method without `! E`.
pub async fn server_streaming<'c, Q, T>(
    channel: &'c (impl Channel + ?Sized),
    start: CallStart<'c>,
    request_codec: &dyn RecordCodec<Q>,
    request: &Q,
    item_codec: &'c dyn RecordCodec<T>,
) -> Result<ItemStream<'c, T>, Failure> {
    let call = open(channel, start, request_codec, request).await?;
    Ok(ItemStream::new(
        Held::Owned(call),
        item_codec,
        Status::INTERNAL,
    ))
}

/// A server-streaming call of a method with `! E`: reads the head first (decision 36).
pub async fn server_streaming_checked<'c, Q, T, E>(
    channel: &'c (impl Channel + ?Sized),
    start: CallStart<'c>,
    request_codec: &dyn RecordCodec<Q>,
    request: &Q,
    head_codec: &dyn RecordCodec<Result<(), E>>,
    item_codec: &'c dyn RecordCodec<T>,
) -> Result<ItemStream<'c, T>, CallError<E>> {
    let mut call = open(channel, start, request_codec, request).await?;
    let head = match call.recv().await {
        None => return Err(Failure::new(Status::INTERNAL, "the stream ended with no head").into()),
        Some(r) => r?,
    };
    match decode(head_codec, &head) {
        Err(e) => Err(Failure::new(Status::INTERNAL, format!("the stream head: {e}")).into()),
        Ok(Err(e)) => match call.recv().await {
            None => Err(CallError::Contract(e)),
            Some(Err(f)) => Err(f.into()),
            Some(Ok(_)) => Err(Failure::new(Status::INTERNAL, "items after an error head").into()),
        },
        Ok(Ok(())) => Ok(ItemStream::new(
            Held::Owned(call),
            item_codec,
            Status::INTERNAL,
        )),
    }
}

/// A client-streaming call.
pub async fn client_streaming<'c, T, R>(
    channel: &'c (impl Channel + ?Sized),
    start: CallStart<'c>,
    item_codec: &'c dyn RecordCodec<T>,
    reply_codec: &'c dyn RecordCodec<R>,
) -> Result<ClientStream<'c, T, R>, Failure> {
    start.ctx.count_call(start.path, start.batch)?;
    let call = channel.start(start).await?;
    Ok(ClientStream {
        items: ItemSink::new(
            Held::Owned(call),
            item_codec,
            false,
            Status::INVALID_ARGUMENT,
        ),
        reply: reply_codec,
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Server helpers, for generated dispatch

/// Reads exactly one request message (`INTERNAL` for none or two) and decodes it (`INVALID_ARGUMENT`).
pub async fn read_request<Q>(
    call: &mut (dyn Call + '_),
    codec: &dyn RecordCodec<Q>,
) -> Result<Q, Failure> {
    let m = match call.recv().await {
        None => return Err(Failure::new(Status::INTERNAL, "a request with no message")),
        Some(r) => r?,
    };
    match call.recv().await {
        None => {}
        Some(Err(f)) => return Err(f),
        Some(Ok(_)) => {
            return Err(Failure::new(
                Status::INTERNAL,
                "a request with more than one message",
            ));
        }
    }
    decode(codec, &m)
        .map_err(|e| Failure::new(Status::INVALID_ARGUMENT, format!("the request: {e}")))
}

/// Checks a command's `idempotency-key` header against its parameter 1 (wiki ARCH-RPC-Format, "Commands").
pub fn check_command_key(ctx: &CallContext, key: &Uuid) -> Result<(), Failure> {
    match ctx.metadata().idempotency_key {
        None => Err(Failure::new(
            Status::INVALID_ARGUMENT,
            "a command without an idempotency-key header",
        )),
        Some(k) if k != *key => Err(Failure::new(
            Status::INVALID_ARGUMENT,
            "the idempotency-key header differs from parameter 1",
        )),
        Some(_) => Ok(()),
    }
}

/// Sends the reply record; a reply the codec refuses to write is `INTERNAL`.
pub async fn send_reply<R>(
    call: &mut (dyn Call + '_),
    codec: &dyn RecordCodec<R>,
    reply: &R,
) -> Result<(), Failure> {
    let bytes = encode(codec, reply)
        .map_err(|e| Failure::new(Status::INTERNAL, format!("the reply: {e}")))?;
    call.send(bytes).await?;
    call.close().await
}

/// A handler's `Result<T, CallError<E>>` as the reply value `Result<T, E>`, or the status to end the call with.
pub fn split<T, E>(r: Result<T, CallError<E>>) -> Result<Result<T, E>, Failure> {
    match r {
        Ok(v) => Ok(Ok(v)),
        Err(CallError::Contract(e)) => Ok(Err(e)),
        Err(CallError::Status(f)) => Err(f),
    }
}

/// The sink a server-streaming handler sends into; `head` for a method with `! E`.
pub fn server_sink<'c, 'a: 'c, T>(
    call: &'c mut (dyn Call + 'a),
    codec: &'c dyn RecordCodec<T>,
    head: bool,
) -> ItemSink<'c, T> {
    let call: &'c mut (dyn Call + 'c) = call;
    ItemSink::new(Held::Borrowed(call), codec, head, Status::INTERNAL)
}

/// The stream a client-streaming handler reads.
pub fn server_stream<'c, 'a: 'c, T>(
    call: &'c mut (dyn Call + 'a),
    codec: &'c dyn RecordCodec<T>,
) -> ItemStream<'c, T> {
    let call: &'c mut (dyn Call + 'c) = call;
    ItemStream::new(Held::Borrowed(call), codec, Status::INVALID_ARGUMENT)
}

/// Ends a server-streaming call of a method without `! E`.
pub async fn end_stream<T>(
    mut sink: ItemSink<'_, T>,
    r: Result<(), Failure>,
) -> Result<(), Failure> {
    r?;
    sink.call.get().close().await
}

/// Ends a server-streaming call of a method with `! E` (decision 36): the success head when no item was sent, or the
/// error head when the handler failed before any item; an error after items is `INTERNAL`.
pub async fn end_stream_checked<T, E>(
    mut sink: ItemSink<'_, T>,
    head_codec: &dyn RecordCodec<Result<(), E>>,
    r: Result<(), CallError<E>>,
) -> Result<(), Failure> {
    match r {
        Ok(()) => {
            if sink.head_pending {
                sink.call.get().send(Vec::new()).await?;
            }
        }
        Err(CallError::Status(f)) => return Err(f),
        Err(CallError::Contract(e)) => {
            if !sink.head_pending {
                return Err(Failure::new(
                    Status::INTERNAL,
                    "a contract error after the stream's items",
                ));
            }
            let bytes = encode(head_codec, &Err(e))
                .map_err(|e| Failure::new(Status::INTERNAL, format!("the error head: {e}")))?;
            sink.call.get().send(bytes).await?;
        }
    }
    sink.call.get().close().await
}

/// The JSON debug mode's request: `INVALID_ARGUMENT` when it doesn't decode.
pub fn json_request<Q>(codec: &dyn RecordCodec<Q>, body: &[u8]) -> Result<Q, Failure> {
    decode_json(codec, body, &json_limits())
        .map_err(|e| Failure::new(Status::INVALID_ARGUMENT, format!("the request: {e}")))
}

/// What a JSON debug mode call gives: the result's JSON, a contract error's JSON, or a status.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonOutcome {
    Value(Value),
    ContractError(Value),
    Failed(Failure),
}

/// The outcome of a method without `! E`: the reply codec's JSON of the result.
pub fn json_outcome<R>(codec: &dyn RecordCodec<R>, r: Result<R, Failure>) -> JsonOutcome {
    match r {
        Err(f) => JsonOutcome::Failed(f),
        Ok(v) => match codec.to_json(&v) {
            Ok(j) => JsonOutcome::Value(j),
            Err(e) => {
                JsonOutcome::Failed(Failure::new(Status::INTERNAL, format!("the reply: {e}")))
            }
        },
    }
}

/// The outcome of a method with `! E`: the result's JSON, or the error's JSON for the problem details.
pub fn json_outcome_checked<T, E, FV: Field<T>, CE: Codec<E>>(
    reply: &ResultReply<FV, CE>,
    r: Result<T, CallError<E>>,
) -> JsonOutcome {
    let written = match split(r) {
        Err(f) => return JsonOutcome::Failed(f),
        Ok(Ok(v)) => reply
            .0
            .to_json(&v)
            .map(|j| JsonOutcome::Value(j.unwrap_or(Value::Null))),
        Ok(Err(e)) => reply.error_json(&e).map(JsonOutcome::ContractError),
    };
    written.unwrap_or_else(|e| {
        JsonOutcome::Failed(Failure::new(Status::INTERNAL, format!("the reply: {e}")))
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Services

/// The form of a method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Unary,
    ServerStreaming,
    ClientStreaming,
}

/// A method as `arch-rpc` routes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MethodInfo {
    pub name: &'static str,
    /// `/<package>.<Service>/<method>`.
    pub path: &'static str,
    pub kind: MethodKind,
    pub command: bool,
}

/// A service's dispatch: what `arch-rpc` routes calls to. Generated as `<Service>Service<S>`.
pub trait Service {
    fn methods(&self) -> &'static [MethodInfo];

    /// Runs method `method` (an index into [`Service::methods`]) on an open call. `Err` is the status to end the call
    /// with; `Ok` ends it with status 0.
    fn call<'a>(
        &'a self,
        method: usize,
        ctx: &'a CallContext,
        call: &'a mut (dyn Call + 'a),
    ) -> LocalBoxFuture<'a, Result<(), Failure>>;

    /// Runs a unary method in the JSON debug mode, on the request body.
    fn call_json<'a>(
        &'a self,
        method: usize,
        ctx: &'a CallContext,
        body: &'a [u8],
    ) -> LocalBoxFuture<'a, JsonOutcome>;
}

impl<S: Service + ?Sized> Service for Rc<S> {
    fn methods(&self) -> &'static [MethodInfo] {
        (**self).methods()
    }

    fn call<'a>(
        &'a self,
        method: usize,
        ctx: &'a CallContext,
        call: &'a mut (dyn Call + 'a),
    ) -> LocalBoxFuture<'a, Result<(), Failure>> {
        (**self).call(method, ctx, call)
    }

    fn call_json<'a>(
        &'a self,
        method: usize,
        ctx: &'a CallContext,
        body: &'a [u8],
    ) -> LocalBoxFuture<'a, JsonOutcome> {
        (**self).call_json(method, ctx, body)
    }
}

/// An in-memory channel to a [`Service`], for tests and demos without a transport. A call runs its handler when the
/// client closes its side, so the client's messages are all there first and the handler's sends never wait; items
/// reach the client after the handler returns. Deadlines are not enforced.
pub mod mem {
    use std::collections::VecDeque;

    use super::*;

    /// Routes each call to `service` by path.
    pub struct MemChannel<S> {
        service: S,
    }

    impl<S: Service> MemChannel<S> {
        pub fn new(service: S) -> MemChannel<S> {
            MemChannel { service }
        }

        pub fn service(&self) -> &S {
            &self.service
        }
    }

    impl<S: Service> Channel for MemChannel<S> {
        fn start<'a>(
            &'a self,
            start: CallStart<'a>,
        ) -> LocalBoxFuture<'a, Result<Box<dyn Call + 'a>, Failure>> {
            Box::pin(async move {
                let Some(index) = self
                    .service
                    .methods()
                    .iter()
                    .position(|m| m.path == start.path)
                else {
                    return Err(Failure::new(
                        Status::UNIMPLEMENTED,
                        format!("no method {}", start.path),
                    ));
                };
                // The handler sees what a remote server would read, and a strict caller's handler counts its own
                // calls (decision 25).
                let metadata = start.ctx.metadata().as_sent(start.idempotency_key.as_ref());
                let mut ctx = start.ctx.clone().with_metadata(metadata);
                if ctx.is_strict() {
                    ctx = ctx.with_strict_scope();
                }
                let call: Box<dyn Call + 'a> = Box::new(ClientEnd {
                    service: &self.service,
                    index,
                    ctx,
                    sent: VecDeque::new(),
                    replies: None,
                });
                Ok(call)
            })
        }
    }

    struct ClientEnd<'a, S> {
        service: &'a S,
        index: usize,
        ctx: CallContext,
        sent: VecDeque<Vec<u8>>,
        /// The handler's messages and its end, once it has run.
        replies: Option<Replies>,
    }

    /// The handler's messages, and how its call ended.
    type Replies = (VecDeque<Vec<u8>>, Result<(), Failure>);

    struct ServerEnd {
        received: VecDeque<Vec<u8>>,
        sent: VecDeque<Vec<u8>>,
    }

    impl Call for ServerEnd {
        fn send(&mut self, message: Vec<u8>) -> LocalBoxFuture<'_, Result<(), Failure>> {
            self.sent.push_back(message);
            Box::pin(async { Ok(()) })
        }

        fn close(&mut self) -> LocalBoxFuture<'_, Result<(), Failure>> {
            Box::pin(async { Ok(()) })
        }

        fn recv(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, Failure>>> {
            let m = self.received.pop_front().map(Ok);
            Box::pin(async move { m })
        }
    }

    impl<S: Service> Call for ClientEnd<'_, S> {
        fn send(&mut self, message: Vec<u8>) -> LocalBoxFuture<'_, Result<(), Failure>> {
            self.sent.push_back(message);
            Box::pin(async { Ok(()) })
        }

        fn close(&mut self) -> LocalBoxFuture<'_, Result<(), Failure>> {
            Box::pin(async move {
                if self.replies.is_none() {
                    let mut server = ServerEnd {
                        received: std::mem::take(&mut self.sent),
                        sent: VecDeque::new(),
                    };
                    let end = self.service.call(self.index, &self.ctx, &mut server).await;
                    // A failed call sends no reply message (Trailers-Only), as on the wire.
                    let sent = if end.is_ok()
                        || self.service.methods()[self.index].kind == MethodKind::ServerStreaming
                    {
                        server.sent
                    } else {
                        VecDeque::new()
                    };
                    self.replies = Some((sent, end));
                }
                Ok(())
            })
        }

        fn recv(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, Failure>>> {
            Box::pin(async move {
                let (messages, end) = self.replies.as_mut()?;
                match messages.pop_front() {
                    Some(m) => Some(Ok(m)),
                    None => match std::mem::replace(end, Ok(())) {
                        Ok(()) => None,
                        Err(f) => Some(Err(f)),
                    },
                }
            })
        }
    }

    /// Runs a future that never waits (as every [`MemChannel`] call is) to completion.
    pub fn block_on<F: Future>(f: F) -> F::Output {
        let mut f = std::pin::pin!(f);
        let mut cx = Context::from_waker(Waker::noop());
        match f.as_mut().poll(&mut cx) {
            Poll::Ready(v) => v,
            Poll::Pending => {
                panic!("block_on: the future waited, which a MemChannel call never does")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mem::{MemChannel, block_on};
    use super::*;
    use crate::codec::{Opt, Req, ResultReply, StreamHead, ValueReply};
    use crate::cxw::{Reader, Writer};
    use crate::{Codec, Error, Field};

    /// A record `{1: text}`, for the tests.
    struct Name;

    impl RecordCodec<String> for Name {
        fn write_body(&self, w: &mut Writer, v: &String) -> Result<(), Error> {
            Req(&crate::codec::Text).write_field(w, 1, v)
        }

        fn read_body(&self, r: &mut Reader<'_>) -> Result<String, Error> {
            let mut slot = None;
            while let Some((n, wt)) = r.next_field()? {
                match n {
                    1 => Req(&crate::codec::Text).read_field(r, 1, wt, &mut slot)?,
                    _ => r.skip(wt)?,
                }
            }
            Req(&crate::codec::Text).finish(slot, 1)
        }

        fn to_json(&self, v: &String) -> Result<Value, Error> {
            Ok(Value::Object(vec![(
                "name".to_owned(),
                crate::codec::Text.to_json(v)?,
            )]))
        }

        fn read_json(&self, v: &Value, depth: u32) -> Result<String, Error> {
            let m = crate::codec::members(v, &["name"])?;
            Req(&crate::codec::Text).read_json(m[0], depth)
        }
    }

    const ECHO: &str = "/t.T/echo";
    const LIST: &str = "/t.T/list";
    const COUNT: &str = "/t.T/count";
    const CMD: &str = "/t.T/cmd";
    const FAILS: &str = "/t.T/fails";

    struct T;

    const METHODS: &[MethodInfo] = &[
        MethodInfo {
            name: "echo",
            path: ECHO,
            kind: MethodKind::Unary,
            command: false,
        },
        MethodInfo {
            name: "list",
            path: LIST,
            kind: MethodKind::ServerStreaming,
            command: false,
        },
        MethodInfo {
            name: "count",
            path: COUNT,
            kind: MethodKind::ClientStreaming,
            command: false,
        },
        MethodInfo {
            name: "cmd",
            path: CMD,
            kind: MethodKind::Unary,
            command: true,
        },
        MethodInfo {
            name: "fails",
            path: FAILS,
            kind: MethodKind::ServerStreaming,
            command: false,
        },
    ];

    impl Service for T {
        fn methods(&self) -> &'static [MethodInfo] {
            METHODS
        }

        fn call<'a>(
            &'a self,
            method: usize,
            ctx: &'a CallContext,
            call: &'a mut (dyn Call + 'a),
        ) -> LocalBoxFuture<'a, Result<(), Failure>> {
            Box::pin(async move {
                match method {
                    0 => {
                        let name = read_request(call, &Name).await?;
                        let r: Result<String, CallError<String>> = if name.is_empty() {
                            Err(CallError::Contract("empty".into()))
                        } else {
                            Ok(name)
                        };
                        send_reply(
                            call,
                            &ResultReply(Req(crate::codec::Text), crate::codec::Text),
                            &split(r)?,
                        )
                        .await
                    }
                    1 | 4 => {
                        let name = read_request(call, &Name).await?;
                        let mut sink = server_sink(&mut *call, &Name, method == 4);
                        let mut r = Ok(());
                        for i in 0..name.len() {
                            if method == 4 && i == 1 {
                                r = Err(CallError::Contract("late".to_owned()));
                                break;
                            }
                            sink.send(name[..=i].to_owned()).await?;
                        }
                        if method == 4 && name.is_empty() {
                            r = Err(CallError::Contract("none".to_owned()));
                        }
                        end_stream_checked(sink, &StreamHead(crate::codec::Text), r).await
                    }
                    2 => {
                        let mut items = server_stream(&mut *call, &Name);
                        let mut n = 0i64;
                        while let Some(i) = items.next().await {
                            i?;
                            n += 1;
                        }
                        drop(items);
                        send_reply(call, &ValueReply(Req(crate::codec::Int64)), &n).await
                    }
                    _ => {
                        let key = Uuid([7; 16]);
                        check_command_key(ctx, &key)?;
                        read_request(call, &Name).await?;
                        send_reply(call, &ValueReply(Opt(crate::codec::Text)), &None).await
                    }
                }
            })
        }

        fn call_json<'a>(
            &'a self,
            _: usize,
            _: &'a CallContext,
            body: &'a [u8],
        ) -> LocalBoxFuture<'a, JsonOutcome> {
            Box::pin(async move {
                json_outcome(
                    &ValueReply(Req(crate::codec::Text)),
                    json_request(&Name, body),
                )
            })
        }
    }

    fn start<'a>(path: &'static str, ctx: &'a CallContext) -> CallStart<'a> {
        CallStart {
            path,
            ctx,
            idempotency_key: None,
            batch: false,
        }
    }

    #[test]
    fn a_unary_call_gives_the_value_or_the_contract_error() {
        let ch = MemChannel::new(T);
        let ctx = CallContext::new();
        let reply = ResultReply(Req(crate::codec::Text), crate::codec::Text);
        let r = block_on(unary(
            &ch,
            start(ECHO, &ctx),
            &Name,
            &"a".to_owned(),
            &reply,
        ));
        assert_eq!(checked(r), Ok("a".to_owned()));
        let r = block_on(unary(&ch, start(ECHO, &ctx), &Name, &String::new(), &reply));
        assert_eq!(checked(r), Err(CallError::Contract("empty".to_owned())));
        let r = block_on(unary(
            &ch,
            start("/t.T/nope", &ctx),
            &Name,
            &String::new(),
            &reply,
        ));
        assert_eq!(r.unwrap_err().status, Status::UNIMPLEMENTED);
    }

    #[test]
    fn items_flow_both_ways() {
        let ch = MemChannel::new(T);
        let ctx = CallContext::new();
        let mut s = block_on(server_streaming(
            &ch,
            start(LIST, &ctx),
            &Name,
            &"abc".to_owned(),
            &Name,
        ))
        .unwrap();
        let mut got = Vec::new();
        while let Some(i) = block_on(s.next()) {
            got.push(i.unwrap());
        }
        assert_eq!(got, ["a", "ab", "abc"]);

        let reply = ValueReply(Req(crate::codec::Int64));
        let mut c = block_on(client_streaming(&ch, start(COUNT, &ctx), &Name, &reply)).unwrap();
        for s in ["x", "y"] {
            block_on(c.items().send(s.to_owned())).unwrap();
        }
        assert_eq!(c.items().sent(), 2);
        assert_eq!(block_on(c.finish()), Ok(2));
    }

    #[test]
    fn a_stream_with_an_error_sends_its_head_first() {
        let ch = MemChannel::new(T);
        let ctx = CallContext::new();
        let head = StreamHead(crate::codec::Text);
        let go = |name: &str| {
            block_on(async {
                let mut s = server_streaming_checked(
                    &ch,
                    start(FAILS, &ctx),
                    &Name,
                    &name.to_owned(),
                    &head,
                    &Name,
                )
                .await?;
                let mut got = Vec::new();
                while let Some(i) = s.next().await {
                    got.push(i?);
                }
                Ok::<_, CallError<String>>(got)
            })
        };
        assert_eq!(go("a"), Ok(vec!["a".to_owned()]));
        assert_eq!(go(""), Err(CallError::Contract("none".to_owned())));
        // An error after items is INTERNAL; the client sees the item, then the status.
        let e = go("ab").unwrap_err();
        assert!(
            matches!(&e, CallError::Status(f) if f.status == Status::INTERNAL),
            "{e}"
        );
    }

    #[test]
    fn a_command_needs_its_key_header() {
        let ch = MemChannel::new(T);
        let ctx = CallContext::new();
        let reply = ValueReply(Opt(crate::codec::Text));
        let mut s = start(CMD, &ctx);
        let r = block_on(unary(&ch, s, &Name, &"a".to_owned(), &reply));
        assert_eq!(r.unwrap_err().status, Status::INVALID_ARGUMENT);
        s.idempotency_key = Some(Uuid([8; 16]));
        let r = block_on(unary(&ch, s, &Name, &"a".to_owned(), &reply));
        assert_eq!(r.unwrap_err().status, Status::INVALID_ARGUMENT);
        s.idempotency_key = Some(Uuid([7; 16]));
        assert_eq!(
            block_on(unary(&ch, s, &Name, &"a".to_owned(), &reply)),
            Ok(None)
        );
    }

    #[test]
    fn the_json_mode_refuses_a_bad_request_as_invalid_argument() {
        let ctx = CallContext::new();
        assert_eq!(
            block_on(T.call_json(0, &ctx, br#"{"name":"a"}"#)),
            JsonOutcome::Value(Value::String("a".to_owned()))
        );
        let JsonOutcome::Failed(f) = block_on(T.call_json(0, &ctx, br#"{"nom":"a"}"#)) else {
            panic!()
        };
        assert_eq!(f.status, Status::INVALID_ARGUMENT);
    }

    #[test]
    fn cancel_wakes_its_waiters() {
        let c = Cancel::new();
        let ctx = CallContext::new()
            .with_cancel(c.clone())
            .with_deadline(Duration::from_secs(1));
        assert!(!ctx.cancel().is_cancelled());
        let mut f = Box::pin(ctx.cancel().cancelled());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(f.as_mut().poll(&mut cx).is_pending());
        c.fire();
        assert!(f.as_mut().poll(&mut cx).is_ready());
        assert_eq!(ctx.deadline(), Some(Duration::from_secs(1)));
    }
}
