//! The evaluator: one IR expression, one row of bindings, one value.
//!
//! Semantics (DB 18 decisions 112–116): SQL's three-valued logic; arguments are evaluated left to right and
//! evaluation stops as soon as the result is known (`AND`, `OR`, `CASE`, `COALESCE`, `IN`); comparisons order values
//! as `row-key/1` does, so NaN equals NaN and sorts above every number and −0 equals +0, and `TEXT` compares in its
//! collation (code point order by default).

use crate::cast;
use crate::error::{EvalError, Unsupported};
use crate::math;
use crate::num::{self, Arith};
use crossdb_ir::expr::{Arg, Expr, Func, values};
use crossdb_ir::{ColId, ExprId, Ir, ParamId};
use crossdb_types::key;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::{Base, Collation};
use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::HashMap;

/// The values an expression reads: its columns and its statement parameters.
pub trait Bindings {
    /// The column's value (`Some(None)` for NULL), or `None` when the column is not bound.
    fn column(&self, c: ColId) -> Option<Option<&Value>>;
    /// The parameter's value (`Some(None)` for NULL), or `None` when it is not bound.
    fn param(&self, p: ParamId) -> Option<Option<&Value>>;
}

/// No bindings: for constant expressions.
pub struct NoBindings;

impl Bindings for NoBindings {
    fn column(&self, _: ColId) -> Option<Option<&Value>> {
        None
    }
    fn param(&self, _: ParamId) -> Option<Option<&Value>> {
        None
    }
}

/// Columns bound by position in a row: `positions[c.index()]` is the column's place in `row`.
pub struct RowBindings<'a> {
    pub positions: &'a [Option<usize>],
    pub row: &'a [Option<Value>],
    pub params: &'a [Option<Value>],
}

impl Bindings for RowBindings<'_> {
    fn column(&self, c: ColId) -> Option<Option<&Value>> {
        let at = (*self.positions.get(c.index())?)?;
        self.row.get(at).map(Option::as_ref)
    }
    fn param(&self, p: ParamId) -> Option<Option<&Value>> {
        self.params.get(p.index()).map(Option::as_ref)
    }
}

/// An evaluator over one IR, with its collations resolved.
pub struct Evaluator<R: Borrow<Ir>> {
    ir: R,
    collations: HashMap<String, Collation>,
}

/// The value of an expression: `None` is NULL.
pub type Datum = Option<Value>;

impl<R: Borrow<Ir>> Evaluator<R> {
    /// An evaluator over `ir`. Every collation the IR names (its `collate` expressions and its columns') is
    /// resolved here; a name that does not resolve is an error.
    pub fn new(ir: R) -> Result<Evaluator<R>, EvalError> {
        let mut collations = HashMap::new();
        {
            let g: &Ir = ir.borrow();
            let mut names: Vec<&str> = Vec::new();
            for e in g.exprs() {
                if let Expr::Collate { collation, .. } = e {
                    names.push(collation);
                }
                if let Expr::Col(c) = e
                    && let Some(n) = &g.column(*c).collation
                {
                    names.push(n);
                }
            }
            for n in names {
                if !collations.contains_key(n) {
                    let c = Collation::resolve(n).map_err(|e| {
                        EvalError::invalid(format!("collation {n} does not resolve: {}", e.reason))
                    })?;
                    collations.insert(n.to_string(), c);
                }
            }
        }
        Ok(Evaluator { ir, collations })
    }

    pub fn ir(&self) -> &Ir {
        self.ir.borrow()
    }

    /// The expression's value.
    pub fn eval(&self, e: ExprId, b: &dyn Bindings) -> Result<Datum, EvalError> {
        let ir = self.ir();
        match ir.expr(e) {
            Expr::Col(c) => b
                .column(*c)
                .map(|v| v.cloned())
                .ok_or_else(|| EvalError::Unbound {
                    what: format!("column #{}", c.index()),
                }),
            Expr::Param(p) => b
                .param(*p)
                .map(|v| v.cloned())
                .ok_or_else(|| EvalError::Unbound {
                    what: format!("parameter ${}", ir.param(*p).marker),
                }),
            Expr::Lit { value, .. } => Ok(value.clone()),
            Expr::Cast { arg, ty } => {
                let from = ir.expr_type(*arg);
                match self.eval(*arg, b)? {
                    None => Ok(None),
                    Some(v) => cast::cast(v, &from, ty).map(Some),
                }
            }
            Expr::Collate { arg, .. } => self.eval(*arg, b),
            Expr::Call { func, ty, args } => self.call(func, ty, args, b),
            Expr::Navigate { .. } | Expr::Has { .. } | Expr::Current => {
                Err(EvalError::not_built("document paths"))
            }
            Expr::Legacy { .. } => Err(EvalError::not_built("legacy MATCH_RECOGNIZE text")),
        }
    }

    /// A predicate's value: `Some(true)`, `Some(false)` or `None` for unknown.
    pub fn eval_bool(&self, e: ExprId, b: &dyn Bindings) -> Result<Option<bool>, EvalError> {
        match self.eval(e, b)? {
            None => Ok(None),
            Some(Value::Boolean(v)) => Ok(Some(v)),
            Some(v) => Err(EvalError::invalid(format!("a predicate gave {}", v.kind()))),
        }
    }

    /// The collation an expression's text compares in: an explicit `collate` first, then a column's.
    pub(crate) fn collation_of(&self, e: ExprId) -> Option<&Collation> {
        let mut implicit = None;
        let explicit = self.find_collation(e, &mut implicit);
        explicit.or(implicit).and_then(|n| self.collations.get(n))
    }

    fn find_collation<'s>(&'s self, e: ExprId, implicit: &mut Option<&'s str>) -> Option<&'s str> {
        let ir = self.ir();
        match ir.expr(e) {
            Expr::Collate { collation, .. } => Some(collation),
            Expr::Col(c) => {
                if implicit.is_none() {
                    *implicit = ir.column(*c).collation.as_deref();
                }
                None
            }
            Expr::Cast { arg, ty } if *ty == Type::Text => self.find_collation(*arg, implicit),
            Expr::Call { func, ty, args } if *ty == Type::Text || func.is_predicate() => {
                for a in values(args) {
                    if let Some(x) = self.find_collation(a, implicit) {
                        return Some(x);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// The collation of the operands of a comparison call: the first explicit one, else the first implicit one.
    pub(crate) fn operands_collation(&self, args: &[ExprId]) -> Option<&Collation> {
        let mut implicit = None;
        for a in args {
            if let Some(x) = self.find_collation(*a, &mut implicit) {
                return self.collations.get(x);
            }
        }
        implicit.and_then(|n| self.collations.get(n))
    }

    fn call(
        &self,
        func: &Func,
        ty: &Type,
        args: &[Arg],
        b: &dyn Bindings,
    ) -> Result<Datum, EvalError> {
        let vals = values(args);
        let bool_datum = |v: Option<bool>| Ok(v.map(Value::Boolean));
        match func {
            Func::And => {
                let mut unknown = false;
                for a in &vals {
                    match self.eval_bool(*a, b)? {
                        Some(false) => return bool_datum(Some(false)),
                        None => unknown = true,
                        Some(true) => {}
                    }
                }
                bool_datum(if unknown { None } else { Some(true) })
            }
            Func::Or => {
                let mut unknown = false;
                for a in &vals {
                    match self.eval_bool(*a, b)? {
                        Some(true) => return bool_datum(Some(true)),
                        None => unknown = true,
                        Some(false) => {}
                    }
                }
                bool_datum(if unknown { None } else { Some(false) })
            }
            Func::Xor => {
                let x = self.eval_bool(vals[0], b)?;
                let y = self.eval_bool(vals[1], b)?;
                bool_datum(x.zip(y).map(|(x, y)| x != y))
            }
            Func::Not => bool_datum(self.eval_bool(vals[0], b)?.map(|x| !x)),
            Func::IsTrue => bool_datum(Some(self.eval_bool(vals[0], b)? == Some(true))),
            Func::IsFalse => bool_datum(Some(self.eval_bool(vals[0], b)? == Some(false))),
            Func::IsUnknown => bool_datum(Some(self.eval_bool(vals[0], b)?.is_none())),
            Func::Eq | Func::Ne | Func::Lt | Func::Le | Func::Gt | Func::Ge => {
                let coll = self.operands_collation(&vals);
                let x = self.eval(vals[0], b)?;
                let y = self.eval(vals[1], b)?;
                let (Some(x), Some(y)) = (x, y) else {
                    return Ok(None);
                };
                bool_datum(compare_op(func, &x, &y, coll)?)
            }
            Func::IsNull | Func::IsNotNull => {
                let v = self.eval(vals[0], b)?;
                let want_null = *func == Func::IsNull;
                let r = match v {
                    None => want_null,
                    // A row is NULL when every field is, and NOT NULL when none is (ISO/IEC 9075-2, 8.8).
                    Some(Value::Row(fields)) => {
                        if want_null {
                            fields.iter().all(Option::is_none)
                        } else {
                            fields.iter().all(Option::is_some)
                        }
                    }
                    Some(_) => !want_null,
                };
                bool_datum(Some(r))
            }
            Func::IsDistinct | Func::IsNotDistinct => {
                let coll = self.operands_collation(&vals);
                let x = self.eval(vals[0], b)?;
                let y = self.eval(vals[1], b)?;
                let same = match (&x, &y) {
                    (None, None) => true,
                    (Some(x), Some(y)) => not_distinct(x, y, coll)?,
                    _ => false,
                };
                bool_datum(Some(if *func == Func::IsDistinct {
                    !same
                } else {
                    same
                }))
            }
            Func::InList => {
                let coll = self.operands_collation(&vals);
                let Some(x) = self.eval(vals[0], b)? else {
                    return Ok(None);
                };
                let mut unknown = false;
                for a in &vals[1..] {
                    match self.eval(*a, b)? {
                        None => unknown = true,
                        Some(y) => match equal(&x, &y, coll)? {
                            Some(true) => return bool_datum(Some(true)),
                            None => unknown = true,
                            Some(false) => {}
                        },
                    }
                }
                bool_datum(if unknown { None } else { Some(false) })
            }
            Func::Between | Func::BetweenSymmetric => {
                let coll = self.operands_collation(&vals);
                let x = self.eval(vals[0], b)?;
                let lo = self.eval(vals[1], b)?;
                let hi = self.eval(vals[2], b)?;
                let within = |lo: &Datum, hi: &Datum| -> Result<Option<bool>, EvalError> {
                    let ge = match (&x, lo) {
                        (Some(x), Some(lo)) => compare_op(&Func::Ge, x, lo, coll)?,
                        _ => None,
                    };
                    let le = match (&x, hi) {
                        (Some(x), Some(hi)) => compare_op(&Func::Le, x, hi, coll)?,
                        _ => None,
                    };
                    Ok(and3(ge, le))
                };
                let r = within(&lo, &hi)?;
                if *func == Func::Between {
                    return bool_datum(r);
                }
                bool_datum(or3(r, within(&hi, &lo)?))
            }
            Func::Add | Func::Sub | Func::Mul | Func::Div | Func::Mod => {
                let x = self.eval(vals[0], b)?;
                let y = self.eval(vals[1], b)?;
                let (Some(x), Some(y)) = (x, y) else {
                    return Ok(None);
                };
                if !num::is_numeric(ty) {
                    return Err(EvalError::not_built(format!("{} on {ty}", func.name())));
                }
                let op = match func {
                    Func::Add => Arith::Add,
                    Func::Sub => Arith::Sub,
                    Func::Mul => Arith::Mul,
                    Func::Div => Arith::Div,
                    _ => Arith::Mod,
                };
                num::arith(op, &x, &y, ty).map(Some)
            }
            Func::Neg => match self.eval(vals[0], b)? {
                None => Ok(None),
                Some(x) if num::is_numeric(ty) => num::neg(&x, ty).map(Some),
                Some(_) => Err(EvalError::not_built(format!("neg on {ty}"))),
            },
            Func::Concat => {
                let x = self.eval(vals[0], b)?;
                let y = self.eval(vals[1], b)?;
                let (Some(x), Some(y)) = (x, y) else {
                    return Ok(None);
                };
                concat(x, y).map(Some)
            }
            Func::Case => {
                let n = vals.len();
                let mut i = 0;
                while i + 1 < n {
                    if self.eval_bool(vals[i], b)? == Some(true) {
                        return self.eval(vals[i + 1], b);
                    }
                    i += 2;
                }
                if n % 2 == 1 {
                    self.eval(vals[n - 1], b)
                } else {
                    Ok(None)
                }
            }
            Func::Coalesce => {
                for a in &vals {
                    if let Some(v) = self.eval(*a, b)? {
                        return Ok(Some(v));
                    }
                }
                Ok(None)
            }
            Func::NullIf => {
                let coll = self.operands_collation(&vals);
                let Some(x) = self.eval(vals[0], b)? else {
                    return Ok(None);
                };
                match self.eval(vals[1], b)? {
                    Some(y) if equal(&x, &y, coll)? == Some(true) => Ok(None),
                    _ => Ok(Some(x)),
                }
            }
            Func::Row => Ok(Some(Value::Row(self.eval_all(&vals, b)?))),
            Func::Array | Func::List => Ok(Some(Value::Array(self.eval_all(&vals, b)?))),
            Func::CurrentDate
            | Func::CurrentTime
            | Func::CurrentTimestamp
            | Func::LocalTime
            | Func::LocalTimestamp => Err(EvalError::Unsupported {
                what: func.name(),
                why: Unsupported::NotBuilt,
            }),
            Func::Named(name) => math::call(self, name, ty, &vals, b),
            other => Err(EvalError::not_built(other.name())),
        }
    }

    pub(crate) fn eval_all(
        &self,
        vals: &[ExprId],
        b: &dyn Bindings,
    ) -> Result<Vec<Datum>, EvalError> {
        vals.iter().map(|a| self.eval(*a, b)).collect()
    }
}

pub(crate) fn and3(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

pub(crate) fn or3(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

fn uses(coll: Option<&Collation>) -> Option<&Collation> {
    coll.filter(|c| c.base != Base::CodePoint)
}

/// The order of two non-NULL values of one type. Rows compare field by field and are unknown (`None`) at the first
/// NULL field before an unequal pair; every other value compares by its `row-key/1` bytes, `TEXT` in its collation.
pub(crate) fn compare(
    a: &Value,
    b: &Value,
    coll: Option<&Collation>,
) -> Result<Option<Ordering>, EvalError> {
    match (a, b) {
        (Value::Row(x), Value::Row(y)) => {
            for (p, q) in x.iter().zip(y) {
                let (Some(p), Some(q)) = (p, q) else {
                    return Ok(None);
                };
                match compare(p, q, None)? {
                    Some(Ordering::Equal) => {}
                    other => return Ok(other),
                }
            }
            Ok(Some(x.len().cmp(&y.len())))
        }
        (Value::Text(x), Value::Text(y)) if uses(coll).is_some() => {
            Ok(uses(coll).map(|c| c.compare(x, y)))
        }
        _ => key::sql_cmp(a, b)
            .map(Some)
            .ok_or_else(|| EvalError::not_built(format!("comparing {} values", a.kind()))),
    }
}

/// SQL equality of two non-NULL values: for rows, false if any pair of fields is unequal, else unknown if any field
/// is NULL, else true (ISO/IEC 9075-2, 8.2).
pub(crate) fn equal(
    a: &Value,
    b: &Value,
    coll: Option<&Collation>,
) -> Result<Option<bool>, EvalError> {
    if let (Value::Row(x), Value::Row(y)) = (a, b) {
        let mut unknown = false;
        for (p, q) in x.iter().zip(y) {
            match (p, q) {
                (Some(p), Some(q)) => match equal(p, q, None)? {
                    Some(false) => return Ok(Some(false)),
                    None => unknown = true,
                    Some(true) => {}
                },
                _ => unknown = true,
            }
        }
        return Ok(if unknown {
            None
        } else {
            Some(x.len() == y.len())
        });
    }
    Ok(compare(a, b, coll)?.map(|o| o == Ordering::Equal))
}

/// `IS NOT DISTINCT FROM` on two non-NULL values: NULL fields of rows and arrays equal each other.
fn not_distinct(a: &Value, b: &Value, coll: Option<&Collation>) -> Result<bool, EvalError> {
    if let (Value::Text(x), Value::Text(y)) = (a, b)
        && let Some(c) = uses(coll)
    {
        return Ok(c.compare(x, y) == Ordering::Equal);
    }
    key::sql_eq(a, b).ok_or_else(|| EvalError::not_built(format!("comparing {} values", a.kind())))
}

fn compare_op(
    func: &Func,
    a: &Value,
    b: &Value,
    coll: Option<&Collation>,
) -> Result<Option<bool>, EvalError> {
    if matches!(func, Func::Eq | Func::Ne) {
        let eq = equal(a, b, coll)?;
        return Ok(if *func == Func::Eq {
            eq
        } else {
            eq.map(|x| !x)
        });
    }
    Ok(compare(a, b, coll)?.map(|o| match func {
        Func::Lt => o == Ordering::Less,
        Func::Le => o != Ordering::Greater,
        Func::Gt => o == Ordering::Greater,
        _ => o != Ordering::Less,
    }))
}

fn concat(x: Value, y: Value) -> Result<Value, EvalError> {
    match (x, y) {
        (Value::Text(mut a), Value::Text(b)) => {
            a.push_str(&b);
            Ok(Value::Text(a))
        }
        (Value::Binary(mut a), Value::Binary(b)) => {
            a.extend_from_slice(&b);
            Ok(Value::Binary(a))
        }
        (Value::Array(mut a), Value::Array(b)) => {
            a.extend(b);
            Ok(Value::Array(a))
        }
        (a, b) => Err(EvalError::invalid(format!(
            "concat of {} and {}",
            a.kind(),
            b.kind()
        ))),
    }
}
