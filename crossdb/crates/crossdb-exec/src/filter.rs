//! Filtered indexes (DB 18, JAM-745, decisions 103, 106, 107 and 196 to 198): an IR predicate as a `crossdb-table`
//! [`RowFilter`], evaluated by this crate's expression evaluator ([`crate::eval::expr`]).
//!
//! A filter is checked when it is made: it must be a `BOOLEAN` expression over the table's columns only, with no
//! parameters and nothing non-deterministic. Rule 19 code is refused until DB 18a ships it (decision 107): non-binary
//! collations, dates and times, `LIKE`, `SIMILAR TO` and `LIKE_REGEX`, and the Unicode text functions. The SQL/JSON
//! functions and document paths are allowed (decision 197). Whatever the evaluator can't compile is refused with its
//! own error. A row is in the index when the predicate is TRUE; FALSE and unknown leave it out, as `WHERE` does. An
//! evaluation error fails the write with the error's SQLSTATE (decisions 106 and 198).

use std::fmt;
use std::sync::Arc;

use crossdb_diag::{Code, Diagnostic, Field};
use crossdb_ir::expr::{Expr, Func, values};
use crossdb_ir::{ColId, ExprId, Ir};
use crossdb_table::RowFilter;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Base;

use crate::error::{ExecError, Result as ExecResult};
use crate::eval::expr::{self, Env, Program, Row};

/// Why a filter part is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Rule 19 code that does not ship until DB 18a (decision 107).
    Rule19,
    /// A value that changes between evaluations, which a stored filter can't use.
    NotDeterministic,
}

/// Why a filter could not be made, or failed on a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterError {
    /// The predicate is not `BOOLEAN`.
    NotBoolean { ty: String },
    /// A column the table doesn't bind, or a parameter.
    Unbound { what: String },
    /// A part a stored filter may not use.
    Refused { what: String, why: Refusal },
    /// The evaluator's own error: compiling the predicate, or evaluating it on a row.
    Exec(ExecError),
}

impl From<ExecError> for FilterError {
    fn from(e: ExecError) -> FilterError {
        FilterError::Exec(e)
    }
}

impl fmt::Display for FilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FilterError::NotBoolean { ty } => {
                write!(f, "a filter must be a BOOLEAN predicate, not {ty}")
            }
            FilterError::Unbound { what } => write!(f, "{what} was not given"),
            FilterError::Refused { what, why } => match why {
                Refusal::Rule19 => {
                    write!(f, "{what} is rule 19 code that does not ship until DB 18a")
                }
                Refusal::NotDeterministic => {
                    write!(
                        f,
                        "{what} is not deterministic, so a stored filter can't use it"
                    )
                }
            },
            FilterError::Exec(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for FilterError {}

/// The engine code with `sqlstate`: the first in `crossdb/errors.txt` order, so a SQLSTATE shared by several codes
/// gets its general one (`XX000` is `InternalError`, `0A000` is `FeatureNotSupported`).
pub(crate) fn engine_code(sqlstate: &str) -> Option<Code> {
    Code::ALL.iter().copied().find(|c| c.sqlstate() == sqlstate)
}

impl Diagnostic for FilterError {
    fn code(&self) -> Code {
        match self {
            FilterError::NotBoolean { .. } | FilterError::Unbound { .. } => Code::InvalidArgument,
            FilterError::Refused { .. } => Code::FeatureNotSupported,
            // A SQLSTATE of the query language's syntax class (a SQL/JSON path text that doesn't parse, found when
            // the filter is compiled) is a CrossQL error of the filter's text.
            FilterError::Exec(e) if e.sqlstate.starts_with("42") => Code::CrossQlError,
            FilterError::Exec(e) => engine_code(e.sqlstate).unwrap_or(Code::InternalError),
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            FilterError::Refused { what, .. } => out.push(Field::new("feature", what.clone())),
            FilterError::Exec(e) => {
                if e.code != "XX000" {
                    out.push(Field::new("cq", e.code));
                }
                if engine_code(e.sqlstate).is_none_or(|c| c.sqlstate() != e.sqlstate) {
                    out.push(Field::new("sqlstate", e.sqlstate));
                }
            }
            _ => {}
        }
    }
}

impl FilterError {
    /// The error as an engine error, for [`RowFilter::matches`] and the DDL that makes the filter.
    pub fn to_diag(&self) -> crossdb_diag::Error {
        crossdb_diag::Error::from_diagnostic(self.clone())
    }
}

/// An IR predicate over a table's rows.
pub struct IrFilter {
    program: Program,
    env: Env,
    text: String,
}

/// A table row as the evaluator's [`Row`]: layout position `i` is the table's column `i`.
struct TableRow<'a>(&'a [Option<Value>]);

impl Row for TableRow<'_> {
    fn value(&self, i: usize) -> ExecResult<Option<Value>> {
        self.0
            .get(i)
            .cloned()
            .ok_or_else(|| ExecError::internal(format!("the row has no column {i}")))
    }
}

impl IrFilter {
    /// A filter on `expr`, a predicate in `ir`. `columns` maps each IR column the predicate reads to its position
    /// in the table's rows; `text` is the predicate as written, which [`RowFilter::describe`] returns.
    pub fn new(
        ir: Arc<Ir>,
        expr: ExprId,
        columns: &[(ColId, usize)],
        text: impl Into<String>,
    ) -> Result<IrFilter, FilterError> {
        let ty = ir.expr_type(expr);
        if ty != Type::Boolean {
            return Err(FilterError::NotBoolean { ty: ty.to_string() });
        }
        let mut positions = vec![None; ir.col_count()];
        for (c, at) in columns {
            if let Some(p) = positions.get_mut(c.index()) {
                *p = Some(*at);
            }
        }
        check_filter(&ir, expr, &positions)?;
        let layout = |c: ColId| positions.get(c.index()).copied().flatten();
        let program = expr::compile(&ir, expr, &layout)?;
        Ok(IrFilter {
            program,
            env: Env::default(),
            text: text.into(),
        })
    }

    /// The predicate's value for `row`: true, false or unknown.
    pub fn test(&self, row: &[Option<Value>]) -> Result<Option<bool>, FilterError> {
        Ok(self.program.test(&TableRow(row), &self.env)?)
    }
}

impl RowFilter for IrFilter {
    fn matches(&self, row: &[Option<Value>]) -> Result<bool, crossdb_diag::Error> {
        self.test(row)
            .map(|v| v == Some(true))
            .map_err(|e| e.to_diag())
    }

    fn describe(&self) -> String {
        self.text.clone()
    }
}

fn refuse(what: impl Into<String>, why: Refusal) -> FilterError {
    FilterError::Refused {
        what: what.into(),
        why,
    }
}

fn is_datetime(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Date
            | Type::Time
            | Type::TimeTz
            | Type::Timestamp
            | Type::TimestampTz
            | Type::IntervalYm
            | Type::IntervalDs
    )
}

/// Whether a cast from `from` to `to` converts dates or times (rule 19, decision 107), at any depth.
fn cast_is_rule19(from: &Type, to: &Type) -> bool {
    if from == to {
        return false;
    }
    if is_datetime(from) || is_datetime(to) {
        return true;
    }
    match (from, to) {
        (Type::Array(a), Type::Array(b)) | (Type::Multiset(a), Type::Multiset(b)) => {
            cast_is_rule19(a, b)
        }
        (Type::Row(a), Type::Row(b)) => a.iter().zip(b).any(|(x, y)| cast_is_rule19(&x.1, &y.1)),
        _ => false,
    }
}

/// The collation `args` are compared in, when it is not a binary one: rule 19 Unicode code (decision 107).
fn unicode_collation(ir: &Ir, args: &[ExprId]) -> Result<Option<String>, FilterError> {
    Ok(expr::collation_of(ir, args)?
        .filter(|c| c.base != Base::CodePoint)
        .map(|c| c.name.clone()))
}

/// Checks that a stored filter can use `e`: every column is bound, there are no parameters, and no part is
/// non-deterministic or rule 19 code. `positions[c.index()]` is the table column IR column `c` reads.
pub fn check_filter(ir: &Ir, e: ExprId, positions: &[Option<usize>]) -> Result<(), FilterError> {
    match ir.expr(e) {
        Expr::Col(c) => {
            if positions.get(c.index()).copied().flatten().is_none() {
                return Err(FilterError::Unbound {
                    what: format!("a table column for #{} ({})", c.index(), ir.column(*c).name),
                });
            }
        }
        Expr::Param(p) => {
            return Err(FilterError::Unbound {
                what: format!(
                    "parameter ${}: a filter has no parameters",
                    ir.param(*p).marker
                ),
            });
        }
        Expr::Lit { .. } | Expr::Current | Expr::Legacy { .. } => {}
        Expr::Collate { arg, collation } => {
            if unicode_collation(ir, &[e])?.is_some() {
                return Err(refuse(format!("collation {collation}"), Refusal::Rule19));
            }
            check_filter(ir, *arg, positions)?;
        }
        Expr::Cast { arg, ty } => {
            let from = ir.expr_type(*arg);
            if cast_is_rule19(&from, ty) {
                return Err(refuse(format!("CAST from {from} to {ty}"), Refusal::Rule19));
            }
            check_filter(ir, *arg, positions)?;
        }
        Expr::Navigate { arg, .. } | Expr::Has { arg, .. } => check_filter(ir, *arg, positions)?,
        Expr::Call { func, ty, args } => {
            let vals = values(args);
            check_func(ir, func, ty, &vals)?;
            for a in vals {
                check_filter(ir, a, positions)?;
            }
        }
    }
    Ok(())
}

fn check_func(ir: &Ir, func: &Func, ty: &Type, vals: &[ExprId]) -> Result<(), FilterError> {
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
        if vals.iter().any(|a| ir.expr_type(*a) == Type::Text)
            && let Some(name) = unicode_collation(ir, vals)?
        {
            return Err(refuse(
                format!("comparing TEXT in collation {name}"),
                Refusal::Rule19,
            ));
        }
        if vals.iter().any(|a| is_datetime(&ir.expr_type(*a))) {
            return Err(refuse("comparing dates and times", Refusal::Rule19));
        }
    }
    match func {
        Func::CurrentDate
        | Func::CurrentTime
        | Func::CurrentTimestamp
        | Func::LocalTime
        | Func::LocalTimestamp => Err(refuse(func.name(), Refusal::NotDeterministic)),
        Func::Like
        | Func::Similar
        | Func::LikeRegex
        | Func::Extract
        | Func::Overlaps
        | Func::Substring
        | Func::Trim
        | Func::Overlay
        | Func::AtTimeZone
        | Func::AtLocal => Err(refuse(func.name(), Refusal::Rule19)),
        Func::Add | Func::Sub | Func::Mul | Func::Div | Func::Mod | Func::Neg
            if is_datetime(ty) || vals.iter().any(|a| is_datetime(&ir.expr_type(*a))) =>
        {
            Err(refuse(
                format!("{} on dates and times", func.name()),
                Refusal::Rule19,
            ))
        }
        Func::Named(n) if TEXT_FUNCTIONS.contains(&n.as_str()) || n == "json_schema_valid" => {
            Err(refuse(func.name(), Refusal::Rule19))
        }
        _ => Ok(()),
    }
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
