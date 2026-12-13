//! The planning metrics (DB 46 decision 12; `analyze`, DB 46b decision 8).

#![forbid(unsafe_code)]

mod common;

use crossdb_bind::ScanPolicy;
use crossdb_diag::error::Field;
use crossdb_diag::metrics::{MetricValue, MetricsRegistry};
use crossdb_opt::metrics::{PlanMetrics, plan_observed};

const SETUP: &str = "CREATE TABLE item (id BIGINT PRIMARY KEY, sku TEXT NOT NULL,
  PATH by_sku (sku) ALLOW SCAN 'a short list');";

#[test]
fn refusals_exemptions_explains_and_durations_are_recorded() {
    let registry = MetricsRegistry::new(2, 0);
    let m = PlanMetrics::new(&registry);
    for (q, ok) in [
        ("SELECT sku FROM item WHERE id = 1", true),
        ("SELECT sku FROM item", false),
        ("SELECT id FROM item WHERE sku = 'a'", true),
        ("SELECT id FROM item WHERE sku = 'b'", true),
        ("EXPLAIN SELECT sku FROM item", true),
        ("EXPLAIN ANALYZE SELECT sku FROM item WHERE id = 1", true),
        ("EXPLAIN ANALYZE SELECT id FROM item WHERE sku = 'c'", true),
        // Refused as the statement alone would be: it counts as refused, not as an EXPLAIN (DB 46b decision 3).
        ("EXPLAIN ANALYZE SELECT sku FROM item", false),
    ] {
        let (cat, _, st, ir) = common::prepare(SETUP, q);
        let r = plan_observed(&st, &ir, &cat, ScanPolicy::Forbid, &m, 1);
        assert_eq!(r.is_ok(), ok, "{q}: {r:?}");
    }
    let snap = registry.snapshot(1).points;
    let get = |name: &str, attrs: Vec<Field>| {
        snap.iter()
            .find(|p| p.descriptor.name == name && p.attributes == attrs)
            .map(|p| p.value.clone())
    };
    assert_eq!(
        get("crossql.plan.refused", vec![Field::new("table", "item")]),
        Some(MetricValue::Counter(2))
    );
    assert_eq!(
        get(
            "crossql.plan.exempt",
            vec![Field::new("table", "item"), Field::new("path", "by_sku")]
        ),
        Some(MetricValue::Counter(3))
    );
    assert_eq!(
        get("crossql.plan.explain", vec![Field::new("analyze", "false")]),
        Some(MetricValue::Counter(1))
    );
    assert_eq!(
        get("crossql.plan.explain", vec![Field::new("analyze", "true")]),
        Some(MetricValue::Counter(2))
    );
    match get("crossql.plan.duration", vec![Field::new("kind", "query")]) {
        Some(MetricValue::Histogram(h)) => assert_eq!(h.count, 8),
        v => panic!("{v:?}"),
    }
}
