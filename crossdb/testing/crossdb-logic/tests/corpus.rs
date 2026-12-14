//! DB 42's sqllogictest corpus (decision 21): `corpus/*.slt` covers the core operators (joins, aggregates, grouping
//! sets, windows, sort and limit, DML, identity) in pipe CrossQL, and every record passes on CrossDB. Since JAM-1057's
//! decision 25bo the scripts are CrossQL only, so they no longer run on SQLite and PostgreSQL; those engines stay the
//! oracles of the generated differential tests.
#![forbid(unsafe_code)]
#![cfg(not(miri))]

use std::path::{Path, PathBuf};

use crossdb_logic::crossdb::CrossDb;
use crossdb_logic::slt;

/// The corpus scripts, in a fixed order.
fn scripts() -> Vec<(PathBuf, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "slt"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|p| {
            let text = std::fs::read_to_string(&p).unwrap();
            (p, text)
        })
        .collect()
}

/// Runs every script on `db` (each on a fresh database: [`slt::run`] starts one) and fails on any failed record.
fn run_all(db: &mut dyn slt::SqlEngine) {
    let mut failures = Vec::new();
    let engine = db.slt_name();
    let (mut statements, mut queries) = (0, 0);
    for (p, text) in scripts() {
        let records = slt::parse(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let report = slt::run(&records, db).unwrap();
        statements += report.statements;
        queries += report.queries;
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        failures.extend(report.failures.into_iter().map(|f| format!("{name}: {f}")));
    }
    eprintln!(
        "{engine}: {statements} statements, {queries} queries, {} failed",
        failures.len()
    );
    assert!(
        failures.is_empty(),
        "{} failures on {engine}:\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

#[test]
fn the_corpus_has_seven_scripts_that_parse() {
    let s = scripts();
    assert_eq!(
        s.len(),
        7,
        "{:?}",
        s.iter().map(|x| &x.0).collect::<Vec<_>>()
    );
    for (p, text) in &s {
        slt::parse(text).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    }
}

#[test]
fn every_record_passes_on_crossdb() {
    run_all(&mut CrossDb::new());
}
