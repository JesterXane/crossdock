//! The SQL subset compared (decision 8) as a tree, and its text in each dialect.
//!
//! The tree is typed so every generated statement is valid in both SQLite and PostgreSQL: numbers are compared with
//! numbers and text with text, booleans are never selected, every `NULL` and `REAL` literal carries its type in
//! PostgreSQL, and text uses the `C` collation there (byte order, as SQLite's default `BINARY`).

use crate::value::{Ty, Value};

/// The SQL dialect a statement is printed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Sqlite,
    Postgres,
    /// CrossDB's own CrossQL 1 (DB 42): ISO types and `CAST`s, no `::`.
    CrossQl,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub name: String,
    pub ty: Ty,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub name: String,
    pub columns: Vec<Column>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    pub const ALL: [CmpOp; 6] = [
        CmpOp::Eq,
        CmpOp::Ne,
        CmpOp::Lt,
        CmpOp::Le,
        CmpOp::Gt,
        CmpOp::Ge,
    ];

    pub fn sql(self) -> &'static str {
        match self {
            CmpOp::Eq => "=",
            CmpOp::Ne => "<>",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggFn {
    /// `COUNT(*)`; its argument is `None`.
    CountStar,
    Count,
    /// `SUM`, over INTEGER only, so engines that sum floating point in different orders cannot disagree.
    Sum,
    Min,
    Max,
}

/// An expression. Boolean expressions (comparisons, `AND`, `OR`, `NOT`, `IS NULL`, `IN`, `EXISTS`) are used only as
/// conditions; the others have the type in [`Expr::ty`].
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Lit(Value, Ty),
    /// `alias.column`.
    Col {
        alias: String,
        column: String,
        ty: Ty,
    },
    Cmp(CmpOp, Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    /// `e IS NULL`, or `e IS NOT NULL` when the flag is set. `e` may be a value or a condition.
    IsNull(Box<Expr>, bool),
    Case {
        when: Box<Expr>,
        then: Box<Expr>,
        otherwise: Box<Expr>,
        ty: Ty,
    },
    Coalesce(Vec<Expr>, Ty),
    /// `e IN (subquery)`; the subquery is uncorrelated and has one column.
    InSub(Box<Expr>, Box<Select>),
    /// `EXISTS (subquery)`; uncorrelated.
    Exists(Box<Select>),
    /// An aggregate; the argument is `None` for `COUNT(*)`.
    Agg(AggFn, Option<Box<Expr>>),
}

impl Expr {
    /// The type of a value expression; `None` for conditions.
    pub fn ty(&self) -> Option<Ty> {
        match self {
            Expr::Lit(_, t) | Expr::Col { ty: t, .. } | Expr::Coalesce(_, t) => Some(*t),
            Expr::Case { ty, .. } => Some(*ty),
            Expr::Agg(f, arg) => match f {
                AggFn::CountStar | AggFn::Count | AggFn::Sum => Some(Ty::Int),
                AggFn::Min | AggFn::Max => arg.as_ref().and_then(|a| a.ty()),
            },
            _ => None,
        }
    }

    /// Whether the expression contains an aggregate (outside subqueries).
    pub fn has_agg(&self) -> bool {
        match self {
            Expr::Agg(..) => true,
            Expr::Lit(..) | Expr::Col { .. } | Expr::Exists(_) => false,
            Expr::Cmp(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) => a.has_agg() || b.has_agg(),
            Expr::Not(a) | Expr::IsNull(a, _) | Expr::InSub(a, _) => a.has_agg(),
            Expr::Case {
                when,
                then,
                otherwise,
                ..
            } => when.has_agg() || then.has_agg() || otherwise.has_agg(),
            Expr::Coalesce(args, _) => args.iter().any(Expr::has_agg),
        }
    }

    pub fn negated(self) -> Expr {
        Expr::Not(Box::new(self))
    }

    pub fn is_null(self) -> Expr {
        Expr::IsNull(Box::new(self), false)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableRef {
    pub table: String,
    pub alias: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Join {
    pub kind: JoinKind,
    pub table: TableRef,
    pub on: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FromClause {
    pub base: TableRef,
    pub joins: Vec<Join>,
}

impl FromClause {
    /// The table references in order: the base, then each join.
    pub fn tables(&self) -> impl Iterator<Item = &TableRef> {
        std::iter::once(&self.base).chain(self.joins.iter().map(|j| &j.table))
    }
}

/// A `SELECT`. `order_by` holds 0-based positions in `items`; each sorts ascending with NULLs first.
#[derive(Debug, Clone, PartialEq)]
pub struct Select {
    pub distinct: bool,
    pub items: Vec<Expr>,
    pub from: FromClause,
    pub filter: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    pub order_by: Vec<usize>,
}

impl Select {
    /// A plain `SELECT items FROM from`.
    pub fn new(items: Vec<Expr>, from: FromClause) -> Select {
        Select {
            distinct: false,
            items,
            from,
            filter: None,
            group_by: Vec::new(),
            having: None,
            order_by: Vec::new(),
        }
    }

    /// Whether the rows are groups: there is a `GROUP BY`, a `HAVING` or an aggregate in the items.
    pub fn is_aggregate(&self) -> bool {
        !self.group_by.is_empty() || self.having.is_some() || self.items.iter().any(Expr::has_agg)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    CreateTable(Table),
    Insert {
        table: String,
        rows: Vec<Vec<Value>>,
    },
    Query(Box<Select>),
}

/// Prints statements in one dialect.
pub struct Printer {
    pub dialect: Dialect,
}

impl Printer {
    pub fn new(dialect: Dialect) -> Printer {
        Printer { dialect }
    }

    pub fn statement(&self, s: &Statement) -> String {
        match s {
            Statement::CreateTable(t) => self.create(t),
            Statement::Insert { table, rows } => self.insert(table, rows),
            Statement::Query(q) => self.select(q),
        }
    }

    fn type_name(&self, ty: Ty) -> &'static str {
        match (self.dialect, ty) {
            (Dialect::Sqlite, Ty::Int) => "INTEGER",
            (Dialect::Sqlite, Ty::Real) => "REAL",
            (Dialect::Sqlite, Ty::Text) => "TEXT",
            (Dialect::Postgres, Ty::Int) => "BIGINT",
            (Dialect::Postgres, Ty::Real) => "DOUBLE PRECISION",
            (Dialect::Postgres, Ty::Text) => "TEXT COLLATE \"C\"",
            (Dialect::CrossQl, Ty::Int) => "INT64",
            (Dialect::CrossQl, Ty::Real) => "FLOAT64",
            // The default collation orders by code point, which is UTF-8 byte order, as the C collation does.
            (Dialect::CrossQl, Ty::Text) => "TEXT",
        }
    }

    fn create(&self, t: &Table) -> String {
        let cols: Vec<String> = t
            .columns
            .iter()
            .map(|c| format!("{} {}", c.name, self.type_name(c.ty)))
            .collect();
        format!("CREATE TABLE {} ({})", t.name, cols.join(", "))
    }

    fn insert(&self, table: &str, rows: &[Vec<Value>]) -> String {
        let rows: Vec<String> = rows
            .iter()
            .map(|r| {
                let v: Vec<String> = r.iter().map(|v| self.value(v, None)).collect();
                format!("({})", v.join(", "))
            })
            .collect();
        if self.dialect == Dialect::CrossQl {
            return format!("VALUES {} |> INSERT INTO {table}", rows.join(", "));
        }
        format!("INSERT INTO {table} VALUES {}", rows.join(", "))
    }

    /// A literal. In PostgreSQL a typed literal carries its type (`ty`) so `NULL` and `REAL` never default to `text`
    /// or `numeric`, and text carries the `C` collation so it never meets a column's `C` with the database default;
    /// inside `INSERT` the column decides, so `ty` is `None`.
    pub fn value(&self, v: &Value, ty: Option<Ty>) -> String {
        let pg = self.dialect == Dialect::Postgres;
        if self.dialect == Dialect::CrossQl {
            return match (v, ty) {
                (Value::Null, Some(t)) => format!("CAST(NULL AS {})", self.type_name(t)),
                (Value::Null, None) => "NULL".into(),
                (Value::Int(i), _) if *i < 0 => format!("({i})"),
                (Value::Int(i), _) => format!("{i}"),
                (Value::Real(r), _) => format!("CAST({r:?} AS FLOAT64)"),
                (Value::Text(s), _) => format!("'{}'", s.replace('\'', "''")),
            };
        }
        match v {
            Value::Null => match (pg, ty) {
                (true, Some(Ty::Int)) => "NULL::bigint".into(),
                (true, Some(Ty::Real)) => "NULL::float8".into(),
                (true, Some(Ty::Text)) => "(NULL::text COLLATE \"C\")".into(),
                _ => "NULL".into(),
            },
            Value::Int(i) if *i < 0 => format!("({i})"),
            Value::Int(i) => format!("{i}"),
            Value::Real(r) => {
                // `{:?}` is the shortest text that reads back as the same f64, and always has a `.` or `e`.
                let text = format!("{r:?}");
                if pg {
                    format!("CAST({text} AS DOUBLE PRECISION)")
                } else if *r < 0.0 {
                    format!("({text})")
                } else {
                    text
                }
            }
            Value::Text(s) => {
                let quoted = format!("'{}'", s.replace('\'', "''"));
                if pg {
                    format!("({quoted} COLLATE \"C\")")
                } else {
                    quoted
                }
            }
        }
    }

    pub fn expr(&self, e: &Expr) -> String {
        match e {
            Expr::Lit(v, ty) => self.value(v, Some(*ty)),
            Expr::Col { alias, column, .. } if alias.is_empty() => column.clone(),
            Expr::Col { alias, column, .. } => format!("{alias}.{column}"),
            Expr::Cmp(op, a, b) => format!("({} {} {})", self.expr(a), op.sql(), self.expr(b)),
            Expr::And(a, b) => format!("({} AND {})", self.expr(a), self.expr(b)),
            Expr::Or(a, b) => format!("({} OR {})", self.expr(a), self.expr(b)),
            Expr::Not(a) => format!("(NOT {})", self.expr(a)),
            Expr::IsNull(a, negated) => format!(
                "({} IS {}NULL)",
                self.expr(a),
                if *negated { "NOT " } else { "" }
            ),
            Expr::Case {
                when,
                then,
                otherwise,
                ..
            } => format!(
                "(CASE WHEN {} THEN {} ELSE {} END)",
                self.expr(when),
                self.expr(then),
                self.expr(otherwise)
            ),
            Expr::Coalesce(args, _) => {
                let a: Vec<String> = args.iter().map(|x| self.expr(x)).collect();
                format!("COALESCE({})", a.join(", "))
            }
            Expr::InSub(a, q) => format!("({} IN ({}))", self.expr(a), self.select(q)),
            Expr::Exists(q) => format!("(EXISTS ({}))", self.select(q)),
            Expr::Agg(f, arg) => {
                let name = match f {
                    AggFn::CountStar => return "COUNT(*)".into(),
                    AggFn::Count => "COUNT",
                    AggFn::Sum => "SUM",
                    AggFn::Min => "MIN",
                    AggFn::Max => "MAX",
                };
                let arg = arg.as_ref().map(|a| self.expr(a)).unwrap_or_default();
                format!("{name}({arg})")
            }
        }
    }

    pub fn select(&self, q: &Select) -> String {
        if self.dialect == Dialect::CrossQl {
            return self.pipe_select(q);
        }
        let items: Vec<String> = q.items.iter().map(|e| self.expr(e)).collect();
        let mut s = format!(
            "SELECT {}{} FROM {} AS {}",
            if q.distinct { "DISTINCT " } else { "" },
            items.join(", "),
            q.from.base.table,
            q.from.base.alias
        );
        for j in &q.from.joins {
            let kind = match j.kind {
                JoinKind::Inner => "JOIN",
                JoinKind::Left => "LEFT JOIN",
            };
            s.push_str(&format!(
                " {kind} {} AS {} ON {}",
                j.table.table,
                j.table.alias,
                self.expr(&j.on)
            ));
        }
        if let Some(w) = &q.filter {
            s.push_str(&format!(" WHERE {}", self.expr(w)));
        }
        if !q.group_by.is_empty() {
            let g: Vec<String> = q.group_by.iter().map(|e| self.expr(e)).collect();
            s.push_str(&format!(" GROUP BY {}", g.join(", ")));
        }
        if let Some(h) = &q.having {
            s.push_str(&format!(" HAVING {}", self.expr(h)));
        }
        if !q.order_by.is_empty() {
            let o: Vec<String> = q
                .order_by
                .iter()
                .map(|i| format!("{} ASC NULLS FIRST", i + 1))
                .collect();
            s.push_str(&format!(" ORDER BY {}", o.join(", ")));
        }
        s
    }
}

impl Printer {
    /// A `SELECT` as CrossQL's pipe syntax (decision 24): `FROM`, the joins, `WHERE`, then for a grouped query an
    /// `AGGREGATE` step that names each aggregate `aN` and each grouping expression `gN`, a `WHERE` for the `HAVING`
    /// and a `SELECT` over those names; the items are named `cN` so `ORDER BY` can sort by them.
    fn pipe_select(&self, q: &Select) -> String {
        let mut s = format!("FROM {} AS {}", q.from.base.table, q.from.base.alias);
        for j in &q.from.joins {
            let kind = match j.kind {
                JoinKind::Inner => "JOIN",
                JoinKind::Left => "LEFT JOIN",
            };
            s.push_str(&format!(
                " |> {kind} {} AS {} ON {}",
                j.table.table,
                j.table.alias,
                self.expr(&j.on)
            ));
        }
        if let Some(w) = &q.filter {
            s.push_str(&format!(" |> WHERE {}", self.expr(w)));
        }
        let (items, having) = if q.is_aggregate() {
            let mut aggs = Vec::new();
            for e in q.items.iter().chain(&q.having) {
                collect_aggs(e, &mut aggs);
            }
            let mut step = Vec::new();
            for (i, a) in aggs.iter().enumerate() {
                step.push(format!("{} AS a{i}", self.expr(a)));
            }
            s.push_str(" |> AGGREGATE ");
            s.push_str(&step.join(", "));
            if !q.group_by.is_empty() {
                let g: Vec<String> = q
                    .group_by
                    .iter()
                    .enumerate()
                    .map(|(i, e)| format!("{} AS g{i}", self.expr(e)))
                    .collect();
                if !step.is_empty() {
                    s.push(' ');
                }
                s.push_str(&format!("GROUP BY {}", g.join(", ")));
            }
            let named = |e: &Expr| renamed(e, &aggs, &q.group_by);
            (
                q.items.iter().map(named).collect::<Vec<_>>(),
                q.having.as_ref().map(named),
            )
        } else {
            (q.items.clone(), None)
        };
        if let Some(h) = &having {
            s.push_str(&format!(" |> WHERE {}", self.expr(h)));
        }
        let items: Vec<String> = items
            .iter()
            .enumerate()
            .map(|(i, e)| format!("{} AS c{i}", self.expr(e)))
            .collect();
        s.push_str(&format!(
            " |> SELECT {}{}",
            if q.distinct { "DISTINCT " } else { "" },
            items.join(", ")
        ));
        if !q.order_by.is_empty() {
            let o: Vec<String> = q
                .order_by
                .iter()
                .map(|i| format!("c{i} ASC NULLS FIRST"))
                .collect();
            s.push_str(&format!(" |> ORDER BY {}", o.join(", ")));
        }
        s
    }
}

/// The distinct aggregates in `e`, outside subqueries, in order of first appearance.
fn collect_aggs(e: &Expr, out: &mut Vec<Expr>) {
    match e {
        Expr::Agg(..) => {
            if !out.contains(e) {
                out.push(e.clone());
            }
        }
        Expr::Lit(..) | Expr::Col { .. } | Expr::Exists(_) => {}
        Expr::Cmp(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) => {
            collect_aggs(a, out);
            collect_aggs(b, out);
        }
        Expr::Not(a) | Expr::IsNull(a, _) | Expr::InSub(a, _) => collect_aggs(a, out),
        Expr::Case {
            when,
            then,
            otherwise,
            ..
        } => {
            collect_aggs(when, out);
            collect_aggs(then, out);
            collect_aggs(otherwise, out);
        }
        Expr::Coalesce(args, _) => args.iter().for_each(|a| collect_aggs(a, out)),
    }
}

/// `e` with each aggregate replaced by its `aN` and each grouping expression by its `gN`.
fn renamed(e: &Expr, aggs: &[Expr], groups: &[Expr]) -> Expr {
    let name = |n: String, ty: Ty| Expr::Col {
        alias: String::new(),
        column: n,
        ty,
    };
    if let Some(i) = aggs.iter().position(|a| a == e) {
        return name(format!("a{i}"), e.ty().unwrap_or(Ty::Int));
    }
    if let Some(i) = groups.iter().position(|g| g == e)
        && let Some(ty) = e.ty()
    {
        return name(format!("g{i}"), ty);
    }
    let r = |x: &Expr| Box::new(renamed(x, aggs, groups));
    match e {
        Expr::Lit(..) | Expr::Col { .. } | Expr::Exists(_) | Expr::Agg(..) => e.clone(),
        Expr::Cmp(op, a, b) => Expr::Cmp(*op, r(a), r(b)),
        Expr::And(a, b) => Expr::And(r(a), r(b)),
        Expr::Or(a, b) => Expr::Or(r(a), r(b)),
        Expr::Not(a) => Expr::Not(r(a)),
        Expr::IsNull(a, n) => Expr::IsNull(r(a), *n),
        Expr::InSub(a, q) => Expr::InSub(r(a), q.clone()),
        Expr::Case {
            when,
            then,
            otherwise,
            ty,
        } => Expr::Case {
            when: r(when),
            then: r(then),
            otherwise: r(otherwise),
            ty: *ty,
        },
        Expr::Coalesce(args, ty) => {
            Expr::Coalesce(args.iter().map(|a| renamed(a, aggs, groups)).collect(), *ty)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(alias: &str, column: &str, ty: Ty) -> Expr {
        Expr::Col {
            alias: alias.into(),
            column: column.into(),
            ty,
        }
    }

    #[test]
    fn statements_print_in_both_dialects() {
        let t = Table {
            name: "t0".into(),
            columns: vec![
                Column {
                    name: "c0".into(),
                    ty: Ty::Int,
                },
                Column {
                    name: "c1".into(),
                    ty: Ty::Text,
                },
            ],
        };
        let lite = Printer::new(Dialect::Sqlite);
        let pg = Printer::new(Dialect::Postgres);
        assert_eq!(
            lite.statement(&Statement::CreateTable(t.clone())),
            "CREATE TABLE t0 (c0 INTEGER, c1 TEXT)"
        );
        assert_eq!(
            pg.statement(&Statement::CreateTable(t)),
            "CREATE TABLE t0 (c0 BIGINT, c1 TEXT COLLATE \"C\")"
        );
        let mut q = Select::new(
            vec![col("a", "c0", Ty::Int)],
            FromClause {
                base: TableRef {
                    table: "t0".into(),
                    alias: "a".into(),
                },
                joins: vec![],
            },
        );
        q.filter = Some(Expr::Cmp(
            CmpOp::Ge,
            Box::new(col("a", "c0", Ty::Int)),
            Box::new(Expr::Lit(Value::Real(-1.5), Ty::Real)),
        ));
        q.order_by = vec![0];
        assert_eq!(
            lite.select(&q),
            "SELECT a.c0 FROM t0 AS a WHERE (a.c0 >= (-1.5)) ORDER BY 1 ASC NULLS FIRST"
        );
        assert_eq!(
            pg.select(&q),
            "SELECT a.c0 FROM t0 AS a WHERE (a.c0 >= CAST(-1.5 AS DOUBLE PRECISION)) ORDER BY 1 ASC NULLS FIRST"
        );
        assert_eq!(
            pg.value(&Value::Null, Some(Ty::Text)),
            "(NULL::text COLLATE \"C\")"
        );
        assert_eq!(lite.value(&Value::Text("it's".into()), None), "'it''s'");
    }
}
