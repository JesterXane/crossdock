//! The DB 46 demo's scenes and REPL do what the recording shows.
#![forbid(unsafe_code)]

use std::io::Write;
use std::process::{Command, Stdio};

use crossdb_opt::Planned;
use crossdb_plan_demo::{
    EXPLAINS, Repl, catalog, exempt_scene, explain, forbid_scene, metrics_scene, plan_paths, tree,
};

#[test]
fn explain_draws_the_join_and_the_match_with_index_seeks() {
    let mut cat = catalog().unwrap();
    let join = tree(&explain(EXPLAINS[0], &mut cat).unwrap());
    assert!(
        join.contains("    IndexNestedLoopJoin  eq(item.id, stock.item_id)\n"),
        "{join}"
    );
    assert!(
        join.contains("      Scan item [index-seek PRIMARY KEY (id)] indexed"),
        "{join}"
    );
    let graph = tree(&explain(EXPLAINS[1], &mut cat).unwrap());
    assert!(
        graph.contains("ElementScan ships_to [index-seek ships_to_customer (customer_id)] indexed"),
        "{graph}"
    );
}

#[test]
fn forbid_refuses_until_the_index_exists() {
    let s = forbid_scene().unwrap();
    for (what, ok) in s.checks() {
        assert!(ok, "{what}");
    }
}

#[test]
fn the_exempt_path_reads_whole_and_nothing_else_does() {
    let (path, other) = exempt_scene().unwrap();
    assert!(matches!(path, Ok(Planned::Run(_))));
    assert_eq!(other.unwrap_err().code, "CQ-PLAN-0001");
}

#[test]
fn declared_paths_are_planned_after_the_summary_lines() {
    let script = "schema shop: 1 table\n\nCREATE TABLE shop.t (
  id BIGINT NOT NULL, k TEXT NOT NULL, \"order\" TEXT NOT NULL,
  CONSTRAINT t_pk PRIMARY KEY (id),
  PATH by_id (id),
  PATH by_k_order (k, \"order\"),
  PATH by_order (\"order\")
);
CREATE INDEX t_k_order ON shop.t (k, \"order\");
";
    let plans = plan_paths(script).unwrap();
    let names: Vec<_> = plans.iter().map(|p| (p.path.as_str(), p.ok())).collect();
    assert_eq!(
        names,
        [
            ("shop.t.by_id", true),
            ("shop.t.by_k_order", true),
            ("shop.t.by_order", false)
        ]
    );
    assert!(
        plans[1]
            .statement
            .ends_with("WHERE \"k\" = $1 AND \"order\" = $2"),
        "{}",
        plans[1].statement
    );
}

#[test]
fn the_metrics_count_the_workload() {
    let s = metrics_scene().unwrap();
    for (what, ok) in s.checks() {
        assert!(ok, "{what}: {s:?}");
    }
}

#[test]
fn the_repl_keeps_schema_changes_and_the_scan_policy() {
    let mut r = Repl::new().unwrap();
    assert!(
        r.run("FROM item |> WHERE name = 'bolt' |> SELECT id;")
            .starts_with("refused: CQ-PLAN-0001")
    );
    assert_eq!(r.run("SET SESSION SCAN POLICY ALLOW;"), "ok\n");
    assert!(
        r.run("FROM item |> WHERE name = 'bolt' |> SELECT id;")
            .contains("item full-scan (FORBID would refuse it)")
    );
    r.run("SET SESSION SCAN POLICY FORBID; CREATE INDEX item_name ON item (name);");
    let out = r.run("EXPLAIN FROM item |> WHERE name = 'bolt' |> SELECT id;");
    assert!(
        out.contains("Scan item [index-seek item_name (name)] indexed"),
        "{out}"
    );
    r.rows = true;
    let out = r.run("EXPLAIN FROM item |> WHERE name = 'bolt' |> SELECT id;");
    assert!(out.starts_with("node\tparent\toperator\t"), "{out}");
    assert!(r.observer.export().contains("crossql.plan.refused"));
}

#[test]
fn the_binary_runs_a_scripted_repl_session() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_crossdb-plan-demo"))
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
            b"FROM item |> WHERE sku = 'A-1' |> SELECT price;\n\\rows\nEXPLAIN VALUES (1);\n\\q\n",
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("runs: item index-seek UNIQUE (sku) (sku) indexed"),
        "{text}"
    );
    assert!(text.contains("EXPLAIN prints its rows"), "{text}");
    assert!(text.contains("forbid > "), "{text}");
}
