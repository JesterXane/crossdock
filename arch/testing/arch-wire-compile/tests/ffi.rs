//! `rpc-ffi/1` end to end (ARCH 8, JAM-675; wiki ARCH-RPC-FFI-Format): the generated `Catalog` client calls the
//! generated dispatch through the ABI's exports, called directly as a C caller would, on a host with its own runtime
//! thread. A test channel, `FfiChannel`, maps the client's calls onto `archrpc_call_*` and the completion queue. It
//! covers every method form, contract errors, the idempotency key, metadata, deadlines, cancellation, panics, the
//! limits, misuse, versions and the error record.

use std::future::pending;
use std::sync::Mutex;
use std::time::Duration;

use arch_rpc_ffi::abi::*;
use arch_rpc_ffi::exports::*;
use arch_wire::call::mem::block_on;
use arch_wire::call::{Call, CallStart, Channel, LocalBoxFuture};
use arch_wire::{
    CallContext, CallError, Failure, ItemSink, ItemStream, Metadata, Priority, Status, TraceParent,
};
use arch_wire_compile::{CatalogClient, CatalogServer, CatalogService};
use contract_kernel::{IdempotencyKey, Money};
use contract_sample::{CatalogError, Empty, Kind};
use crossdb_types::num::Decimal;
use crossdb_types::uuid::Uuid;

const MISSING: &str = "00000000-0000-0000-0000-000000000001";

/// A money value at scale 4, the scale its cxw codec writes, so a value reads back exactly as built.
fn money(amount: &str, currency: &str) -> Money {
    let (int, frac) = amount.split_once('.').unwrap_or((amount, ""));
    Money {
        amount: Decimal::parse(&format!("{int}.{frac:0<4}")).unwrap(),
        currency_code: currency.into(),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The service

/// What the handlers saw, across every host of the test binary. Each test tells its records apart by a label.
static PINGS: Mutex<Vec<(Metadata, bool)>> = Mutex::new(Vec::new());
/// `(label, cancelled)` for each `slow:<label>` handler dropped before it finished.
static DROPS: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());
/// The idempotency key in the metadata and in parameter 1 of `put`.
static KEYS: Mutex<Vec<(Option<Uuid>, Uuid)>> = Mutex::new(Vec::new());

struct OnDrop<'a> {
    label: String,
    ctx: &'a CallContext,
    done: bool,
}

impl Drop for OnDrop<'_> {
    fn drop(&mut self) {
        if !self.done {
            let cancelled = self.ctx.cancel().is_cancelled();
            DROPS
                .lock()
                .unwrap()
                .push((std::mem::take(&mut self.label), cancelled));
        }
    }
}

struct FfiShop;

impl CatalogServer for FfiShop {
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
        if let Some(label) = name.strip_prefix("slow:") {
            let mut guard = OnDrop {
                label: label.to_owned(),
                ctx,
                done: false,
            };
            pending::<()>().await;
            guard.done = true;
        }
        match name.as_str() {
            "none" => Ok(None),
            "panic" => panic!("the handler gave up"),
            "deadline" => Ok(ctx.deadline().map(|_| money("1", "DLN"))),
            "big" => Ok(Some(Money {
                amount: Decimal::parse("1").unwrap(),
                currency_code: "x".repeat(5 << 20),
            })),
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
        KEYS.lock()
            .unwrap()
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
        PINGS
            .lock()
            .unwrap()
            .push((ctx.metadata().clone(), ctx.deadline().is_some()));
        Ok(Empty {})
    }
}

fn make() -> Box<dyn arch_wire::Service> {
    Box::new(CatalogService(FfiShop))
}

// ---------------------------------------------------------------------------------------------------------------
// A host and a test channel over the exports

fn open_options() -> archrpc_open_options {
    archrpc_open_options {
        size: size_of::<archrpc_open_options>() as u32,
        abi_major: ARCHRPC_ABI_MAJOR,
        abi_minor: ARCHRPC_ABI_MINOR,
        ..archrpc_open_options::zeroed()
    }
}

/// An open host, closed on drop.
struct Host(*mut archrpc_host);

impl Host {
    fn open() -> Host {
        arch_rpc_ffi::register(make);
        let mut host = std::ptr::null_mut();
        // SAFETY: valid options and out pointer.
        let s = unsafe { archrpc_open(&open_options(), &mut host) };
        assert_eq!(s, ARCHRPC_OK, "{}", open_error());
        Host(host)
    }

    /// The host's error record for this thread.
    fn error(&self) -> (i32, String) {
        let mut info = archrpc_error_info {
            size: size_of::<archrpc_error_info>() as u32,
            ..archrpc_error_info::zeroed()
        };
        // SAFETY: a live host and a valid out struct.
        assert_eq!(unsafe { archrpc_host_error(self.0, &mut info) }, ARCHRPC_OK);
        (info.status, text(info.message, info.message_len))
    }

    fn start(&self, path: &str, options: &archrpc_call_options) -> Result<*mut archrpc_call, i32> {
        let mut call = std::ptr::null_mut();
        // SAFETY: a live host, a valid path, options and out pointer.
        let s = unsafe {
            archrpc_call_start(self.0, path.as_ptr(), path.len() as u64, options, &mut call)
        };
        if s == ARCHRPC_OK { Ok(call) } else { Err(s) }
    }

    /// Waits for and returns the next completion, copied.
    fn next(&self) -> Done {
        loop {
            let mut c = [archrpc_completion::zeroed(); 1];
            let mut n = 0;
            // SAFETY: a live host, one writable entry and a writable count.
            let s = unsafe { archrpc_poll(self.0, c.as_mut_ptr(), 1, &mut n) };
            assert_eq!(s, ARCHRPC_OK);
            if n == 1 {
                return Done::copy(&c[0]);
            }
            // SAFETY: a live host.
            let s = unsafe { archrpc_wait(self.0, 10_000) };
            assert_eq!(s, ARCHRPC_OK, "no completion within 10 s");
        }
    }

    /// Waits for `call`'s end completion, skipping its messages.
    fn end_of(&self, call: *mut archrpc_call) -> Done {
        loop {
            let d = self.next();
            if d.call == call && d.kind == ARCHRPC_END {
                return d;
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: a live host, closed once.
        let s = unsafe { archrpc_close(self.0) };
        if !std::thread::panicking() {
            assert_eq!(s, ARCHRPC_OK, "{:?}", self.error());
        }
    }
}

fn text(ptr: *const u8, len: u64) -> String {
    if len == 0 {
        return String::new();
    }
    // SAFETY: the library's bytes, valid until the next export on the host.
    String::from_utf8(unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec()).unwrap()
}

fn open_error() -> String {
    let mut info = archrpc_error_info {
        size: size_of::<archrpc_error_info>() as u32,
        ..archrpc_error_info::zeroed()
    };
    // SAFETY: a null host reads the thread's last open failure; a valid out struct.
    let s = unsafe { archrpc_host_error(std::ptr::null_mut(), &mut info) };
    assert_eq!(s, ARCHRPC_OK);
    text(info.message, info.message_len)
}

/// A completion, copied out of the library's memory.
#[derive(Debug)]
struct Done {
    kind: u32,
    tag: u64,
    call: *mut archrpc_call,
    message: Vec<u8>,
    status: i32,
    detail: String,
}

impl Done {
    fn copy(c: &archrpc_completion) -> Done {
        let message = if c.message_len == 0 {
            Vec::new()
        } else {
            // SAFETY: the library's bytes, valid until the next poll.
            unsafe { std::slice::from_raw_parts(c.message, c.message_len as usize) }.to_vec()
        };
        Done {
            kind: c.kind,
            tag: c.tag,
            call: c.call,
            message,
            status: c.grpc_status,
            detail: text(c.detail, c.detail_len),
        }
    }
}

fn call_options() -> archrpc_call_options {
    archrpc_call_options {
        size: size_of::<archrpc_call_options>() as u32,
        priority_urgency: 3,
        ..archrpc_call_options::zeroed()
    }
}

fn release(call: *mut archrpc_call) {
    // SAFETY: a live call, released once.
    assert_eq!(unsafe { archrpc_call_release(call) }, ARCHRPC_OK);
}

/// A channel over the exports, for one call at a time: every future completes before it returns, blocking in
/// `archrpc_wait`, so `block_on` drives the generated client.
struct FfiChannel<'h> {
    host: &'h Host,
    /// The deadline each call is given, in nanoseconds from its start.
    deadline: Option<Duration>,
}

/// Header-form strings as the options carry them: the bare value.
fn bare(v: &Option<String>) -> (*const u8, u64) {
    v.as_ref()
        .map_or((std::ptr::null(), 0), |s| (s.as_ptr(), s.len() as u64))
}

impl Channel for FfiChannel<'_> {
    fn start<'a>(
        &'a self,
        call: CallStart<'a>,
    ) -> LocalBoxFuture<'a, Result<Box<dyn Call + 'a>, Failure>> {
        Box::pin(async move {
            let m = call.ctx.metadata();
            let traceparent = m.traceparent.as_ref().map(TraceParent::text);
            let mut o = call_options();
            o.priority_urgency = m.priority.urgency;
            o.priority_incremental = u8::from(m.priority.incremental);
            if let Some(d) = self.deadline {
                o.flags |= ARCHRPC_HAS_DEADLINE;
                o.deadline_ns = d.as_nanos() as u64;
            }
            if let Some(k) = call.idempotency_key {
                o.flags |= ARCHRPC_HAS_IDEMPOTENCY_KEY;
                o.idempotency_key = k.0;
            }
            (o.traceparent, o.traceparent_len) = bare(&traceparent);
            (o.baggage, o.baggage_len) = bare(&m.baggage);
            (o.actor, o.actor_len) = bare(&m.actor);
            (o.correlation_id, o.correlation_id_len) = bare(&m.correlation_id);
            (o.tenant, o.tenant_len) = bare(&m.tenant);
            (o.cell, o.cell_len) = bare(&m.cell);
            if let Some(id) = &m.identity {
                o.identity = id.as_ptr();
                o.identity_len = id.len() as u64;
            }
            let c = self
                .host
                .start(call.path, &o)
                .map_err(|s| Failure::new(Status::INTERNAL, format!("call_start: {s}")))?;
            Ok(Box::new(FfiCall {
                host: self.host,
                call: c,
                ended: false,
            }) as Box<dyn Call + 'a>)
        })
    }
}

struct FfiCall<'h> {
    host: &'h Host,
    call: *mut archrpc_call,
    ended: bool,
}

impl Call for FfiCall<'_> {
    fn send(&mut self, message: Vec<u8>) -> LocalBoxFuture<'_, Result<(), Failure>> {
        // SAFETY: a live call and the message's bytes.
        let s = unsafe { archrpc_call_send(self.call, message.as_ptr(), message.len() as u64) };
        Box::pin(async move {
            match s {
                ARCHRPC_OK => Ok(()),
                s => Err(Failure::new(Status::INTERNAL, format!("call_send: {s}"))),
            }
        })
    }

    fn close(&mut self) -> LocalBoxFuture<'_, Result<(), Failure>> {
        // SAFETY: a live call.
        let s = unsafe { archrpc_call_close(self.call) };
        Box::pin(async move {
            match s {
                ARCHRPC_OK => Ok(()),
                s => Err(Failure::new(Status::INTERNAL, format!("call_close: {s}"))),
            }
        })
    }

    fn recv(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, Failure>>> {
        let out = if self.ended {
            None
        } else {
            let d = self.host.next();
            assert_eq!(d.call, self.call, "one call at a time");
            if d.kind == ARCHRPC_MESSAGE {
                Some(Ok(d.message))
            } else {
                self.ended = true;
                (d.status != 0).then(|| Err(Failure::new(Status(d.status as u32), d.detail)))
            }
        };
        Box::pin(async move { out })
    }
}

impl Drop for FfiCall<'_> {
    fn drop(&mut self) {
        release(self.call);
    }
}

fn client(host: &Host) -> CatalogClient<FfiChannel<'_>> {
    CatalogClient::new(FfiChannel {
        host,
        deadline: None,
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Tests

#[test]
fn the_version_and_the_methods() {
    assert_eq!(archrpc_abi_version(), 1 << 16);
    let host = Host::open();
    let mut list = [archrpc_method_info::zeroed(); 16];
    let mut n = 0;
    // SAFETY: a live host, 16 writable entries and a writable count.
    let s = unsafe { archrpc_methods(host.0, list.as_mut_ptr(), 16, &mut n) };
    assert_eq!(s, ARCHRPC_OK);
    assert_eq!(n, 9);
    let got: Vec<(String, u32, u32)> = list[..9]
        .iter()
        .map(|m| (text(m.path, m.path_len), m.kind, m.command))
        .collect();
    assert_eq!(got[0], ("/sample.Catalog/get".into(), ARCHRPC_UNARY, 0));
    assert_eq!(got[4], ("/sample.Catalog/put".into(), ARCHRPC_UNARY, 1));
    assert_eq!(
        got[5],
        ("/sample.Catalog/watch".into(), ARCHRPC_SERVER_STREAMING, 0)
    );
    assert_eq!(
        got[7],
        ("/sample.Catalog/upload".into(), ARCHRPC_CLIENT_STREAMING, 0)
    );
    // A smaller array gets what fits, and the count is still every method.
    let mut n = 0;
    // SAFETY: as above, with a capacity of 2.
    let s = unsafe { archrpc_methods(host.0, list.as_mut_ptr(), 2, &mut n) };
    assert_eq!(s, ARCHRPC_OK);
    assert_eq!(n, 9);
}

#[test]
fn every_method_form_through_the_generated_client() {
    let host = Host::open();
    let c = client(&host);
    let ctx = CallContext::new();
    block_on(async {
        assert_eq!(
            c.get(&ctx, Uuid([7; 16])).await.unwrap(),
            money("12.5", "EUR")
        );
        assert_eq!(
            c.get(&ctx, Uuid::parse(MISSING).unwrap()).await,
            Err(CallError::Contract(CatalogError {
                reason: "no such item".into()
            }))
        );
        assert_eq!(
            c.find(&ctx, "x".into(), Some(4)).await.unwrap(),
            Some(money("4", "USD"))
        );
        assert_eq!(c.find(&ctx, "none".into(), None).await.unwrap(), None);
        let f = c.find(&ctx, "fail".into(), None).await.unwrap_err();
        assert_eq!(
            (f.status, f.message.as_str()),
            (Status::NOT_FOUND, "no 100% match: é")
        );
        assert_eq!(c.names(&ctx).await, Err(CallError::Contract(Kind::Labor)));
        assert_eq!(
            c.count(&ctx, vec!["a".into(), "b".into()]).await.unwrap(),
            2
        );

        let mut items = c.watch(&ctx, "W".into()).await.unwrap();
        let mut got = Vec::new();
        while let Some(m) = items.next().await {
            got.push(m.unwrap());
        }
        assert_eq!(got, vec![money("1", "W"), money("2", "W"), money("3", "W")]);
        drop(items);

        let mut items = c.follow(&ctx, "broken".into()).await.unwrap();
        assert_eq!(items.next().await.unwrap().unwrap(), money("1", "broken"));
        assert_eq!(items.next().await.unwrap().unwrap(), money("2", "broken"));
        let f = items.next().await.unwrap().unwrap_err();
        assert_eq!(f.status, Status::UNAVAILABLE);
        drop(items);

        let mut up = c.upload(&ctx).await.unwrap();
        for i in 0..5 {
            up.items().send(money(&i.to_string(), "UP")).await.unwrap();
        }
        assert_eq!(up.finish().await.unwrap(), 5);
    });
}

#[test]
fn the_idempotency_key_reaches_the_handler() {
    let host = Host::open();
    let c = client(&host);
    let key = Uuid::parse("0190f1b2-0000-7000-8000-00000000f0f1").unwrap();
    let out = block_on(c.put(
        &CallContext::new(),
        IdempotencyKey { value: key },
        money("9", "EUR"),
    ));
    assert_eq!(out.unwrap(), money("9", "EUR"));
    assert!(KEYS.lock().unwrap().contains(&(Some(key), key)));
}

#[test]
fn metadata_is_checked_as_the_http2_server_checks_it() {
    let host = Host::open();
    let c = client(&host);
    let m = Metadata {
        correlation_id: Some("ffi-metadata".into()),
        actor: Some("clerk \"7\"".into()),
        tenant: Some("acme".into()),
        // Only spaces: dropped, as the server drops it.
        cell: Some("   ".into()),
        baggage: Some("k=v".into()),
        identity: Some(vec![1, 2, 3]),
        traceparent: TraceParent::parse("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"),
        priority: Priority {
            urgency: 6,
            incremental: true,
        },
        ..Metadata::default()
    };
    block_on(c.ping(&CallContext::new().with_metadata(m.clone()))).unwrap();
    let pings = PINGS.lock().unwrap();
    let (seen, deadline) = pings
        .iter()
        .find(|(p, _)| p.correlation_id.as_deref() == Some("ffi-metadata"))
        .unwrap();
    assert!(!deadline);
    assert_eq!(seen.actor.as_deref(), Some("clerk \"7\""));
    assert_eq!(seen.tenant.as_deref(), Some("acme"));
    assert_eq!(seen.cell, None);
    assert_eq!(seen.baggage.as_deref(), Some("k=v"));
    assert_eq!(seen.identity.as_deref(), Some(&[1u8, 2, 3][..]));
    assert_eq!(seen.traceparent, m.traceparent);
    assert_eq!(seen.priority, m.priority);
}

#[test]
fn a_deadline_reaches_the_handler_and_ends_a_slow_call() {
    let host = Host::open();
    let c = CatalogClient::new(FfiChannel {
        host: &host,
        deadline: Some(Duration::from_secs(30)),
    });
    let ctx = CallContext::new();
    assert_eq!(
        block_on(c.find(&ctx, "deadline".into(), None)).unwrap(),
        Some(money("1", "DLN"))
    );
    let c = CatalogClient::new(FfiChannel {
        host: &host,
        deadline: Some(Duration::from_millis(50)),
    });
    let f = block_on(c.find(&ctx, "slow:deadline".into(), None)).unwrap_err();
    assert_eq!(
        (f.status, f.message.as_str()),
        (
            Status::DEADLINE_EXCEEDED,
            "the deadline passed before the handler finished"
        )
    );
    assert!(DROPS.lock().unwrap().contains(&("deadline".into(), true)));
}

/// The request record of `find(name)`, as the generated client writes it.
fn find_request(name: &str) -> Vec<u8> {
    let q = arch_wire_compile::CatalogFindRequest {
        name: name.into(),
        limit: None,
    };
    arch_wire::codec::encode(&arch_wire_compile::CatalogFindRequestCodec, &q).unwrap()
}

#[test]
fn cancel_ends_the_call_and_the_handler_sees_it() {
    let host = Host::open();
    let mut o = call_options();
    o.tag = 41;
    let call = host.start("/sample.Catalog/find", &o).unwrap();
    let req = find_request("slow:cancel");
    // SAFETY: a live call and the request's bytes.
    unsafe {
        assert_eq!(
            archrpc_call_send(call, req.as_ptr(), req.len() as u64),
            ARCHRPC_OK
        );
        assert_eq!(archrpc_call_close(call), ARCHRPC_OK);
        assert_eq!(archrpc_call_cancel(call), ARCHRPC_OK);
    }
    let end = host.end_of(call);
    assert_eq!(
        (end.tag, end.status, end.detail.as_str()),
        (41, 1, "the call was cancelled")
    );
    assert!(DROPS.lock().unwrap().contains(&("cancel".into(), true)));
    // After the end, sending is misuse.
    // SAFETY: a live call.
    assert_eq!(unsafe { archrpc_call_close(call) }, ARCHRPC_MISUSE);
    assert_eq!(
        host.error(),
        (
            ARCHRPC_MISUSE,
            "the call's messages are already closed".into()
        )
    );
    release(call);
}

#[test]
fn release_cancels_a_call_that_has_not_ended() {
    let host = Host::open();
    let call = host.start("/sample.Catalog/find", &call_options()).unwrap();
    let req = find_request("slow:release");
    // SAFETY: a live call and the request's bytes.
    unsafe {
        assert_eq!(
            archrpc_call_send(call, req.as_ptr(), req.len() as u64),
            ARCHRPC_OK
        );
        assert_eq!(archrpc_call_close(call), ARCHRPC_OK);
    }
    release(call);
    let end = host.next();
    assert_eq!((end.kind, end.status), (ARCHRPC_END, 1));
    assert!(DROPS.lock().unwrap().contains(&("release".into(), true)));
}

#[test]
fn a_handler_panic_ends_its_call_with_internal() {
    let host = Host::open();
    let f = block_on(client(&host).find(&CallContext::new(), "panic".into(), None)).unwrap_err();
    assert_eq!(
        (f.status, f.message.as_str()),
        (Status::INTERNAL, "the handler panicked")
    );
    // The host is not poisoned: handler code is the service's.
    assert_eq!(
        block_on(client(&host).count(&CallContext::new(), vec![])).unwrap(),
        0
    );
}

#[test]
fn an_unknown_path_is_unimplemented() {
    let host = Host::open();
    let mut o = call_options();
    o.tag = 9;
    let call = host.start("/sample.Catalog/nope", &o).unwrap();
    let end = host.end_of(call);
    assert_eq!(
        (end.tag, end.status, end.detail.as_str()),
        (9, 12, "no method /sample.Catalog/nope")
    );
    release(call);
}

#[test]
fn the_message_limits() {
    let host = Host::open();
    // A reply over 4 MiB ends the call with RESOURCE_EXHAUSTED.
    let f = block_on(client(&host).find(&CallContext::new(), "big".into(), None)).unwrap_err();
    assert_eq!(f.status, Status::RESOURCE_EXHAUSTED);
    assert!(f.message.starts_with("a reply of "), "{}", f.message);
    // A request over 4 MiB is refused at the boundary.
    let call = host.start("/sample.Catalog/find", &call_options()).unwrap();
    let big = vec![0u8; ARCHRPC_MAX_MESSAGE_BYTES as usize + 1];
    // SAFETY: a live call and the bytes.
    let s = unsafe { archrpc_call_send(call, big.as_ptr(), big.len() as u64) };
    assert_eq!(s, ARCHRPC_INVALID_ARGUMENT);
    assert_eq!(
        host.error().1,
        format!(
            "a message of {} bytes is over the limit of {ARCHRPC_MAX_MESSAGE_BYTES}",
            big.len()
        )
    );
    release(call);
    let _ = host.end_of(call);
}

#[test]
fn the_in_flight_limit_and_the_close_order() {
    let host = Host::open();
    let mut calls = Vec::new();
    for _ in 0..ARCHRPC_MAX_IN_FLIGHT {
        calls.push(host.start("/sample.Catalog/ping", &call_options()).unwrap());
    }
    assert_eq!(
        host.start("/sample.Catalog/ping", &call_options()),
        Err(ARCHRPC_QUEUE_FULL)
    );
    // SAFETY: a live host.
    assert_eq!(unsafe { archrpc_close(host.0) }, ARCHRPC_MISUSE);
    assert_eq!(
        host.error(),
        (
            ARCHRPC_MISUSE,
            format!("{ARCHRPC_MAX_IN_FLIGHT} calls of this host are unreleased")
        )
    );
    for c in &calls {
        release(*c);
    }
    let mut ends = 0;
    while ends < calls.len() {
        if host.next().kind == ARCHRPC_END {
            ends += 1;
        }
    }
}

#[test]
fn misuse_and_invalid_arguments() {
    let host = Host::open();
    // A null out pointer.
    let p = "/sample.Catalog/ping";
    // SAFETY: a live host and a valid path; the null out pointer is what is tested.
    let s = unsafe {
        archrpc_call_start(
            host.0,
            p.as_ptr(),
            p.len() as u64,
            &call_options(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(s, ARCHRPC_INVALID_ARGUMENT);
    assert_eq!(
        host.error(),
        (ARCHRPC_INVALID_ARGUMENT, "out_call is null".into())
    );
    // Unknown flags, reserved bytes, priority out of range, a short struct, invalid UTF-8.
    let mut o = call_options();
    o.flags = 4;
    assert_eq!(host.start(p, &o), Err(ARCHRPC_INVALID_ARGUMENT));
    let mut o = call_options();
    o.reserved[2] = 1;
    assert_eq!(host.start(p, &o), Err(ARCHRPC_INVALID_ARGUMENT));
    let mut o = call_options();
    o.priority_urgency = 8;
    assert_eq!(host.start(p, &o), Err(ARCHRPC_INVALID_ARGUMENT));
    let mut o = call_options();
    o.size = 8;
    assert_eq!(host.start(p, &o), Err(ARCHRPC_INVALID_ARGUMENT));
    let mut o = call_options();
    let bad = [0xffu8];
    o.actor = bad.as_ptr();
    o.actor_len = 1;
    assert_eq!(host.start(p, &o), Err(ARCHRPC_INVALID_ARGUMENT));
    // A successful export clears the record.
    let call = host.start(p, &call_options()).unwrap();
    assert_eq!(host.error(), (ARCHRPC_OK, String::new()));
    // Send after close is misuse.
    // SAFETY: a live call.
    unsafe {
        assert_eq!(archrpc_call_close(call), ARCHRPC_OK);
        assert_eq!(archrpc_call_send(call, std::ptr::null(), 0), ARCHRPC_MISUSE);
    }
    release(call);
    let _ = host.end_of(call);
    // Null handles.
    // SAFETY: null handles are refused before use.
    unsafe {
        assert_eq!(
            archrpc_close(std::ptr::null_mut()),
            ARCHRPC_INVALID_ARGUMENT
        );
        assert_eq!(
            archrpc_call_release(std::ptr::null_mut()),
            ARCHRPC_INVALID_ARGUMENT
        );
        assert_eq!(
            archrpc_wait(std::ptr::null_mut(), 0),
            ARCHRPC_INVALID_ARGUMENT
        );
    }
}

#[test]
fn the_queue_wait_and_its_handle() {
    let host = Host::open();
    // SAFETY: a live host.
    assert_eq!(unsafe { archrpc_wait(host.0, 1) }, ARCHRPC_TIMEOUT);
    let mut handle = 0u64;
    // SAFETY: a live host and a writable out pointer.
    let s = unsafe { archrpc_wait_handle(host.0, &mut handle) };
    assert_eq!(s, ARCHRPC_OK);
    assert_ne!(handle, 0);
    let call = host.start("/sample.Catalog/nope", &call_options()).unwrap();
    // SAFETY: a live host.
    let s = unsafe { archrpc_wait(host.0, ARCHRPC_WAIT_FOREVER) };
    assert_eq!(s, ARCHRPC_OK);
    let end = host.next();
    assert_eq!((end.kind, end.call), (ARCHRPC_END, call));
    release(call);
}

#[test]
fn opening_checks_the_version_and_the_options() {
    arch_rpc_ffi::register(make);
    let open = |o: archrpc_open_options| {
        let mut host = std::ptr::null_mut();
        // SAFETY: valid options and out pointer.
        let s = unsafe { archrpc_open(&o, &mut host) };
        (s, open_error())
    };
    let mut o = open_options();
    o.abi_minor = 1;
    assert_eq!(
        open(o),
        (
            ARCHRPC_VERSION_MISMATCH,
            "this library is RPC FFI 1.0; the caller was built for 1.1".into()
        )
    );
    let mut o = open_options();
    o.abi_major = 2;
    assert_eq!(open(o).0, ARCHRPC_VERSION_MISMATCH);
    let mut o = open_options();
    o.threads = 2;
    assert_eq!(open(o).0, ARCHRPC_INVALID_ARGUMENT);
    let mut o = open_options();
    o.reserved = 1;
    assert_eq!(open(o).0, ARCHRPC_INVALID_ARGUMENT);
    let mut o = open_options();
    o.size = 4;
    assert_eq!(open(o).0, ARCHRPC_INVALID_ARGUMENT);
    // SAFETY: the null out pointer is what is tested.
    let s = unsafe { archrpc_open(&open_options(), std::ptr::null_mut()) };
    assert_eq!(s, ARCHRPC_INVALID_ARGUMENT);
    // A successful open clears the thread's record.
    drop(Host::open());
    assert_eq!(open_error(), "");
}
