//! `check-binder`: the corpus through the CrossQL binder (`crossdb-bind`, DB 36). For each case, its setups are
//! bound into an in-memory catalog, then its statements are bound in order with one session:
//!
//! - a case whose expected error is a bind error must fail with that code at exactly that span;
//! - a valid case, and a case whose expected error comes when it runs, must bind; when the case lists result
//!   columns, the last result of its last statement must have them (name, type, graph and labels);
//! - lex and parse errors are `check-parser`'s, and T-SQL cases wait for DB 50.
//!
//! Golden files are frozen (rule 14), so a frozen case whose expectation is wrong is listed in [`OVERRIDES`] with the
//! binder's expectation and the reason, and a later corpus file adds the corrected case (user decision 31).

use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::{Column as BoundColumn, Kind, Statement};
use crossdb_bind::script::{ScriptError, bind_script};
use crossdb_bind::{Session, types};
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::lex::Dialect as ParserDialect;
use crossdb_crossql::span::LineIndex;
use crossdb_types::ty::Type;

use crate::catalogue::{Catalogue, Stage};
use crate::check::{Loaded, Run};
use crate::corpus::{Case, Column, Expect, Expected, Item, Setup};
use crate::script::Dialect;
use crate::value::{Ident, Value};

/// A frozen case whose expectation the binder overrides.
pub(crate) struct Override {
    pub case: &'static str,
    /// The bind error code and span the binder reports instead; `None` when the case binds now.
    code: Option<&'static str>,
    span: &'static str,
    #[allow(dead_code)]
    reason: &'static str,
}

pub(crate) const OVERRIDES: &[Override] = &[
    Override {
        case: "expr-aggregates-with-modifiers",
        code: Some("CQ-QRY-0001"),
        span: "5:20-5:25",
        reason: "the window function reads total and id, which aren't grouped in a query with aggregates; ISO SQL \
                 rejects it. The corrected case is expr-02.cqc's expr-aggregates-with-window",
    },
    Override {
        case: "ddl-create-table-elements",
        code: Some("CQ-COLL-0003"),
        span: "3:21-3:37",
        reason: "crossdb-unicode ships no en collation (user decision 32). The corrected case is ddl-03.cqc's \
                 ddl-create-table-elements-root",
    },
    Override {
        case: "plan-explain-analyze-not-yet",
        code: None,
        span: "",
        reason: "DB 46b (JAM-1057) runs EXPLAIN ANALYZE, so CQ-PLAN-0003 is no longer raised. The corrected case is \
                 plan-02.cqc's plan-explain-analyze",
    },
];

/// The text of a corpus identifier as the binder compares it: a regular one folds case, a delimited one doesn't.
fn same_name(a: &Ident, b: &str) -> bool {
    match a {
        Ident::Regular(s) => s.to_lowercase() == b.to_lowercase(),
        Ident::Delimited(s) => s == b,
    }
}

pub(crate) fn describe(e: &ScriptError, text: &str) -> String {
    let at = LineIndex::new(text).format(e.span());
    match e {
        ScriptError::Parse(d) => format!("{} at {at}: {}", d.code.as_str(), d.message),
        ScriptError::Bind(b) => format!("{} at {at}: {}", b.code.as_str(), b.message),
    }
}

/// A parameter's type from its corpus value.
pub(crate) fn param_type(v: &Value) -> Option<Type> {
    Some(match v {
        Value::Null => return None,
        Value::Bool(_) => Type::Boolean,
        Value::Exact(s) => types::literal(s)?,
        Value::Approx(_) => Type::Float64,
        Value::Text(_) => Type::Text,
        Value::Typed(k, _) => Type::parse(k).ok()?,
        Value::Binary(_) => Type::Binary,
        Value::Document(_) => Type::Document,
        _ => return None,
    })
}

fn column_matches(want: &Column, got: &BoundColumn) -> Result<(), String> {
    let name = got
        .name
        .as_ref()
        .map(|n| n.text.clone())
        .unwrap_or_default();
    if !same_name(&want.name, &name) {
        return Err(format!("column {} is named {name:?}", want.name));
    }
    let ty = Type::parse(&want.ty)
        .map_err(|e| format!("column {}: {} isn't a type: {e}", want.name, want.ty))?;
    if ty != got.ty {
        return Err(format!(
            "column {} is {}, not {}",
            want.name,
            got.ty.name(),
            ty.name()
        ));
    }
    match (&want.graph, &got.model.graph) {
        (None, None) => {}
        (Some(w), Some(g)) if same_name(w, g) => {}
        (w, g) => return Err(format!("column {}: graph {g:?}, expected {w:?}", want.name)),
    }
    let labels_ok = want.labels.len() == got.model.labels.len()
        && want
            .labels
            .iter()
            .zip(&got.model.labels)
            .all(|(w, g)| same_name(w, g));
    if !labels_ok {
        return Err(format!(
            "column {}: labels {}, expected {}",
            want.name,
            got.model.labels.join("|"),
            want.labels
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("|")
        ));
    }
    Ok(())
}

fn result_matches(expected: &Expected, last: &Statement) -> Result<(), String> {
    match expected {
        Expected::Affected(_) => {
            if matches!(last.kind, Kind::Change) {
                Ok(())
            } else {
                Err(format!(
                    "the case expects a row count, but the last statement is {:?}",
                    last.kind
                ))
            }
        }
        Expected::Rows { columns, .. } => {
            let results = last.result_columns();
            let Some(got) = results.last() else {
                return Err("the case expects rows, but the last statement returns none".into());
            };
            if got.len() != columns.len() {
                return Err(format!(
                    "{} result columns, expected {}",
                    got.len(),
                    columns.len()
                ));
            }
            for (w, g) in columns.iter().zip(got.iter()) {
                column_matches(w, g)?;
            }
            Ok(())
        }
    }
}

/// Binds the case's setups into a new catalog.
pub(crate) fn catalog(c: &Case, setups: &[&Setup]) -> Result<MemoryCatalog, String> {
    let mut cat = MemoryCatalog::new();
    for g in &c.given {
        let Some(s) = setups.iter().find(|s| &s.id == g) else {
            return Err(format!("no setup {g}"));
        };
        let mut session = Session::default();
        bind_script(
            &s.statements,
            ParserDialect::CrossQl1,
            &mut cat,
            &mut session,
            &[],
            &AllowAll,
        )
        .map_err(|e| format!("setup {g} doesn't bind: {}", describe(&e, &s.statements)))?;
    }
    Ok(cat)
}

fn case(catalogue: &Catalogue, c: &Case, setups: &[&Setup]) -> Option<Result<(), String>> {
    let d = match Dialect::from_corpus(c.dialect())? {
        Dialect::CrossQl1 => ParserDialect::CrossQl1,
        Dialect::Gql => ParserDialect::Gql,
        Dialect::Tsql => return None,
    };
    if let Some(o) = OVERRIDES.iter().find(|o| o.case == c.id) {
        return Some(bind(
            c,
            setups,
            d,
            o.code.map(|code| (code, o.span.to_string())),
        ));
    }
    let bind_error = match &c.expect {
        Expect::Valid => None,
        Expect::Error { code, span, .. } => match catalogue.get(code)?.stage {
            Stage::Lex | Stage::Parse => return None,
            Stage::Bind => Some((code.as_str(), span.to_string())),
            Stage::Lower | Stage::Plan | Stage::Run => None,
        },
        // Version 2 only: not a CrossQL error, so nothing to bind.
        Expect::Unspanned { .. } => return None,
    };
    Some(bind(c, setups, d, bind_error))
}

/// Binds the case; `bind_error`: the bind error (code, span) it must fail with.
fn bind(
    c: &Case,
    setups: &[&Setup],
    d: ParserDialect,
    bind_error: Option<(&str, String)>,
) -> Result<(), String> {
    {
        let mut cat = catalog(c, setups)?;
        let given: Vec<(String, Type)> = c
            .params
            .iter()
            .filter_map(|(n, v)| param_type(v).map(|t| (n.clone(), t)))
            .collect();
        let mut session = Session::default();
        let r = bind_script(&c.query, d, &mut cat, &mut session, &given, &AllowAll);
        match (bind_error, r) {
            (Some((code, want)), Err(e)) => {
                let got = LineIndex::new(&c.query).format(e.span());
                if e.code() == code && got == want {
                    Ok(())
                } else {
                    Err(format!(
                        "expected {code} at {want}, got {}",
                        describe(&e, &c.query)
                    ))
                }
            }
            (Some((code, want)), Ok(_)) => {
                Err(format!("expected {code} at {want}, but the case binds"))
            }
            (None, Err(e)) => Err(format!("the case must bind: {}", describe(&e, &c.query))),
            (None, Ok(statements)) => match (&c.result, statements.last()) {
                (Some(expected), Some(last)) => result_matches(expected, last),
                _ => Ok(()),
            },
        }
    }
}

/// Runs the corpus through the binder.
pub fn against_binder(files: &[Loaded], catalogue: &Catalogue, problems: &mut Vec<String>) -> Run {
    let setups: Vec<&Setup> = files
        .iter()
        .flat_map(|f| &f.file.items)
        .filter_map(|i| match i {
            Item::Setup(s) => Some(s),
            _ => None,
        })
        .collect();
    let mut run = Run::default();
    for f in files {
        for item in &f.file.items {
            if let Item::Case(c) = item {
                match case(catalogue, c, &setups) {
                    None => run.skipped += 1,
                    Some(r) => {
                        run.checked += 1;
                        if let Err(m) = r {
                            problems.push(format!("{}:{}: case {}: {m}", f.name, c.line, c.id));
                        }
                    }
                }
            }
        }
    }
    run
}
