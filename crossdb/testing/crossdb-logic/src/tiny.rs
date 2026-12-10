//! A small in-memory engine for the subset, with three planted bugs (decision U), each off by default.
//!
//! It interprets the statement tree directly. Its evaluator, with every bug off, is also what PQS uses to work out
//! which rows a predicate must keep, so its semantics are SQL's three-valued logic:
//!
//! - a comparison with NULL is unknown; `NOT unknown` is unknown; `unknown AND false` is false;
//! - `WHERE`, `ON` and `HAVING` keep a row only when the condition is true;
//! - `x IN (subquery)` is true on a match, otherwise unknown when `x` or any subquery value is NULL, otherwise false;
//! - `COUNT` skips NULLs, `SUM`, `MIN` and `MAX` of no values are NULL, and `DISTINCT` and `GROUP BY` treat NULLs as
//!   equal.
//!
//! The planted bugs:
//!
//! - [`Bugs::not_null_true`] (for TLP): `NOT unknown` gives true.
//! - [`Bugs::eq_fast_path`] (for NoREC): when the `WHERE` clause is, or starts with, `column = literal`, an
//!   "optimized" path compares the stored value's representation, so INTEGER `1` and REAL `1.0` differ.
//! - [`Bugs::coalesce_skips_zero`] (for PQS): `COALESCE` skips a first argument that is the integer `0`.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::ast::{AggFn, CmpOp, Dialect, Expr, JoinKind, Select, Statement, Table};
use crate::engine::{Engine, EngineError};
use crate::value::{Canon, Row, Value};

/// Which planted bugs are switched on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bugs {
    pub not_null_true: bool,
    pub eq_fast_path: bool,
    pub coalesce_skips_zero: bool,
}

impl Bugs {
    pub const NONE: Bugs = Bugs {
        not_null_true: false,
        eq_fast_path: false,
        coalesce_skips_zero: false,
    };
}

/// A truth value of SQL's three-valued logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truth {
    True,
    False,
    Unknown,
}

impl Truth {
    fn from_cmp(op: CmpOp, ord: Option<Ordering>) -> Truth {
        let Some(o) = ord else {
            return Truth::Unknown;
        };
        let t = match op {
            CmpOp::Eq => o == Ordering::Equal,
            CmpOp::Ne => o != Ordering::Equal,
            CmpOp::Lt => o == Ordering::Less,
            CmpOp::Le => o != Ordering::Greater,
            CmpOp::Gt => o == Ordering::Greater,
            CmpOp::Ge => o != Ordering::Less,
        };
        if t { Truth::True } else { Truth::False }
    }
}

/// The tables in memory.
#[derive(Debug, Clone, Default)]
pub struct Tiny {
    pub bugs: Bugs,
    tables: BTreeMap<String, (Table, Vec<Row>)>,
}

/// The rows visible to an expression: one row (or `None`, for the NULL side of a LEFT JOIN) per table reference, by
/// alias, and the group's rows when aggregates are evaluated.
struct Ctx<'a> {
    aliases: &'a [(String, Table)],
    row: &'a [Option<Row>],
    group: Option<&'a [Vec<Option<Row>>]>,
}

impl Tiny {
    pub fn new(bugs: Bugs) -> Tiny {
        Tiny {
            bugs,
            tables: BTreeMap::new(),
        }
    }

    /// A table's rows, for PQS's pivot.
    pub fn rows(&self, table: &str) -> Option<&[Row]> {
        self.tables.get(table).map(|(_, r)| r.as_slice())
    }

    /// Evaluates a condition for one combination of rows, with these bugs (PQS calls it with [`Bugs::NONE`]).
    pub fn truth_of(
        bugs: Bugs,
        tables: &Tiny,
        aliases: &[(String, Table)],
        row: &[Option<Row>],
        e: &Expr,
    ) -> Result<Truth, EngineError> {
        let ev = Eval { bugs, db: tables };
        ev.truth(
            e,
            &Ctx {
                aliases,
                row,
                group: None,
            },
        )
    }

    fn query(&self, q: &Select) -> Result<Vec<Row>, EngineError> {
        Eval {
            bugs: self.bugs,
            db: self,
        }
        .select(q)
    }
}

impl Engine for Tiny {
    fn name(&self) -> &str {
        "tiny"
    }

    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    fn execute(&mut self, stmt: &Statement) -> Result<Vec<Row>, EngineError> {
        match stmt {
            Statement::CreateTable(t) => {
                if self.tables.contains_key(&t.name) {
                    return Err(EngineError::new(format!("table {} already exists", t.name)));
                }
                self.tables.insert(t.name.clone(), (t.clone(), Vec::new()));
                Ok(Vec::new())
            }
            Statement::Insert { table, rows } => {
                let (t, stored) = self
                    .tables
                    .get_mut(table)
                    .ok_or_else(|| EngineError::new(format!("no table {table}")))?;
                for r in rows {
                    if r.len() != t.columns.len() {
                        return Err(EngineError::new("wrong number of values"));
                    }
                    // Column affinity, as in SQLite and PostgreSQL: an integer stored in a REAL column is a real.
                    let r: Row = r
                        .iter()
                        .zip(&t.columns)
                        .map(|(v, c)| match (v, c.ty) {
                            (Value::Int(i), crate::value::Ty::Real) => Value::Real(*i as f64),
                            _ => v.clone(),
                        })
                        .collect();
                    stored.push(r);
                }
                Ok(Vec::new())
            }
            Statement::Query(q) => self.query(q),
        }
    }

    fn reset(&mut self) -> Result<(), EngineError> {
        self.tables.clear();
        Ok(())
    }
}

/// The table references by alias, and every combination of their rows.
type Joined = (Vec<(String, Table)>, Vec<Vec<Option<Row>>>);

struct Eval<'a> {
    bugs: Bugs,
    db: &'a Tiny,
}

impl Eval<'_> {
    fn table(&self, name: &str) -> Result<&(Table, Vec<Row>), EngineError> {
        self.db
            .tables
            .get(name)
            .ok_or_else(|| EngineError::new(format!("no table {name}")))
    }

    /// Every combination of rows the `FROM` clause produces, after the `ON` conditions.
    fn joined_rows(&self, q: &Select) -> Result<Joined, EngineError> {
        let (base_t, base_rows) = self.table(&q.from.base.table)?;
        let mut aliases = vec![(q.from.base.alias.clone(), base_t.clone())];
        let mut combos: Vec<Vec<Option<Row>>> =
            base_rows.iter().map(|r| vec![Some(r.clone())]).collect();
        for j in &q.from.joins {
            let (t, rows) = self.table(&j.table.table)?;
            aliases.push((j.table.alias.clone(), t.clone()));
            let mut next = Vec::new();
            for combo in combos {
                let mut matched = false;
                for r in rows {
                    let mut c = combo.clone();
                    c.push(Some(r.clone()));
                    let ctx = Ctx {
                        aliases: &aliases,
                        row: &c,
                        group: None,
                    };
                    if self.truth(&j.on, &ctx)? == Truth::True {
                        matched = true;
                        next.push(c);
                    }
                }
                if !matched && j.kind == JoinKind::Left {
                    let mut c = combo;
                    c.push(None);
                    next.push(c);
                }
            }
            combos = next;
        }
        Ok((aliases, combos))
    }

    fn select(&self, q: &Select) -> Result<Vec<Row>, EngineError> {
        let (aliases, combos) = self.joined_rows(q)?;

        let mut kept = Vec::new();
        let fast = if self.bugs.eq_fast_path {
            q.filter.as_ref().and_then(fast_path_eq)
        } else {
            None
        };
        for c in combos {
            let ctx = Ctx {
                aliases: &aliases,
                row: &c,
                group: None,
            };
            if let Some((col, lit)) = &fast {
                // The planted bug: the representation is compared, not the value.
                if self.value(col, &ctx)? != *lit {
                    continue;
                }
            }
            let keep = match &q.filter {
                Some(w) => self.truth(w, &ctx)? == Truth::True,
                None => true,
            };
            if keep {
                kept.push(c);
            }
        }

        // Each output row with its sort keys.
        let mut out: Vec<Row> = Vec::new();
        if q.is_aggregate() {
            let mut groups: BTreeMap<Vec<Canon>, Vec<Vec<Option<Row>>>> = BTreeMap::new();
            for c in kept {
                let ctx = Ctx {
                    aliases: &aliases,
                    row: &c,
                    group: None,
                };
                let key = q
                    .group_by
                    .iter()
                    .map(|g| self.value(g, &ctx).map(|v| v.canonical()))
                    .collect::<Result<Vec<_>, _>>()?;
                groups.entry(key).or_default().push(c);
            }
            if groups.is_empty() && q.group_by.is_empty() {
                groups.insert(Vec::new(), Vec::new());
            }
            for rows in groups.values() {
                let empty: Vec<Option<Row>> = aliases.iter().map(|_| None).collect();
                let first = rows.first().unwrap_or(&empty);
                let ctx = Ctx {
                    aliases: &aliases,
                    row: first,
                    group: Some(rows),
                };
                if let Some(h) = &q.having
                    && self.truth(h, &ctx)? != Truth::True
                {
                    continue;
                }
                out.push(
                    q.items
                        .iter()
                        .map(|e| self.value(e, &ctx))
                        .collect::<Result<_, _>>()?,
                );
            }
        } else {
            for c in &kept {
                let ctx = Ctx {
                    aliases: &aliases,
                    row: c,
                    group: None,
                };
                out.push(
                    q.items
                        .iter()
                        .map(|e| self.value(e, &ctx))
                        .collect::<Result<_, _>>()?,
                );
            }
        }

        if q.distinct {
            let mut seen = std::collections::BTreeSet::new();
            out.retain(|r| seen.insert(r.iter().map(Value::canonical).collect::<Vec<_>>()));
        }
        if !q.order_by.is_empty() {
            out.sort_by(|a, b| {
                for &i in &q.order_by {
                    let o = order_key(&a[i], &b[i]);
                    if o != Ordering::Equal {
                        return o;
                    }
                }
                Ordering::Equal
            });
        }
        Ok(out)
    }

    fn column(&self, alias: &str, column: &str, ctx: &Ctx) -> Result<Value, EngineError> {
        let i = ctx
            .aliases
            .iter()
            .position(|(a, _)| a == alias)
            .ok_or_else(|| EngineError::new(format!("no alias {alias}")))?;
        let t = &ctx.aliases[i].1;
        let c = t
            .columns
            .iter()
            .position(|c| c.name == column)
            .ok_or_else(|| EngineError::new(format!("no column {alias}.{column}")))?;
        Ok(match &ctx.row[i] {
            Some(r) => r[c].clone(),
            None => Value::Null,
        })
    }

    fn value(&self, e: &Expr, ctx: &Ctx) -> Result<Value, EngineError> {
        Ok(match e {
            Expr::Lit(v, _) => v.clone(),
            Expr::Col { alias, column, .. } => self.column(alias, column, ctx)?,
            Expr::Case {
                when,
                then,
                otherwise,
                ..
            } => {
                if self.truth(when, ctx)? == Truth::True {
                    self.value(then, ctx)?
                } else {
                    self.value(otherwise, ctx)?
                }
            }
            Expr::Coalesce(args, _) => {
                for (i, a) in args.iter().enumerate() {
                    let v = self.value(a, ctx)?;
                    if i == 0 && self.bugs.coalesce_skips_zero && v == Value::Int(0) {
                        continue;
                    }
                    if !v.is_null() {
                        return Ok(v);
                    }
                }
                Value::Null
            }
            Expr::Agg(f, arg) => self.aggregate(*f, arg.as_deref(), ctx)?,
            cond => {
                return Err(EngineError::new(format!(
                    "a condition used as a value: {cond:?}"
                )));
            }
        })
    }

    fn aggregate(&self, f: AggFn, arg: Option<&Expr>, ctx: &Ctx) -> Result<Value, EngineError> {
        let group = ctx
            .group
            .ok_or_else(|| EngineError::new("an aggregate outside a group"))?;
        if f == AggFn::CountStar {
            return Ok(Value::Int(group.len() as i64));
        }
        let arg = arg.ok_or_else(|| EngineError::new("an aggregate without its argument"))?;
        let mut values = Vec::new();
        for r in group {
            let c = Ctx {
                aliases: ctx.aliases,
                row: r,
                group: None,
            };
            let v = self.value(arg, &c)?;
            if !v.is_null() {
                values.push(v);
            }
        }
        Ok(match f {
            AggFn::CountStar => unreachable!("handled above"),
            AggFn::Count => Value::Int(values.len() as i64),
            AggFn::Sum => {
                if values.is_empty() {
                    Value::Null
                } else {
                    let mut s: i64 = 0;
                    for v in &values {
                        match v {
                            Value::Int(i) => {
                                s = s
                                    .checked_add(*i)
                                    .ok_or_else(|| EngineError::new("integer overflow in SUM"))?
                            }
                            other => return Err(EngineError::new(format!("SUM of {other}"))),
                        }
                    }
                    Value::Int(s)
                }
            }
            AggFn::Min | AggFn::Max => {
                let mut best: Option<Value> = None;
                for v in values {
                    let better = match &best {
                        None => true,
                        Some(b) => {
                            let o = v.sql_cmp(b).unwrap_or(Ordering::Equal);
                            if f == AggFn::Min {
                                o == Ordering::Less
                            } else {
                                o == Ordering::Greater
                            }
                        }
                    };
                    if better {
                        best = Some(v);
                    }
                }
                best.unwrap_or(Value::Null)
            }
        })
    }

    fn truth(&self, e: &Expr, ctx: &Ctx) -> Result<Truth, EngineError> {
        Ok(match e {
            Expr::Cmp(op, a, b) => {
                let (x, y) = (self.value(a, ctx)?, self.value(b, ctx)?);
                Truth::from_cmp(*op, x.sql_cmp(&y))
            }
            Expr::And(a, b) => match (self.truth(a, ctx)?, self.truth(b, ctx)?) {
                (Truth::False, _) | (_, Truth::False) => Truth::False,
                (Truth::True, Truth::True) => Truth::True,
                _ => Truth::Unknown,
            },
            Expr::Or(a, b) => match (self.truth(a, ctx)?, self.truth(b, ctx)?) {
                (Truth::True, _) | (_, Truth::True) => Truth::True,
                (Truth::False, Truth::False) => Truth::False,
                _ => Truth::Unknown,
            },
            Expr::Not(a) => match self.truth(a, ctx)? {
                Truth::True => Truth::False,
                Truth::False => Truth::True,
                Truth::Unknown if self.bugs.not_null_true => Truth::True,
                Truth::Unknown => Truth::Unknown,
            },
            Expr::IsNull(a, negated) => {
                let null = if a.ty().is_some() {
                    self.value(a, ctx)?.is_null()
                } else {
                    self.truth(a, ctx)? == Truth::Unknown
                };
                if null != *negated {
                    Truth::True
                } else {
                    Truth::False
                }
            }
            Expr::InSub(a, q) => {
                let x = self.value(a, ctx)?;
                let rows = self.select(q)?;
                if rows.is_empty() {
                    Truth::False
                } else if x.is_null() {
                    Truth::Unknown
                } else {
                    let mut unknown = false;
                    let mut found = false;
                    for r in &rows {
                        match x.sql_cmp(&r[0]) {
                            Some(Ordering::Equal) => found = true,
                            None => unknown = true,
                            _ => {}
                        }
                    }
                    if found {
                        Truth::True
                    } else if unknown {
                        Truth::Unknown
                    } else {
                        Truth::False
                    }
                }
            }
            Expr::Exists(q) => {
                if self.select(q)?.is_empty() {
                    Truth::False
                } else {
                    Truth::True
                }
            }
            value => {
                return Err(EngineError::new(format!(
                    "a value used as a condition: {value:?}"
                )));
            }
        })
    }
}

/// `column = literal` at the start of a `WHERE` clause (alone, or as the left of an `AND` chain): the planted fast path.
fn fast_path_eq(w: &Expr) -> Option<(Expr, Value)> {
    match w {
        Expr::Cmp(CmpOp::Eq, a, b) => match (a.as_ref(), b.as_ref()) {
            (c @ Expr::Col { .. }, Expr::Lit(v, _)) | (Expr::Lit(v, _), c @ Expr::Col { .. })
                if !v.is_null() =>
            {
                Some((c.clone(), v.clone()))
            }
            _ => None,
        },
        Expr::And(a, _) => fast_path_eq(a),
        _ => None,
    }
}

/// `ORDER BY ... ASC NULLS FIRST` order of two values.
pub fn order_key(a: &Value, b: &Value) -> Ordering {
    match (a.is_null(), b.is_null()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.sql_cmp(b).unwrap_or(Ordering::Equal),
    }
}
