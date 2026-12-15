//! Every rpc/v1 golden file through the generated wire code (decision 32): records and requests through their
//! generated codecs, and replies through the generated client and dispatch. The reference codec
//! (`arch-wire-ref`, decision 25) has already checked each file against its value; here the generated code must
//! write the same bytes and JSON, and refuse each `bad-` input with the same code.
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use arch_wire::call::mem::block_on;
use arch_wire::codec::{decode, decode_json, encode, encode_json, json_limits};
use arch_wire::{
    Call, CallContext, CallError, CallStart, Channel, Code, Failure, ItemSink, ItemStream,
    JsonOutcome, LocalBoxFuture, RecordCodec, Service,
};
use arch_wire_compile::*;
use contract_kernel::{IdempotencyKey, Money};
use contract_sample::{CatalogError, Empty, Kind};
use crossdb_types::uuid::Uuid;

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/arch-wire/golden/rpc/v1")
}

fn text(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .trim_end_matches('\n')
        .to_owned()
}

fn stems(ext: &str) -> BTreeSet<String> {
    fs::read_dir(dir())
        .unwrap()
        .filter_map(|e| {
            let name = e.unwrap().file_name().into_string().unwrap();
            name.strip_suffix(&format!(".{ext}")).map(str::to_owned)
        })
        .collect()
}

/// A record or request codec, by its type.
trait Case {
    /// cxw → value → cxw, value → JSON, and JSON → value → cxw.
    fn round_trip(&self, cxw: &[u8], json: Option<&str>) -> Result<(), String>;
    fn refuse_cxw(&self, b: &[u8]) -> Option<Code>;
    fn refuse_json(&self, t: &str) -> Option<Code>;
}

struct C<T, R>(R, PhantomData<fn() -> T>);

impl<T, R: RecordCodec<T>> Case for C<T, R> {
    fn round_trip(&self, cxw: &[u8], json: Option<&str>) -> Result<(), String> {
        let v = decode(&self.0, cxw).map_err(|e| format!("decode: {e}"))?;
        let again = encode(&self.0, &v).map_err(|e| format!("encode: {e}"))?;
        if again != cxw {
            return Err(format!("cxw differs: {again:02x?}"));
        }
        if let Some(j) = json {
            let written = encode_json(&self.0, &v).map_err(|e| format!("encode_json: {e}"))?;
            if written != j {
                return Err(format!("JSON differs: {written}"));
            }
            let back = decode_json(&self.0, j.as_bytes(), &json_limits())
                .map_err(|e| format!("decode_json: {e}"))?;
            if encode(&self.0, &back).map_err(|e| e.to_string())? != cxw {
                return Err("the JSON reads back to another value".to_owned());
            }
        }
        Ok(())
    }

    fn refuse_cxw(&self, b: &[u8]) -> Option<Code> {
        decode(&self.0, b).err().map(|e| e.code)
    }

    fn refuse_json(&self, t: &str) -> Option<Code> {
        decode_json(&self.0, t.as_bytes(), &json_limits())
            .err()
            .map(|e| e.code)
    }
}

fn c<T: 'static, R: RecordCodec<T> + 'static>(r: R) -> Box<dyn Case> {
    Box::new(C(r, PhantomData))
}

/// The codec of a record or request head (`sample.Scalars`, `sample.Catalog.get()`).
fn case(head: &str) -> Option<Box<dyn Case>> {
    Some(match head {
        "sample.Scalars" => c(ScalarsCodec),
        "sample.Optionals" => c(OptionalsCodec),
        "sample.Collections" => c(CollectionsCodec),
        "sample.Tree" => c(TreeCodec),
        "sample.Holder" => c(HolderCodec),
        "sample.Empty" => c(EmptyCodec),
        "sample.Catalog.get()" => c(CatalogGetRequestCodec),
        "sample.Catalog.find()" => c(CatalogFindRequestCodec),
        "sample.Catalog.names()" => c(CatalogNamesRequestCodec),
        "sample.Catalog.count()" => c(CatalogCountRequestCodec),
        "sample.Catalog.put()" => c(CatalogPutRequestCodec),
        "sample.Catalog.watch()" => c(CatalogWatchRequestCodec),
        "sample.Catalog.follow()" => c(CatalogFollowRequestCodec),
        "sample.Catalog.ping()" => c(CatalogPingRequestCodec),
        _ => return None,
    })
}

/// A value file's head: `sample.Scalars`, `sample.Catalog.get()` or `sample.Catalog.get ->`.
fn head_of(value: &str) -> String {
    if let Some((h, _)) = value.split_once(" -> ") {
        return format!("{h} ->");
    }
    if let Some((h, _)) = value.split_once('(') {
        return format!("{h}()");
    }
    value.split_once(' ').map_or(value, |(h, _)| h).to_owned()
}

// ---------------------------------------------------------------------------------------------------------------
// Replies, through the generated client and dispatch

/// A channel whose every call answers with the given messages, then OK.
struct Answer(Vec<Vec<u8>>);

struct AnswerCall(std::vec::IntoIter<Vec<u8>>);

impl Call for AnswerCall {
    fn send(&mut self, _: Vec<u8>) -> LocalBoxFuture<'_, Result<(), Failure>> {
        Box::pin(async { Ok(()) })
    }
    fn close(&mut self) -> LocalBoxFuture<'_, Result<(), Failure>> {
        Box::pin(async { Ok(()) })
    }
    fn recv(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, Failure>>> {
        let m = self.0.next().map(Ok);
        Box::pin(async move { m })
    }
}

impl Channel for Answer {
    fn start<'a>(
        &'a self,
        _: CallStart<'a>,
    ) -> LocalBoxFuture<'a, Result<Box<dyn Call + 'a>, Failure>> {
        let call: Box<dyn Call + 'a> = Box::new(AnswerCall(self.0.clone().into_iter()));
        Box::pin(async move { Ok(call) })
    }
}

/// A call that holds one request message and keeps what the dispatch sends.
struct Capture {
    request: Option<Vec<u8>>,
    sent: Vec<Vec<u8>>,
}

impl Call for Capture {
    fn send(&mut self, m: Vec<u8>) -> LocalBoxFuture<'_, Result<(), Failure>> {
        self.sent.push(m);
        Box::pin(async { Ok(()) })
    }
    fn close(&mut self) -> LocalBoxFuture<'_, Result<(), Failure>> {
        Box::pin(async { Ok(()) })
    }
    fn recv(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, Failure>>> {
        let m = self.request.take().map(Ok);
        Box::pin(async move { m })
    }
}

type Checked<T, E> = Result<T, CallError<E>>;

/// A server that returns the values it was given.
#[derive(Default)]
struct Replay {
    get: RefCell<Option<Checked<Money, CatalogError>>>,
    find: RefCell<Option<Option<Money>>>,
    names: RefCell<Option<Checked<Vec<String>, Kind>>>,
    count: RefCell<Option<i64>>,
    follow: RefCell<Option<Checked<(), CatalogError>>>,
    ping: RefCell<Option<Empty>>,
}

impl CatalogServer for Replay {
    async fn get(&self, _: &CallContext, _: Uuid) -> Checked<Money, CatalogError> {
        self.get.borrow().clone().unwrap()
    }
    async fn find(
        &self,
        _: &CallContext,
        _: String,
        _: Option<i32>,
    ) -> Result<Option<Money>, Failure> {
        Ok(self.find.borrow().clone().unwrap())
    }
    async fn names(&self, _: &CallContext) -> Checked<Vec<String>, Kind> {
        self.names.borrow().clone().unwrap()
    }
    async fn count(&self, _: &CallContext, _: Vec<String>) -> Result<i64, Failure> {
        Ok(self.count.borrow().unwrap())
    }
    async fn put(
        &self,
        _: &CallContext,
        _: IdempotencyKey,
        m: Money,
    ) -> Checked<Money, CatalogError> {
        Ok(m)
    }
    async fn watch(
        &self,
        _: &CallContext,
        _: String,
        _: &mut ItemSink<'_, Money>,
    ) -> Result<(), Failure> {
        Ok(())
    }
    async fn follow(
        &self,
        _: &CallContext,
        _: String,
        _: &mut ItemSink<'_, Money>,
    ) -> Checked<(), CatalogError> {
        self.follow.borrow().clone().unwrap()
    }
    async fn upload(&self, _: &CallContext, _: ItemStream<'_, Money>) -> Result<i64, Failure> {
        Ok(0)
    }
    async fn ping(&self, _: &CallContext) -> Result<Empty, Failure> {
        Ok(self.ping.borrow().clone().unwrap())
    }
}

const NO_ID: Uuid = Uuid([0; 16]);

/// What the dispatch of method `index` sends for the replayed value, and its JSON outcome.
fn serve(
    replay: Replay,
    index: usize,
    request: Vec<u8>,
    json_request: Option<&str>,
) -> (Vec<Vec<u8>>, Option<JsonOutcome>) {
    let svc = CatalogService(replay);
    let ctx = CallContext::new();
    let mut cap = Capture {
        request: Some(request),
        sent: Vec::new(),
    };
    block_on(svc.call(index, &ctx, &mut cap))
        .unwrap_or_else(|f| panic!("the dispatch failed: {f}"));
    let json = json_request.map(|j| block_on(svc.call_json(index, &ctx, j.as_bytes())));
    (cap.sent, json)
}

fn request<T, R: RecordCodec<T>>(codec: R, v: T) -> Vec<u8> {
    encode(&codec, &v).unwrap()
}

/// Reads a reply through the client, serves the value back through the dispatch, and gives what it sent and its
/// JSON; `Err` is the client's failure.
fn reply(method: &str, cxw: &[u8]) -> Result<(Vec<Vec<u8>>, Option<String>), Failure> {
    let client = CatalogClient::new(Answer(vec![cxw.to_vec()]));
    let ctx = CallContext::new();
    let r = Replay::default();
    let (index, req, json_req): (usize, Vec<u8>, Option<&str>) = match method {
        "get" => {
            match block_on(client.get(&ctx, NO_ID)) {
                Err(CallError::Status(f)) => return Err(f),
                v => *r.get.borrow_mut() = Some(v),
            }
            (
                0,
                request(CatalogGetRequestCodec, CatalogGetRequest { id: NO_ID }),
                Some(r#"{"id":"00000000-0000-0000-0000-000000000000"}"#),
            )
        }
        "find" => {
            *r.find.borrow_mut() = Some(block_on(client.find(&ctx, String::new(), None))?);
            (
                1,
                request(
                    CatalogFindRequestCodec,
                    CatalogFindRequest {
                        name: String::new(),
                        limit: None,
                    },
                ),
                Some(r#"{"name":""}"#),
            )
        }
        "names" => {
            match block_on(client.names(&ctx)) {
                Err(CallError::Status(f)) => return Err(f),
                v => *r.names.borrow_mut() = Some(v),
            }
            (
                2,
                request(CatalogNamesRequestCodec, CatalogNamesRequest {}),
                Some("{}"),
            )
        }
        "count" => {
            *r.count.borrow_mut() = Some(block_on(client.count(&ctx, Vec::new()))?);
            (
                3,
                request(
                    CatalogCountRequestCodec,
                    CatalogCountRequest { tags: Vec::new() },
                ),
                Some(r#"{"tags":[]}"#),
            )
        }
        "follow" => {
            let v = match block_on(client.follow(&ctx, String::new())) {
                Ok(_) => Ok(()),
                Err(CallError::Status(f)) => return Err(f),
                Err(e) => Err(e),
            };
            *r.follow.borrow_mut() = Some(v);
            (
                6,
                request(
                    CatalogFollowRequestCodec,
                    CatalogFollowRequest {
                        name: String::new(),
                    },
                ),
                None,
            )
        }
        "ping" => {
            *r.ping.borrow_mut() = Some(block_on(client.ping(&ctx))?);
            (
                8,
                request(CatalogPingRequestCodec, CatalogPingRequest {}),
                Some("{}"),
            )
        }
        m => panic!("no reply case for method `{m}`"),
    };
    let (sent, json) = serve(r, index, req, json_req);
    let json = match json {
        Some(JsonOutcome::Value(v)) => Some(v.to_text()),
        Some(JsonOutcome::ContractError(_)) | None => None,
        Some(JsonOutcome::Failed(f)) => panic!("the JSON call failed: {f}"),
    };
    Ok((sent, json))
}

/// `sample.Catalog.get ->` → `get`.
fn reply_method(head: &str) -> Option<&str> {
    head.strip_prefix("sample.Catalog.")?.strip_suffix(" ->")
}

/// The code inside a client's failure message: `the reply: bad-reply: …`.
fn failure_code(f: &Failure) -> Option<Code> {
    let rest = f.message.split_once(": ")?.1;
    Code::parse(rest.split_once(':')?.0)
}

// ---------------------------------------------------------------------------------------------------------------

#[test]
fn every_value_case_round_trips_through_the_generated_code() {
    let mut n = 0;
    for stem in stems("value") {
        let base = dir().join(&stem);
        let head = head_of(&text(&base.with_extension("value")));
        let cxw = fs::read(base.with_extension("cxw")).unwrap();
        let json = fs::read_to_string(base.with_extension("json"))
            .ok()
            .map(|j| j.trim_end_matches('\n').to_owned());
        if let Some(m) = reply_method(&head) {
            let (sent, written) =
                reply(m, &cxw).unwrap_or_else(|f| panic!("{stem}: the client failed: {f}"));
            assert_eq!(sent, vec![cxw.clone()], "{stem}: what the dispatch sends");
            assert_eq!(written, json, "{stem}: the JSON debug mode's reply");
        } else {
            let c = case(&head).unwrap_or_else(|| panic!("{stem}: no codec for `{head}`"));
            c.round_trip(&cxw, json.as_deref())
                .unwrap_or_else(|e| panic!("{stem}: {e}"));
        }
        n += 1;
    }
    assert!(n >= 30, "only {n} value cases");
}

#[test]
fn an_older_generated_reader_skips_what_a_newer_writer_added() {
    let model = arch_idl::read_case(&dir(), "sample").unwrap();
    let ctx = model.package("sample").unwrap();
    for stem in stems("skip") {
        let base = dir().join(&stem);
        let skip = text(&base.with_extension("skip"));
        // The bytes `sample.cxi` writes for what its reader must see, from the reference codec.
        let seen = arch_wire_ref::value::parse(&model, ctx, &skip).unwrap();
        let expected = arch_wire_ref::codec::encode(&model, &seen).unwrap();
        let c = case(&head_of(&skip)).unwrap();
        let newer = fs::read(base.with_extension("cxw")).unwrap();
        // Reading the newer bytes and writing them again gives exactly the older writer's bytes.
        c.round_trip(&expected, None).unwrap();
        assert_eq!(c.refuse_cxw(&newer), None, "{stem}: refused");
        let again = match head_of(&skip).as_str() {
            "sample.Optionals" => {
                encode(&OptionalsCodec, &decode(&OptionalsCodec, &newer).unwrap()).unwrap()
            }
            "sample.Collections" => encode(
                &CollectionsCodec,
                &decode(&CollectionsCodec, &newer).unwrap(),
            )
            .unwrap(),
            "sample.Catalog.find()" => encode(
                &CatalogFindRequestCodec,
                &decode(&CatalogFindRequestCodec, &newer).unwrap(),
            )
            .unwrap(),
            h => panic!("{stem}: no skip case for `{h}`"),
        };
        assert_eq!(again, expected, "{stem}: what the older reader sees");
    }
}

#[test]
fn every_bad_case_is_refused_with_its_code() {
    let mut seen = BTreeSet::new();
    for stem in stems("error") {
        let base = dir().join(&stem);
        let head = text(&base.with_extension("type"));
        let want = Code::parse(&text(&base.with_extension("error"))).unwrap();
        let cxw = fs::read(base.with_extension("cxw")).ok();
        let got = match (reply_method(&head), cxw) {
            (Some(m), Some(b)) => {
                let f = reply(m, &b)
                    .err()
                    .unwrap_or_else(|| panic!("{stem} must be refused"));
                failure_code(&f)
            }
            // The generated code never reads a reply's JSON: the JSON debug mode's replies are for people.
            (Some(_), None) => continue,
            (None, Some(b)) => case(&head).unwrap().refuse_cxw(&b),
            (None, None) => case(&head)
                .unwrap()
                .refuse_json(&text(&base.with_extension("json"))),
        };
        assert_eq!(got, Some(want), "{stem}");
        seen.insert(want);
    }
    // Every code but the one only a reply's JSON shows is covered here too.
    for code in Code::ALL {
        assert!(
            seen.contains(&code),
            "no bad case reached code `{code}` through the generated code"
        );
    }
}
