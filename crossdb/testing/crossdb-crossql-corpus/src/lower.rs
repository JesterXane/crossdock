//! `check-lower`: the bound corpus through lowering (`crossdb-lower`, DB 37). Each case that `check-binder` binds
//! is bound again, and every statement of its script is lowered:
//!
//! - a case whose expected error is a lower error (`CQ-LOWER-*`) must fail lowering with that code;
//! - any other case must lower, and its IR's `crossdb-ir-text/1` dump must read back in canonical form to the same
//!   text.
//!
//! Cases with a lex, parse or bind error, and T-SQL cases, are left to the earlier checks.

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::script::bind_script;
use crossdb_crossql::lex::Dialect as ParserDialect;
use crossdb_ir::text::{self, WriteOptions};
use crossdb_types::ty::Type;

use crate::binder::{catalog, describe, param_type};

use crate::catalogue::{Catalogue, Stage};
use crate::check::{Loaded, Run};
use crate::corpus::{Case, Expect, Item, Setup};
use crate::script::Dialect;

fn case(catalogue: &Catalogue, c: &Case, setups: &[&Setup]) -> Option<Result<(), String>> {
    let d = match Dialect::from_corpus(c.dialect())? {
        Dialect::CrossQl1 => ParserDialect::CrossQl1,
        Dialect::Gql => ParserDialect::Gql,
        Dialect::Tsql => return None,
    };
    if crate::binder::OVERRIDES.iter().any(|o| o.case == c.id) {
        return None;
    }
    let lower_error = match &c.expect {
        Expect::Valid => None,
        Expect::Error { code, .. } => match catalogue.get(code)?.stage {
            Stage::Lex | Stage::Parse | Stage::Bind => return None,
            Stage::Lower => Some(code.as_str()),
            Stage::Plan | Stage::Run => None,
        },
        // Version 2 only: not a CrossQL error.
        Expect::Unspanned { .. } => return None,
    };
    let mut cat = match catalog(c, setups) {
        Ok(cat) => cat,
        Err(m) => return Some(Err(m)),
    };
    let given: Vec<(String, Type)> = c
        .params
        .iter()
        .filter_map(|(n, v)| param_type(v).map(|t| (n.clone(), t)))
        .collect();
    let mut session = Session::default();
    // A frozen case the binder overrides (check-binder) doesn't bind; it has nothing to lower.
    let statements = match bind_script(&c.query, d, &mut cat, &mut session, &given, &AllowAll) {
        Ok(s) => s,
        Err(_) if lower_error.is_none() && matches!(c.expect, Expect::Error { .. }) => return None,
        Err(e) => {
            return Some(Err(format!(
                "the case must bind: {}",
                describe(&e, &c.query)
            )));
        }
    };
    let mut failed = None;
    for (i, st) in statements.iter().enumerate() {
        match crossdb_lower::lower(st, d) {
            Ok(ir) => {
                let out = text::write(&ir, WriteOptions::default());
                match text::read_canonical(&out) {
                    Ok(back) if text::write(&back, WriteOptions::default()) == out => {}
                    Ok(_) => {
                        return Some(Err(format!(
                            "statement {}: the IR doesn't read back to the same text",
                            i + 1
                        )));
                    }
                    Err(e) => {
                        return Some(Err(format!(
                            "statement {}: the IR doesn't read back: {e}\n{out}",
                            i + 1
                        )));
                    }
                }
            }
            Err(e) => {
                failed = Some((i, e));
                break;
            }
        }
    }
    Some(match (lower_error, failed) {
        (None, None) => Ok(()),
        (Some(code), Some((_, e))) if e.code == code => Ok(()),
        (Some(code), None) => Err(format!("expected {code}, but the case lowers")),
        (_, Some((i, e))) => Err(format!("statement {}: {e}", i + 1)),
    })
}

/// Runs the bound corpus through lowering.
pub fn against_lower(files: &[Loaded], catalogue: &Catalogue, problems: &mut Vec<String>) -> Run {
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
