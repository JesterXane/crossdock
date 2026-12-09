//! PostgreSQL as a reference engine: the client, the three oracles on PostgreSQL, the tiny engine checked against
//! PostgreSQL, and SQLite against PostgreSQL.
//!
//! These need a server that trusts local logins, named by `CROSSDB_PG_ADDR` (CI installs one). Without it they skip,
//! unless `CROSSDB_ORACLES_REQUIRED=1`, where they fail.
#![forbid(unsafe_code)]
#![cfg(not(miri))]

use std::cell::RefCell;

use crossdb_fuzz::Choices;
use crossdb_fuzz::prop::Config;
use crossdb_logic::postgres::Postgres;
use crossdb_logic::sqlite::Sqlite;
use crossdb_logic::tiny::{Bugs, Tiny};
use crossdb_logic::{Engine, Value, oracle, oracles};
use crossdb_sys::events::NoopSink;

fn postgres() -> Option<Postgres> {
    match Postgres::from_env() {
        Some(p) => Some(p.expect("PostgreSQL connects")),
        None if oracles::required() => {
            panic!("CROSSDB_ORACLES_REQUIRED=1 but CROSSDB_PG_ADDR is not set")
        }
        None => {
            eprintln!("skipped: CROSSDB_PG_ADDR is not set");
            None
        }
    }
}

fn config(cases: u64) -> Config {
    Config {
        cases,
        ..Config::default()
    }
}

#[test]
fn the_client_runs_statements_reports_errors_and_resets() {
    let Some(mut pg) = postgres() else { return };
    pg.sql("CREATE TABLE t (a BIGINT, b DOUBLE PRECISION, c TEXT COLLATE \"C\")")
        .unwrap();
    pg.sql("INSERT INTO t VALUES (1, 2, 'x,''y'), (NULL, 0.5, '')")
        .unwrap();
    assert_eq!(
        pg.sql("SELECT a, b, c FROM t ORDER BY 1 NULLS FIRST")
            .unwrap(),
        vec![
            vec![Value::Null, Value::Real(0.5), Value::Text(String::new())],
            vec![Value::Int(1), Value::Real(2.0), Value::Text("x,'y".into())],
        ]
    );
    assert_eq!(
        pg.sql("SELECT SUM(a), COUNT(*) FROM t").unwrap(),
        vec![vec![Value::Int(1), Value::Int(2)]]
    );
    let err = pg.sql("SELEC 1").unwrap_err();
    assert!(err.message.contains("42601"), "{err}");
    // The connection survives the error.
    assert_eq!(pg.sql("SELECT 7").unwrap(), vec![vec![Value::Int(7)]]);
    pg.reset().unwrap();
    assert!(
        pg.sql("SELECT * FROM t").is_err(),
        "reset dropped the table"
    );
}

type OracleFn = fn(&mut dyn Engine, &mut Choices) -> Result<(), oracle::Failure>;

#[test]
fn the_oracles_find_nothing_on_postgres() {
    let Some(pg) = postgres() else { return };
    let pg = RefCell::new(pg);
    for (name, f) in [
        ("tlp", oracle::tlp as OracleFn),
        ("norec", oracle::norec),
        ("pqs", oracle::pqs),
    ] {
        if let Err(report) = oracle::check(
            &format!("logic.postgres.{name}"),
            config(300),
            &NoopSink,
            |c| f(&mut *pg.borrow_mut(), c),
        ) {
            panic!("{name} on PostgreSQL:\n{report}");
        }
    }
}

#[test]
fn the_tiny_engine_agrees_with_postgres() {
    let Some(pg) = postgres() else { return };
    let pg = RefCell::new(pg);
    if let Err(report) = oracle::check("logic.postgres.diff", config(1_000), &NoopSink, |c| {
        let mut tiny = Tiny::new(Bugs::NONE);
        oracle::differential(&mut tiny, &mut *pg.borrow_mut(), c)
    }) {
        panic!("the tiny engine and PostgreSQL disagree:\n{report}");
    }
}

#[test]
fn sqlite_agrees_with_postgres() {
    let Some(pg) = postgres() else { return };
    let Some(lite) = Sqlite::from_env() else {
        assert!(
            !oracles::required(),
            "CROSSDB_ORACLES_REQUIRED=1 but sqlite3 is not built"
        );
        eprintln!("skipped: sqlite3 is not built");
        return;
    };
    let (pg, lite) = (
        RefCell::new(pg),
        RefCell::new(lite.expect("sqlite3 starts")),
    );
    if let Err(report) = oracle::check(
        "logic.sqlite-postgres.diff",
        config(1_000),
        &NoopSink,
        |c| oracle::differential(&mut *lite.borrow_mut(), &mut *pg.borrow_mut(), c),
    ) {
        panic!("SQLite and PostgreSQL disagree:\n{report}");
    }
}
