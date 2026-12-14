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
        ("FROM item |> WHERE id = 1 |> SELECT sku", true),
        ("FROM item |> SELECT sku", false),
        ("FROM item |> WHERE sku = 'a' |> SELECT id", true),
        ("FROM item |> WHERE sku = 'b' |> SELECT id", true),
        ("EXPLAIN FROM item |> SELECT sku", true),
        (
            "EXPLAIN ANALYZE FROM item |> WHERE id = 1 |> SELECT sku",
            true,
        ),
        (
            "EXPLAIN ANALYZE FROM item |> WHERE sku = 'c' |> SELECT id",
            true,
        ),
        // Refused as the statement alone would be: it counts as refused, not as an EXPLAIN (DB 46b decision 3).
        ("EXPLAIN ANALYZE FROM item |> SELECT sku", false),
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
    // By kind and construct (JAM-1057 decision 25cp): an EXPLAIN keeps its statement's kind, and is `explain`.
    for construct in ["query", "explain"] {
        match get(
            "crossql.plan.duration",
            vec![
                Field::new("kind", "query"),
                Field::new("construct", construct),
            ],
        ) {
            Some(MetricValue::Histogram(h)) => assert_eq!(h.count, 4, "{construct}"),
            v => panic!("{construct}: {v:?}"),
        }
    }
    let durations = snap
        .iter()
        .filter(|p| p.descriptor.name == "crossql.plan.duration")
        .count();
    assert_eq!(durations, 2);
}
