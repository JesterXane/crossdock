//! The golden `sample.cxi` Catalog (version 1.0.0) and `sample-next.cxi` (1.1.0): servers with every method form,
//! and the checks `call sample` runs.
//!
//! The version 1 server answers as `tests/Crossdock.Rpc.Tests`' C# `Shop` does, so `call sample` checks either one.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use arch_rpc::RpcChannel;
use arch_wire::{CallContext, CallError, Failure, ItemSink, ItemStream, Status};
use crossdb_rt::Runtime;
use crossdb_types::num::Decimal;
use crossdb_types::uuid::Uuid;
use sample_kernel::{IdempotencyKey, Money};
use sample_v1::{CatalogError, Empty, Kind};

pub const MISSING: &str = "00000000-0000-0000-0000-000000000001";
pub const ITEM: &str = "0190f1b2-0000-7000-8000-000000000002";

pub fn money(amount: &str, currency: &str) -> Money {
    Money {
        amount: Decimal::parse(amount).expect("a valid decimal"),
        currency_code: currency.into(),
    }
}

pub fn show(m: &Money) -> String {
    format!("{} {}", m.amount, m.currency_code)
}

/// What the handlers saw; shared with the scene that started the server.
#[derive(Default)]
pub struct Seen {
    /// Handlers dropped before they finished.
    pub dropped: AtomicU32,
    /// Of those, the handlers whose cancellation signal had fired.
    pub cancelled: AtomicU32,
    /// Whether the last `find` had a deadline.
    pub deadline: AtomicBool,
}

/// Counts a handler dropped before it finished.
struct OnDrop<'a> {
    seen: &'a Seen,
    ctx: &'a CallContext,
    done: bool,
}

impl Drop for OnDrop<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.seen.dropped.fetch_add(1, Ordering::SeqCst);
            if self.ctx.cancel().is_cancelled() {
                self.seen.cancelled.fetch_add(1, Ordering::SeqCst);
            }
            println!(
                "  [server] the `find(\"slow\")` handler was dropped before it finished (cancellation signal fired: {})",
                self.ctx.cancel().is_cancelled()
            );
        }
    }
}

/// `find`'s answers in both versions: `none`, `slow` (never finishes), `fail` (NOT_FOUND), or `limit` USD.
async fn find(
    seen: &Seen,
    ctx: &CallContext,
    name: &str,
    limit: Option<i32>,
) -> Result<Option<Money>, Failure> {
    seen.deadline
        .store(ctx.deadline().is_some(), Ordering::SeqCst);
    match name {
        "none" => Ok(None),
        "panic" => panic!("the handler gave up"),
        "slow" => {
            let mut guard = OnDrop {
                seen,
                ctx,
                done: false,
            };
            std::future::pending::<()>().await;
            guard.done = true;
            Ok(None)
        }
        "fail" => Err(Failure::new(Status::NOT_FOUND, "no 100% match: é")),
        _ => Ok(Some(money(&limit.unwrap_or(0).to_string(), "USD"))),
    }
}

/// The version 1.0.0 server.
pub struct ShopV1(pub Arc<Seen>);

impl sample_v1_wire::CatalogServer for ShopV1 {
    async fn get(&self, _ctx: &CallContext, id: Uuid) -> Result<Money, CallError<CatalogError>> {
        if id == Uuid::parse(MISSING).expect("a valid uuid") {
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
        find(&self.0, ctx, &name, limit).await
    }

    async fn names(&self, _ctx: &CallContext) -> Result<Vec<String>, CallError<Kind>> {
        Err(CallError::Contract(Kind::Labor))
    }

    async fn count(&self, _ctx: &CallContext, tags: Vec<String>) -> Result<i64, Failure> {
        Ok(tags.len() as i64)
    }

    async fn put(
        &self,
        _ctx: &CallContext,
        _key: IdempotencyKey,
        money: Money,
    ) -> Result<Money, CallError<CatalogError>> {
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

    async fn ping(&self, _ctx: &CallContext) -> Result<Empty, Failure> {
        Ok(Empty {})
    }
}

/// The version 1.1.0 server: `find` has a third parameter, `exact: boolean?`, which it reports.
pub struct ShopV2(pub Arc<Seen>);

impl sample_v2_wire::CatalogServer for ShopV2 {
    async fn get(
        &self,
        _ctx: &CallContext,
        _id: Uuid,
    ) -> Result<Money, CallError<sample_v2::CatalogError>> {
        Ok(money("12.5", "EUR"))
    }

    async fn find(
        &self,
        ctx: &CallContext,
        name: String,
        limit: Option<i32>,
        exact: Option<bool>,
    ) -> Result<Option<Money>, Failure> {
        println!("  [v2 server] find(name: {name:?}, limit: {limit:?}, exact: {exact:?})");
        find(&self.0, ctx, &name, limit).await
    }

    async fn names(&self, _ctx: &CallContext) -> Result<Vec<String>, CallError<sample_v2::Kind>> {
        Ok(vec!["bolts".into()])
    }

    async fn count(&self, _ctx: &CallContext, tags: Vec<String>) -> Result<i64, Failure> {
        Ok(tags.len() as i64)
    }

    async fn put(
        &self,
        _ctx: &CallContext,
        _key: IdempotencyKey,
        money: Money,
    ) -> Result<Money, CallError<sample_v2::CatalogError>> {
        Ok(money)
    }

    async fn watch(
        &self,
        _ctx: &CallContext,
        _name: String,
        _items: &mut ItemSink<'_, Money>,
    ) -> Result<(), Failure> {
        Ok(())
    }

    async fn follow(
        &self,
        _ctx: &CallContext,
        _name: String,
        _items: &mut ItemSink<'_, Money>,
    ) -> Result<(), CallError<sample_v2::CatalogError>> {
        Ok(())
    }

    async fn upload(
        &self,
        _ctx: &CallContext,
        _items: ItemStream<'_, Money>,
    ) -> Result<i64, Failure> {
        Ok(0)
    }

    async fn ping(&self, _ctx: &CallContext) -> Result<sample_v2::Empty, Failure> {
        Ok(sample_v2::Empty {})
    }
}

fn check(what: &str, shown: String, ok: bool) -> Result<(), String> {
    println!("{} {what} -> {shown}", if ok { "ok  " } else { "FAIL" });
    if ok {
        Ok(())
    } else {
        Err(format!("{what} gave {shown}"))
    }
}

/// The checks `call sample` runs against a version 1 `Catalog` server, in Rust or C#.
pub async fn calls<R: Runtime>(
    rt: &R,
    client: &sample_v1_wire::CatalogClient<RpcChannel<R>>,
) -> Result<(), String> {
    let ctx = CallContext::new();
    let r = client.get(&ctx, Uuid::parse(ITEM).expect("uuid")).await;
    check("get(ITEM)", format!("{r:?}"), r == Ok(money("12.5", "EUR")))?;
    let r = client.get(&ctx, Uuid::parse(MISSING).expect("uuid")).await;
    let want = Err(CallError::Contract(CatalogError {
        reason: "no such item".into(),
    }));
    check("get(MISSING)", format!("{r:?}"), r == want)?;
    let r = client.names(&ctx).await;
    check(
        "names()",
        format!("{r:?}"),
        r == Err(CallError::Contract(Kind::Labor)),
    )?;
    let r = client.find(&ctx, "x".into(), Some(7)).await;
    check(
        "find(\"x\", 7)",
        format!("{r:?}"),
        r == Ok(Some(money("7", "USD"))),
    )?;
    let r = client.find(&ctx, "none".into(), None).await;
    check("find(\"none\", null)", format!("{r:?}"), r == Ok(None))?;
    let r = client.count(&ctx, vec!["a".into(), "b".into()]).await;
    check("count([a, b])", format!("{r:?}"), r == Ok(2))?;
    let r = client.ping(&ctx).await;
    check("ping()", format!("{r:?}"), r == Ok(Empty {}))?;
    let r = client.find(&ctx, "fail".into(), None).await;
    check(
        "find(\"fail\", null)",
        format!("{r:?}"),
        r == Err(Failure::new(Status::NOT_FOUND, "no 100% match: é")),
    )?;
    let key = IdempotencyKey {
        value: Uuid::parse(ITEM).expect("uuid"),
    };
    let r = client.put(&ctx, key, money("3", "GBP")).await;
    check(
        "put(key, 3 GBP)",
        format!("{r:?}"),
        r == Ok(money("3", "GBP")),
    )?;

    let mut got = Vec::new();
    let mut items = client
        .watch(&ctx, "EUR".into())
        .await
        .map_err(|f| f.to_string())?;
    while let Some(m) = items.next().await {
        got.push(m.map_err(|f| f.to_string())?);
    }
    drop(items);
    let shown: Vec<String> = got.iter().map(show).collect();
    check(
        "watch(\"EUR\")",
        format!("{shown:?}"),
        got == vec![money("1", "EUR"), money("2", "EUR"), money("3", "EUR")],
    )?;

    let r = client.follow(&ctx, "missing".into()).await.err();
    check(
        "follow(\"missing\")",
        format!("{r:?}"),
        r == Some(CallError::Contract(CatalogError {
            reason: "no such list".into(),
        })),
    )?;
    let mut items = client
        .follow(&ctx, "broken".into())
        .await
        .map_err(|e| format!("{e:?}"))?;
    let mut outcomes = Vec::new();
    while let Some(m) = items.next().await {
        outcomes.push(m.map(|m| show(&m)).map_err(|f| f.to_string()));
    }
    drop(items);
    check(
        "follow(\"broken\")",
        format!("{outcomes:?}"),
        outcomes
            == vec![
                Ok("1.0000 broken".to_string()),
                Ok("2.0000 broken".to_string()),
                Err("14 UNAVAILABLE: the list went away".to_string()),
            ],
    )?;

    let mut up = client.upload(&ctx).await.map_err(|f| f.to_string())?;
    for i in 0..5 {
        up.items()
            .send(money(&i.to_string(), "EUR"))
            .await
            .map_err(|f| f.to_string())?;
    }
    let r = up.finish().await;
    check("upload(5 items)", format!("{r:?}"), r == Ok(5))?;

    let short = CallContext::new().with_deadline(rt.now() + Duration::from_millis(100));
    let r = client.find(&short, "slow".into(), None).await;
    check(
        "find(\"slow\") with a 100 ms deadline",
        format!("{r:?}"),
        matches!(&r, Err(f) if f.status == Status::DEADLINE_EXCEEDED),
    )?;
    Ok(())
}
