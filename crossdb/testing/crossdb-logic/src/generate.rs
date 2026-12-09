//! Schemas, rows and queries drawn from a choice stream (decision 5), so a failing case shrinks to a small one.
//!
//! Every draw maps smaller choices to simpler SQL: the first option of each choice is a literal, a plain comparison,
//! one table, no join. Values come from small pools so equal values, NULLs and integral reals (`1.0` beside `1`) are
//! common.

use crossdb_fuzz::Choices;

use crate::ast::{
    AggFn, CmpOp, Column, Expr, FromClause, Join, JoinKind, Select, Statement, Table, TableRef,
};
use crate::value::{Row, Ty, Value};

/// Integers are drawn from this range, so equal values are common and sums never overflow.
pub const INT_RANGE: (i64, i64) = (-3, 3);
/// Reals: half are integral, so INTEGER `1` meets REAL `1.0`; all are exact in binary, so every engine prints and
/// parses them the same.
pub const REALS: [f64; 8] = [0.0, 1.0, 0.5, -1.0, -0.5, 2.0, 1.5, -2.0];
/// Texts: ASCII only, with an uppercase letter so byte order differs from a case-insensitive order.
pub const TEXTS: [&str; 6] = ["", "a", "b", "ab", "B", "a b"];

/// A generated database: its tables and their rows.
#[derive(Debug, Clone, PartialEq)]
pub struct Db {
    pub tables: Vec<Table>,
    pub rows: Vec<Vec<Row>>,
}

impl Db {
    /// The statements that create and fill it.
    pub fn statements(&self) -> Vec<Statement> {
        let mut s = Vec::new();
        for (t, rows) in self.tables.iter().zip(&self.rows) {
            s.push(Statement::CreateTable(t.clone()));
            if !rows.is_empty() {
                s.push(Statement::Insert {
                    table: t.name.clone(),
                    rows: rows.clone(),
                });
            }
        }
        s
    }
}

/// A column an expression may name: `alias.column` of type `ty`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeCol {
    pub alias: String,
    pub column: String,
    pub ty: Ty,
}

impl ScopeCol {
    pub fn expr(&self) -> Expr {
        Expr::Col {
            alias: self.alias.clone(),
            column: self.column.clone(),
            ty: self.ty,
        }
    }
}

/// The columns of a table reference.
pub fn scope_of(t: &Table, alias: &str) -> Vec<ScopeCol> {
    t.columns
        .iter()
        .map(|c| ScopeCol {
            alias: alias.into(),
            column: c.name.clone(),
            ty: c.ty,
        })
        .collect()
}

pub fn ty(c: &mut Choices) -> Ty {
    *c.pick(&Ty::ALL)
}

/// A value of `ty`; NULL one time in eight.
pub fn value(c: &mut Choices, ty: Ty) -> Value {
    if c.int_in(0, 7) == 7 {
        return Value::Null;
    }
    match ty {
        Ty::Int => Value::Int(c.i64_in(INT_RANGE.0, INT_RANGE.1)),
        Ty::Real => Value::Real(*c.pick(&REALS)),
        Ty::Text => Value::Text((*c.pick(&TEXTS)).to_string()),
    }
}

/// One to three tables `t0`, `t1`, ... of one to three columns, each with zero to six rows.
pub fn db(c: &mut Choices) -> Db {
    let n = c.int_in(1, 3) as usize;
    let mut tables = Vec::new();
    let mut rows = Vec::new();
    for t in 0..n {
        c.start_span();
        let cols = c.int_in(1, 3) as usize;
        let table = Table {
            name: format!("t{t}"),
            columns: (0..cols)
                .map(|i| Column {
                    name: format!("c{i}"),
                    ty: ty(c),
                })
                .collect(),
        };
        let r = c.list(0, 6, 3, |c| {
            table
                .columns
                .iter()
                .map(|col| value(c, col.ty))
                .collect::<Row>()
        });
        tables.push(table);
        rows.push(r);
        c.end_span();
    }
    Db { tables, rows }
}

/// Draws expressions over a scope.
pub struct Gen<'a> {
    pub scope: Vec<ScopeCol>,
    /// The tables subqueries may read; `None` turns subqueries off.
    pub db: Option<&'a Db>,
}

impl Gen<'_> {
    /// A value expression of exactly `ty`.
    pub fn value(&self, c: &mut Choices, ty: Ty, depth: u32) -> Expr {
        let top = if depth == 0 { 1 } else { 3 };
        match c.int_in(0, top) {
            1 => {
                let cols: Vec<&ScopeCol> = self.scope.iter().filter(|s| s.ty == ty).collect();
                if cols.is_empty() {
                    Expr::Lit(value(c, ty), ty)
                } else {
                    c.pick(&cols).expr()
                }
            }
            2 => Expr::Case {
                when: Box::new(self.cond(c, depth - 1)),
                then: Box::new(self.value(c, ty, depth - 1)),
                otherwise: Box::new(self.value(c, ty, depth - 1)),
                ty,
            },
            3 => {
                let n = c.int_in(2, 3) as usize;
                Expr::Coalesce((0..n).map(|_| self.value(c, ty, depth - 1)).collect(), ty)
            }
            _ => Expr::Lit(value(c, ty), ty),
        }
    }

    /// Two comparable types: numbers (INTEGER or REAL, in any mix) or text.
    fn comparable_pair(c: &mut Choices) -> (Ty, Ty) {
        match c.int_in(0, 2) {
            0 => (Ty::Int, *c.pick(&[Ty::Int, Ty::Real])),
            1 => (Ty::Real, *c.pick(&[Ty::Real, Ty::Int])),
            _ => (Ty::Text, Ty::Text),
        }
    }

    /// A condition.
    pub fn cond(&self, c: &mut Choices, depth: u32) -> Expr {
        let top = if depth == 0 {
            1
        } else if self.db.is_some() {
            6
        } else {
            4
        };
        match c.int_in(0, top) {
            1 => {
                let negated = c.bool();
                let inner = if depth > 0 && c.bool() {
                    self.cond(c, depth - 1)
                } else {
                    let t = ty(c);
                    self.value(c, t, depth.saturating_sub(1))
                };
                Expr::IsNull(Box::new(inner), negated)
            }
            2 => Expr::And(
                Box::new(self.cond(c, depth - 1)),
                Box::new(self.cond(c, depth - 1)),
            ),
            3 => Expr::Or(
                Box::new(self.cond(c, depth - 1)),
                Box::new(self.cond(c, depth - 1)),
            ),
            4 => self.cond(c, depth - 1).negated(),
            5 => self.in_sub(c, depth),
            6 => {
                let db = self.db.expect("subqueries are on");
                Expr::Exists(Box::new(subquery(c, db, None)))
            }
            _ => {
                let (a, b) = Self::comparable_pair(c);
                let op = *c.pick(&CmpOp::ALL);
                let d = depth.saturating_sub(1);
                Expr::Cmp(
                    op,
                    Box::new(self.value(c, a, d)),
                    Box::new(self.value(c, b, d)),
                )
            }
        }
    }

    fn in_sub(&self, c: &mut Choices, depth: u32) -> Expr {
        let db = self.db.expect("subqueries are on");
        let (a, b) = Self::comparable_pair(c);
        let x = self.value(c, a, depth.saturating_sub(1));
        Expr::InSub(Box::new(x), Box::new(subquery(c, db, Some(b))))
    }

    /// A select item: a value of any type.
    pub fn item(&self, c: &mut Choices, depth: u32) -> Expr {
        let t = ty(c);
        self.value(c, t, depth)
    }

    /// An aggregate over this scope.
    pub fn aggregate(&self, c: &mut Choices) -> Expr {
        match c.int_in(0, 4) {
            1 => {
                let t = ty(c);
                Expr::Agg(AggFn::Count, Some(Box::new(self.value(c, t, 1))))
            }
            2 => Expr::Agg(AggFn::Sum, Some(Box::new(self.value(c, Ty::Int, 1)))),
            3 => {
                let t = ty(c);
                Expr::Agg(AggFn::Min, Some(Box::new(self.value(c, t, 1))))
            }
            4 => {
                let t = ty(c);
                Expr::Agg(AggFn::Max, Some(Box::new(self.value(c, t, 1))))
            }
            _ => Expr::Agg(AggFn::CountStar, None),
        }
    }
}

/// An uncorrelated one-table subquery. With `column`, it selects one value of that type; otherwise it selects a
/// literal (for `EXISTS`).
pub fn subquery(c: &mut Choices, db: &Db, column: Option<Ty>) -> Select {
    let t = c.pick(&db.tables).clone();
    let scope = scope_of(&t, "sq");
    let g = Gen {
        scope: scope.clone(),
        db: None,
    };
    let item = match column {
        Some(ty) => g.value(c, ty, 1),
        None => Expr::Lit(Value::Int(1), Ty::Int),
    };
    let mut q = Select::new(
        vec![item],
        FromClause {
            base: TableRef {
                table: t.name.clone(),
                alias: "sq".into(),
            },
            joins: Vec::new(),
        },
    );
    if c.bool() {
        q.filter = Some(g.cond(c, 1));
    }
    q
}

/// A `FROM` clause over one to three table references (`a0`, `a1`, ...), inner or left joined, and its scope.
pub fn from(c: &mut Choices, db: &Db) -> (FromClause, Vec<ScopeCol>) {
    let t = c.pick(&db.tables).clone();
    let mut scope = scope_of(&t, "a0");
    let base = TableRef {
        table: t.name.clone(),
        alias: "a0".into(),
    };
    let mut joins = Vec::new();
    let n = c.int_in(0, 2) as usize;
    for i in 1..=n {
        c.start_span();
        let t = c.pick(&db.tables).clone();
        let alias = format!("a{i}");
        let kind = if c.bool() {
            JoinKind::Left
        } else {
            JoinKind::Inner
        };
        scope.extend(scope_of(&t, &alias));
        let on = Gen {
            scope: scope.clone(),
            db: None,
        }
        .cond(c, 1);
        joins.push(Join {
            kind,
            table: TableRef {
                table: t.name.clone(),
                alias,
            },
            on,
        });
        c.end_span();
    }
    (FromClause { base, joins }, scope)
}

/// Any query of the subset, for differential testing: plain, filtered, distinct, grouped (with `HAVING`), or ordered.
pub fn query(c: &mut Choices, db: &Db) -> Select {
    let (from, scope) = from(c, db);
    let g = Gen {
        scope: scope.clone(),
        db: Some(db),
    };
    let mut q = if c.int_in(0, 3) == 3 {
        // Grouped: by one to two columns, selecting them and one to two aggregates.
        let by: Vec<Expr> = (0..c.int_in(1, 2)).map(|_| c.pick(&scope).expr()).collect();
        let mut items = by.clone();
        for _ in 0..c.int_in(1, 2) {
            items.push(g.aggregate(c));
        }
        let mut q = Select::new(items, from);
        q.group_by = by;
        if c.bool() {
            q.having = Some(having(c, &g, &q.group_by));
        }
        q
    } else {
        let items: Vec<Expr> = (0..c.int_in(1, 3)).map(|_| g.item(c, 1)).collect();
        Select::new(items, from)
    };
    if c.bool() {
        q.filter = Some(g.cond(c, 2));
    }
    q.distinct = c.int_in(0, 3) == 3;
    if c.bool() {
        let n = q.items.len();
        q.order_by = (0..c.int_in(1, n as u64)).map(|_| c.index(n)).collect();
    }
    q
}

/// A `HAVING` condition: an aggregate or a grouped column compared with a literal or another of them.
pub fn having(c: &mut Choices, g: &Gen, group_by: &[Expr]) -> Expr {
    let side = |c: &mut Choices| -> Expr {
        if c.bool() || group_by.is_empty() {
            g.aggregate(c)
        } else {
            c.pick(group_by).clone()
        }
    };
    let a = side(c);
    let at = a.ty().unwrap_or(Ty::Int);
    let b = if c.bool() {
        let t = if at.is_numeric() {
            *c.pick(&[Ty::Int, Ty::Real])
        } else {
            Ty::Text
        };
        Expr::Lit(value(c, t), t)
    } else {
        let b = side(c);
        match b.ty() {
            Some(bt) if bt.comparable(at) => b,
            _ => Expr::Lit(value(c, at), at),
        }
    };
    let cmp = Expr::Cmp(*c.pick(&CmpOp::ALL), Box::new(a), Box::new(b));
    match c.int_in(0, 2) {
        1 => cmp.negated(),
        2 => cmp.is_null(),
        _ => cmp,
    }
}
