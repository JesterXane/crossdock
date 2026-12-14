//! The DB 37 demo's scenes do what the recording shows.
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crossdb_ir::op::Op;
use crossdb_ir_demo::{PAIRS, Repl, goldens, lower_query, metrics_scene, pairs};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn the_query_lowers_to_one_plan_with_its_graph_match() {
    let (text, ops) = lower_query().unwrap();
    for op in ["Scan", "Filter", "NodeScan", "Expand", "Aggregate", "Sort"] {
        assert!(ops.contains(&op), "{op}:\n{text}");
    }
    assert!(text.contains("param $min DECIMAL(10, 2)"), "{text}");
}

#[test]
fn every_pipe_query_prints_as_its_nested_twin() {
    let rows = pairs().unwrap();
    assert_eq!(rows.len(), PAIRS.len());
    for p in &rows {
        assert!(p.same, "{}\n{}", p.pipe, p.nested);
    }
}

#[test]
fn every_golden_file_reads_back_and_every_operator_is_used() {
    let g = goldens(&root(), "graph-03.cxir").unwrap();
    assert!(g.unstable.is_empty(), "{:?}", g.unstable);
    assert_eq!(g.ops.len(), Op::NAMES.len());
    assert!(g.shown.1.contains("= Match graph(supply)"));
}

#[test]
fn the_metrics_match_the_workload() {
    let s = metrics_scene().unwrap();
    for (what, passed) in s.checks() {
        assert!(passed, "{what}");
    }
}

#[test]
fn the_repl_keeps_schema_changes() {
    let mut r = Repl::new().unwrap();
    let out = r.run("CREATE TABLE parts (id BIGINT PRIMARY KEY, title TEXT NOT NULL)");
    assert!(out.contains("= CreateTable table(parts)"), "{out}");
    let out = r.run("FROM parts |> WHERE id = 7 |> SELECT title");
    assert!(out.contains("= Scan table(parts)"), "{out}");
    let out = r.run("FROM parts |> SELECT nope");
    assert!(out.contains("CQ-PIPE-0002"), "{out}");
}

#[test]
fn the_binary_runs_the_repl_from_a_pipe() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_crossdb-ir-demo"))
        .arg("--repl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"FROM customers |> SELECT id;\n\\metrics\n\\q\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("= Scan table(customers)"), "{text}");
    assert!(
        text.contains(
            "metric=crossql.lower.duration kind=query model=relational construct=query count=1"
        ),
        "{text}"
    );
}
