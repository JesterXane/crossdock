//! The DB 36 demo's scenes do what the recording shows.
#![forbid(unsafe_code)]

use std::io::Write;
use std::process::{Command, Stdio};

use crossdb_bind_demo::{
    MISTAKES, Repl, TYPES, authorizer_scene, bind_query, collation_of_name, metrics_scene,
    mistakes, types_scene,
};

#[test]
fn the_query_binds_with_its_result_and_privileges() {
    let st = bind_query().unwrap();
    let cols = st.result_columns();
    let names: Vec<String> = cols[0]
        .iter()
        .map(|c| c.name.as_ref().unwrap().to_string())
        .collect();
    assert_eq!(names, ["city", "late_total", "orders"]);
    assert_eq!(cols[0][1].ty.name(), "DECIMAL(38, 2)");
    assert_eq!(st.params[0].ty.name(), "DECIMAL(10, 2)");
    assert!(st.privileges.iter().any(|p| p.columns == ["city"]));
}

#[test]
fn every_expression_has_its_type() {
    let rows = types_scene().unwrap();
    assert_eq!(rows.len(), TYPES.len());
    for r in &rows {
        assert!(r.ok(), "{}: {} (expected {})", r.expr, r.got, r.expected);
    }
    assert_eq!(
        rows.iter()
            .find(|r| r.expr == "$1 * id")
            .unwrap()
            .param
            .as_deref(),
        Some("INT64")
    );
    assert!(collation_of_name().unwrap().contains("und-u-ks-level2"));
}

#[test]
fn every_mistake_has_its_code_and_a_caret() {
    let rows = mistakes().unwrap();
    assert_eq!(rows.len(), MISTAKES.len());
    for m in &rows {
        assert_eq!(m.got, m.expected, "{}", m.text);
        assert!(m.report.contains('^'), "{}", m.report);
    }
}

#[test]
fn the_authorizer_refuses_only_the_total() {
    let rows = authorizer_scene().unwrap();
    assert!(rows[0].2.is_ok());
    let refused = rows[1].2.as_ref().unwrap_err();
    assert!(refused.contains("CQ-AUTH-0001"), "{refused}");
}

#[test]
fn the_metrics_match_the_workload() {
    let s = metrics_scene().unwrap();
    for (what, passed) in s.checks() {
        assert!(passed, "{what}");
    }
    assert_eq!(s.errors.len(), MISTAKES.len());
}

#[test]
fn the_repl_keeps_schema_changes() {
    let mut r = Repl::new().unwrap();
    let out = r.run("CREATE TABLE notes (id BIGINT PRIMARY KEY, body TEXT NOT NULL)");
    assert!(out.starts_with("DDL"), "{out}");
    let out = r.run("FROM notes |> WHERE id = $1 |> SELECT body");
    assert!(out.contains("parameter $1: INT64"), "{out}");
    let out = r.run("FROM notes |> SELECT nope");
    assert!(out.contains("CQ-PIPE-0002"), "{out}");
}

#[test]
fn the_binary_runs_the_repl_from_a_pipe() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_crossdb-bind-demo"))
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
    assert!(
        text.contains("result 1: customers.id TEXT NOT NULL"),
        "{text}"
    );
    assert!(
        text.contains("crossql.bind.duration construct=query count=1"),
        "{text}"
    );
}
