//! Queries: `WITH`, set operations, `SELECT`, `FROM` items and joins, grouping, `ORDER BY` and paging.

use std::sync::Arc;

use crossdb_catalog::{Ident, Name, Table};
use crossdb_crossql::ast::{self, GroupingElement, SetExpr, TableRef};
use crossdb_crossql::span::Span;
use crossdb_types::ty::Type;

use super::{Binder, Cte, Cx, Entry, Result, Scope, ident, name};
use crate::bound::{
    Action, Column, CteCycle, CteSearch, ExprId, ExprKind, JoinKind, JsonDetail, JsonTableColumn,
    JsonTableDetail, ObjectRef, RelId, RelOp, SetKind,
};
use crate::collation::Coll;
use crate::error::Code;
use crate::types::{self, Ty};

/// A bound `ORDER BY` key before its relation exists: the expression and its direction.
type Key = (ExprId, bool, Option<bool>);

impl Binder<'_> {
    /// Binds a query: `WITH`, the body, `ORDER BY`, paging and pipe steps. `top`: the statement's own query.
    pub fn query(&mut self, q: ast::Id<ast::Query>, top: bool) -> Result<RelId> {
        let ast = self.ast;
        let qq = &ast[q];
        if let Some(w) = &qq.with {
            self.with(w)?;
        }
        let r = self.query_rest(qq, top);
        if qq.with.is_some() {
            self.ctes.pop();
        }
        r
    }

    fn query_rest(&mut self, qq: &ast::Query, top: bool) -> Result<RelId> {
        let ast = self.ast;
        let mut r = match (&ast[qq.body], qq.order_by.is_empty()) {
            (SetExpr::Select(s), false) => self.select(*s, &qq.order_by)?,
            _ => {
                let r = self.set_expr(qq.body)?;
                if qq.order_by.is_empty() {
                    r
                } else {
                    self.order_outputs(r, &qq.order_by)?
                }
            }
        };
        if let Some(p) = &qq.paging {
            r = self.paging(r, p)?;
        }
        if !qq.pipes.is_empty() {
            r = self.pipes(r, &qq.pipes, top, None)?;
        }
        Ok(r)
    }

    /// `ORDER BY` over a relation's output columns (a set operation, `VALUES`, `FROM` alone).
    pub fn order_outputs(&mut self, r: RelId, specs: &[ast::SortSpec]) -> Result<RelId> {
        let scope = Scope {
            entries: self.entries(r, None, None),
            ..Scope::default()
        };
        let keys = self.with_scope(scope, |b| {
            let mut keys = Vec::new();
            for s in specs {
                let e = match b.position(s.expr, r)? {
                    Some(i) => b.output_ref(r, i, b.ast.span(s.expr)),
                    None => b.expr(s.expr, Cx::plain())?,
                };
                b.sortable(e)?;
                keys.push((e, s.ascending.unwrap_or(true), s.nulls_first));
            }
            Ok(keys)
        })?;
        Ok(self.sort(r, keys))
    }

    /// An `ORDER BY n`: the output position, or `CQ-QRY-0005` when out of range. `None` when not an integer literal.
    fn position(&self, e: ast::Id<ast::Expr>, r: RelId) -> Result<Option<usize>> {
        if let ast::Expr::Literal(l) = &self.ast[e]
            && l.kind == ast::LiteralKind::Exact
        {
            let span = self.ast.span(e);
            let n = self.columns(r).len();
            return match self.text(span).parse::<usize>() {
                Ok(i) if (1..=n).contains(&i) => Ok(Some(i - 1)),
                _ => Err(self.err(
                    Code::Qry0005,
                    span,
                    format!(
                        "ORDER BY {} is out of range: the query has {n} columns",
                        self.text(span)
                    ),
                )),
            };
        }
        Ok(None)
    }

    /// A reference to output column `i` of `r`, at this query level.
    pub fn output_ref(&mut self, r: RelId, i: usize, span: Span) -> ExprId {
        let c = self.columns(r)[i].clone();
        self.tree.push_expr(crate::bound::Expr {
            kind: ExprKind::Column {
                levels: 0,
                rel: r,
                index: i,
            },
            ty: Ty::Known(c.ty),
            nullable: c.nullable,
            collation: c.collation,
            model: c.model,
            span,
        })
    }

    pub fn sort(&mut self, r: RelId, keys: Vec<Key>) -> RelId {
        let cols = self.columns(r).to_vec();
        let span = self.tree.rel(r).span;
        let dirs = keys.iter().map(|k| (k.1, k.2)).collect();
        self.rel(
            RelOp::Sort(dirs),
            vec![r],
            keys.iter().map(|k| k.0).collect(),
            cols,
            span,
        )
    }

    fn paging(&mut self, r: RelId, p: &ast::Paging) -> Result<RelId> {
        let (limit, offset, with_ties) = match p {
            ast::Paging::Limit { limit, offset } => (Some(*limit), *offset, false),
            ast::Paging::Offset { offset, fetch } => (
                fetch.as_ref().and_then(|f| f.count),
                Some(*offset),
                fetch.as_ref().is_some_and(|f| f.with_ties),
            ),
            ast::Paging::Fetch(f) => (f.count, None, f.with_ties),
        };
        self.limit(r, limit, offset, with_ties)
    }

    pub fn limit(
        &mut self,
        r: RelId,
        limit: Option<ast::Id<ast::Expr>>,
        offset: Option<ast::Id<ast::Expr>>,
        with_ties: bool,
    ) -> Result<RelId> {
        let mut exprs = Vec::new();
        if let Some(l) = limit {
            exprs.push(self.integer(l, Cx::plain())?);
        }
        if let Some(o) = offset {
            exprs.push(self.integer(o, Cx::plain())?);
        }
        let cols = self.columns(r).to_vec();
        let span = self.tree.rel(r).span;
        Ok(self.rel(
            RelOp::Limit {
                limit: limit.is_some(),
                offset: offset.is_some(),
                with_ties,
            },
            vec![r],
            exprs,
            cols,
            span,
        ))
    }

    // -----------------------------------------------------------------------------------------------------------
    // WITH

    fn with(&mut self, w: &ast::With) -> Result<()> {
        self.ctes.push(Vec::new());
        for t in &w.tables {
            let rel = self.common_table(t, w.recursive)?;
            self.ctes.last_mut().expect("pushed").push(Cte {
                name: ident(&t.name),
                rel,
            });
        }
        Ok(())
    }

    /// The columns of `r` renamed by a column list; more names than columns is `CQ-QRY-0007`.
    pub fn renamed(&self, r: RelId, names: &[ast::Ident]) -> Result<Vec<Column>> {
        let mut cols = self.columns(r).to_vec();
        if names.len() > cols.len() {
            let span = names[cols.len()].span.to(names.last().expect("more").span);
            return Err(self.err(
                Code::Qry0007,
                span,
                format!(
                    "the column list names {} columns, and the query has {}",
                    names.len(),
                    cols.len()
                ),
            ));
        }
        for (c, n) in cols.iter_mut().zip(names) {
            c.name = Some(ident(n));
        }
        for c in &mut cols {
            c.qualifier = None;
        }
        Ok(cols)
    }

    /// The span of a parenthesized query: its text widened to the parentheses around it.
    fn parenthesized(&self, span: Span) -> Span {
        let b = self.src.as_bytes();
        let mut s = span.start as usize;
        while s > 0 && b[s - 1].is_ascii_whitespace() {
            s -= 1;
        }
        let mut e = span.end as usize;
        while e < b.len() && b[e].is_ascii_whitespace() {
            e += 1;
        }
        if s > 0 && b[s - 1] == b'(' && e < b.len() && b[e] == b')' {
            Span::new((s - 1) as u32, (e + 1) as u32)
        } else {
            span
        }
    }

    fn common_table(&mut self, t: &ast::CommonTable, recursive: bool) -> Result<RelId> {
        let ast = self.ast;
        let q = &ast[t.query];
        let name = ident(&t.name);
        let qspan = self.ast.span(t.query);
        let body = if recursive
            && q.with.is_none()
            && let SetExpr::SetOp {
                op: ast::SetOp::Union,
                quantifier,
                left,
                right,
                ..
            } = &ast[q.body]
        {
            self.depth += 1;
            let l = self.set_expr(*left)?;
            let cols = self.renamed(l, &t.columns)?;
            let placeholder = self.rel(
                RelOp::Cte {
                    name: name.clone(),
                    recursive: true,
                    search: None,
                    cycle: None,
                },
                vec![],
                vec![],
                cols.clone(),
                qspan,
            );
            self.ctes.last_mut().expect("WITH").push(Cte {
                name: name.clone(),
                rel: placeholder,
            });
            let r = self.set_expr(*right);
            self.ctes.last_mut().expect("WITH").pop();
            let r = r?;
            if self.columns(r).len() != cols.len() {
                return Err(self.err(
                    Code::Qry0002,
                    self.set_operator_span(*left, *right, "UNION"),
                    format!(
                        "the queries of UNION have {} and {} columns",
                        cols.len(),
                        self.columns(r).len()
                    ),
                ));
            }
            let mut ucols = cols;
            for (i, c) in ucols.iter_mut().enumerate() {
                let rc = &self.tree.rel(r).columns[i];
                if let Some(t) = types::common(&c.ty, &rc.ty) {
                    c.ty = t;
                }
                c.nullable |= rc.nullable;
            }
            let u = self.rel(
                RelOp::SetOp {
                    kind: SetKind::Union,
                    all: matches!(quantifier, Some(ast::SetQuantifier::All)),
                    by_name: false,
                    outer: None,
                    pairs: (0..ucols.len()).map(|i| (Some(i), Some(i))).collect(),
                },
                vec![l, r],
                vec![],
                ucols.clone(),
                qspan,
            );
            let mut u = u;
            if !q.order_by.is_empty() {
                u = self.order_outputs(u, &q.order_by)?;
            }
            if let Some(p) = &q.paging {
                u = self.paging(u, p)?;
            }
            self.depth -= 1;
            let p = self.tree.rel_mut(placeholder);
            p.inputs = vec![u];
            p.columns = ucols;
            placeholder
        } else {
            let r = match self.subquery(t.query) {
                Err(e)
                    if recursive
                        && e.code == Code::Name0001
                        && Ident::new(self.text(e.span).to_string()).matches(&name) =>
                {
                    return Err(self.err(
                        Code::Qry0003,
                        self.parenthesized(qspan),
                        format!(
                            "WITH RECURSIVE {name}: a query that names itself must be base UNION [ALL] recursive part"
                        ),
                    ));
                }
                r => r?,
            };
            let cols = self.renamed(r, &t.columns)?;
            self.rel(
                RelOp::Cte {
                    name: name.clone(),
                    recursive: false,
                    search: None,
                    cycle: None,
                },
                vec![r],
                vec![],
                cols,
                qspan,
            )
        };
        if let Some(s) = &t.search {
            let mut by = Vec::new();
            for b in &s.by {
                by.push(self.cte_column(body, b)?);
            }
            let c = Self::column(Some(ident(&s.set)), Type::Int64, false);
            self.tree.rel_mut(body).columns.push(c);
            if let RelOp::Cte { search, .. } = &mut self.tree.rel_mut(body).op {
                *search = Some(CteSearch {
                    depth_first: s.depth_first,
                    by,
                });
            }
        }
        if let Some(c) = &t.cycle {
            let mut fields = Vec::new();
            let mut by = Vec::new();
            for n in &c.columns {
                let i = self.cte_column(body, n)?;
                by.push(i);
                let col = &self.tree.rel(body).columns[i];
                fields.push((n.value.to_string(), col.ty.clone()));
            }
            // `TO v DEFAULT d`: the cycle column takes the values' common type (`BOOLEAN` without them).
            let (mark, mark_ty) = match &c.values {
                Some((v, d)) => {
                    let lit_span = |l: &ast::Literal| {
                        let (a, b) = (l.parts[0], l.parts[l.parts.len() - 1]);
                        a.to(b)
                    };
                    let v = self.literal(v, lit_span(v))?;
                    let d = self.literal(d, lit_span(d))?;
                    let span = self.span_of(v).to(self.span_of(d));
                    let (es, ty) = self.unify(&[v, d], span, true)?;
                    let ty = ty.known().cloned().unwrap_or(Type::Text);
                    (Some((es[0], es[1])), ty)
                }
                None => (None, Type::Boolean),
            };
            if let RelOp::Cte { cycle, .. } = &mut self.tree.rel_mut(body).op {
                *cycle = Some(CteCycle { by, mark });
            }
            let set = Self::column(Some(ident(&c.set)), mark_ty, false);
            let using = Self::column(
                Some(ident(&c.using)),
                Type::Array(Box::new(Type::Row(fields))),
                false,
            );
            let cols = &mut self.tree.rel_mut(body).columns;
            cols.push(set);
            cols.push(using);
        }
        Ok(body)
    }

    fn cte_column(&self, r: RelId, n: &ast::Ident) -> Result<usize> {
        let i = ident(n);
        self.columns(r)
            .iter()
            .position(|c| c.name.as_ref().is_some_and(|x| x.matches(&i)))
            .ok_or_else(|| self.err(Code::Name0002, n.span, format!("no column is named {i}")))
    }

    // -----------------------------------------------------------------------------------------------------------
    // Set operations

    /// The span of a set operator's first word, found in the text between its operands.
    pub fn set_operator_span(
        &self,
        left: ast::Id<SetExpr>,
        right: ast::Id<SetExpr>,
        word: &str,
    ) -> Span {
        let (l, r) = (self.ast.span(left), self.ast.span(right));
        self.word_between(l.end, r.start, word).unwrap_or(l.to(r))
    }

    /// The first occurrence of `word` (any case) as a whole word in the text between `from` and `to`.
    pub fn word_between(&self, from: u32, to: u32, word: &str) -> Option<Span> {
        let text = &self.src[from as usize..to as usize];
        let upper = text.to_ascii_uppercase();
        let b = upper.as_bytes();
        let mut at = 0;
        while let Some(i) = upper[at..].find(word) {
            let s = at + i;
            let e = s + word.len();
            let before = s == 0 || !(b[s - 1].is_ascii_alphanumeric() || b[s - 1] == b'_');
            let after = e == b.len() || !(b[e].is_ascii_alphanumeric() || b[e] == b'_');
            if before && after {
                return Some(Span::new(from + s as u32, from + e as u32));
            }
            at = e;
        }
        None
    }

    pub fn set_expr(&mut self, id: ast::Id<SetExpr>) -> Result<RelId> {
        let ast = self.ast;
        let span = self.ast.span(id);
        match &ast[id] {
            SetExpr::Select(s) => self.select(*s, &[]),
            SetExpr::From(items) => self.with_scope(Scope::default(), |b| {
                let r = b.bind_from(items)?;
                Ok(b.expose(r, span))
            }),
            SetExpr::Values(rows) => self.values(rows, span),
            SetExpr::Exprs(list) => {
                let row = vec![list.clone()];
                self.values_rows(&row, span)
            }
            SetExpr::Table(n) => {
                let r = self.named_table(&name(n), n.span, None)?;
                Ok(r.0)
            }
            SetExpr::Nested(q) => self.subquery(*q),
            SetExpr::SetOp {
                op,
                quantifier,
                corresponding,
                left,
                right,
            } => {
                let l = self.set_expr(*left)?;
                let r = self.set_expr(*right)?;
                let word = match op {
                    ast::SetOp::Union => "UNION",
                    ast::SetOp::Except => "EXCEPT",
                    ast::SetOp::Intersect => "INTERSECT",
                };
                let op_span = self.set_operator_span(*left, *right, word);
                let kind = match op {
                    ast::SetOp::Union => SetKind::Union,
                    ast::SetOp::Except => SetKind::Except,
                    ast::SetOp::Intersect => SetKind::Intersect,
                };
                let all = matches!(quantifier, Some(ast::SetQuantifier::All));
                self.set_operation(
                    kind,
                    all,
                    corresponding.as_ref(),
                    None,
                    l,
                    r,
                    op_span,
                    span,
                    Code::Qry0002,
                )
            }
        }
    }

    /// Combines two relations by a set operation, checking their arity and types.
    #[allow(clippy::too_many_arguments)]
    pub fn set_operation(
        &mut self,
        kind: SetKind,
        all: bool,
        corresponding: Option<&ast::Corresponding>,
        outer: Option<String>,
        l: RelId,
        r: RelId,
        op_span: Span,
        span: Span,
        arity: Code,
    ) -> Result<RelId> {
        let word = match kind {
            SetKind::Union => "UNION",
            SetKind::Except => "EXCEPT",
            SetKind::Intersect => "INTERSECT",
        };
        let lc = self.columns(l).to_vec();
        let rc = self.columns(r).to_vec();
        let same = |a: &Column, n: &Ident| a.name.as_ref().is_some_and(|x| x.matches(n));
        // The output columns, each with its position in the left and the right input.
        let mut pairs: Vec<(Option<usize>, Option<usize>)> = Vec::new();
        let by_name = matches!(corresponding, Some(ast::Corresponding::ByName { .. }));
        match corresponding {
            None => {
                if lc.len() != rc.len() {
                    return Err(self.err(
                        arity,
                        op_span,
                        format!(
                            "the queries of {word} have {} and {} columns",
                            lc.len(),
                            rc.len()
                        ),
                    ));
                }
                pairs = (0..lc.len()).map(|i| (Some(i), Some(i))).collect();
            }
            Some(ast::Corresponding::ByName { on }) if on.is_empty() => {
                // DuckDB's UNION BY NAME: the left's columns, then the right's new ones.
                for (i, c) in lc.iter().enumerate() {
                    let j = c
                        .name
                        .as_ref()
                        .and_then(|n| rc.iter().position(|x| same(x, n)));
                    pairs.push((Some(i), j));
                }
                for (j, c) in rc.iter().enumerate() {
                    if !pairs.iter().any(|p| p.1 == Some(j)) {
                        pairs.push((None, Some(j)));
                    }
                    let _ = c;
                }
                if kind != SetKind::Union && pairs.iter().any(|p| p.0.is_none() || p.1.is_none()) {
                    return Err(self.err(
                        arity,
                        op_span,
                        format!("{word} BY NAME needs the same column names on both sides"),
                    ));
                }
            }
            Some(ast::Corresponding::ByName { on: names })
            | Some(ast::Corresponding::Corresponding { by: names, .. }) => {
                let names: Vec<Ident> = if names.is_empty() {
                    lc.iter()
                        .filter_map(|c| c.name.clone())
                        .filter(|n| rc.iter().any(|x| same(x, n)))
                        .collect()
                } else {
                    names.iter().map(ident).collect()
                };
                for n in &names {
                    let i = lc.iter().position(|x| same(x, n));
                    let j = rc.iter().position(|x| same(x, n));
                    if i.is_none() || j.is_none() {
                        return Err(self.err(
                            Code::Name0002,
                            op_span,
                            format!("both queries of {word} CORRESPONDING need a column {n}"),
                        ));
                    }
                    pairs.push((i, j));
                }
                if pairs.is_empty() {
                    return Err(self.err(
                        arity,
                        op_span,
                        format!("the queries of {word} have no column in common"),
                    ));
                }
            }
        }
        let mut cols = Vec::new();
        for &(i, j) in &pairs {
            let c = match (i.map(|i| &lc[i]), j.map(|j| &rc[j])) {
                (Some(a), Some(b)) => {
                    let ty = types::common(&a.ty, &b.ty).ok_or_else(|| {
                        self.err(
                            Code::Type0001,
                            op_span,
                            format!(
                                "column {} of {word} is {} on one side and {} on the other",
                                cols.len() + 1,
                                a.ty.name(),
                                b.ty.name()
                            ),
                        )
                    })?;
                    let collation = if ty == Type::Text {
                        let cs = [
                            a.collation.clone().unwrap_or(Coll::Default),
                            b.collation.clone().unwrap_or(Coll::Default),
                        ];
                        match crate::collation::combine(&cs) {
                            Ok(c) => Some(c),
                            Err(c) => {
                                return Err(self.err(
                                    Code::Coll0001,
                                    op_span,
                                    format!("the operands have different explicit collations, \"{}\" and \"{}\"", c.0, c.1),
                                ));
                            }
                        }
                    } else {
                        None
                    };
                    let mut model = a.model.clone();
                    if model != b.model {
                        model.labels.clear();
                    }
                    Column {
                        name: a.name.clone(),
                        qualifier: None,
                        ty,
                        nullable: a.nullable || b.nullable,
                        collation,
                        model,
                    }
                }
                (Some(a), None) | (None, Some(a)) => Column {
                    qualifier: None,
                    nullable: true,
                    ..a.clone()
                },
                (None, None) => unreachable!("one side has it"),
            };
            cols.push(c);
        }
        Ok(self.rel(
            RelOp::SetOp {
                kind,
                all,
                by_name,
                outer,
                pairs,
            },
            vec![l, r],
            vec![],
            cols,
            span,
        ))
    }

    fn values(&mut self, rows: &[ast::Id<ast::Expr>], span: Span) -> Result<RelId> {
        let rows: Vec<Vec<ast::Id<ast::Expr>>> = rows
            .iter()
            .map(|r| match &self.ast[*r] {
                ast::Expr::Parenthesized(l) | ast::Expr::Row(l) => l.clone(),
                _ => vec![*r],
            })
            .collect();
        self.values_rows(&rows, span)
    }

    /// `VALUES`: every row has the same number of values; each column's type is the rows' common type.
    pub fn values_rows(&mut self, rows: &[Vec<ast::Id<ast::Expr>>], span: Span) -> Result<RelId> {
        let n = rows.first().map_or(0, Vec::len);
        let mut bound: Vec<Vec<ExprId>> = Vec::new();
        for row in rows {
            if row.len() != n {
                let rs = self
                    .ast
                    .span(row[0])
                    .to(self.ast.span(*row.last().unwrap_or(&row[0])));
                return Err(self.err(
                    Code::Qry0002,
                    rs,
                    format!("VALUES rows have {n} and {} values", row.len()),
                ));
            }
            let mut b = Vec::new();
            for e in row {
                b.push(self.expr(*e, Cx::plain())?);
            }
            bound.push(b);
        }
        let mut cols = Vec::new();
        for c in 0..n {
            let es: Vec<ExprId> = bound.iter().map(|r| r[c]).collect();
            let (es, _) = self.unify(&es, span, true)?;
            for (r, e) in bound.iter_mut().zip(es) {
                r[c] = e;
            }
            let first = bound[0][c];
            let mut col = self.column_of(first, Some(Ident::new(format!("column{}", c + 1))));
            col.nullable = bound.iter().any(|r| self.tree.expr(r[c]).nullable);
            cols.push(col);
        }
        let exprs = bound.into_iter().flatten().collect();
        Ok(self.rel(
            RelOp::Values { rows: rows.len() },
            vec![],
            exprs,
            cols,
            span,
        ))
    }

    // -----------------------------------------------------------------------------------------------------------
    // SELECT

    /// A projection of every visible column of the current scope, keeping qualifiers (`FROM` alone).
    pub fn expose(&mut self, input: RelId, span: Span) -> RelId {
        let entries: Vec<Entry> = self
            .scope()
            .entries
            .iter()
            .filter(|e| !e.hidden)
            .cloned()
            .collect();
        let mut exprs = Vec::new();
        let mut cols = Vec::new();
        for e in &entries {
            exprs.push(self.entry_ref(e, span));
            let mut c = e.col.clone();
            c.name = e.name.clone();
            c.qualifier = e.qualifier.clone();
            cols.push(c);
        }
        self.rel(
            RelOp::Project { distinct: false },
            vec![input],
            exprs,
            cols,
            span,
        )
    }

    /// A column reference to an entry of the innermost scope.
    pub fn entry_ref(&mut self, e: &Entry, span: Span) -> ExprId {
        if let (Some(t), Some(n)) = (&e.table, &e.name) {
            self.need(
                ObjectRef::Table(t.name.to_string()),
                Action::Select,
                vec![n.text.clone()],
                span,
            );
        }
        self.tree.push_expr(crate::bound::Expr {
            kind: ExprKind::Column {
                levels: 0,
                rel: e.rel,
                index: e.index,
            },
            ty: Ty::Known(e.col.ty.clone()),
            nullable: e.col.nullable,
            collation: e.col.collation.clone(),
            model: e.col.model.clone(),
            span,
        })
    }

    /// The name a select item gets with no alias: a column's or field's name.
    pub fn derived_name(&self, e: ast::Id<ast::Expr>) -> Option<Ident> {
        match &self.ast[e] {
            ast::Expr::Name(n) => Some(ident(n)),
            ast::Expr::Member { field, .. } => Some(ident(field)),
            ast::Expr::Cast { expr, .. } => self.derived_name(*expr),
            ast::Expr::Parenthesized(l) if l.len() == 1 => self.derived_name(l[0]),
            _ => None,
        }
    }

    /// Binds a select list (or a pipe `SELECT`/`EXTEND` list) in the current scope: each item's expression and name.
    pub fn select_items(
        &mut self,
        items: &[ast::SelectItem],
        cx: Cx,
    ) -> Result<Vec<(ExprId, Option<Ident>)>> {
        let mut out = Vec::new();
        for it in items {
            match it {
                ast::SelectItem::Star(span) => {
                    let entries: Vec<Entry> = self
                        .scope()
                        .entries
                        .iter()
                        .filter(|e| !e.hidden && e.name.is_some())
                        .cloned()
                        .collect();
                    for e in &entries {
                        let x = self.entry_ref(e, *span);
                        out.push((x, e.name.clone()));
                    }
                }
                ast::SelectItem::Expr { expr, alias } => {
                    if let ast::Expr::MemberStar(base) = &self.ast[*expr] {
                        out.extend(self.member_star(*base, self.ast.span(*expr), cx)?);
                        continue;
                    }
                    let e = self.expr(*expr, cx)?;
                    // An untyped NULL is TEXT; an untyped parameter stays unknown (CQ-TYPE-0002).
                    if *self.ty(e) == Ty::Unknown
                        && !matches!(self.tree.expr(e).kind, ExprKind::Param(_))
                    {
                        self.set_type(e, &Type::Text);
                    }
                    let n = alias
                        .as_ref()
                        .map(ident)
                        .or_else(|| self.derived_name(*expr));
                    out.push((e, n));
                }
            }
        }
        Ok(out)
    }

    /// `q.*`: the columns of range variable `q`, or the fields of a row value.
    fn member_star(
        &mut self,
        base: ast::Id<ast::Expr>,
        span: Span,
        cx: Cx,
    ) -> Result<Vec<(ExprId, Option<Ident>)>> {
        if let ast::Expr::Name(q) = &self.ast[base] {
            let q = ident(q);
            let entries: Vec<Entry> = self
                .scope()
                .entries
                .iter()
                .filter(|e| e.qualifier.as_ref().is_some_and(|x| x.matches(&q)))
                .cloned()
                .collect();
            if !entries.is_empty() {
                let mut out = Vec::new();
                for e in &entries {
                    let x = self.entry_ref(e, span);
                    out.push((x, e.name.clone()));
                }
                return Ok(out);
            }
        }
        let b = self.expr(base, cx)?;
        match self.ty(b).clone() {
            Ty::Known(Type::Row(fields)) => {
                let mut out = Vec::new();
                for (n, t) in fields {
                    let e = self.op(
                        crate::bound::Op::Member(n.clone()),
                        vec![b],
                        Ty::Known(t),
                        span,
                    );
                    out.push((e, Some(Ident::new(n))));
                }
                Ok(out)
            }
            t => Err(self.err(
                Code::Type0001,
                span,
                format!("{} has no fields to expand", t.name()),
            )),
        }
    }

    /// The output columns of bound select items.
    pub fn item_columns(&self, items: &[(ExprId, Option<Ident>)]) -> Vec<Column> {
        items
            .iter()
            .map(|(e, n)| self.column_of(*e, n.clone()))
            .collect()
    }

    fn select(
        &mut self,
        sid: ast::Id<ast::SelectQuery>,
        order_by: &[ast::SortSpec],
    ) -> Result<RelId> {
        let span = self.ast.span(sid);
        let saved_aggs = std::mem::take(&mut self.aggregates);
        let defs = self.ast[sid]
            .windows
            .iter()
            .map(|w| (ident(&w.name), w.spec.clone()))
            .collect();
        let saved_windows = std::mem::replace(&mut self.windows, defs);
        let r = self.with_scope(Scope::default(), |b| b.select_body(sid, order_by, span));
        self.aggregates = saved_aggs;
        self.windows = saved_windows;
        r
    }

    fn select_body(
        &mut self,
        sid: ast::Id<ast::SelectQuery>,
        order_by: &[ast::SortSpec],
        span: Span,
    ) -> Result<RelId> {
        let ast = self.ast;
        let s = &ast[sid];
        let mut rel = if s.from.is_empty() {
            self.rel(RelOp::OneRow, vec![], vec![], vec![], span)
        } else {
            self.bind_from(&s.from)?
        };
        if let Some(w) = s.where_ {
            let c = self.boolean(w, Cx::plain())?;
            rel = self.filter(rel, c);
        }
        let mut keys: Vec<ExprId> = Vec::new();
        let mut sets: Vec<Vec<usize>> = vec![Vec::new()];
        if let Some(g) = &s.group_by {
            for el in &g.elements {
                let el_sets = self.grouping(el, &mut keys, false)?;
                let mut next = Vec::new();
                for a in &sets {
                    for b in &el_sets {
                        let mut s = a.clone();
                        for k in b {
                            if !s.contains(k) {
                                s.push(*k);
                            }
                        }
                        next.push(s);
                    }
                }
                sets = next;
            }
        }
        let items = self.select_items(&s.items, Cx::projection())?;
        let having = match s.having {
            Some(h) => Some(self.boolean(
                h,
                Cx {
                    aggregates: true,
                    ..Cx::plain()
                },
            )?),
            None => None,
        };
        // ORDER BY: an output position, an output name, or an expression over the FROM items.
        // Each key, and the select item it names (by position or name), if any.
        let mut sort: Vec<(Key, Option<usize>)> = Vec::new();
        for spec in order_by {
            let span = self.ast.span(spec.expr);
            let e = if let ast::Expr::Literal(l) = &self.ast[spec.expr]
                && l.kind == ast::LiteralKind::Exact
            {
                let n = items.len();
                match self.text(span).parse::<usize>() {
                    Ok(i) if (1..=n).contains(&i) => (items[i - 1].0, Some(i - 1)),
                    _ => {
                        return Err(self.err(
                            Code::Qry0005,
                            span,
                            format!(
                                "ORDER BY {} is out of range: the query has {n} columns",
                                self.text(span)
                            ),
                        ));
                    }
                }
            } else if let ast::Expr::Name(n) = &self.ast[spec.expr]
                && let Some(i) = items
                    .iter()
                    .position(|(_, x)| x.as_ref().is_some_and(|x| x.matches(&ident(n))))
            {
                (items[i].0, Some(i))
            } else {
                (self.expr(spec.expr, Cx::projection())?, None)
            };
            self.sortable_at(e.0, span)?;
            sort.push(((e.0, spec.ascending.unwrap_or(true), spec.nulls_first), e.1));
        }
        let distinct = matches!(s.quantifier, Some(ast::SetQuantifier::Distinct));
        let grouped = s.group_by.is_some() || !self.aggregates.is_empty() || having.is_some();
        let (mut items, mut sort, having) = (items, sort, having);
        if grouped {
            let aggs = std::mem::take(&mut self.aggregates);
            self.check_grouping(&keys, &aggs)?;
            let agg = self.aggregate(rel, &keys, &aggs, sets, span);
            for it in &mut items {
                it.0 = self.regroup(it.0, &keys, &aggs, agg, Code::Qry0001)?;
            }
            // A key that names a select item reads the item as regrouped (over the aggregate's output); any other
            // key is regrouped itself.
            for k in &mut sort {
                k.0.0 = match k.1 {
                    Some(i) => items[i].0,
                    None => self.regroup(k.0.0, &keys, &aggs, agg, Code::Qry0001)?,
                };
            }
            rel = agg;
            if let Some(h) = having {
                let h = self.regroup(h, &keys, &aggs, agg, Code::Qry0001)?;
                rel = self.filter(rel, h);
            }
        }
        // With DISTINCT, an ORDER BY that names select items sorts the distinct rows: DISTINCT keeps no order.
        if distinct && !sort.is_empty() && sort.iter().all(|k| k.1.is_some()) {
            let cols = self.item_columns(&items);
            let project = self.rel(
                RelOp::Project { distinct },
                vec![rel],
                items.into_iter().map(|i| i.0).collect(),
                cols,
                span,
            );
            let keys = sort
                .into_iter()
                .map(|((_, asc, nulls), i)| {
                    let e = self.output_ref(project, i.expect("checked above"), span);
                    (e, asc, nulls)
                })
                .collect();
            return Ok(self.sort(project, keys));
        }
        if !sort.is_empty() {
            rel = self.sort(rel, sort.into_iter().map(|k| k.0).collect());
        }
        let cols = self.item_columns(&items);
        Ok(self.rel(
            RelOp::Project { distinct },
            vec![rel],
            items.into_iter().map(|i| i.0).collect(),
            cols,
            span,
        ))
    }

    pub fn filter(&mut self, r: RelId, cond: ExprId) -> RelId {
        let cols = self.columns(r).to_vec();
        let span = self.tree.expr(cond).span;
        self.rel(RelOp::Filter, vec![r], vec![cond], cols, span)
    }

    /// The aggregation of `r`: its grouping keys, then its aggregates.
    pub fn aggregate(
        &mut self,
        r: RelId,
        keys: &[ExprId],
        aggs: &[ExprId],
        sets: Vec<Vec<usize>>,
        span: Span,
    ) -> RelId {
        let many = sets.len() > 1;
        let mut cols = Vec::new();
        for k in keys {
            // A key that is a plain column keeps its name, so the bound tree reads `customer_id`, not `?column?`.
            let named = match self.tree.expr(*k).kind {
                ExprKind::Column { rel, index, .. } => {
                    Some(self.tree.rel(rel).columns[index].clone())
                }
                _ => None,
            };
            let mut c = self.column_of(*k, named.as_ref().and_then(|n| n.name.clone()));
            c.qualifier = named.and_then(|n| n.qualifier);
            c.nullable |= many;
            cols.push(c);
        }
        for a in aggs {
            cols.push(self.column_of(*a, None));
        }
        let exprs = keys.iter().chain(aggs).copied().collect();
        self.rel(
            RelOp::Aggregate {
                keys: keys.len(),
                sets,
            },
            vec![r],
            exprs,
            cols,
            span,
        )
    }

    /// A grouping element's grouping sets, as positions in `keys` (adding new keys).
    fn grouping(
        &mut self,
        el: &GroupingElement,
        keys: &mut Vec<ExprId>,
        in_sets: bool,
    ) -> Result<Vec<Vec<usize>>> {
        let list = |b: &mut Self,
                    l: &[ast::Id<ast::Expr>],
                    keys: &mut Vec<ExprId>|
         -> Result<Vec<usize>> {
            let mut out = Vec::new();
            for e in l {
                out.push(b.key(*e, keys)?);
            }
            Ok(out)
        };
        Ok(match el {
            GroupingElement::Expr(e) => match &self.ast[*e] {
                ast::Expr::Parenthesized(l) if in_sets => vec![list(self, l, keys)?],
                ast::Expr::Row(l) if in_sets => vec![list(self, l, keys)?],
                _ => vec![vec![self.key(*e, keys)?]],
            },
            GroupingElement::Empty => vec![Vec::new()],
            GroupingElement::Rollup(l) => {
                let ks = list(self, l, keys)?;
                (0..=ks.len()).rev().map(|n| ks[..n].to_vec()).collect()
            }
            GroupingElement::Cube(l) => {
                let ks = list(self, l, keys)?;
                let n = ks.len();
                (0..(1u64 << n))
                    .rev()
                    .map(|m| {
                        (0..n)
                            .filter(|i| m & (1 << (n - 1 - i)) != 0)
                            .map(|i| ks[i])
                            .collect()
                    })
                    .collect()
            }
            GroupingElement::Sets(els) => {
                let mut out = Vec::new();
                for e in els {
                    out.extend(self.grouping(e, keys, true)?);
                }
                out
            }
        })
    }

    /// A grouping key's position, binding it once.
    fn key(&mut self, e: ast::Id<ast::Expr>, keys: &mut Vec<ExprId>) -> Result<usize> {
        let x = self.expr(e, Cx::plain())?;
        if *self.ty(x) == Ty::Unknown {
            self.set_type(x, &Type::Text);
        }
        self.collate(&[x], self.span_of(x), true)?;
        if let Some(i) = keys.iter().position(|k| self.same(*k, x)) {
            return Ok(i);
        }
        keys.push(x);
        Ok(keys.len() - 1)
    }

    /// Whether two bound expressions compute the same value (the grouping rule's structural equality).
    pub fn same(&self, a: ExprId, b: ExprId) -> bool {
        if a == b {
            return true;
        }
        let (x, y) = (self.tree.expr(a), self.tree.expr(b));
        if x.ty != y.ty {
            return false;
        }
        let all = |p: &[ExprId], q: &[ExprId]| {
            p.len() == q.len() && p.iter().zip(q).all(|(m, n)| self.same(*m, *n))
        };
        match (&x.kind, &y.kind) {
            (ExprKind::Literal(p), ExprKind::Literal(q)) => p == q,
            (ExprKind::Param(p), ExprKind::Param(q)) => p == q,
            (ExprKind::Column { .. }, ExprKind::Column { .. }) => x.kind == y.kind,
            (
                ExprKind::Op {
                    op: o1,
                    args: a1,
                    negated: n1,
                },
                ExprKind::Op {
                    op: o2,
                    args: a2,
                    negated: n2,
                },
            ) => o1 == o2 && n1 == n2 && all(a1, a2),
            (
                ExprKind::Call {
                    function: f1,
                    args: a1,
                    distinct: d1,
                    over: None,
                    filter: None,
                    ..
                },
                ExprKind::Call {
                    function: f2,
                    args: a2,
                    distinct: d2,
                    over: None,
                    filter: None,
                    ..
                },
            ) => std::ptr::eq(*f1, *f2) && d1 == d2 && all(a1, a2),
            (
                ExprKind::Cast {
                    expr: p,
                    implicit: i,
                },
                ExprKind::Cast {
                    expr: q,
                    implicit: j,
                },
            ) => i == j && self.same(*p, *q),
            (ExprKind::Collate(p), ExprKind::Collate(q)) => {
                x.collation == y.collation && self.same(*p, *q)
            }
            _ => false,
        }
    }

    /// Rewrites `e` over the aggregation `agg`: grouping keys and aggregates become its columns; any other column of
    /// this query level is `code` (`CQ-QRY-0001`, or `CQ-PIPE-0001` in a pipe's `AGGREGATE`).
    pub fn regroup(
        &mut self,
        e: ExprId,
        keys: &[ExprId],
        aggs: &[ExprId],
        agg: RelId,
        code: Code,
    ) -> Result<ExprId> {
        if let Some(i) = keys.iter().position(|k| self.same(*k, e)) {
            let span = self.span_of(e);
            return Ok(self.output_ref(agg, i, span));
        }
        if let Some(j) = aggs.iter().position(|a| *a == e) {
            let span = self.span_of(e);
            return Ok(self.output_ref(agg, keys.len() + j, span));
        }
        let x = self.tree.expr(e).clone();
        let mut y = x.clone();
        match &mut y.kind {
            ExprKind::Column { levels: 0, .. } => {
                let what = self.text(x.span);
                return Err(match code {
                    Code::Pipe0001 => self.err(
                        code,
                        x.span,
                        format!("AGGREGATE: {what} is neither aggregated nor grouped"),
                    ),
                    _ => self.err(
                        code,
                        x.span,
                        format!("{what} must be in GROUP BY or used in an aggregate function"),
                    ),
                });
            }
            ExprKind::Column { .. }
            | ExprKind::PatternColumn { .. }
            | ExprKind::Literal(_)
            | ExprKind::Param(_)
            | ExprKind::Current => return Ok(e),
            ExprKind::Op { args, .. } => {
                for a in args.iter_mut() {
                    *a = self.regroup(*a, keys, aggs, agg, code)?;
                }
            }
            ExprKind::Call {
                args,
                filter,
                order_by,
                within,
                over,
                ..
            } => {
                for a in args.iter_mut() {
                    *a = self.regroup(*a, keys, aggs, agg, code)?;
                }
                if let Some(f) = filter {
                    *f = self.regroup(*f, keys, aggs, agg, code)?;
                }
                for k in order_by.iter_mut() {
                    k.expr = self.regroup(k.expr, keys, aggs, agg, code)?;
                }
                if let Some(k) = within {
                    k.expr = self.regroup(k.expr, keys, aggs, agg, code)?;
                }
                if let Some(w) = over {
                    for p in w.partition_by.iter_mut() {
                        *p = self.regroup(*p, keys, aggs, agg, code)?;
                    }
                    for k in w.order_by.iter_mut() {
                        k.expr = self.regroup(k.expr, keys, aggs, agg, code)?;
                    }
                }
            }
            ExprKind::Cast { expr, .. } | ExprKind::Collate(expr) => {
                *expr = self.regroup(*expr, keys, aggs, agg, code)?;
            }
            ExprKind::Subquery { operand, .. } => {
                if let Some(o) = operand {
                    *o = self.regroup(*o, keys, aggs, agg, code)?;
                }
            }
        }
        if y == x {
            return Ok(e);
        }
        Ok(self.tree.push_expr(y))
    }

    // -----------------------------------------------------------------------------------------------------------
    // FROM

    /// Binds a FROM list into the current scope; the items are cross joined (later items see earlier ones, for
    /// `LATERAL`).
    pub fn bind_from(&mut self, items: &[ast::Id<TableRef>]) -> Result<RelId> {
        let mut rel: Option<RelId> = None;
        for it in items {
            let r = self.table_ref(*it)?;
            rel = Some(match rel {
                None => r,
                Some(l) => {
                    let lateral = matches!(self.ast[*it], TableRef::Derived { lateral: true, .. });
                    self.join_rels(l, r, JoinKind::Cross, lateral, None, self.ast.span(*it))
                }
            });
        }
        Ok(rel.expect("FROM has an item"))
    }

    pub fn join_rels(
        &mut self,
        l: RelId,
        r: RelId,
        kind: JoinKind,
        lateral: bool,
        on: Option<ExprId>,
        span: Span,
    ) -> RelId {
        let mut cols = self.columns(l).to_vec();
        let right_nullable = matches!(kind, JoinKind::Left | JoinKind::Full);
        let left_nullable = matches!(kind, JoinKind::Right | JoinKind::Full);
        for c in &mut cols {
            c.nullable |= left_nullable;
        }
        for c in self.columns(r) {
            let mut c = c.clone();
            c.nullable |= right_nullable;
            cols.push(c);
        }
        self.rel(
            RelOp::Join { kind, lateral },
            vec![l, r],
            on.into_iter().collect(),
            cols,
            span,
        )
    }

    /// A table or a common table expression by name, with the scope entries naming its columns.
    pub fn named_table(
        &mut self,
        n: &Name,
        span: Span,
        qualifier: Option<Ident>,
    ) -> Result<(RelId, Option<Arc<Table>>)> {
        if let Some(c) = self.cte(n) {
            let mut cols = self.columns(c).to_vec();
            let q = qualifier.unwrap_or_else(|| n.parts[0].clone());
            for col in &mut cols {
                col.qualifier = Some(q.clone());
            }
            return Ok((self.rel(RelOp::CteRef, vec![c], vec![], cols, span), None));
        }
        let t = self
            .catalog
            .table(n)
            .ok_or_else(|| self.err(Code::Name0001, span, format!("no table is named {n}")))?;
        let q = qualifier.unwrap_or_else(|| t.name.last().clone());
        let cols = t
            .columns
            .iter()
            .map(|c| Column {
                name: Some(c.name.clone()),
                qualifier: Some(q.clone()),
                ty: c.ty.clone(),
                nullable: c.nullable,
                collation: (c.ty == Type::Text).then(|| match &c.collation {
                    Some(k) => Coll::Implicit(k.clone()),
                    None => Coll::Default,
                }),
                model: Default::default(),
            })
            .collect();
        let r = self.rel(RelOp::Table(t.clone()), vec![], vec![], cols, span);
        Ok((r, Some(t)))
    }

    /// Adds `r`'s columns to the current scope, qualified and renamed by `alias`.
    pub fn add_entries(
        &mut self,
        r: RelId,
        alias: Option<&ast::Alias>,
        table: Option<&Arc<Table>>,
    ) -> Result<()> {
        let q = alias.map(|a| ident(&a.name));
        let mut es = self.entries(r, q.as_ref(), table);
        if let Some(a) = alias {
            let cols = self.renamed(r, &a.columns)?;
            for (e, c) in es.iter_mut().zip(cols) {
                e.name = c.name.clone();
                e.col.name = c.name;
            }
        }
        self.scope_mut().entries.extend(es);
        Ok(())
    }

    /// Binds one FROM item, adding its columns to the current scope.
    pub fn table_ref(&mut self, id: ast::Id<TableRef>) -> Result<RelId> {
        let ast = self.ast;
        let span = self.ast.span(id);
        match &ast[id] {
            TableRef::Named {
                name: n,
                alias,
                sample,
            } => {
                let (mut r, t) =
                    self.named_table(&name(n), n.span, alias.as_ref().map(|a| ident(&a.name)))?;
                if let Some(s) = sample {
                    r = self.sample(r, s)?;
                }
                self.add_entries(r, alias.as_ref(), t.as_ref())?;
                Ok(r)
            }
            TableRef::Derived { query, alias, .. } => {
                let r = self.subquery(*query)?;
                for c in &mut self.tree.rel_mut(r).columns {
                    c.qualifier = None;
                }
                self.add_entries(r, alias.as_ref(), None)?;
                Ok(r)
            }
            TableRef::Parenthesized { inner, alias } => {
                let start = self.scope().entries.len();
                let r = self.table_ref(*inner)?;
                if let Some(a) = alias {
                    let q = ident(&a.name);
                    let n = self.scope().entries.len() - start;
                    if a.columns.len() > n {
                        let span = a.columns[n].span.to(a.columns.last().expect("more").span);
                        return Err(self.err(
                            Code::Qry0007,
                            span,
                            format!(
                                "the column list names {} columns, and the join has {n}",
                                a.columns.len()
                            ),
                        ));
                    }
                    let entries = &mut self.scope_mut().entries[start..];
                    for (i, e) in entries.iter_mut().enumerate() {
                        e.qualifier = Some(q.clone());
                        if let Some(c) = a.columns.get(i) {
                            e.name = Some(ident(c));
                        }
                    }
                }
                Ok(r)
            }
            TableRef::Unnest {
                exprs,
                ordinality,
                alias,
            } => {
                let mut es = Vec::new();
                let mut cols = Vec::new();
                for e in exprs {
                    let x = self.expr(*e, Cx::plain())?;
                    let elem = match self.ty(x).clone() {
                        Ty::Known(Type::Array(t) | Type::Multiset(t)) => *t,
                        Ty::Known(Type::Document | Type::Json) => Type::Document,
                        t => {
                            return Err(self.err(
                                Code::Type0001,
                                self.span_of(x),
                                format!("UNNEST needs an array, found {}", t.name()),
                            ));
                        }
                    };
                    es.push(x);
                    cols.push(Self::column(Some(Ident::new("unnest")), elem, true));
                }
                if *ordinality {
                    cols.push(Self::column(
                        Some(Ident::new("ordinality")),
                        Type::Int64,
                        false,
                    ));
                }
                let r = self.rel(
                    RelOp::Unnest {
                        ordinality: *ordinality,
                        outer: false,
                    },
                    vec![],
                    es,
                    cols,
                    span,
                );
                self.add_entries(r, alias.as_ref(), None)?;
                Ok(r)
            }
            TableRef::JsonTable { table, alias } => {
                let r = self.json_table(*table, span)?;
                self.add_entries(r, alias.as_ref(), None)?;
                Ok(r)
            }
            TableRef::GraphTable { table, alias } => {
                let r = self.graph_table(*table, span)?;
                self.add_entries(r, alias.as_ref(), None)?;
                Ok(r)
            }
            TableRef::Join {
                left,
                kind,
                natural,
                right,
                spec,
                ..
            } => {
                let start = self.scope().entries.len();
                let l = self.table_ref(*left)?;
                let mid = self.scope().entries.len();
                let r = self.table_ref(*right)?;
                let kind = match kind {
                    ast::JoinKind::Inner => JoinKind::Inner,
                    ast::JoinKind::Left => JoinKind::Left,
                    ast::JoinKind::Right => JoinKind::Right,
                    ast::JoinKind::Full => JoinKind::Full,
                    ast::JoinKind::Cross => JoinKind::Cross,
                };
                let lateral = matches!(self.ast[*right], TableRef::Derived { lateral: true, .. });
                self.join_tail(
                    l,
                    r,
                    kind,
                    lateral,
                    *natural,
                    spec.as_ref(),
                    start,
                    mid,
                    span,
                )
            }
        }
    }

    /// The condition and output of a join: `ON`, `USING` or `NATURAL`.
    #[allow(clippy::too_many_arguments)]
    pub fn join_tail(
        &mut self,
        l: RelId,
        r: RelId,
        kind: JoinKind,
        lateral: bool,
        natural: bool,
        spec: Option<&ast::JoinSpec>,
        start: usize,
        mid: usize,
        span: Span,
    ) -> Result<RelId> {
        let mut on = None;
        let using: Vec<(Ident, Span)> = match spec {
            Some(ast::JoinSpec::On(e)) => {
                on = Some(self.boolean(*e, Cx::plain())?);
                Vec::new()
            }
            Some(ast::JoinSpec::Using { columns, .. }) => {
                columns.iter().map(|c| (ident(c), c.span)).collect()
            }
            None if natural => {
                let entries = &self.scope().entries;
                entries[start..mid]
                    .iter()
                    .filter_map(|e| e.name.clone())
                    .filter(|n| {
                        entries[mid..]
                            .iter()
                            .any(|x| x.name.as_ref().is_some_and(|y| y.matches(n)))
                    })
                    .map(|n| (n, span))
                    .collect()
            }
            None => Vec::new(),
        };
        let mut conds = Vec::new();
        for (n, nspan) in using {
            let find = |b: &Self, range: std::ops::Range<usize>| {
                range
                    .into_iter()
                    .filter(|i| {
                        !b.scope().entries[*i].hidden
                            && b.scope().entries[*i]
                                .name
                                .as_ref()
                                .is_some_and(|x| x.matches(&n))
                    })
                    .collect::<Vec<_>>()
            };
            let li = find(self, start..mid);
            let ri = find(self, mid..self.scope().entries.len());
            let (Some(&i), Some(&j)) = (li.first(), ri.first()) else {
                return Err(self.err(
                    Code::Name0002,
                    nspan,
                    format!("both sides of the join need a column {n}"),
                ));
            };
            if li.len() > 1 || ri.len() > 1 {
                return Err(self.err(
                    Code::Name0003,
                    nspan,
                    format!("{n} matches more than one column: qualify it"),
                ));
            }
            let (le, re) = (
                self.scope().entries[i].clone(),
                self.scope().entries[j].clone(),
            );
            let a = self.entry_ref(&le, nspan);
            let b = self.entry_ref(&re, nspan);
            let (es, _) = self.unify(&[a, b], nspan, true)?;
            self.collate(&es, nspan, true)?;
            conds.push(self.op(crate::bound::Op::Eq, es, Ty::Known(Type::Boolean), nspan));
            self.scope_mut().entries[j].hidden = true;
        }
        for c in conds {
            on = Some(match on {
                None => c,
                Some(p) => {
                    let s = self.span_of(p);
                    self.op(
                        crate::bound::Op::And,
                        vec![p, c],
                        Ty::Known(Type::Boolean),
                        s,
                    )
                }
            });
        }
        Ok(self.join_rels(l, r, kind, lateral, on, span))
    }

    pub fn sample(&mut self, r: RelId, s: &ast::TableSample) -> Result<RelId> {
        let size = self.expr(s.size, Cx::plain())?;
        match self.ty(size).clone() {
            Ty::Unknown => self.set_type(size, &Type::Float64),
            Ty::Known(t) if types::is_numeric(&t) => {}
            Ty::Known(t) => {
                return Err(self.err(
                    Code::Type0001,
                    self.span_of(size),
                    format!("TABLESAMPLE needs a number, found {}", t.name()),
                ));
            }
        }
        let mut exprs = vec![size];
        if let Some(rep) = s.repeatable {
            exprs.push(self.integer(rep, Cx::plain())?);
        }
        let cols = self.columns(r).to_vec();
        let span = self.tree.rel(r).span;
        Ok(self.rel(
            RelOp::Sample {
                method: s.method.value.to_ascii_uppercase(),
            },
            vec![r],
            exprs,
            cols,
            span,
        ))
    }

    fn json_table(&mut self, t: ast::Id<ast::JsonTable>, span: Span) -> Result<RelId> {
        let ast = self.ast;
        let jt = &ast[t];
        let ctx = self.expr(jt.context.expr, Cx::plain())?;
        match self.ty(ctx).clone() {
            Ty::Known(Type::Json | Type::Document | Type::Text) => {}
            Ty::Unknown => self.set_type(ctx, &Type::Text),
            Ty::Known(t) => {
                return Err(self.err(
                    Code::Type0001,
                    self.span_of(ctx),
                    format!(
                        "JSON_TABLE needs JSON, a DOCUMENT or text, found {}",
                        t.name()
                    ),
                ));
            }
        }
        let mut exprs = vec![ctx];
        let mut passing = Vec::new();
        for (e, n) in &jt.passing {
            let x = self.expr(*e, Cx::plain())?;
            if *self.ty(x) == Ty::Unknown {
                self.set_type(x, &Type::Text);
            }
            exprs.push(x);
            passing.push((n.value.to_string(), x));
        }
        let path = self.json_table_path(&jt.path, span)?;
        exprs.push(path);
        let mut cols = Vec::new();
        let columns = self.json_table_columns(&jt.columns, &mut cols, &mut exprs, span)?;
        let detail = JsonTableDetail {
            context: ctx,
            format_json: jt.context.format_json,
            path,
            passing,
            columns,
            error_on_error: jt.on_error.as_ref().map(|k| k.text() == "ERROR"),
        };
        Ok(self.rel(
            RelOp::JsonTable(Box::new(detail)),
            vec![],
            exprs,
            cols,
            span,
        ))
    }

    fn json_table_columns(
        &mut self,
        cs: &[ast::JsonTableColumn],
        out: &mut Vec<Column>,
        exprs: &mut Vec<ExprId>,
        span: Span,
    ) -> Result<Vec<JsonTableColumn>> {
        let mut detail = Vec::new();
        for c in cs {
            detail.push(match c {
                ast::JsonTableColumn::Ordinality(n) => {
                    out.push(Self::column(Some(ident(n)), Type::Int64, false));
                    JsonTableColumn::Ordinality
                }
                ast::JsonTableColumn::Regular {
                    name: n,
                    ty,
                    format_json,
                    exists,
                    path,
                    wrapper,
                    quotes,
                    behaviors,
                } => {
                    let t = self.ast_type(*ty)?;
                    let t = if *exists
                        && t != Type::Boolean
                        && !types::is_numeric(&t)
                        && t != Type::Text
                    {
                        Type::Boolean
                    } else {
                        t
                    };
                    let path = match path {
                        Some(p) => {
                            let e = self.json_table_path(p, span)?;
                            exprs.push(e);
                            Some(e)
                        }
                        None => None,
                    };
                    let mut d = JsonDetail::default();
                    exprs.extend(self.behaviors(behaviors, &t, Cx::plain(), &mut d)?);
                    out.push(Self::column(Some(ident(n)), t, true));
                    JsonTableColumn::Regular {
                        path,
                        exists: *exists,
                        format_json: *format_json,
                        wrapper: wrapper.as_ref().map(super::expr::wrapper_word),
                        keep_quotes: quotes.as_ref().map(|q| q.keep),
                        on_empty: d.on_empty,
                        on_error: d.on_error,
                    }
                }
                ast::JsonTableColumn::Nested { path, columns, .. } => {
                    let p = self.json_table_path(path, span)?;
                    exprs.push(p);
                    let columns = self.json_table_columns(columns, out, exprs, span)?;
                    JsonTableColumn::Nested { path: p, columns }
                }
            });
        }
        Ok(detail)
    }
}
