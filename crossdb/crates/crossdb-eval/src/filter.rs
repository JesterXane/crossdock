//! Filtered indexes (DB 18 decision 103): an IR predicate as a `crossdb-table` [`RowFilter`].
//!
//! A filter is checked when it is made: it must be a `BOOLEAN` expression over the table's columns only, with no
//! parameters, nothing non-deterministic and nothing this evaluator can't run. Rule 19 code (decision 107: non-binary
//! collations, dates and times, JSON parsing, and the text and regular-expression functions) is refused until
//! DB 18a ships it. A row is in the index when the predicate is TRUE; FALSE and unknown leave it out, as `WHERE`
//! does. An evaluation error fails the write with the error's code (decision 106).

use crate::cast;
use crate::error::{EvalError, Unsupported};
use crate::eval::{Evaluator, RowBindings};
use crate::math::FUNCTIONS;
use crate::num;
use crossdb_ir::expr::{Expr, Func, values};
use crossdb_ir::{ColId, ExprId, Ir};
use crossdb_table::RowFilter;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Base;
use std::borrow::Borrow;
use std::sync::Arc;

/// An IR predicate over a table's rows.
pub struct IrFilter {
    eval: Evaluator<Arc<Ir>>,
    expr: ExprId,
    /// `positions[c.index()]`: the table column that IR column `c` reads.
    positions: Vec<Option<usize>>,
    text: String,
}

impl IrFilter {
    /// A filter on `expr`, a predicate in `ir`. `columns` maps each IR column the predicate reads to its position
    /// in the table's rows; `text` is the predicate as written, which [`RowFilter::describe`] returns.
    pub fn new(
        ir: Arc<Ir>,
        expr: ExprId,
        columns: &[(ColId, usize)],
        text: impl Into<String>,
    ) -> Result<IrFilter, EvalError> {
        let eval = Evaluator::new(ir)?;
        let g = eval.ir();
        if g.expr_type(expr) != Type::Boolean {
            return Err(EvalError::Unbound {
                what: format!("a BOOLEAN predicate (the filter is {})", g.expr_type(expr)),
            });
        }
        let mut positions = vec![None; g.col_count()];
        for (c, at) in columns {
            if let Some(p) = positions.get_mut(c.index()) {
                *p = Some(*at);
            }
        }
        check_filter(&eval, expr, &positions)?;
        Ok(IrFilter {
            eval,
            expr,
            positions,
            text: text.into(),
        })
    }
}

impl RowFilter for IrFilter {
    fn matches(&self, row: &[Option<Value>]) -> Result<bool, crossdb_diag::Error> {
        let b = RowBindings {
            positions: &self.positions,
            row,
            params: &[],
        };
        self.eval
            .eval_bool(self.expr, &b)
            .map(|v| v == Some(true))
            .map_err(|e| e.to_diag())
    }

    fn describe(&self) -> String {
        self.text.clone()
    }
}

fn refuse(what: impl Into<String>, why: Unsupported) -> EvalError {
    EvalError::Unsupported {
        what: what.into(),
        why,
    }
}

/// Checks that a stored filter can use `e`: every column is bound, there are no parameters, and every part is
/// built, deterministic and not rule 19 code.
pub fn check_filter<R: Borrow<Ir>>(
    ev: &Evaluator<R>,
    e: ExprId,
    positions: &[Option<usize>],
) -> Result<(), EvalError> {
    let ir = ev.ir();
    match ir.expr(e) {
        Expr::Col(c) => {
            if positions.get(c.index()).copied().flatten().is_none() {
                return Err(EvalError::Unbound {
                    what: format!("a table column for #{} ({})", c.index(), ir.column(*c).name),
                });
            }
        }
        Expr::Param(p) => {
            return Err(EvalError::Unbound {
                what: format!(
                    "parameter ${}: a filter has no parameters",
                    ir.param(*p).marker
                ),
            });
        }
        Expr::Lit { .. } => {}
        Expr::Collate { arg, collation } => {
            if ev
                .collation_of(e)
                .is_some_and(|c| c.base != Base::CodePoint)
            {
                return Err(refuse(
                    format!("collation {collation}"),
                    Unsupported::Rule19,
                ));
            }
            check_filter(ev, *arg, positions)?;
        }
        Expr::Cast { arg, ty } => {
            let from = ir.expr_type(*arg);
            if cast::is_rule19(&from, ty) {
                return Err(refuse(
                    format!("CAST from {from} to {ty}"),
                    Unsupported::Rule19,
                ));
            }
            if !cast_built(&from, ty) {
                return Err(refuse(
                    format!("CAST from {from} to {ty}"),
                    Unsupported::NotBuilt,
                ));
            }
            check_filter(ev, *arg, positions)?;
        }
        Expr::Navigate { .. } | Expr::Has { .. } | Expr::Current => {
            return Err(refuse("document paths", Unsupported::NotBuilt));
        }
        Expr::Legacy { .. } => {
            return Err(refuse("legacy MATCH_RECOGNIZE text", Unsupported::NotBuilt));
        }
        Expr::Call { func, ty, args } => {
            let vals = values(args);
            check_func(ev, func, ty, &vals)?;
            for a in vals {
                check_filter(ev, a, positions)?;
            }
        }
    }
    Ok(())
}

fn check_func<R: Borrow<Ir>>(
    ev: &Evaluator<R>,
    func: &Func,
    ty: &Type,
    vals: &[ExprId],
) -> Result<(), EvalError> {
    let ir = ev.ir();
    let compares = matches!(
        func,
        Func::Eq
            | Func::Ne
            | Func::Lt
            | Func::Le
            | Func::Gt
            | Func::Ge
            | Func::IsDistinct
            | Func::IsNotDistinct
            | Func::InList
            | Func::Between
            | Func::BetweenSymmetric
            | Func::NullIf
    ) || matches!(func, Func::Named(n) if n == "greatest" || n == "least" || n == "nullif");
    if compares {
        if let Some(c) = ev
            .operands_collation(vals)
            .filter(|c| c.base != Base::CodePoint)
            && vals.iter().any(|a| ir.expr_type(*a) == Type::Text)
        {
            return Err(refuse(
                format!("comparing TEXT in collation {}", c.name),
                Unsupported::Rule19,
            ));
        }
        if vals.iter().any(|a| cast::is_datetime(&ir.expr_type(*a))) {
            return Err(refuse("comparing dates and times", Unsupported::Rule19));
        }
    }
    let built = match func {
        Func::And
        | Func::Or
        | Func::Xor
        | Func::Not
        | Func::IsTrue
        | Func::IsFalse
        | Func::IsUnknown
        | Func::IsNull
        | Func::IsNotNull
        | Func::Case
        | Func::Coalesce
        | Func::Row
        | Func::Array
        | Func::List => true,
        _ if compares => true,
        Func::Add | Func::Sub | Func::Mul | Func::Div | Func::Mod | Func::Neg => {
            if !num::is_numeric(ty) {
                let why = if cast::is_datetime(ty) {
                    Unsupported::Rule19
                } else {
                    Unsupported::NotBuilt
                };
                return Err(refuse(format!("{} on {ty}", func.name()), why));
            }
            true
        }
        Func::Concat => matches!(ty, Type::Text | Type::Binary | Type::Array(_)),
        Func::CurrentDate
        | Func::CurrentTime
        | Func::CurrentTimestamp
        | Func::LocalTime
        | Func::LocalTimestamp => return Err(refuse(func.name(), Unsupported::NotDeterministic)),
        Func::Like
        | Func::Similar
        | Func::LikeRegex
        | Func::Extract
        | Func::Substring
        | Func::Trim
        | Func::Overlay
        | Func::AtTimeZone
        | Func::AtLocal => return Err(refuse(func.name(), Unsupported::Rule19)),
        Func::Named(n) => FUNCTIONS.contains(&n.as_str()),
        _ => false,
    };
    if !built {
        let what = func.name();
        let why = match func {
            Func::Named(n) if TEXT_FUNCTIONS.contains(&n.as_str()) => Unsupported::Rule19,
            _ => Unsupported::NotBuilt,
        };
        return Err(refuse(what, why));
    }
    Ok(())
}

/// The text functions of `functions-1.txt`: Unicode text handling, so rule 19 code (decision 107).
const TEXT_FUNCTIONS: &[&str] = &[
    "character_length",
    "char_length",
    "concat",
    "lower",
    "lpad",
    "ltrim",
    "octet_length",
    "position",
    "replace",
    "rpad",
    "rtrim",
    "starts_with",
    "upper",
];

/// Whether `cast::cast` runs this conversion.
fn cast_built(from: &Type, to: &Type) -> bool {
    if from == to || *to == Type::Any || *from == Type::Any {
        return true;
    }
    if num::is_numeric(from) && num::is_numeric(to) {
        return true;
    }
    match (from, to) {
        (Type::Boolean, t) | (t, Type::Boolean) if num::int_bits(t).is_some() => true,
        (Type::Text, t) | (t, Type::Text) => !cast::is_datetime(t),
        (Type::Json, Type::Document) | (Type::Document, Type::Json) => true,
        (Type::Array(a), Type::Array(b)) | (Type::Multiset(a), Type::Multiset(b)) => {
            cast_built(a, b)
        }
        (Type::Row(a), Type::Row(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| cast_built(&x.1, &y.1))
        }
        _ => false,
    }
}
