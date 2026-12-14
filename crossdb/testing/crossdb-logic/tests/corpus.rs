//! DB 42's sqllogictest corpus (decision 21): `corpus/*.slt` covers the core operators (joins, aggregates, grouping
//! sets, windows, sort and limit, DML, identity) in pipe CrossQL (JAM-1057 decision 25bo). Since decision 25f each
//! record is paired: CrossDB runs its CrossQL text and SQLite and PostgreSQL its SQL text after `==== sql`, and all
//! three must meet the same expected result. A record with no SQL text runs on CrossDB only.
//!
//! SQLite needs the shell built by `cargo run -p crossdb-logic --bin crossdb-oracles -- sqlite`, PostgreSQL a server
//! named by `CROSSDB_PG_ADDR`. Without them those two tests skip, unless `CROSSDB_ORACLES_REQUIRED=1` or
//! `CROSSDB_PG_REQUIRED=1` (CI), where they fail.
#![forbid(unsafe_code)]
#![cfg(not(miri))]

use std::path::{Path, PathBuf};

use crossdb_logic::crossdb::CrossDb;
use crossdb_logic::postgres::Postgres;
use crossdb_logic::sqlite::Sqlite;
use crossdb_logic::{oracles, slt};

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

/// Runs every script on `db` (each on a fresh database: [`slt::run_paired`] starts one) and fails on any failed
/// record.
fn run_all(db: &mut dyn slt::SqlEngine) {
    let mut failures = Vec::new();
    let engine = db.slt_name();
    let (mut statements, mut queries, mut skipped) = (0, 0, 0);
    for (p, text) in scripts() {
        let records = slt::parse(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let report = slt::run_paired(&records, db).unwrap();
        statements += report.statements;
        queries += report.queries;
        skipped += report.skipped;
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        failures.extend(report.failures.into_iter().map(|f| format!("{name}: {f}")));
    }
    eprintln!(
        "{engine}: {statements} statements, {queries} queries, {skipped} skipped, {} failed",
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

#[test]
fn every_paired_record_passes_on_sqlite() {
    match Sqlite::from_env() {
        Some(s) => run_all(&mut s.expect("sqlite3 starts")),
        None if oracles::required() => panic!(
            "CROSSDB_ORACLES_REQUIRED=1 but {} is missing",
            oracles::sqlite_path().display()
        ),
        None => eprintln!(
            "skipped: {} is not built (cargo run -p crossdb-logic --bin crossdb-oracles -- sqlite)",
            oracles::sqlite_path().display()
        ),
    }
}

#[test]
fn every_paired_record_passes_on_postgresql() {
    match Postgres::from_env() {
        Some(p) => run_all(&mut p.expect("PostgreSQL connects")),
        None if oracles::pg_required() => {
            panic!("CROSSDB_PG_REQUIRED=1 but CROSSDB_PG_ADDR is not set")
        }
        None => eprintln!("skipped: CROSSDB_PG_ADDR is not set"),
    }
}
