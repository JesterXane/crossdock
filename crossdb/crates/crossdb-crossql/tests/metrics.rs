//! The parse metrics (decisions 17 to 29): parse_observed records what parse reports, and a snapshot shows it.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use crossdb_crossql::error::Code;
use crossdb_crossql::fingerprint;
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
fn a_fresh_registry_shows_the_statements_histogram_and_no_attribute_series() {
    let r = MetricsRegistry::new(2, 0);
    let _m = ParseMetrics::new(&r);
    let s = r.snapshot(1);
    let names: Vec<&str> = s.points.iter().map(|p| p.descriptor.name).collect();
    // The duration has one series per construct, so it appears once a parse is recorded.
    assert_eq!(names, ["crossql.parse.statements"]);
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
    let text = "FROM t |> WHERE x = 1; FROM t |> WHERE x = 2; FORM t";
    let o = parse_observed(text, &m, 0);
    assert_eq!(o.script, parse(text));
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
        "FROM t |> WHERE x = 1",
        "FROM t |> WHERE x = 2; FROM u |> SELECT b",
        "FORM t",
        "VALUES ('open)",
        "FROM t |> WHERE x = 3 |> ORDER",
        "MATCH ON g NODE n",
        "MATCH ON g NODE n IS Person",
    ];
    let mut errors: BTreeMap<Code, u64> = BTreeMap::new();
    let mut stmts = 0u64;
    let mut fingerprinted = 0u64;
    for (i, text) in workload.iter().enumerate() {
        let o = parse_observed(text, &m, i);
        for diag in &o.script.diagnostics {
            *errors.entry(diag.code).or_default() += 1;
        }
        stmts += o.script.statements.len() as u64;
        fingerprinted += o.fingerprints.len() as u64;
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
    assert_eq!(
        got,
        BTreeMap::from([(vec![], MetricValue::Counter(fingerprinted))])
    );
    assert_eq!(fingerprinted, stmts);

    // Four shapes: x = 1 and x = 2 share one, the FROM u statement is the second, the two graph statements are the
    // third and fourth, and the x = 3 statement fails.
    let got = series(&s, "crossql.parse.fingerprints.distinct");
    assert_eq!(got, BTreeMap::from([(vec![], MetricValue::Gauge(4))]));

    match &series(&s, "crossql.parse.statements")[&vec![]] {
        MetricValue::Histogram(h) => {
            assert_eq!(h.count, workload.len() as u64);
            assert_eq!(h.sum, stmts);
        }
        v => panic!("{v:?}"),
    }
    // One series per construct (JAM-1057 decisions 25cp to 25cr): the three one-statement reads are `query`, the
    // two-statement script is `script`, and the three texts with an error are `unknown`.
    let got: BTreeMap<_, _> = series(&s, "crossql.parse.duration")
        .into_iter()
        .map(|(k, v)| match v {
            MetricValue::Histogram(h) => {
                assert!(h.sum > 0);
                (k, h.count)
            }
            v => panic!("{v:?}"),
        })
        .collect();
    let want = BTreeMap::from([
        (key(&[("construct", "query")]), 3),
        (key(&[("construct", "script")]), 1),
        (key(&[("construct", "unknown")]), 3),
    ]);
    assert_eq!(got, want);
}

#[test]
fn the_distinct_estimate_tracks_many_shapes() {
    let r = MetricsRegistry::new(8, 0);
    let m = ParseMetrics::new(&r);
    // Each table name is a different shape; each shape is parsed three times with different literals.
    let shapes = 5_000u64;
    for i in 0..shapes {
        for lit in 0..3 {
            let text = format!("FROM t{i} |> WHERE x = {lit} |> SELECT a");
            parse_observed(&text, &m, (i + lit) as usize);
        }
    }
    let s = r.snapshot(1);
    let got = series(&s, "crossql.parse.fingerprints");
    assert_eq!(got[&vec![]], MetricValue::Counter(shapes * 3));
    match series(&s, "crossql.parse.fingerprints.distinct")[&vec![]] {
        MetricValue::Gauge(n) => {
            let err = (n as f64 - shapes as f64).abs() / shapes as f64;
            // 4096 registers: standard error about 1.04 / sqrt(4096) = 1.6% (Flajolet et al. 2007); 5% is over 3 of them.
            assert!(err < 0.05, "estimate {n} for {shapes}");
        }
        ref v => panic!("{v:?}"),
    }
}
