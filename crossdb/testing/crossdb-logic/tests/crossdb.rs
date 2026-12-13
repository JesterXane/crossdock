//! DB 42 decision 3: the query logic oracles on CrossDB itself, with fixed case budgets in the normal test run.
//! TLP and NoREC need no reference engine; the differential check compares CrossDB with SQLite and PostgreSQL when
//! they are available (`CROSSDB_ORACLES_REQUIRED=1` and `CROSSDB_PG_REQUIRED=1` make them required, as in CI).
#![forbid(unsafe_code)]
#![cfg(not(miri))]

use std::cell::RefCell;

use crossdb_fuzz::Choices;
use crossdb_fuzz::prop::Config;
use crossdb_logic::crossdb::CrossDb;
use crossdb_logic::oracle::{self, Failure};
use crossdb_logic::oracles;
use crossdb_logic::postgres::Postgres;
use crossdb_logic::sqlite::Sqlite;
use crossdb_sys::events::NoopSink;

/// The cases each oracle runs on CrossDB in the normal test run (decision 3); longer runs are Machinery.
const CASES: u64 = 300;

fn run(name: &str, f: fn(&mut CrossDb, &mut Choices) -> Result<(), Failure>) {
    let config = Config {
        cases: CASES,
        ..Config::default()
    };
    let db = RefCell::new(CrossDb::new());
    if let Err(report) = oracle::check(name, config, &NoopSink, |c| f(&mut db.borrow_mut(), c)) {
        panic!("{name} found a mismatch on CrossDB:\n{report}");
    }
}

#[test]
fn tlp_is_clean_on_crossdb() {
    run("logic.crossdb.tlp", |e, c| oracle::tlp(e, c));
}

#[test]
fn norec_is_clean_on_crossdb() {
    run("logic.crossdb.norec", |e, c| oracle::norec(e, c));
}

#[test]
fn pqs_is_clean_on_crossdb() {
    run("logic.crossdb.pqs", |e, c| oracle::pqs(e, c));
}

#[test]
fn crossdb_agrees_with_postgres() {
    let Some(pg) = Postgres::from_env() else {
        assert!(
            !oracles::pg_required(),
            "CROSSDB_PG_REQUIRED=1 but CROSSDB_PG_ADDR is not set"
        );
        eprintln!("skipped: CROSSDB_PG_ADDR is not set");
        return;
    };
    let pg = RefCell::new(pg.expect("PostgreSQL connects"));
    let db = RefCell::new(CrossDb::new());
    let config = Config {
        cases: CASES,
        ..Config::default()
    };
    if let Err(report) = oracle::check("logic.crossdb.diff.postgres", config, &NoopSink, |c| {
        oracle::differential(&mut *pg.borrow_mut(), &mut *db.borrow_mut(), c)
    }) {
        panic!("CrossDB and PostgreSQL disagree:\n{report}");
    }
}

#[test]
fn crossdb_agrees_with_sqlite() {
    let Some(lite) = Sqlite::from_env() else {
        assert!(
            !oracles::required(),
            "CROSSDB_ORACLES_REQUIRED=1 but sqlite3 is not built"
        );
        eprintln!("skipped: sqlite3 is not built");
        return;
    };
    let lite = RefCell::new(lite.expect("sqlite3 starts"));
    let db = RefCell::new(CrossDb::new());
    let config = Config {
        cases: CASES,
        ..Config::default()
    };
    if let Err(report) = oracle::check("logic.crossdb.diff.sqlite", config, &NoopSink, |c| {
        oracle::differential(&mut *lite.borrow_mut(), &mut *db.borrow_mut(), c)
    }) {
        panic!("CrossDB and SQLite disagree:\n{report}");
    }
}
