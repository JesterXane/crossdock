//! Binding, lowering and planning a script's last statement, for the tests.
#![allow(dead_code)]

use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::Statement;
use crossdb_bind::script::bind_script;
use crossdb_bind::{ScanPolicy, Session};
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::lex::Dialect;
use crossdb_ir::Ir;
use crossdb_opt::{PlanError, Planned, plan_statement, write_rows, write_rows_version};

/// Binds `setup` into a new catalog, then binds and lowers `statement`.
pub fn prepare(setup: &str, statement: &str) -> (MemoryCatalog, Session, Statement, Ir) {
    let mut cat = MemoryCatalog::new();
    let mut session = Session::default();
    bind_script(
        setup,
        Dialect::CrossQl1,
        &mut cat,
        &mut session,
        &[],
        &AllowAll,
    )
    .unwrap_or_else(|e| panic!("setup: {e:?}"));
    let mut sts = bind_script(
        statement,
        Dialect::CrossQl1,
        &mut cat,
        &mut session,
        &[],
        &AllowAll,
    )
    .unwrap_or_else(|e| panic!("{statement}: {e:?}"));
    let st = sts.pop().expect("one statement");
    let ir = crossdb_lower::lower(&st, Dialect::CrossQl1).unwrap_or_else(|e| panic!("{e}"));
    (cat, session, st, ir)
}

/// Plans `statement` under the session's policy after `setup`.
pub fn run(setup: &str, statement: &str) -> Result<Planned, PlanError> {
    let (cat, session, st, ir) = prepare(setup, statement);
    plan_statement(&st, &ir, &cat, session.scan_policy)
}

/// Plans `statement` under `policy`.
pub fn run_with(setup: &str, statement: &str, policy: ScanPolicy) -> Result<Planned, PlanError> {
    let (cat, _, st, ir) = prepare(setup, statement);
    plan_statement(&st, &ir, &cat, policy)
}

/// The rows text of an `EXPLAIN` statement.
pub fn explain(setup: &str, statement: &str) -> String {
    match run(setup, statement) {
        Ok(Planned::Explain(rows)) => write_rows(&rows),
        other => panic!("{statement}: not EXPLAIN rows: {other:?}"),
    }
}

/// The rows text of an `EXPLAIN` statement in format version `version`.
pub fn explain_version(setup: &str, statement: &str, version: u32) -> String {
    match run(setup, statement) {
        Ok(Planned::Explain(rows)) => write_rows_version(&rows, version),
        other => panic!("{statement}: not EXPLAIN rows: {other:?}"),
    }
}
