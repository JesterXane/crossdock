//! Consumer contract tests (CLAUDE.md rule 11): what a registry client and an admin expect of a node, checked against
//! real nodes in this process over TCP (wiki ARCH-Registry-Format, "A node", "The contract" and "The admin view").
//! ARCH 35 moves expectations like these to a contract broker.
#![forbid(unsafe_code)]

use std::net::{SocketAddr, TcpListener};
use std::rc::Rc;
use std::time::Duration;

use arch_chassis::{LISTEN_ENV, Options, Running, start};
use arch_http::client::{ClientRequest, H1Client};
use arch_rpc::RpcChannel;
use arch_topology::Timings;
use arch_wire::{CallContext, CallError};
use contract_registry::{Instance, InstanceStatus, RegistryErrorCode};
use contract_registry_wire::RegistryClient;
use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig};
use registry::{Config, MemoryStore, Service};

/// Short timings, so a lease ends within a test. A threshold of 49% keeps self-preservation off with one instance:
/// floor(1 × 2 × 49 / 100) = 0.
fn timings() -> Timings {
    Timings {
        renew: 200,
        expire: 400,
        eviction_interval: 100,
        renewal_threshold: 49,
        threshold_update_interval: 60_000,
        fetch_interval: 200,
        delta_retention: 2_000,
        sync_empty_wait: 300,
        stale_after: 2_000,
    }
}

/// `n` free addresses on the loopback interface.
fn addresses(n: usize) -> Vec<String> {
    let held: Vec<TcpListener> = (0..n)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("a free port"))
        .collect();
    held.iter()
        .map(|l| l.local_addr().expect("its address").to_string())
        .collect()
}

fn node(rt: &RealRuntime, nodes: &[String], index: u32) -> (Running, Rc<MemoryStore>) {
    let config = Config {
        index,
        nodes: nodes.to_vec(),
        timings: timings(),
    };
    let listen = config.address().to_string();
    let store = Rc::new(MemoryStore::default());
    let service = Service::new(rt.clone(), config, store.clone());
    let options = Options {
        env: Rc::new(move |k| (k == LISTEN_ENV).then(|| listen.clone())),
        ..Options::default()
    };
    (start(rt, service, options).expect("the node starts"), store)
}

type Client = RegistryClient<RpcChannel<RealRuntime>>;

async fn client(rt: &RealRuntime, addr: &str) -> Client {
    let a: SocketAddr = addr.parse().expect("an address");
    let ch = RpcChannel::connect(rt, a, addr, arch_rpc::Options::default())
        .await
        .expect("connect");
    RegistryClient::new(ch)
}

fn ctx() -> CallContext {
    CallContext::new()
}

fn incarnation(k: u8) -> crossdb_types::uuid::Uuid {
    let mut b = [0u8; 16];
    b[6] = 0x70;
    b[8] = 0x80;
    b[15] = k;
    crossdb_types::uuid::Uuid(b)
}

fn instance(address: &str, k: u8, revision: u64, status: InstanceStatus) -> Instance {
    Instance {
        id: format!("pim@{address}"),
        service_name: "pim".into(),
        address: address.into(),
        zone: "default".into(),
        cell: "default".into(),
        build: "0.1.0".into(),
        incarnation: incarnation(k),
        revision,
        status,
        admin_override: None,
    }
}

fn code<T: std::fmt::Debug>(
    r: Result<T, CallError<contract_kernel::Error<RegistryErrorCode>>>,
) -> RegistryErrorCode {
    match r {
        Err(CallError::Contract(e)) => e.code,
        other => panic!("expected a contract error, got {other:?}"),
    }
}

/// Polls `check` every 20 ms for up to 3 s.
async fn eventually<F, Fut>(rt: &RealRuntime, what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..150 {
        if check().await {
            return;
        }
        rt.sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting until {what}");
}

fn run<F, Fut>(f: F)
where
    F: FnOnce(RealRuntime) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + 'static,
{
    let config = RuntimeConfig {
        cores: 1,
        ..RuntimeConfig::default()
    };
    RealRuntime::block_on(config, f).expect("the runtime runs");
}

#[test]
fn writes_answer_by_version_and_replicate_to_the_peer() {
    run(|rt| async move {
        let nodes = addresses(2);
        let (n0, store0) = node(&rt, &nodes, 0);
        let (n1, _) = node(&rt, &nodes, 1);
        let c0 = client(&rt, &nodes[0]).await;
        let c1 = client(&rt, &nodes[1]).await;
        let me = "127.0.0.1:9001";

        // Register STARTING, then UP: each a new revision, each a change.
        assert!(
            c0.register(&ctx(), instance(me, 1, 1, InstanceStatus::Starting), false)
                .await
                .unwrap()
        );
        assert!(
            c0.register(&ctx(), instance(me, 1, 2, InstanceStatus::Up), false)
                .await
                .unwrap()
        );
        // The same write again changes nothing (rule 4).
        assert!(
            !c0.register(&ctx(), instance(me, 1, 2, InstanceStatus::Up), false)
                .await
                .unwrap()
        );
        // An older revision is superseded.
        assert_eq!(
            code(
                c0.register(&ctx(), instance(me, 1, 1, InstanceStatus::Up), false)
                    .await
            ),
            RegistryErrorCode::Superseded
        );
        // A renewal of the held version restarts the lease and changes nothing.
        let id = format!("pim@{me}");
        assert!(
            !c0.renew(&ctx(), id.clone(), incarnation(1), 2, false)
                .await
                .unwrap()
        );
        // An id the node does not hold is not_found; so is a newer version than the one held.
        assert_eq!(
            code(
                c0.renew(
                    &ctx(),
                    "pim@127.0.0.1:9999".into(),
                    incarnation(1),
                    1,
                    false
                )
                .await
            ),
            RegistryErrorCode::NotFound
        );
        assert_eq!(
            code(c0.renew(&ctx(), id.clone(), incarnation(2), 1, false).await),
            RegistryErrorCode::NotFound
        );
        // A record whose id is not service@address is invalid.
        let mut bad = instance(me, 1, 1, InstanceStatus::Up);
        bad.id = "pim@elsewhere:1".into();
        assert_eq!(
            code(c0.register(&ctx(), bad, false).await),
            RegistryErrorCode::InvalidInstance
        );

        // Node 1 starts with no peer data to sync, so it answers syncing first; the forwards reach it either way.
        eventually(&rt, "node 1 holds the replicated record", || async {
            match c1.fetch_full(&ctx()).await {
                Ok(s) => s
                    .instances
                    .iter()
                    .any(|i| i.id == id && i.status == InstanceStatus::Up),
                Err(_) => false,
            }
        })
        .await;
        let full0 = c0.fetch_full(&ctx()).await.unwrap();
        let full1 = c1.fetch_full(&ctx()).await.unwrap();
        assert_eq!(
            full0.digest, full1.digest,
            "both nodes hold the same registry"
        );
        assert_eq!(store0.instances().len(), 1, "the store holds the record");

        // A cancel removes it on both nodes, and the delta names it as removed.
        assert!(
            c0.cancel(&ctx(), id.clone(), incarnation(1), false)
                .await
                .unwrap()
        );
        eventually(&rt, "node 1 drops the cancelled record", || async {
            c1.fetch_full(&ctx())
                .await
                .is_ok_and(|s| s.instances.is_empty())
        })
        .await;
        let delta = c0.fetch_delta(&ctx()).await.unwrap();
        assert_eq!(delta.removed, vec![id]);
        assert!(store0.instances().is_empty());
        let telemetry = n0.telemetry();
        assert!(telemetry.contains_key("registry.replications{node=0,result=sent}"));
        n0.stop().await.unwrap();
        n1.stop().await.unwrap();
    });
}

#[test]
fn an_override_from_one_node_reaches_the_other_and_the_view() {
    run(|rt| async move {
        let nodes = addresses(2);
        let (n0, _) = node(&rt, &nodes, 0);
        let (n1, _) = node(&rt, &nodes, 1);
        let c0 = client(&rt, &nodes[0]).await;
        let c1 = client(&rt, &nodes[1]).await;
        let me = "127.0.0.1:9002";
        let id = format!("pim@{me}");
        c0.register(&ctx(), instance(me, 1, 1, InstanceStatus::Up), false)
            .await
            .unwrap();
        // An admin's override on node 1: stamped there, forwarded to node 0.
        assert!(
            c1.set_override(&ctx(), id.clone(), true, None, false)
                .await
                .unwrap()
        );
        eventually(&rt, "node 0 holds the override", || async {
            c0.fetch_full(&ctx()).await.is_ok_and(|s| {
                s.instances.iter().any(|i| {
                    i.admin_override
                        .as_ref()
                        .is_some_and(|o| o.out_of_service && o.revision == 1 && o.node == 1)
                })
            })
        })
        .await;

        let addr: SocketAddr = nodes[0].parse().unwrap();
        let mut h = H1Client::connect(&rt, addr).await.expect("connect");
        let r = h
            .send(&ClientRequest::get("/registry/v1/view", "registry"))
            .await
            .expect("a response");
        let body = String::from_utf8_lossy(&r.body).into_owned();
        assert_eq!(r.status, 200, "{body}");
        assert_eq!(r.headers.get_str("content-type"), Some("application/json"));
        assert!(
            body.starts_with(r#"{"node":0,"selfPreservation":false,"#),
            "{body}"
        );
        assert!(
            body.contains(&format!(
                r#""id":"{id}","service":"pim","address":"{me}","zone":"default","cell":"default","build":"0.1.0""#
            )),
            "{body}"
        );
        assert!(
            body.contains(r#""status":"UP","override":{"outOfService":true,"revision":1,"node":1},"effectiveStatus":"OUT_OF_SERVICE""#),
            "{body}"
        );
        n0.stop().await.unwrap();
        n1.stop().await.unwrap();
    });
}

#[test]
fn a_late_node_syncs_and_an_unrenewed_lease_is_evicted() {
    run(|rt| async move {
        let nodes = addresses(2);
        let (n0, _) = node(&rt, &nodes, 0);
        let c0 = client(&rt, &nodes[0]).await;
        let me = "127.0.0.1:9003";
        let id = format!("pim@{me}");
        // Node 0 answers syncing until sync-empty-wait ends: node 1 is not running.
        assert_eq!(
            code(c0.fetch_full(&ctx()).await),
            RegistryErrorCode::Syncing
        );
        c0.register(&ctx(), instance(me, 1, 1, InstanceStatus::Up), false)
            .await
            .unwrap();
        rt.sleep(Duration::from_millis(350)).await;
        assert_eq!(c0.fetch_full(&ctx()).await.unwrap().instances.len(), 1);
        // Keep the lease alive while node 1 starts and syncs from node 0.
        c0.renew(&ctx(), id.clone(), incarnation(1), 1, false)
            .await
            .unwrap();
        let (n1, _) = node(&rt, &nodes, 1);
        let c1 = client(&rt, &nodes[1]).await;
        eventually(&rt, "node 1 synced the record from node 0", || async {
            c1.fetch_full(&ctx())
                .await
                .is_ok_and(|s| s.instances.len() == 1)
        })
        .await;
        // No renewals: each node evicts on its own once the lease is past.
        eventually(&rt, "both nodes evicted the record", || async {
            let a = c0
                .fetch_full(&ctx())
                .await
                .is_ok_and(|s| s.instances.is_empty());
            let b = c1
                .fetch_full(&ctx())
                .await
                .is_ok_and(|s| s.instances.is_empty());
            a && b
        })
        .await;
        assert_eq!(
            n0.telemetry().get("registry.evictions{node=0}"),
            Some(&arch_chassis::telemetry::MetricValue::Counter(1))
        );
        n0.stop().await.unwrap();
        n1.stop().await.unwrap();
    });
}
