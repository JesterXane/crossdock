//! Location transparency (ARCH 8, decisions 2, 6, 11, 22, 24 to 26): the generated `CatalogLocal`, `CatalogCaller`
//! and `CatalogBinding` on the `sample` service, which has every method form. The same calls give the same results
//! through the client (over the in-memory channel) and through the in-process adapter.
#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use arch_wire::call::mem::{MemChannel, block_on};
use arch_wire::{
    BindingProblem, Bindings, CallContext, CallError, Clock, Failure, ItemSink, ItemStream,
    LocalOptions, Metadata, Status,
};
use arch_wire_compile::{
    CatalogBinding, CatalogCaller, CatalogClient, CatalogLocal, CatalogServer, CatalogService,
};
use contract_kernel::{IdempotencyKey, Money};
use contract_sample::{CatalogError, Empty, Kind};
use crossdb_types::num::Decimal;
use crossdb_types::uuid::Uuid;

/// A money value at scale 4, the scale its cxw codec writes, so a value reads back exactly as built.
fn money(amount: &str, currency: &str) -> Money {
    let (int, frac) = amount.split_once('.').unwrap_or((amount, ""));
    Money {
        amount: Decimal::parse(&format!("{int}.{frac:0<4}")).unwrap(),
        currency_code: currency.into(),
    }
}

/// One `put` as the implementation saw it: the actor, the idempotency key, and whether its context was strict.
type Put = (Option<String>, Option<Uuid>, bool);

/// What the implementation saw.
#[derive(Default)]
struct Seen {
    /// The actor and idempotency key `put` saw, and whether its context was strict.
    puts: RefCell<Vec<Put>>,
    /// Items the endless `watch` has sent.
    watched: Cell<u32>,
}

#[derive(Clone, Default)]
struct Shop(Rc<Seen>);

impl CatalogServer for Shop {
    async fn get(&self, _: &CallContext, id: Uuid) -> Result<Money, CallError<CatalogError>> {
        if id == Uuid([0; 16]) {
            return Err(CallError::Contract(CatalogError {
                reason: "no such item".into(),
            }));
        }
        Ok(money("12.5", "EUR"))
    }

    async fn find(
        &self,
        _: &CallContext,
        name: String,
        limit: Option<i32>,
    ) -> Result<Option<Money>, Failure> {
        match name.as_str() {
            "none" => Ok(None),
            "fail" => Err(Failure::new(Status::NOT_FOUND, "no match")),
            _ => Ok(Some(money(&limit.unwrap_or(0).to_string(), "USD"))),
        }
    }

    async fn names(&self, _: &CallContext) -> Result<Vec<String>, CallError<Kind>> {
        Err(CallError::Contract(Kind::Labor))
    }

    async fn count(&self, _: &CallContext, tags: Vec<String>) -> Result<i64, Failure> {
        Ok(tags.len() as i64)
    }

    async fn put(
        &self,
        ctx: &CallContext,
        _key: IdempotencyKey,
        money: Money,
    ) -> Result<Money, CallError<CatalogError>> {
        let m = ctx.metadata();
        self.0
            .puts
            .borrow_mut()
            .push((m.actor.clone(), m.idempotency_key, ctx.is_strict()));
        Ok(money)
    }

    async fn watch(
        &self,
        _: &CallContext,
        name: String,
        items: &mut ItemSink<'_, Money>,
    ) -> Result<(), Failure> {
        // `endless` never ends: the caller reads as many as it wants (in-process only; the in-memory channel of the
        // remote path runs a handler to its end). Any other name sends three items.
        let mut n = 0;
        while name == "endless" || n < 3 {
            n += 1;
            self.0.watched.set(n);
            items.send(money(&n.to_string(), &name)).await?;
        }
        Ok(())
    }

    async fn follow(
        &self,
        _: &CallContext,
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
        Ok(())
    }

    async fn upload(
        &self,
        _: &CallContext,
        mut items: ItemStream<'_, Money>,
    ) -> Result<i64, Failure> {
        let mut n = 0;
        while let Some(m) = items.next().await {
            m?;
            n += 1;
        }
        Ok(n)
    }

    async fn ping(&self, _: &CallContext) -> Result<Empty, Failure> {
        Ok(Empty {})
    }
}

/// A clock that stands at `now`.
struct Fixed(Duration);

impl Clock for Fixed {
    fn now(&self) -> Duration {
        self.0
    }
}

fn options() -> LocalOptions {
    LocalOptions::new(Rc::new(Fixed(Duration::from_secs(100))))
}

type Caller = CatalogCaller<MemChannel<CatalogService<Shop>>, Shop>;

fn both(options: LocalOptions) -> [Caller; 2] {
    [
        CatalogCaller::Remote(CatalogClient::new(MemChannel::new(CatalogService(
            Shop::default(),
        )))),
        CatalogCaller::Local(CatalogLocal::new(Shop::default(), options)),
    ]
}

/// What every method gives, as text, so the two paths can be compared.
fn run_all(c: &Caller) -> Vec<String> {
    block_on(async {
        let ctx = CallContext::new();
        let mut out = vec![
            format!("{:?}", c.get(&ctx, Uuid([1; 16])).await),
            format!("{:?}", c.get(&ctx, Uuid([0; 16])).await),
            format!("{:?}", c.find(&ctx, "x".into(), Some(3)).await),
            format!("{:?}", c.find(&ctx, "none".into(), None).await),
            format!("{:?}", c.find(&ctx, "fail".into(), None).await),
            format!("{:?}", c.names(&ctx).await),
            format!("{:?}", c.count(&ctx, vec!["a".into(), "b".into()]).await),
            format!(
                "{:?}",
                c.put(
                    &ctx,
                    IdempotencyKey {
                        value: Uuid([5; 16])
                    },
                    money("3", "GBP")
                )
                .await
            ),
            format!("{:?}", c.ping(&ctx).await),
        ];
        let mut w = c.watch(&ctx, "W".into()).await.unwrap();
        while let Some(i) = w.next().await {
            out.push(format!("{i:?}"));
        }
        let mut f = c.follow(&ctx, "F".into()).await.unwrap();
        while let Some(i) = f.next().await {
            out.push(format!("{i:?}"));
        }
        out.push(format!(
            "{:?}",
            c.follow(&ctx, "missing".into()).await.map(|_| ())
        ));
        let mut u = c.upload(&ctx).await.unwrap();
        for i in 0..4 {
            u.items().send(money(&i.to_string(), "X")).await.unwrap();
        }
        out.push(format!("{:?}", u.finish().await));
        out
    })
}

#[test]
fn the_client_and_the_in_process_adapter_give_the_same_results() {
    for strict in [false, true] {
        let [remote, local] = both(options().with_strict(strict));
        let r = run_all(&remote);
        assert_eq!(r, run_all(&local), "strict {strict}");
        assert!(
            r[1].contains("no such item") && r[4].contains("NOT_FOUND")
                || r[4].contains("no match")
        );
        assert_eq!(r.len(), 9 + 3 + 2 + 2);
    }
}

#[test]
fn an_endless_stream_is_read_one_item_at_a_time() {
    let local = CatalogLocal::new(Shop::default(), options());
    block_on(async {
        let ctx = CallContext::new();
        let mut w = local.watch(&ctx, "endless".into()).await.unwrap();
        for _ in 0..5 {
            w.next().await.unwrap().unwrap();
        }
        // One item is waiting to be read, at most.
        assert!(local.server().0.watched.get() <= 6);
    });
}

#[test]
fn the_callee_runs_in_the_callers_context() {
    let local = CatalogLocal::new(Shop::default(), options().with_strict(true));
    let ctx = CallContext::new().with_metadata(Metadata {
        actor: Some("ops@example".into()),
        ..Metadata::default()
    });
    block_on(local.put(
        &ctx,
        IdempotencyKey {
            value: Uuid([5; 16]),
        },
        money("1", "EUR"),
    ))
    .unwrap();
    assert_eq!(
        *local.server().0.puts.borrow(),
        vec![(Some("ops@example".into()), Some(Uuid([5; 16])), true)]
    );
}

#[test]
fn the_minimum_budget_and_cancellation_apply_in_process() {
    let local = CatalogLocal::new(
        Shop::default(),
        options().with_min_budget(Duration::from_millis(10)),
    );
    let now = Duration::from_secs(100);
    block_on(async {
        let short = CallContext::new().with_deadline(now + Duration::from_millis(5));
        assert_eq!(
            local.ping(&short).await.unwrap_err().status,
            Status::DEADLINE_EXCEEDED
        );
        let e = local.get(&short, Uuid([1; 16])).await.unwrap_err();
        assert!(matches!(e, CallError::Status(f) if f.status == Status::DEADLINE_EXCEEDED));
        assert_eq!(
            local.watch(&short, "W".into()).await.err().unwrap().status,
            Status::DEADLINE_EXCEEDED
        );
        let enough = CallContext::new().with_deadline(now + Duration::from_millis(10));
        local.ping(&enough).await.unwrap();
        let cancelled = CallContext::new();
        cancelled.cancel().fire();
        assert_eq!(
            local.ping(&cancelled).await.unwrap_err().status,
            Status::CANCELLED
        );
    });
}

#[test]
fn strict_mode_refuses_a_chatty_call_on_both_paths() {
    for c in both(options().with_strict(true)) {
        block_on(async {
            let ctx = CallContext::new().with_strict_scope();
            c.count(&ctx, vec![]).await.unwrap();
            let e = c.count(&ctx, vec![]).await.unwrap_err();
            assert_eq!(e.status, Status::FAILED_PRECONDITION);
            assert_eq!(
                e.message,
                "chatty call: /sample.Catalog/count called twice in one call context"
            );
            let mut w = c.watch(&ctx, "W".into()).await.unwrap();
            w.next().await.unwrap().unwrap();
            assert_eq!(
                c.watch(&ctx, "W".into()).await.err().unwrap().status,
                Status::FAILED_PRECONDITION
            );
        });
    }
}

#[test]
fn the_binding_table_gives_the_caller_or_a_startup_error() {
    block_on(async {
        let connect = |addr: String| async move {
            assert_eq!(addr, "127.0.0.1:7001");
            Ok::<_, Failure>(MemChannel::new(CatalogService(Shop::default())))
        };
        let local = Bindings::new().local("sample.Catalog");
        let c: Caller = local
            .catalog(Shop::default, options(), connect)
            .await
            .unwrap();
        assert!(matches!(c, CatalogCaller::Local(_)));
        let remote = Bindings::new().remote("sample.Catalog", "127.0.0.1:7001");
        let c: Caller = remote
            .catalog(Shop::default, options(), connect)
            .await
            .unwrap();
        assert!(matches!(c, CatalogCaller::Remote(_)));
        c.ping(&CallContext::new()).await.unwrap();

        let missing = Bindings::new().local("sample.Other");
        let e = missing
            .catalog::<MemChannel<CatalogService<Shop>>, Shop, _>(Shop::default, options(), connect)
            .await
            .err()
            .unwrap();
        assert_eq!(
            (e.service.as_str(), &e.problem),
            ("sample.Catalog", &BindingProblem::Missing)
        );
        let refused = |_: String| async {
            Err::<MemChannel<CatalogService<Shop>>, _>(Failure::new(Status::UNAVAILABLE, "refused"))
        };
        let e = remote
            .catalog(Shop::default, options(), refused)
            .await
            .err()
            .unwrap();
        assert!(e.to_string().contains("127.0.0.1:7001"), "{e}");
    });
}

/// Strict mode (decision 2) puts the request and the reply through cxw, so the in-process result is what a remote
/// call gives: here a decimal comes back at the scale its codec writes. Without strict mode the value is passed as
/// built.
#[test]
fn strict_mode_returns_what_the_wire_returns() {
    fn amount(r: Result<Money, CallError<CatalogError>>) -> String {
        format!("{:?}", r.unwrap().amount)
    }
    let remote = CatalogClient::new(MemChannel::new(CatalogService(Shop::default())));
    let plain = CatalogLocal::new(Shop::default(), options());
    let strict = CatalogLocal::new(Shop::default(), options().with_strict(true));
    let built = Money {
        amount: Decimal::parse("7.5").unwrap(),
        currency_code: "EUR".into(),
    };
    let key = || IdempotencyKey {
        value: Uuid([5; 16]),
    };
    block_on(async {
        let ctx = CallContext::new();
        let wire = amount(remote.put(&ctx, key(), built.clone()).await);
        assert_eq!(amount(strict.put(&ctx, key(), built.clone()).await), wire);
        assert_ne!(amount(plain.put(&ctx, key(), built.clone()).await), wire);
    });
}
