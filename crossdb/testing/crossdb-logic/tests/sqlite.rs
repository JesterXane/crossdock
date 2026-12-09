//! SQLite as a reference engine: the driver, the three oracles on SQLite, and the tiny engine checked against SQLite.
//!
//! These need the shell built by `cargo run -p crossdb-logic --bin crossdb-oracles -- sqlite`. Without it they skip,
//! unless `CROSSDB_ORACLES_REQUIRED=1` (CI), where they fail.
#![forbid(unsafe_code)]
#![cfg(not(miri))]

use crossdb_fuzz::prop::Config;
use crossdb_logic::ast::Statement;
use crossdb_logic::oracle;
use crossdb_logic::sqlite::Sqlite;
use crossdb_logic::tiny::{Bugs, Tiny};
use crossdb_logic::{Engine, Value, oracles};
use crossdb_sys::events::NoopSink;

fn sqlite() -> Option<Sqlite> {
    match Sqlite::from_env() {
        Some(s) => Some(s.expect("sqlite3 starts")),
        None if oracles::required() => panic!(
            "CROSSDB_ORACLES_REQUIRED=1 but {} is missing",
            oracles::sqlite_path().display()
        ),
        None => {
            eprintln!(
                "skipped: {} is not built (cargo run -p crossdb-logic --bin crossdb-oracles -- sqlite)",
                oracles::sqlite_path().display()
            );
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
fn the_driver_runs_statements_reports_errors_and_resets() {
    let Some(mut db) = sqlite() else { return };
    db.sql("CREATE TABLE t (a INTEGER, b REAL, c TEXT)")
        .unwrap();
    db.sql("INSERT INTO t VALUES (1, 2, 'x,''y'), (NULL, 0.5, '')")
        .unwrap();
    assert_eq!(
        db.sql("SELECT a, b, c FROM t ORDER BY 1 NULLS FIRST")
            .unwrap(),
        vec![
            vec![Value::Null, Value::Real(0.5), Value::Text(String::new())],
            vec![Value::Int(1), Value::Real(2.0), Value::Text("x,'y".into())],
        ]
    );
    assert_eq!(
        db.sql("SELECT char(10)").unwrap(),
        vec![vec![Value::Text("\n".into())]]
    );
    let err = db.sql("SELEC 1").unwrap_err();
    assert!(err.message.contains("syntax error"), "{err}");
    // A fresh process after the error: the old table is gone, and statements run again.
    assert!(db.sql("SELECT * FROM t").is_err());
    db.sql("CREATE TABLE t (a INTEGER)").unwrap();
    db.reset().unwrap();
    db.execute(&Statement::Query(Box::new(
        crossdb_logic::ast::Select::new(
            vec![crossdb_logic::ast::Expr::Lit(
                Value::Int(7),
                crossdb_logic::Ty::Int,
            )],
            crossdb_logic::ast::FromClause {
                base: crossdb_logic::ast::TableRef {
                    table: "t".into(),
                    alias: "a".into(),
                },
                joins: vec![],
            },
        ),
    )))
    .expect_err("reset dropped the table");
}

#[test]
fn the_oracles_find_nothing_on_sqlite() {
    let Some(mut db) = sqlite() else { return };
    let cases = 300;
    for (name, f) in [
        (
            "tlp",
            oracle::tlp as fn(&mut dyn Engine, &mut crossdb_fuzz::Choices) -> _,
        ),
        ("norec", oracle::norec),
        ("pqs", oracle::pqs),
    ] {
        let db = std::cell::RefCell::new(&mut db);
        if let Err(report) = oracle::check(
            &format!("logic.sqlite.{name}"),
            config(cases),
            &NoopSink,
            |c| f(*db.borrow_mut(), c),
        ) {
            panic!("{name} on SQLite:\n{report}");
        }
    }
}

#[test]
fn the_tiny_engine_agrees_with_sqlite() {
    let Some(db) = sqlite() else { return };
    let db = std::cell::RefCell::new(db);
    if let Err(report) = oracle::check("logic.sqlite.diff", config(1_000), &NoopSink, |c| {
        let mut tiny = Tiny::new(Bugs::NONE);
        oracle::differential(&mut tiny, &mut *db.borrow_mut(), c)
    }) {
        panic!("the tiny engine and SQLite disagree:\n{report}");
    }
}

#[test]
fn the_differential_against_sqlite_finds_each_planted_bug() {
    let Some(db) = sqlite() else { return };
    let db = std::cell::RefCell::new(db);
    for bugs in [
        Bugs {
            not_null_true: true,
            ..Bugs::NONE
        },
        Bugs {
            eq_fast_path: true,
            ..Bugs::NONE
        },
        Bugs {
            coalesce_skips_zero: true,
            ..Bugs::NONE
        },
    ] {
        let report = oracle::check("logic.sqlite.diff.bug", config(20_000), &NoopSink, |c| {
            let mut tiny = Tiny::new(bugs);
            oracle::differential(&mut tiny, &mut *db.borrow_mut(), c)
        })
        .expect_err("the planted bug was not found");
        assert!(
            report.contains("diff mismatch on sqlite"),
            "{bugs:?}: {report}"
        );
    }
}
