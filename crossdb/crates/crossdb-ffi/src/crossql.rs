//! CrossQL statements through the ABI (wiki CrossDB-C-ABI, "Statements" and "Explain"): parsed and bound against the
//! database's in-memory catalog (decision 30). DDL changes the catalog when it executes; `EXPLAIN` returns its plan
//! as `crossdb-plan` rows (version 3); any other statement is planned under the session's scan policy and then refused with
//! `FeatureNotSupported` until CrossQL runs (DB 167a, JAM-970).

use crossdb_bind::bound::Kind;
use crossdb_bind::{Session, bind_statement};
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::{ParsedStatement, parse};
use crossdb_opt::{PlanRow, Planned, plan_statement};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::batch::ColumnSpec;
use crate::error::Failure;

/// A prepared CrossQL statement: its text, already checked to be one statement that binds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub text: String,
}

/// What executing a CrossQL statement produces.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// DDL or a session statement: no batch.
    Done,
    /// An `EXPLAIN`: the plan's rows.
    Plan(Vec<PlanRow>),
}

fn one_statement(text: &str) -> Result<ParsedStatement, Failure> {
    let script = parse(text, Dialect::CrossQl1);
    if let Some(d) = script.primary() {
        return Err(Failure::crossql(
            d.code.as_str(),
            d.sqlstate(),
            d.message.clone(),
            text,
            d.span,
        ));
    }
    let mut statements = script.statements;
    match statements.len() {
        1 => Ok(statements.remove(0)),
        0 => Err(Failure::invalid("the CrossQL text holds no statement")),
        n => Err(Failure::invalid(format!(
            "one statement per prepare: the CrossQL text holds {n}"
        ))),
    }
}

fn bind_failure(text: &str, e: crossdb_bind::error::BindError) -> Failure {
    Failure::crossql(e.code.as_str(), e.code.sqlstate(), e.message, text, e.span)
}

/// Prepares `text`: one statement that parses and binds against `catalog` and `session` as they are now. Neither is
/// changed (the binder runs on copies).
pub fn prepare(
    text: &str,
    catalog: &MemoryCatalog,
    session: &Session,
) -> Result<Prepared, Failure> {
    let st = one_statement(text)?;
    let mut s = session.clone();
    bind_statement(text, &st, catalog, &mut s, &[]).map_err(|e| bind_failure(text, e))?;
    Ok(Prepared {
        text: text.to_string(),
    })
}

/// Plans a bound statement: `EXPLAIN` gives its rows; another statement is refused when its plan needs a forbidden
/// full scan.
fn planned(
    text: &str,
    st: &crossdb_bind::bound::Statement,
    catalog: &MemoryCatalog,
    session: &Session,
) -> Result<Planned, Failure> {
    let ir = crossdb_lower::lower(st, Dialect::CrossQl1)
        .map_err(|e| Failure::crossql(e.code, e.sqlstate, e.message.clone(), text, e.span))?;
    plan_statement(st, &ir, catalog, session.scan_policy)
        .map_err(|e| Failure::crossql(e.code, e.sqlstate, e.message.clone(), text, st.span))
}

/// Executes a prepared statement against the catalog and the connection's session, both of which it may change.
pub fn execute(
    p: &Prepared,
    catalog: &mut MemoryCatalog,
    session: &mut Session,
) -> Result<Outcome, Failure> {
    let st = one_statement(&p.text)?;
    let bound = bind_statement(&p.text, &st, catalog, session, &[])
        .map_err(|e| bind_failure(&p.text, e))?;
    if bound.explain.is_some() {
        return match planned(&p.text, &bound, catalog, session)? {
            Planned::Explain(rows) => Ok(Outcome::Plan(rows)),
            Planned::Run(_) => unreachable!("an EXPLAIN plans to its rows"),
        };
    }
    match &bound.kind {
        Kind::Ddl(ddl) => {
            crossdb_bind::apply::apply(catalog, ddl).map_err(|e| {
                let code = crossdb_bind::apply::code_of(&e);
                Failure::crossql(
                    code.as_str(),
                    code.sqlstate(),
                    format!("the catalog refused the change: {e}"),
                    &p.text,
                    bound.span,
                )
            })?;
            Ok(Outcome::Done)
        }
        // Binding applied the setting to the session.
        Kind::Session(_) => Ok(Outcome::Done),
        Kind::Query | Kind::Change => {
            planned(&p.text, &bound, catalog, session)?;
            Err(Failure::unsupported(
                "running CrossQL queries and data changes arrives with DB 167a (JAM-970); DDL, session settings and EXPLAIN run now",
            ))
        }
        Kind::Transaction(_) => Err(Failure::unsupported(
            "CrossQL transaction control arrives with DB 167a (JAM-970); DDL, session settings and EXPLAIN run now",
        )),
    }
}

/// `crossdb_explain`: binds `text` on copies of the catalog and session and returns its plan rows, without running
/// it and without the scan policy refusing it.
pub fn explain(
    text: &str,
    catalog: &MemoryCatalog,
    session: &Session,
) -> Result<Vec<PlanRow>, Failure> {
    let st = one_statement(text)?;
    let mut s = session.clone();
    let mut bound =
        bind_statement(text, &st, catalog, &mut s, &[]).map_err(|e| bind_failure(text, e))?;
    if bound.explain.is_none() {
        bound.explain = Some(crossdb_bind::bound::Explain {
            analyze: false,
            span: bound.span,
        });
    }
    match planned(text, &bound, catalog, &s)? {
        Planned::Explain(rows) => Ok(rows),
        Planned::Run(_) => unreachable!("an EXPLAIN plans to its rows"),
    }
}

/// The plan columns, in the order and types of `crossdb-plan`'s current version, 3 (wiki CrossDB-Plan-Format;
/// DB 18 decision 289).
pub fn plan_columns() -> Vec<ColumnSpec> {
    let text = |n: &str| ColumnSpec::new(n, Type::Text);
    vec![
        ColumnSpec::new("node", Type::Int32),
        ColumnSpec::new("parent", Type::Int32),
        text("operator"),
        text("object"),
        text("access"),
        text("index"),
        text("seek_columns"),
        text("predicate"),
        text("scan_check"),
        text("exemption"),
        ColumnSpec::new("estimate_rows", Type::Int64),
        ColumnSpec::new("actual_rows", Type::Int64),
        text("seeks"),
    ]
}

/// The plan's rows as batch rows.
pub fn plan_rows(rows: &[PlanRow]) -> Vec<Vec<Option<Value>>> {
    let t = |s: &Option<String>| s.clone().map(Value::Text);
    rows.iter()
        .map(|r| {
            vec![
                Some(Value::Int32(r.node)),
                r.parent.map(Value::Int32),
                Some(Value::Text(r.operator.clone())),
                t(&r.object),
                t(&r.access),
                t(&r.index),
                t(&r.seek_columns),
                t(&r.predicate),
                t(&r.scan_check),
                t(&r.exemption),
                r.estimate_rows.map(Value::Int64),
                r.actual_rows.map(Value::Int64),
                t(&r.seeks),
            ]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_diag::Code;

    const DDL: &str = "CREATE TABLE t (id BIGINT PRIMARY KEY, name TEXT NOT NULL)";

    #[test]
    fn ddl_changes_the_catalog_when_it_executes_not_when_it_is_prepared() {
        let mut cat = MemoryCatalog::new();
        let mut session = Session::default();
        let p = prepare(DDL, &cat, &session).expect("prepares");
        let q = "SELECT name FROM t WHERE id = $1";
        assert_eq!(
            prepare(q, &cat, &session).unwrap_err().code,
            Code::CrossQlError,
            "no table yet"
        );
        assert_eq!(
            execute(&p, &mut cat, &mut session).expect("runs"),
            Outcome::Done
        );
        prepare(q, &cat, &session).expect("the table exists now");
    }

    #[test]
    fn explain_returns_plan_rows_and_a_full_scan_is_refused() {
        let mut cat = MemoryCatalog::new();
        let mut session = Session::default();
        execute(
            &prepare(DDL, &cat, &session).expect("prepares"),
            &mut cat,
            &mut session,
        )
        .expect("runs");
        let explain =
            prepare("EXPLAIN SELECT name FROM t WHERE id = $1", &cat, &session).expect("prepares");
        match execute(&explain, &mut cat, &mut session).expect("runs") {
            Outcome::Plan(rows) => assert!(!rows.is_empty()),
            other => panic!("{other:?}"),
        }
        let scan = prepare("SELECT name FROM t WHERE name = $1", &cat, &session).expect("prepares");
        let f = execute(&scan, &mut cat, &mut session).unwrap_err();
        assert_eq!(f.crossql.expect("crossql").code, "CQ-PLAN-0001");
        assert_eq!(f.sqlstate, "42Z01");
        let point = prepare("SELECT name FROM t WHERE id = $1", &cat, &session).expect("prepares");
        assert_eq!(
            execute(&point, &mut cat, &mut session).unwrap_err().code,
            Code::FeatureNotSupported
        );
    }

    /// Decision 289: the batch has `crossdb-plan` version 3's thirteen columns, `seeks` last.
    #[test]
    fn the_plan_batch_ends_with_the_seeks_column() {
        let mut cat = MemoryCatalog::new();
        let mut session = Session::default();
        for ddl in [
            "CREATE TABLE d (id BIGINT PRIMARY KEY, doc DOCUMENT)",
            "CREATE INVERTED INDEX d_doc ON d (doc)",
        ] {
            execute(
                &prepare(ddl, &cat, &session).expect("prepares"),
                &mut cat,
                &mut session,
            )
            .expect("runs");
        }
        let cols = plan_columns();
        assert_eq!(cols.len(), 13);
        assert_eq!(cols[12], ColumnSpec::new("seeks", Type::Text));
        let rows = explain(
            "SELECT id FROM d WHERE JSON_EXISTS(doc, 'strict $.a ? (@ == \"x\")')",
            &cat,
            &session,
        )
        .expect("plans");
        let batch = plan_rows(&rows);
        assert!(batch.iter().all(|r| r.len() == 13));
        assert!(
            batch
                .iter()
                .any(|r| r[12] == Some(Value::Text("'$.a'".to_string()))),
            "{rows:?}"
        );
    }

    #[test]
    fn syntax_errors_and_scripts_are_refused_at_prepare() {
        let cat = MemoryCatalog::new();
        let session = Session::default();
        let f = prepare("SELEC 1", &cat, &session).unwrap_err();
        assert_eq!(f.code, Code::CrossQlError);
        assert!(f.crossql.is_some());
        let f = prepare(
            "CREATE TABLE a (id BIGINT PRIMARY KEY); CREATE TABLE b (id BIGINT PRIMARY KEY)",
            &cat,
            &session,
        )
        .unwrap_err();
        assert_eq!(f.code, Code::InvalidArgument);
    }
}
