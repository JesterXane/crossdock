//! What the vectors do not reach: startup (sync from a peer, or `syncing` for `sync-empty-wait`), the node status,
//! and a client's freshness and seed view.
#![forbid(unsafe_code)]

use arch_registry::vectors::instance;
use arch_registry::{Call, ErrorCode, Freshness, Node, Status};
use arch_topology::Timings;

#[test]
fn a_node_that_synced_nothing_refuses_fetches_for_sync_empty_wait() {
    let t = Timings::default();
    let mut n = Node::new(t, 0, 1_000, 1);
    n.start_empty(1_000);
    assert_eq!(n.fetch_full(1_000), Err(ErrorCode::Syncing));
    assert_eq!(n.fetch_delta(300_999).unwrap_err(), ErrorCode::Syncing);
    // Writes are accepted at once.
    assert!(
        n.handle(
            2_000,
            Call::Register(instance("a", 1, 1, Status::Up)),
            false
        )
        .unwrap()
        .changed
    );
    assert!(n.status(2_000).syncing);
    assert_eq!(n.fetch_full(301_000).unwrap().instances.len(), 1);
}

#[test]
fn a_node_that_synced_from_a_peer_holds_its_records_and_overrides_with_fresh_leases() {
    let t = Timings::default();
    let mut peer = Node::new(t, 0, 0, 1);
    peer.handle(0, Call::Register(instance("a", 1, 1, Status::Up)), false)
        .unwrap();
    peer.handle(
        0,
        Call::SetOverride {
            id: "a@127.0.0.1:1".into(),
            out_of_service: true,
            stamp: None,
        },
        false,
    )
    .unwrap();
    let snap = peer.fetch_full(0).unwrap();
    let mut n = Node::new(t, 1, 50_000, 2);
    n.sync(50_000, &snap);
    assert_eq!(n.fetch_full(50_000).unwrap(), snap);
    let s = n.status(50_000);
    assert_eq!((s.expected, s.threshold, s.syncing), (1, 1, false));
    // The lease is the node's own: from 50 s, it ends at 140 s.
    assert!(
        n.due(140_000)
            .iter()
            .all(|e| !matches!(e, arch_registry::Event::Evicted(_)))
    );
}

#[test]
fn freshness_needs_a_full_fetch_first_and_after_delta_retention_and_flags_stale() {
    let mut f = Freshness::default();
    assert!(f.needs_full(0, 180_000));
    f.fetched(10_000);
    assert!(!f.needs_full(190_000, 180_000));
    assert!(f.needs_full(190_001, 180_000));
    assert!(!f.stale(190_000, 0, 180_000));
    assert!(f.stale(190_001, 0, 180_000));
    assert!(Freshness::default().stale(180_001, 0, 180_000));
}

#[test]
fn the_seed_view_routes_to_the_plans_peers() {
    let mut c = arch_registry::Cache::seed(&[
        ("pim".into(), "127.0.0.1:8101".into()),
        ("pim".into(), "127.0.0.1:8102".into()),
    ]);
    assert_eq!(c.pick("pim").unwrap().id, "pim@127.0.0.1:8101");
    assert_eq!(c.pick("pim").unwrap().id, "pim@127.0.0.1:8102");
    assert!(c.pick("orders").is_none());
}
