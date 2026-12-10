//! The parse metrics (decisions 17 to 29): parse_observed records what parse reports, and a snapshot shows it.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use crossdb_crossql::error::Code;
use crossdb_crossql::fingerprint;
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::metrics::{HISTOGRAM_SCALE, ParseMetrics, parse_observed};
use crossdb_crossql::parse::parse;
use crossdb_diag::metrics::{MetricValue, MetricsRegistry, MetricsSnapshot};

fn attrs(p: &crossdb_diag::metrics::MetricPoint) -> Vec<(String, String)> {
    p.attributes
        .iter()
        .map(|f| (f.key.to_string(), f.value.to_string()))
        .collect()
}

/// Every point named `name`, keyed by its attributes.
fn series(s: &MetricsSnapshot, name: &str) -> BTreeMap<Vec<(String, String)>, MetricValue> {
    s.points
        .iter()
        .filter(|p| p.descriptor.name == name)
        .map(|p| (attrs(p), p.value.clone()))
        .collect()
}

fn key(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn a_fresh_registry_shows_the_histograms_and_no_attribute_series() {
    let r = MetricsRegistry::new(2, 0);
    let _m = ParseMetrics::new(&r);
    let s = r.snapshot(1);
    let names: Vec<&str> = s.points.iter().map(|p| p.descriptor.name).collect();
    assert_eq!(
        names,
        ["crossql.parse.duration", "crossql.parse.statements"]
    );
    for p in &s.points {
        match &p.value {
            MetricValue::Histogram(h) => {
                assert_eq!(h.scale, HISTOGRAM_SCALE);
                assert_eq!(h.count, 0);
            }
            v => panic!("{}: {v:?}", p.descriptor.name),
        }
    }
}

#[test]
fn observed_returns_parse_results_and_their_fingerprints() {
    let r = MetricsRegistry::new(1, 0);
    let m = ParseMetrics::new(&r);
    let text = "SELECT a FROM t WHERE x = 1; SELECT a FROM t WHERE x = 2; SELEC 3";
    let o = parse_observed(text, Dialect::CrossQl1, &m, 0);
    assert_eq!(o.script, parse(text, Dialect::CrossQl1));
    assert_eq!(o.fingerprints.len(), o.script.statements.len());
    for (f, st) in o.fingerprints.iter().zip(&o.script.statements) {
        assert_eq!(*f, fingerprint::of(text, st));
    }
}

#[test]
fn every_series_matches_what_parse_reported() {
    let r = MetricsRegistry::new(4, 0);
    let m = ParseMetrics::new(&r);
    let workload = [
        ("SELECT a FROM t WHERE x = 1", Dialect::CrossQl1),
        (
            "SELECT a FROM t WHERE x = 2; SELECT b FROM u",
            Dialect::CrossQl1,
        ),
        ("SELEC 1", Dialect::CrossQl1),
        ("SELECT 'open", Dialect::CrossQl1),
        ("SELECT a FROM t WHERE x = 3 ORDER", Dialect::CrossQl1),
        ("MATCH (n) RETURN n", Dialect::Gql),
        ("MATCH (n:Person) RETURN n", Dialect::Gql),
    ];
    let mut errors: BTreeMap<Code, u64> = BTreeMap::new();
    let mut stmts = 0u64;
    let mut per_dialect: BTreeMap<&str, u64> = BTreeMap::new();
    for (i, (text, d)) in workload.iter().enumerate() {
        let o = parse_observed(text, *d, &m, i);
        for diag in &o.script.diagnostics {
            *errors.entry(diag.code).or_default() += 1;
        }
        stmts += o.script.statements.len() as u64;
        for f in &o.fingerprints {
            *per_dialect.entry(f.dialect.name()).or_default() += 1;
        }
    }
    assert!(
        errors.len() >= 2,
        "the workload has errors of two codes: {errors:?}"
    );
    assert_eq!(errors.get(&Code::Lex0001), Some(&1));

    let s = r.snapshot(1);
    let got = series(&s, "crossql.parse.errors");
    let want: BTreeMap<_, _> = errors
        .iter()
        .map(|(c, n)| {
            (
                key(&[("code", c.as_str()), ("sqlstate", c.sqlstate())]),
                MetricValue::Counter(*n),
            )
        })
        .collect();
    assert_eq!(got, want);

    let got = series(&s, "crossql.parse.fingerprints");
    let want: BTreeMap<_, _> = per_dialect
        .iter()
        .map(|(d, n)| (key(&[("dialect", d)]), MetricValue::Counter(*n)))
        .collect();
    assert_eq!(got, want);
    assert_eq!(per_dialect.values().sum::<u64>(), stmts);

    // CrossQL: two shapes. x = 1 and x = 2 share one, SELECT b FROM u is the other, and the x = 3 statement fails.
    // GQL: two.
    let got = series(&s, "crossql.parse.fingerprints.distinct");
    assert_eq!(
        got,
        BTreeMap::from([
            (key(&[("dialect", "CROSSQL 1")]), MetricValue::Gauge(2)),
            (key(&[("dialect", "GQL")]), MetricValue::Gauge(2)),
        ])
    );

    match &series(&s, "crossql.parse.statements")[&vec![]] {
        MetricValue::Histogram(h) => {
            assert_eq!(h.count, workload.len() as u64);
            assert_eq!(h.sum, stmts);
        }
        v => panic!("{v:?}"),
    }
    match &series(&s, "crossql.parse.duration")[&vec![]] {
        MetricValue::Histogram(h) => {
            assert_eq!(h.count, workload.len() as u64);
            assert!(h.sum > 0);
        }
        v => panic!("{v:?}"),
    }
}

#[test]
fn the_same_text_in_two_dialects_is_two_fingerprints() {
    let r = MetricsRegistry::new(1, 0);
    let m = ParseMetrics::new(&r);
    let text = "MATCH (n) RETURN n";
    for d in [Dialect::CrossQl1, Dialect::Gql] {
        let o = parse_observed(text, d, &m, 0);
        assert!(o.script.is_ok(), "{d:?}: {:?}", o.script.diagnostics);
    }
    let s = r.snapshot(1);
    let got = series(&s, "crossql.parse.fingerprints.distinct");
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.values().all(|v| *v == MetricValue::Gauge(1)));
}

#[test]
fn the_distinct_estimate_tracks_many_shapes() {
    let r = MetricsRegistry::new(8, 0);
    let m = ParseMetrics::new(&r);
    // Each table name is a different shape; each shape is parsed three times with different literals.
    let shapes = 5_000u64;
    for i in 0..shapes {
        for lit in 0..3 {
            let text = format!("SELECT a FROM t{i} WHERE x = {lit}");
            parse_observed(&text, Dialect::CrossQl1, &m, (i + lit) as usize);
        }
    }
    let s = r.snapshot(1);
    let got = series(&s, "crossql.parse.fingerprints");
    assert_eq!(
        got[&key(&[("dialect", "CROSSQL 1")])],
        MetricValue::Counter(shapes * 3)
    );
    match series(&s, "crossql.parse.fingerprints.distinct")[&key(&[("dialect", "CROSSQL 1")])] {
        MetricValue::Gauge(n) => {
            let err = (n as f64 - shapes as f64).abs() / shapes as f64;
            // 4096 registers: standard error about 1.04 / sqrt(4096) = 1.6% (Flajolet et al. 2007); 5% is over 3 of them.
            assert!(err < 0.05, "estimate {n} for {shapes}");
        }
        ref v => panic!("{v:?}"),
    }
}
