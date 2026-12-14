//! The lowering metrics (DB 37 decisions 17 and 58).

#![forbid(unsafe_code)]

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::script::bind_script;
use crossdb_catalog::MemoryCatalog;
use crossdb_diag::error::Field;
use crossdb_diag::metrics::{MetricValue, MetricsRegistry};
use crossdb_lower::metrics::{LowerMetrics, lower_observed, model};

const SETUP: &str = "CREATE TABLE customers (id TEXT PRIMARY KEY, name TEXT NOT NULL);
CREATE TABLE warehouses (id TEXT PRIMARY KEY, city TEXT NOT NULL);
CREATE TABLE ships_to (id BIGINT PRIMARY KEY, customer_id TEXT NOT NULL REFERENCES customers (id),
  warehouse_id TEXT NOT NULL REFERENCES warehouses (id));
CREATE INDEX ships_to_customer ON ships_to (customer_id);
CREATE INDEX ships_to_warehouse ON ships_to (warehouse_id);
CREATE PROPERTY GRAPH supply
  NODE TABLES (customers KEY (id) LABEL Customer PROPERTIES (id, name),
    warehouses KEY (id) LABEL Warehouse PROPERTIES (id, city))
  EDGE TABLES (ships_to KEY (id) SOURCE KEY (customer_id) REFERENCES customers (id)
    DESTINATION KEY (warehouse_id) REFERENCES warehouses (id) LABEL SHIPS_TO);
";

#[test]
fn every_lowering_is_recorded_by_kind_and_model() {
    let registry = MetricsRegistry::new(2, 0);
    let m = LowerMetrics::new(&registry);
    let src = format!(
        "{SETUP}FROM customers |> SELECT name;
FROM customers |> WHERE id = 'C-1' |> SELECT name;
MATCH ON supply NODE c IS Customer |> FOLLOW OUT SHIPS_TO TO w |> SELECT w.city AS city;
START TRANSACTION"
    );
    let mut cat = MemoryCatalog::new();
    let mut session = Session::default();
    let sts = bind_script(&src, &mut cat, &mut session, &[], &AllowAll).expect("binds");
    for st in &sts[sts.len() - 4..] {
        lower_observed(st, &m, 1).expect("lowers");
    }
    let snap = registry.snapshot(1).points;
    // The duration also carries `construct` (JAM-1057 decision 25cp): every statement here is a query or a
    // transaction.
    let series = |name: &str, kind: &str, model: &str| {
        let mut want = vec![Field::new("kind", kind), Field::new("model", model)];
        if name == "crossql.lower.duration" {
            want.push(Field::new("construct", kind));
        }
        snap.iter()
            .find(|p| p.descriptor.name == name && p.attributes == want)
            .map(|p| match &p.value {
                MetricValue::Histogram(h) => h.count,
                v => panic!("{name} isn't a histogram: {v:?}"),
            })
    };
    for name in [
        "crossql.lower.duration",
        "crossql.lower.nodes",
        "crossql.lower.columns",
    ] {
        assert_eq!(series(name, "query", "relational"), Some(2), "{name}");
        assert_eq!(series(name, "query", "graph+relational"), Some(1), "{name}");
        assert_eq!(series(name, "transaction", "-"), Some(1), "{name}");
    }
    assert!(
        !snap
            .iter()
            .any(|p| p.descriptor.name == "crossql.lower.errors")
    );
}

#[test]
fn the_model_attribute_lists_families_alphabetically() {
    assert_eq!(model(0), "-");
    assert_eq!(model(0b1010), "graph+relational");
    assert_eq!(
        model(0b11_1111),
        "document+graph+hierarchy+relational+search+time-series"
    );
}
