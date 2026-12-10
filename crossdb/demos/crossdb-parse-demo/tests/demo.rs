//! The DB 35 demo's scenes do what the recording shows.
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crossdb_crossql::error::Code;
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::parse;
use crossdb_parse_demo::{
    MISTAKES, OTHER_SHAPE, SAME_SHAPE, TREE_QUERY, corpus, describe, fingerprints, tree,
};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn the_tree_nests_by_span_and_covers_three_models() {
    let s = parse(TREE_QUERY, Dialect::CrossQl1);
    assert!(s.is_ok(), "{:?}", s.diagnostics);
    let rows = tree(TREE_QUERY, &s.statements[0]);
    assert_eq!(rows[0].kind, "Statement");
    assert_eq!(rows[0].depth, 0);
    assert!(rows[1..].iter().all(|r| r.depth > 0));
    for kind in [
        "TableRef::Named",
        "GraphPattern",
        "PathExpr::Edge",
        "JsonFunction::Value",
        "PipeStep::Join",
    ] {
        assert!(rows.iter().any(|r| r.kind == kind), "{kind}");
    }
    // Depth goes up by at most one from a row to the next.
    for w in rows.windows(2) {
        assert!(w[1].depth <= w[0].depth + 1);
    }
    let edge = rows.iter().find(|r| r.kind == "PathExpr::Edge").unwrap();
    assert_eq!(edge.text, "-[:SHIPS_TO]->");
    assert_eq!(edge.at, "3:25-3:39");
}

#[test]
fn three_spellings_one_fingerprint() {
    let mut all = SAME_SHAPE.to_vec();
    all.push(OTHER_SHAPE);
    let f = fingerprints(&all).unwrap();
    assert_eq!(f[0], f[1]);
    assert_eq!(f[0], f[2]);
    assert_ne!(f[0].hash, f[3].hash);
}

#[test]
fn the_mistakes_are_each_reported_and_the_good_statement_parses() {
    let s = parse(MISTAKES, Dialect::CrossQl1);
    let codes: Vec<Code> = s.diagnostics.iter().map(|d| d.code).collect();
    assert_eq!(
        codes,
        [
            Code::Syn0001,
            Code::Syn0001,
            Code::Syn0004,
            Code::Syn0003,
            Code::Syn0001
        ]
    );
    assert_eq!(s.statements.len(), 1);
    // A hint or a suggestion for each, apart from the missing operand.
    let helped = s
        .diagnostics
        .iter()
        .filter(|d| d.hint.is_some() || d.suggestion.is_some())
        .count();
    assert_eq!(helped, 4);
}

#[test]
fn the_corpus_passes_the_parser_gate() {
    let run = corpus(&root()).unwrap();
    assert!(run.checked >= 237, "{}", run.checked);
}

#[test]
fn describe_shows_the_tree_or_the_errors() {
    let ok = describe("select A from T where b = 1;", Dialect::CrossQl1);
    assert!(
        ok.contains("canonical    SELECT A FROM T WHERE b = 1"),
        "{ok}"
    );
    assert!(ok.contains("SELECT a FROM t WHERE b = ?"), "{ok}");
    assert!(ok.contains("Expr::Binary"), "{ok}");
    let bad = describe("SELECT FROM", Dialect::CrossQl1);
    assert!(bad.contains("CQ-SYN-0002"), "{bad}");
    assert!(bad.contains("0 of the script's statements parsed"), "{bad}");
}

#[test]
fn the_repl_reads_statements_switches_dialect_and_quits() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_crossdb-parse-demo"))
        .arg("--repl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            b"SELECT 1\n  FROM t;\n\\gql\nMATCH (n) RETURN n\n\nSELECT FROM\n\n\\q\nSELECT 2;\n",
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("canonical    SELECT 1 FROM t"), "{text}");
    assert!(text.contains("GQL"), "{text}");
    assert!(text.contains("canonical    MATCH (n) RETURN n"), "{text}");
    assert!(text.contains("CQ-SYN-"), "{text}");
    // \q quits before the last statement.
    assert!(!text.contains("SELECT 2"), "{text}");
}

#[test]
fn the_metrics_scene_matches_what_the_parser_returned() {
    let s = crossdb_parse_demo::metrics_scene();
    for (what, ok) in s.checks() {
        assert!(ok, "{what}");
    }
    assert_eq!(s.scripts, crossdb_parse_demo::workload().len());
    assert_eq!(s.distinct.len(), 2, "{:?}", s.distinct);
    assert!(
        s.console.contains("metric=crossql.parse.duration"),
        "{}",
        s.console
    );
    assert!(
        s.console
            .contains("metric=crossql.parse.errors code=CQ-SYN-0003 sqlstate=42601 value=33"),
        "{}",
        s.console
    );
    assert!(
        s.console
            .contains("metric=crossql.parse.fingerprints.distinct dialect=GQL"),
        "{}",
        s.console
    );
}

#[test]
fn the_repl_records_each_statement_and_shows_the_metrics() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_crossdb-parse-demo"))
        .arg("--repl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"SELECT 1;\nSELECT 2;\nSELECT FROM;\n\\metrics\n\\q\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("metric=crossql.parse.duration count=3"),
        "{text}"
    );
    assert!(
        text.contains("metric=crossql.parse.fingerprints dialect=\"CROSSQL 1\" value=2"),
        "{text}"
    );
    assert!(
        text.contains("metric=crossql.parse.fingerprints.distinct dialect="),
        "{text}"
    );
    assert!(
        text.contains("metric=crossql.parse.errors code=CQ-SYN-"),
        "{text}"
    );
}
