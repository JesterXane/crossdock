//! Queries: the leading `WITH`, the sources (`FROM`, `VALUES`, `MATCH`), set operations, `FROM` items and joins,
//! grouping and `ORDER BY`.

use std::sync::Arc;

use crossdb_catalog::{Ident, Name, Table};
use crossdb_crossql::ast::{self, GroupingElement, TableRef};
use crossdb_crossql::span::Span;
use crossdb_types::ty::Type;

use super::{Binder, Cte, Cx, Entry, Result, Scope, ident, name};
use crate::bound::{Column, ExprId, ExprKind, JoinKind, RelId, RelOp, SetKind};
use crate::collation::Coll;
use crate::error::Code;
use crate::types::{self, Ty};

/// A bound `ORDER BY` key before its relation exists: the expression and its direction.
type Key = (ExprId, bool, Option<bool>);

impl Binder<'_> {
    /// Binds a query: its leading `WITH`, its source and its pipe steps (decision 25e). `top`: the statement's own
    /// query.
    pub fn query(&mut self, q: ast::Id<ast::Query>, top: bool) -> Result<RelId> {
        let ast = self.ast;
        let qq = &ast[q];
        if !qq.with.is_empty() {
            self.with(&qq.with)?;
        }
        let current = self.current.take();
        let r = self.query_rest(qq, q, top);
        self.current = current;
        if !qq.with.is_empty() {
            self.ctes.pop();
        }
        r
    }

    fn query_rest(&mut self, qq: &ast::Query, q: ast::Id<ast::Query>, top: bool) -> Result<RelId> {
        let span = self.ast.span(q);
        if top
            && self.depth == 0
            && let ast::QuerySource::From(t) = &qq.source
            && let TableRef::Named { name: n, .. } = &self.ast[*t]
            && self.cte(&name(n)).is_none()
        {
            self.source = self.catalog.table(&name(n));
        }
        let r = match &qq.source {
            ast::QuerySource::From(t) => self.with_scope(Scope::default(), |b| {
                let r = b.table_ref(*t)?;
                Ok(b.expose(r, span))
            })?,
            ast::QuerySource::Values(rows) => {
                let hint = self.insert_hint(qq);
                // The head is the VALUES text: from the query's start (or, after WITH, its first row) to its
                // last row, not the steps after it.
                let head = match (rows.first(), rows.last()) {
                    (Some(_), Some(l)) if qq.with.is_empty() => Span::new(span.start, l.span.end),
                    (Some(f), Some(l)) => f.span.to(l.span),
                    _ => span,
                };
                let r = self.values_rows(rows, hint.as_deref(), hint.is_some(), head)?;
                if top && self.depth == 0 {
                    self.values_row = rows.first().map(|row| (r, row.span));
                }
                r
            }
            ast::QuerySource::Match(m) => self.match_start(m)?,
        };
        if qq.pipes.is_empty() {
            Ok(r)
        } else {
            self.pipes(r, &qq.pipes, top)
        }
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

    pub fn limit(
        &mut self,
        r: RelId,
        limit: Option<ast::Id<ast::Expr>>,
        offset: Option<ast::Id<ast::Expr>>,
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
                with_ties: false,
            },
            vec![r],
            exprs,
            cols,
            span,
        ))
    }

    // -----------------------------------------------------------------------------------------------------------
    // WITH

    /// A leading `WITH` or a `|> WITH` step: each table is visible to the ones after it (decision 25l).
    pub fn with(&mut self, tables: &[ast::CommonTable]) -> Result<()> {
        self.ctes.push(Vec::new());
        for t in tables {
            let rel = self.common_table(t)?;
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

    fn common_table(&mut self, t: &ast::CommonTable) -> Result<RelId> {
        let name = ident(&t.name);
        let qspan = self.ast.span(t.query);
        let r = self.subquery(t.query)?;
        let cols = self.renamed(r, &t.columns)?;
        Ok(self.rel(
            RelOp::Cte {
                name,
                recursive: false,
                search: None,
                cycle: None,
            },
            vec![r],
            vec![],
            cols,
            qspan,
        ))
    }

    // -----------------------------------------------------------------------------------------------------------
    // Set operations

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

    /// Combines two relations by a set operation, checking their arity and types.
    #[allow(clippy::too_many_arguments)]
    pub fn set_operation(
        &mut self,
        kind: SetKind,
        all: bool,
        by_name: Option<&[ast::Ident]>,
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
        match by_name {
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
            Some([]) => {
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
            Some(names) => {
                let names: Vec<Ident> = names.iter().map(ident).collect();
                for n in &names {
                    let i = lc.iter().position(|x| same(x, n));
                    let j = rc.iter().position(|x| same(x, n));
                    if i.is_none() || j.is_none() {
                        return Err(self.err(
                            Code::Name0002,
                            op_span,
                            format!("both queries of {word} BY NAME ON need a column {n}"),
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
                by_name: by_name.is_some(),
                outer,
                pairs,
            },
            vec![l, r],
            vec![],
            cols,
            span,
        ))
    }

    /// `VALUES`: every row has the same number of values and the same names; each column is named by its rows'
    /// `AS name`, else `columnN` (decision 25as), and typed by the rows' common type.
    /// The target column types when a `VALUES` source feeds an `INSERT` step directly (decision 25bp): each bare
    /// `NULL` and `DEFAULT` takes its target column's type, as ISO SQL's `INSERT ... VALUES` does. `None` when the
    /// first step is not an `INSERT` or names an unknown table or column; the `INSERT` step reports those.
    fn insert_hint(&self, qq: &ast::Query) -> Option<Vec<Type>> {
        let first = qq.pipes.first()?;
        let (table, columns) = match &self.ast[*first] {
            ast::PipeStep::Change(ast::ChangeStep::Insert { table, columns }) => {
                (table, &columns[..])
            }
            ast::PipeStep::Change(ast::ChangeStep::Upsert { table, .. }) => (table, &[][..]),
            _ => return None,
        };
        let t = self.catalog.table(&name(table))?;
        if columns.is_empty() {
            return Some(t.columns.iter().map(|c| c.ty.clone()).collect());
        }
        columns
            .iter()
            .map(|c| t.column(&ident(c)).map(|i| t.columns[i].ty.clone()))
            .collect()
    }

    /// `VALUES (row), ...`. `hint`: the types a bare `NULL` or `DEFAULT` takes, column by column (decision 25bp);
    /// `defaults`: the next step is `INSERT` or `UPSERT`, so a cell may be `DEFAULT` (decision 25cz).
    pub fn values_rows(
        &mut self,
        rows: &[ast::ValuesRow],
        hint: Option<&[Type]>,
        defaults: bool,
        span: Span,
    ) -> Result<RelId> {
        let first = rows.first().map_or(&[][..], |r| &r.items[..]);
        let n = first.len();
        let names: Vec<Option<Ident>> = first.iter().map(|(_, a)| a.as_ref().map(ident)).collect();
        let mut bound: Vec<Vec<ExprId>> = Vec::new();
        for row in rows {
            if row.items.len() != n {
                return Err(self.err(
                    Code::Qry0010,
                    row.span,
                    format!("VALUES rows have {n} and {} values", row.items.len()),
                ));
            }
            for ((_, a), want) in row.items.iter().zip(&names) {
                let got = a.as_ref().map(ident);
                // Names come from the first row (decision 25bt): a later row may leave a column unnamed, or
                // repeat the first row's name.
                let same = match (&got, want) {
                    (None, _) => true,
                    (Some(x), Some(y)) => x.matches(y),
                    (Some(_), None) => false,
                };
                if !same {
                    let shown = |x: &Option<Ident>| {
                        x.as_ref()
                            .map_or("no name".to_owned(), |i| format!("the name {i}"))
                    };
                    return Err(self.err(
                        Code::Qry0010,
                        row.span,
                        format!(
                            "a VALUES row names its columns as the first row does: this row gives {} where the first gives {}",
                            shown(&got),
                            shown(want)
                        ),
                    ));
                }
            }
            let mut b = Vec::new();
            for (k, (e, _)) in row.items.iter().enumerate() {
                let x = self.cell(*e, defaults)?;
                let x = match hint.and_then(|h| h.get(k)) {
                    Some(t) if *self.ty(x) == Ty::Unknown => self.coerce(x, t)?,
                    _ => x,
                };
                b.push(x);
            }
            bound.push(b);
        }
        let mut cols = Vec::new();
        for c in 0..n {
            let es: Vec<ExprId> = bound.iter().map(|r| r[c]).collect();
            // A column of untyped parameters (and NULLs) has no type to give them: CQ-TYPE-0002, not TEXT.
            if es.iter().all(|e| *self.ty(*e) == Ty::Unknown)
                && let Some(p) = es.iter().find_map(|e| match self.tree.expr(*e).kind {
                    crate::bound::ExprKind::Param(p) => Some(p),
                    _ => None,
                })
            {
                return Err(self.err(
                    Code::Type0002,
                    self.params[p].span,
                    format!(
                        "the type of parameter {} can't be inferred: give it a CAST",
                        self.params[p].name
                    ),
                ));
            }
            let (es, _) = self.unify(&es, span, true)?;
            for (r, e) in bound.iter_mut().zip(es) {
                r[c] = e;
            }
            let first = bound[0][c];
            let name = names[c]
                .clone()
                .unwrap_or_else(|| Ident::new(format!("column{}", c + 1)));
            let mut col = self.column_of(first, Some(name));
            col.nullable = bound.iter().any(|r| self.tree.expr(r[c]).nullable);
            cols.push(col);
        }
        let exprs = bound.into_iter().flatten().collect();
        Ok(self.rel(
            RelOp::Values {
                rows: rows.len(),
                spans: rows.iter().map(|r| r.span).collect(),
            },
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

    /// An `ORDER BY n`: the position of `r`'s column, or `CQ-QRY-0005` when out of range (decision 25bu). `None`
    /// when the key isn't an integer literal.
    pub fn position(&self, e: ast::Id<ast::Expr>, r: RelId) -> Result<Option<usize>> {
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
                        "ORDER BY {} is out of range: the step's input has {n} columns",
                        self.text(span)
                    ),
                )),
            };
        }
        Ok(None)
    }

    /// A column reference to an entry of the innermost scope.
    pub fn entry_ref(&mut self, e: &Entry, span: Span) -> ExprId {
        // `SELECT` on what the statement reads is recorded after binding (`reads.rs`, decision 25ca).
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
    pub fn grouping(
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
            GroupingElement::Item(it) => match &self.ast[it.expr] {
                ast::Expr::Parenthesized(l) if in_sets => vec![list(self, l, keys)?],
                ast::Expr::Row(l) if in_sets => vec![list(self, l, keys)?],
                _ => vec![vec![self.key(it.expr, keys)?]],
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
    pub fn key(&mut self, e: ast::Id<ast::Expr>, keys: &mut Vec<ExprId>) -> Result<usize> {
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
            | ExprKind::Local { .. }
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
            TableRef::Named { name: n, alias } => {
                let (r, t) =
                    self.named_table(&name(n), n.span, alias.as_ref().map(|a| ident(&a.name)))?;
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
            TableRef::GraphTable { table, alias } => {
                let r = self.graph_table(*table, span)?;
                self.add_entries(r, alias.as_ref(), None)?;
                Ok(r)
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

    /// `|> TABLESAMPLE ...` over `r`; `span` is the step's.
    pub fn sample(&mut self, r: RelId, s: &ast::TableSample, span: Span) -> Result<RelId> {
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
}
