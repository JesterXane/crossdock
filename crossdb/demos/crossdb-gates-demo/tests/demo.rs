//! The demo's scenarios behave as the demo says, and the binary runs end to end.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use crossdb_gates_demo::{SCENARIOS, run};
use crossdb_policy::Rule;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn every_scenario_has_the_expected_outcome() {
    let mut rules = Vec::new();
    for scenario in &SCENARIOS {
        let outcome = run(&root(), scenario).unwrap();
        assert!(
            outcome.as_expected,
            "{}: {:#?}",
            scenario.title, outcome.report.findings
        );
        rules.push(
            outcome
                .report
                .findings
                .iter()
                .map(|f| f.rule)
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(
        rules,
        vec![
            vec![],
            vec![Rule::StdOnly, Rule::StdOnly],
            vec![Rule::Layering],
            vec![Rule::Safety],
            vec![],
        ]
    );
}

#[test]
fn the_justified_block_is_listed_for_miri() {
    let real = vec![
        "crossdb-crossql-corpus".to_string(),
        "crossdb-ffi".to_string(),
        "crossdb-ffi-demo".to_string(),
        "crossdb-ffi-spike".to_string(),
        "crossdb-fuzz".to_string(),
        "crossdb-prims".to_string(),
        "crossdb-prims-demo".to_string(),
        "crossdb-sys".to_string(),
    ];
    assert_eq!(run(&root(), &SCENARIOS[0]).unwrap().miri_crates, real);
    assert_eq!(
        run(&root(), &SCENARIOS[4]).unwrap().miri_crates,
        vec![
            "crossdb-crossql-corpus".to_string(),
            "crossdb-ffi".to_string(),
            "crossdb-ffi-demo".to_string(),
            "crossdb-ffi-spike".to_string(),
            "crossdb-fuzz".to_string(),
            "crossdb-page".to_string(),
            "crossdb-prims".to_string(),
            "crossdb-prims-demo".to_string(),
            "crossdb-sys".to_string()
        ]
    );
}

#[test]
fn the_binary_runs_end_to_end() {
    let out = Command::new(env!("CARGO_BIN_EXE_crossdb-gates-demo"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("Every gate behaved as expected."), "{text}");
    assert_eq!(text.matches("as it should").count(), 3, "{text}");
}
