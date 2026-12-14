//! Expressions: names, operators, functions, casts, documents and their types and collations.

use std::sync::Arc;

use crossdb_catalog::{Ident, PropertyGraph};
use crossdb_crossql::ast::{self, BinaryOp, CallArgs, IsTest, LiteralKind, UnaryOp};
use crossdb_crossql::keywords::Kw;
use crossdb_crossql::span::Span;
use crossdb_types::ty::Type;

use super::{Binder, Cx, Result, ident};
use crate::bound::{
    Action, DocPath, DocStep, Expr, ExprId, ExprKind, Frame, FrameBound, FrameExclude, FrameUnits,
    JsonDetail, JsonOn, Model, ObjectRef, Op, SortKey, SubqueryKind, Window,
};
use crate::collation::{self, Coll};
use crate::error::Code;
use crate::functions::{self, Kind as FnKind};
use crate::types::{self, Arith, Ty, family};

/// How a bare or qualified name resolved.
pub(crate) enum Found {
    Expr(ExprId),
    None,
}

impl Binder<'_> {
    pub fn mk(&mut self, kind: ExprKind, ty: Ty, nullable: bool, span: Span) -> ExprId {
        let collation = match &ty {
            Ty::Known(Type::Text) | Ty::Unknown => Some(Coll::Default),
            _ => None,
        };
        self.tree.push_expr(Expr {
            kind,
            ty,
            nullable,
            collation,
            model: Model::default(),
            span,
        })
    }

    pub fn op(&mut self, op: Op, args: Vec<ExprId>, ty: Ty, span: Span) -> ExprId {
        let nullable = args.iter().any(|a| self.tree.expr(*a).nullable);
        self.mk(
            ExprKind::Op {
                op,
                args,
                negated: false,
            },
            ty,
            nullable,
            span,
        )
    }

    pub fn ty(&self, e: ExprId) -> &Ty {
        &self.tree.expr(e).ty
    }

    pub fn span_of(&self, e: ExprId) -> Span {
        self.tree.expr(e).span
    }

    fn type_error(&self, span: Span, msg: String) -> crate::error::BindError {
        self.err(Code::Type0001, span, msg)
    }

    /// Gives an unknown expression the type `to`, or converts a known one to it. A parameter takes the type.
    pub fn coerce(&mut self, e: ExprId, to: &Type) -> Result<ExprId> {
        match self.ty(e).clone() {
            Ty::Unknown => {
                self.set_type(e, to);
                Ok(e)
            }
            Ty::Known(t) if t == *to => Ok(e),
            Ty::Known(t) => {
                if types::assignable(&t, to) || types::common(&t, to).as_ref() == Some(to) {
                    Ok(self.cast(e, to, true))
                } else {
                    Err(self.type_error(
                        self.span_of(e),
                        format!("expected {}, found {}", to.name(), t.name()),
                    ))
                }
            }
        }
    }

    /// Sets an unknown expression's type, and its parameter's.
    pub fn set_type(&mut self, e: ExprId, to: &Type) {
        let x = self.tree.expr_mut(e);
        x.ty = Ty::Known(to.clone());
        if *to != Type::Text {
            x.collation = None;
        }
        if let ExprKind::Param(p) = x.kind
            && self.params[p].ty == Ty::Unknown
        {
            self.params[p].ty = Ty::Known(to.clone());
        }
        // A row or list of unknowns: nothing more to do; their elements stay unknown and resolve as text.
    }

    pub fn cast(&mut self, e: ExprId, to: &Type, implicit: bool) -> ExprId {
        let (nullable, span, coll) = {
            let x = self.tree.expr(e);
            (x.nullable, x.span, x.collation.clone())
        };
        let id = self.mk(
            ExprKind::Cast { expr: e, implicit },
            Ty::Known(to.clone()),
            nullable,
            span,
        );
        if *to == Type::Text && implicit {
            self.tree.expr_mut(id).collation = coll.or(Some(Coll::Default));
        }
        id
    }

    /// The common type of `es`, converting each to it. All unknown stays unknown unless `text` (then `TEXT`).
    pub fn unify(&mut self, es: &[ExprId], span: Span, text: bool) -> Result<(Vec<ExprId>, Ty)> {
        let mut t = Ty::Unknown;
        for e in es {
            let u = self.ty(*e).clone();
            t = types::common_ty(&t, &u).ok_or_else(|| {
                self.type_error(
                    span,
                    format!("{} and {} don't have a common type", t.name(), u.name()),
                )
            })?;
        }
        if t == Ty::Unknown && text {
            t = Ty::Known(Type::Text);
        }
        let mut out = Vec::with_capacity(es.len());
        for e in es {
            out.push(match &t {
                Ty::Known(k) => self.coerce(*e, k)?,
                Ty::Unknown => *e,
            });
        }
        Ok((out, t))
    }

    /// The combined collation of text operands (user decision 9). `needed`: an indeterminate result is an error.
    pub fn collate(&self, es: &[ExprId], span: Span, needed: bool) -> Result<Option<Coll>> {
        let cs: Vec<Coll> = es
            .iter()
            .filter_map(|e| {
                let x = self.tree.expr(*e);
                match x.ty {
                    Ty::Known(Type::Text) | Ty::Unknown => {
                        Some(x.collation.clone().unwrap_or(Coll::Default))
                    }
                    _ => None,
                }
            })
            .collect();
        if cs.is_empty() {
            return Ok(None);
        }
        match collation::combine(&cs) {
            Err(c) => Err(self.err(
                Code::Coll0001,
                span,
                format!(
                    "the operands have different explicit collations, \"{}\" and \"{}\"",
                    c.0, c.1
                ),
            )),
            Ok(Coll::Indeterminate) if needed => Err(self.err(
                Code::Coll0002,
                span,
                "the operands have different implicit collations: add COLLATE to choose one",
            )),
            Ok(c) => Ok(Some(c)),
        }
    }

    /// Binds a condition: a `BOOLEAN` (or unknown, which becomes one).
    pub fn boolean(&mut self, id: ast::Id<ast::Expr>, cx: Cx) -> Result<ExprId> {
        let e = self.expr(id, cx)?;
        self.require(e, &Type::Boolean)
    }

    /// `e` must already be of type `t` (or unknown, which becomes `t`).
    pub fn require(&mut self, e: ExprId, t: &Type) -> Result<ExprId> {
        match self.ty(e).clone() {
            Ty::Unknown => {
                self.set_type(e, t);
                Ok(e)
            }
            Ty::Known(k) if k == *t => Ok(e),
            Ty::Known(k) => Err(self.type_error(
                self.span_of(e),
                format!("expected {}, found {}", t.name(), k.name()),
            )),
        }
    }

    /// An integer argument (`LIMIT`, `OFFSET`, an index): unknown becomes `INT64`.
    pub fn integer(&mut self, id: ast::Id<ast::Expr>, cx: Cx) -> Result<ExprId> {
        let e = self.expr(id, cx)?;
        match self.ty(e).clone() {
            Ty::Unknown => {
                self.set_type(e, &Type::Int64);
                Ok(e)
            }
            Ty::Known(t) if types::integer(&t).is_some() => Ok(e),
            Ty::Known(t) => Err(self.type_error(
                self.span_of(e),
                format!("expected an integer, found {}", t.name()),
            )),
        }
    }

    /// A column reference to `entry` of scope `level` (0 the innermost).
    fn column_ref(&mut self, scope: usize, k: usize, span: Span) -> ExprId {
        let levels = (self.scopes.len() - 1 - scope) as u32;
        let e = self.scopes[scope].entries[k].clone();
        if let (Some(t), Some(n)) = (&e.table, &e.name) {
            self.need(
                ObjectRef::Table(t.name.to_string()),
                Action::Select,
                vec![n.text.clone()],
                span,
            );
        }
        let kind = match &e.pattern_var {
            _ if e.local => ExprKind::Local {
                rel: e.rel,
                index: e.index,
            },
            Some(var) => ExprKind::PatternColumn {
                var: var.clone(),
                rel: e.rel,
                index: e.index,
            },
            None => ExprKind::Column {
                levels,
                rel: e.rel,
                index: e.index,
            },
        };
        self.tree.push_expr(Expr {
            kind,
            ty: Ty::Known(e.col.ty.clone()),
            nullable: e.col.nullable,
            collation: e.col.collation.clone(),
            model: e.col.model.clone(),
            span,
        })
    }

    /// Finds `[qualifier.]name` in the scopes, innermost first. Two matches in one scope are `CQ-NAME-0003`.
    pub fn lookup(&mut self, qualifier: Option<&Ident>, n: &Ident, span: Span) -> Result<Found> {
        for s in (0..self.scopes.len()).rev() {
            let hits: Vec<usize> = self.scopes[s]
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    (!e.hidden || qualifier.is_some())
                        && e.name.as_ref().is_some_and(|x| x.matches(n))
                        && match qualifier {
                            None => true,
                            Some(q) => e.qualifier.as_ref().is_some_and(|x| x.matches(q)),
                        }
                })
                .map(|(i, _)| i)
                .collect();
            match hits[..] {
                [] => continue,
                [k] => return Ok(Found::Expr(self.column_ref(s, k, span))),
                _ => {
                    return Err(self.err(
                        Code::Name0003,
                        span,
                        format!("{} matches more than one column: qualify it", n),
                    ));
                }
            }
        }
        Ok(Found::None)
    }

    /// The scope entry a graph variable name resolves to: `(scope, index)`.
    fn variable(&self, n: &Ident) -> Option<(usize, usize)> {
        for s in (0..self.scopes.len()).rev() {
            if let Some(k) = self.scopes[s]
                .entries
                .iter()
                .position(|e| e.elems.is_some() && e.name.as_ref().is_some_and(|x| x.matches(n)))
            {
                return Some((s, k));
            }
        }
        None
    }

    fn unknown_column(&self, n: &Ident, span: Span) -> crate::error::BindError {
        if self.scope().pipe {
            self.err(
                Code::Pipe0002,
                span,
                format!("the step's input has no column {n}"),
            )
        } else {
            self.err(Code::Name0002, span, format!("no column is named {n}"))
        }
    }

    /// The property `field` of graph elements from `tables` of `g` (edges when `edge`).
    fn property(
        &mut self,
        base: ExprId,
        g: &Arc<PropertyGraph>,
        tables: &[usize],
        edge: bool,
        field: &ast::Ident,
    ) -> Result<ExprId> {
        let f = ident(field);
        let list = if edge { &g.edges } else { &g.vertices };
        let mut ty: Option<Type> = None;
        for &i in tables {
            if let Some(p) = list[i].property(&f) {
                ty = Some(match ty {
                    None => p.ty.clone(),
                    Some(t) => types::common(&t, &p.ty).ok_or_else(|| {
                        self.type_error(
                            field.span,
                            format!("the property {f} has different types in the graph's tables"),
                        )
                    })?,
                });
                self.need(
                    ObjectRef::Table(list[i].table.to_string()),
                    Action::Select,
                    vec![f.text.clone()],
                    field.span,
                );
            }
        }
        let Some(t) = ty else {
            return Err(self.err(
                Code::Name0002,
                field.span,
                format!("no property is named {f}"),
            ));
        };
        let span = self.span_of(base).to(field.span);
        let e = self.op(Op::Member(f.text), vec![base], Ty::Known(t), span);
        self.tree.expr_mut(e).nullable = true;
        Ok(e)
    }

    /// The element tables a graph-typed expression may come from, by its model's labels.
    fn tables_of(&self, e: ExprId) -> Option<(Arc<PropertyGraph>, Vec<usize>, bool)> {
        let x = self.tree.expr(e);
        let edge = match x.ty {
            Ty::Known(Type::Node) => false,
            Ty::Known(Type::Edge) => true,
            _ => return None,
        };
        let g = self
            .catalog
            .graph(&crossdb_catalog::Name::new(vec![Ident::new(
                x.model.graph.clone()?,
            )]))?;
        let list = if edge { &g.edges } else { &g.vertices };
        let tables = (0..list.len())
            .filter(|&i| {
                x.model
                    .labels
                    .iter()
                    .all(|l| list[i].has_label(&Ident::new(l.clone())))
            })
            .collect();
        Some((g, tables, edge))
    }

    /// `base.field`: a qualified column, a graph element's property, a row's field or a document member.
    fn member(
        &mut self,
        base: ast::Id<ast::Expr>,
        field: &ast::Ident,
        span: Span,
        cx: Cx,
    ) -> Result<ExprId> {
        if let ast::Expr::Name(q) = &self.ast[base] {
            let q = ident(q);
            if !cx.navigate || true {
                if let Some((s, k)) = self.variable(&q) {
                    let e = self.column_ref(s, k, self.ast.span(base));
                    let (g, tables) = self.scopes[s].entries[k].elems.clone().expect("a variable");
                    let edge = self.scopes[s].entries[k].col.ty == Type::Edge;
                    if matches!(self.scopes[s].entries[k].col.ty, Type::Node | Type::Edge) {
                        return self.property(e, &g, &tables, edge, field);
                    }
                }
                if let Found::Expr(e) = self.lookup(Some(&q), &ident(field), span)? {
                    return Ok(e);
                }
            }
        }
        let b = self.expr(base, cx)?;
        if let Some((g, tables, edge)) = self.tables_of(b) {
            return self.property(b, &g, &tables, edge, field);
        }
        let f = ident(field);
        let ty = match self.ty(b).clone() {
            Ty::Known(Type::Row(fields)) => match fields
                .iter()
                .find(|(n, _)| Ident::new(n.clone()).matches(&f))
            {
                Some((_, t)) => Ty::Known(t.clone()),
                None => {
                    return Err(self.err(
                        Code::Name0002,
                        field.span,
                        format!("the row has no field {f}"),
                    ));
                }
            },
            Ty::Known(Type::Record | Type::Any) => Ty::Known(Type::Any),
            Ty::Known(Type::Document | Type::Json) => Ty::Known(Type::Document),
            Ty::Unknown if cx.navigate => Ty::Unknown,
            _ => {
                if let ast::Expr::Name(q) = &self.ast[base] {
                    return Err(self.unknown_qualified(q, field, span));
                }
                return Err(self.type_error(span, format!("{} has no fields", self.ty(b).name())));
            }
        };
        let e = self.op(Op::Member(f.text), vec![b], ty, span);
        self.tree.expr_mut(e).nullable = true;
        Ok(e)
    }

    fn unknown_qualified(
        &self,
        q: &ast::Ident,
        field: &ast::Ident,
        span: Span,
    ) -> crate::error::BindError {
        let qi = ident(q);
        let known = self.scopes.iter().any(|s| {
            s.entries
                .iter()
                .any(|e| e.qualifier.as_ref().is_some_and(|x| x.matches(&qi)))
        });
        if known {
            self.unknown_column(&ident(field), field.span)
        } else {
            self.unknown_column(&qi, span)
        }
    }

    /// A literal's source text, from its first token to its last.
    fn literal_text(&self, l: &ast::Literal) -> String {
        match (l.parts.first(), l.parts.last()) {
            (Some(a), Some(b)) => self.src[a.start as usize..b.end as usize].to_owned(),
            _ => String::new(),
        }
    }

    /// An interval qualifier as written: `DAY(2) TO SECOND(3)`.
    fn qualifier_text(&self, q: &ast::IntervalQualifier) -> String {
        let mut s = q.start.text().to_owned();
        if let Some(p) = q.start_precision {
            s.push_str(&format!("({})", self.text(p)));
        }
        if let Some(e) = &q.end {
            s.push_str(" TO ");
            s.push_str(e.text());
            if let Some(p) = q.end_precision {
                s.push_str(&format!("({})", self.text(p)));
            }
        }
        s
    }

    /// The type an AST type names.
    pub fn ast_type(&self, t: ast::Id<ast::Type>) -> Result<Type> {
        let span = self.ast.span(t);
        let text = self.text(span);
        Type::parse(text).map_err(|e| self.type_error(span, format!("{text} isn't a type: {e}")))
    }

    pub(crate) fn literal(&mut self, l: &ast::Literal, span: Span) -> Result<ExprId> {
        let text = self.text(span).to_string();
        let (ty, nullable) = match l.kind {
            LiteralKind::String | LiteralKind::National | LiteralKind::Unicode => {
                (Ty::Unknown, false)
            }
            LiteralKind::Binary => (Ty::Known(Type::Binary), false),
            LiteralKind::Exact | LiteralKind::Approximate => match types::literal(&text) {
                Some(t) => (Ty::Known(t), false),
                None => {
                    return Err(self.err(
                        Code::Run0002,
                        span,
                        format!("{text} is out of range for every numeric type"),
                    ));
                }
            },
            LiteralKind::True | LiteralKind::False => (Ty::Known(Type::Boolean), false),
            LiteralKind::Unknown => (Ty::Known(Type::Boolean), true),
            LiteralKind::Null => (Ty::Unknown, true),
        };
        Ok(self.mk(ExprKind::Literal(text), ty, nullable, span))
    }

    /// Binds an expression.
    pub fn expr(&mut self, id: ast::Id<ast::Expr>, cx: Cx) -> Result<ExprId> {
        use ast::Expr as E;
        let span = self.ast.span(id);
        let ast = self.ast;
        match &ast[id] {
            E::Literal(l) => self.literal(l, span),
            E::Param(p) => {
                let i = self.param(p, span)?;
                let ty = self.params[i].ty.clone();
                Ok(self.mk(ExprKind::Param(i), ty, true, span))
            }
            E::At => {
                if !cx.navigate {
                    return Err(self.err(
                        Code::Doc0007,
                        span,
                        "`@` is only valid inside a NAVIGATE filter",
                    ));
                }
                Ok(self.mk(ExprKind::Current, Ty::Unknown, true, span))
            }
            E::Name(n) => {
                if self.dialect == crossdb_crossql::lex::Dialect::Gql
                    && n.quoted
                    && self.text(span).starts_with('"')
                {
                    return Ok(self.mk(
                        ExprKind::Literal(self.text(span).into()),
                        Ty::Unknown,
                        false,
                        span,
                    ));
                }
                let n = ident(n);
                if cx.navigate {
                    let at = self.mk(ExprKind::Current, Ty::Unknown, true, span);
                    let e = self.op(Op::Member(n.text), vec![at], Ty::Unknown, span);
                    return Ok(e);
                }
                match self.lookup(None, &n, span)? {
                    Found::Expr(e) => Ok(e),
                    Found::None => Err(self.unknown_column(&n, span)),
                }
            }
            E::Grouping(args) => self.grouping_call(args, span, cx),
            E::Member { base, field } => self.member(*base, field, span, cx),
            E::MemberStar(_) => {
                Err(self.type_error(span, "`.*` is only valid in a SELECT list".into()))
            }
            E::Call(c) => self.call(c, span, cx),
            E::Subscript { base, index } => {
                let b = self.expr(*base, cx)?;
                let i = self.expr(
                    *index,
                    Cx {
                        navigate: false,
                        ..cx
                    },
                )?;
                let ty = match self.ty(b).clone() {
                    Ty::Known(Type::Array(t) | Type::Multiset(t)) => {
                        self.coerce(i, &Type::Int64)?;
                        Ty::Known(*t)
                    }
                    Ty::Known(Type::Document | Type::Json) => Ty::Known(Type::Document),
                    t => {
                        return Err(
                            self.type_error(span, format!("{} can't be subscripted", t.name()))
                        );
                    }
                };
                let e = self.op(Op::Subscript, vec![b, i], ty, span);
                self.tree.expr_mut(e).nullable = true;
                Ok(e)
            }
            E::AtTimeZone { base, zone } => {
                let b = self.expr(*base, cx)?;
                let ty = match self.ty(b).clone() {
                    Ty::Known(Type::Timestamp | Type::TimestampTz) | Ty::Unknown => {
                        Type::TimestampTz
                    }
                    Ty::Known(Type::Time | Type::TimeTz) => Type::TimeTz,
                    t => {
                        return Err(self.type_error(
                            span,
                            format!("AT TIME ZONE needs a time or timestamp, found {}", t.name()),
                        ));
                    }
                };
                let b = self
                    .coerce(
                        b,
                        if ty == Type::TimeTz {
                            &Type::TimeTz
                        } else {
                            &Type::TimestampTz
                        },
                    )
                    .unwrap_or(b);
                match zone {
                    Some(z) => {
                        let z = self.expr(*z, cx)?;
                        let z = self.coerce(z, &Type::Text)?;
                        Ok(self.op(Op::AtTimeZone, vec![b, z], Ty::Known(ty), span))
                    }
                    None => Ok(self.op(Op::AtLocal, vec![b], Ty::Known(ty), span)),
                }
            }
            E::Collate {
                base,
                collation: cn,
            } => {
                let b = self.expr(*base, cx)?;
                let b = self.coerce(b, &Type::Text)?;
                let written = cn
                    .parts
                    .last()
                    .map(|p| p.value.to_string())
                    .unwrap_or_default();
                let canonical = collation::resolve(&written).map_err(|why| {
                    self.err(
                        Code::Coll0003,
                        cn.span,
                        format!("no collation is named \"{written}\": {why}"),
                    )
                })?;
                let nullable = self.tree.expr(b).nullable;
                let e = self.mk(ExprKind::Collate(b), Ty::Known(Type::Text), nullable, span);
                self.tree.expr_mut(e).collation = Some(Coll::Explicit(canonical));
                Ok(e)
            }
            E::Unary { op, operand } => self.unary(*op, *operand, span, cx),
            E::Binary { op, left, right } => self.binary(*op, *left, *right, span, cx),
            E::Quantified {
                op,
                left,
                quantifier,
                query,
            } => {
                let l = self.expr(*left, cx)?;
                let r = self.subquery(*query)?;
                let rt = self.one_column(r, span)?;
                let probe = self.mk(ExprKind::Literal(String::new()), Ty::Known(rt), true, span);
                let (es, _) = self.unify(&[l, probe], span, true)?;
                self.compare_check(*op, &es, span)?;
                let cmp = comparison(*op).expect("a comparison");
                Ok(self.mk(
                    ExprKind::Subquery {
                        kind: SubqueryKind::Quantified(Box::new(cmp), quantifier.text().into()),
                        rel: r,
                        operand: Some(es[0]),
                    },
                    Ty::Known(Type::Boolean),
                    true,
                    span,
                ))
            }
            E::Is { expr, not, test } => self.is(*expr, *not, test, span, cx),
            E::Between {
                expr,
                not,
                symmetry,
                low,
                high,
            } => {
                let es = [
                    self.expr(*expr, cx)?,
                    self.expr(*low, cx)?,
                    self.expr(*high, cx)?,
                ];
                let (es, t) = self.unify(&es, span, true)?;
                if let Ty::Known(t) = &t
                    && !types::orderable(t)
                {
                    return Err(
                        self.type_error(span, format!("{} values can't be ordered", t.name()))
                    );
                }
                self.collate(&es, span, true)?;
                let symmetric = symmetry.is_some_and(|k| k.text() == "SYMMETRIC");
                let e = self.op(
                    Op::Between { symmetric },
                    es,
                    Ty::Known(Type::Boolean),
                    span,
                );
                self.negate(e, *not);
                Ok(e)
            }
            E::In { expr, not, set } => {
                let x = self.expr(*expr, cx)?;
                let e = match &ast[*set] {
                    E::Subquery(q) => {
                        let r = self.subquery(*q)?;
                        let rt = self.one_column(r, span)?;
                        let probe =
                            self.mk(ExprKind::Literal(String::new()), Ty::Known(rt), true, span);
                        let (es, _) = self.unify(&[x, probe], span, true)?;
                        self.mk(
                            ExprKind::Subquery {
                                kind: SubqueryKind::In,
                                rel: r,
                                operand: Some(es[0]),
                            },
                            Ty::Known(Type::Boolean),
                            true,
                            span,
                        )
                    }
                    other => {
                        let items: Vec<ast::Id<ast::Expr>> = match other {
                            E::Parenthesized(list) => list.clone(),
                            _ => vec![*set],
                        };
                        let mut es = vec![x];
                        for i in items {
                            es.push(self.expr(i, cx)?);
                        }
                        let (es, _) = self.unify(&es, span, true)?;
                        self.collate(&es, span, true)?;
                        self.op(Op::InList, es, Ty::Known(Type::Boolean), span)
                    }
                };
                if *not && matches!(self.tree.expr(e).kind, ExprKind::Subquery { .. }) {
                    // `x NOT IN (query)` is `NOT (x IN (query))` (ISO); a subquery has no negated flag of its own.
                    return Ok(self.op(Op::Not, vec![e], Ty::Known(Type::Boolean), span));
                }
                self.negate(e, *not);
                Ok(e)
            }
            E::Like {
                expr,
                not,
                op,
                pattern,
                escape,
            } => {
                let x = self.expr(*expr, cx)?;
                let x = self.coerce(x, &Type::Text)?;
                let p = self.expr(*pattern, cx)?;
                let p = self.coerce(p, &Type::Text)?;
                let mut es = vec![x, p];
                if let Some(e) = escape {
                    let e = self.expr(*e, cx)?;
                    es.push(self.coerce(e, &Type::Text)?);
                }
                self.collate(&es[..2], span, true)?;
                let which = match op.text() {
                    "SIMILAR" => Op::SimilarTo,
                    "LIKE_REGEX" => Op::LikeRegex,
                    _ => Op::Like,
                };
                let e = self.op(which, es, Ty::Known(Type::Boolean), span);
                self.negate(e, *not);
                Ok(e)
            }
            E::Has { expr, not, path } => {
                let b = self.document_operand(*expr, span, cx)?;
                let mut args = vec![b];
                let (xs, p) = self.document_path(path, cx)?;
                args.extend(xs);
                let e = self.op(Op::Has(p), args, Ty::Known(Type::Boolean), span);
                self.negate(e, *not);
                Ok(e)
            }
            E::LabelTest { expr, labels } => {
                let x = self.expr(*expr, cx)?;
                self.element_operand(x)?;
                let text = self.text(self.ast.span(*labels)).to_string();
                Ok(self.op(Op::Labeled(text), vec![x], Ty::Known(Type::Boolean), span))
            }
            E::Navigate { base, path, ty } => {
                let b = self.document_operand(*base, span, cx)?;
                let mut args = vec![b];
                let (xs, p) = self.document_path(path, cx)?;
                args.extend(xs);
                let t = match ty {
                    Some(t) => self.ast_type(*t)?,
                    None => Type::Document,
                };
                let e = self.op(Op::Navigate(p), args, Ty::Known(t), span);
                self.tree.expr_mut(e).nullable = true;
                Ok(e)
            }
            E::Parenthesized(list) => {
                if list.len() == 1 {
                    return self.expr(list[0], cx);
                }
                self.row(list, span, cx)
            }
            E::Row(list) => self.row(list, span, cx),
            E::Subquery(q) => {
                let r = self.subquery(*q)?;
                let t = self.one_column(r, span)?;
                let model = self.columns(r)[0].model.clone();
                let coll = self.columns(r)[0].collation.clone();
                let e = self.mk(
                    ExprKind::Subquery {
                        kind: SubqueryKind::Scalar,
                        rel: r,
                        operand: None,
                    },
                    Ty::Known(t),
                    true,
                    span,
                );
                self.tree.expr_mut(e).model = model;
                if coll.is_some() {
                    self.tree.expr_mut(e).collation = coll;
                }
                Ok(e)
            }
            E::List { items, .. } | E::Array(items) => {
                let mut es = Vec::new();
                for i in items {
                    es.push(self.expr(*i, cx)?);
                }
                let (es, t) = self.unify(&es, span, true)?;
                let elem = t.known().cloned().unwrap_or(Type::Text);
                let which = if matches!(&ast[id], E::Array(_)) {
                    Op::Array
                } else {
                    Op::List
                };
                let e = self.op(which, es, Ty::Known(Type::Array(Box::new(elem))), span);
                self.tree.expr_mut(e).nullable = false;
                Ok(e)
            }
            E::ArrayQuery(q) => {
                let r = self.subquery(*q)?;
                let t = self.one_column(r, span)?;
                Ok(self.mk(
                    ExprKind::Subquery {
                        kind: SubqueryKind::Array,
                        rel: r,
                        operand: None,
                    },
                    Ty::Known(Type::Array(Box::new(t))),
                    false,
                    span,
                ))
            }
            E::Path(items) => {
                let mut es = Vec::new();
                for i in items {
                    let e = self.expr(*i, cx)?;
                    self.element_operand(e)?;
                    es.push(e);
                }
                Ok(self.op(Op::Path, es, Ty::Known(Type::Path), span))
            }
            E::Record { fields, .. } => {
                let mut es = Vec::new();
                let mut names = Vec::new();
                for (n, v) in fields {
                    let e = self.expr(*v, cx)?;
                    if *self.ty(e) == Ty::Unknown {
                        self.set_type(e, &Type::Text);
                    }
                    es.push(e);
                    names.push(n.value.to_string());
                }
                let e = self.op(Op::Record(names), es, Ty::Known(Type::Record), span);
                self.tree.expr_mut(e).nullable = false;
                Ok(e)
            }
            E::Case {
                operand,
                whens,
                else_,
            } => self.case(*operand, whens, *else_, span, cx),
            E::Cast { expr, ty } => {
                let x = self.expr(*expr, cx)?;
                let to = self.ast_type(*ty)?;
                match self.ty(x).clone() {
                    Ty::Unknown => {
                        self.set_type(x, &to);
                        Ok(self.cast(x, &to, false))
                    }
                    Ty::Known(from) if types::castable(&from, &to) => Ok(self.cast(x, &to, false)),
                    Ty::Known(from) => Err(self.type_error(
                        span,
                        format!("{} can't be cast to {}", from.name(), to.name()),
                    )),
                }
            }
            E::Extract { field, from } => {
                let x = self.expr(*from, cx)?;
                let ok = matches!(
                    self.ty(x).known().map(family),
                    Some(
                        types::Family::Datetime
                            | types::Family::Time
                            | types::Family::IntervalYm
                            | types::Family::IntervalDs
                    )
                );
                if !ok {
                    return Err(self.type_error(
                        span,
                        format!(
                            "EXTRACT needs a datetime or an interval, found {}",
                            self.ty(x).name()
                        ),
                    ));
                }
                let t = if field.text() == "SECOND" {
                    Type::Decimal {
                        precision: 9,
                        scale: 7,
                    }
                } else {
                    Type::Int32
                };
                Ok(self.op(
                    Op::Extract(field.text().into()),
                    vec![x],
                    Ty::Known(t),
                    span,
                ))
            }
            E::Substring { expr, from, for_ } => {
                let x = self.expr(*expr, cx)?;
                let mut es = vec![self.coerce(x, &Type::Text)?];
                let f = self.integer(*from, cx)?;
                es.push(f);
                if let Some(n) = for_ {
                    es.push(self.integer(*n, cx)?);
                }
                let coll = self.collate(&es[..1], span, false)?;
                let e = self.op(Op::Substring, es, Ty::Known(Type::Text), span);
                self.tree.expr_mut(e).collation = coll;
                Ok(e)
            }
            E::Trim { side, chars, from } => {
                let x = self.expr(*from, cx)?;
                let mut es = vec![self.coerce(x, &Type::Text)?];
                if let Some(c) = chars {
                    let c = self.expr(*c, cx)?;
                    es.push(self.coerce(c, &Type::Text)?);
                }
                let coll = self.collate(&es, span, false)?;
                let e = self.op(
                    Op::Trim(side.map(|k| k.text().to_string())),
                    es,
                    Ty::Known(Type::Text),
                    span,
                );
                self.tree.expr_mut(e).collation = coll;
                Ok(e)
            }
            E::Overlay {
                expr,
                placing,
                from,
                for_,
            } => {
                let x = self.expr(*expr, cx)?;
                let p = self.expr(*placing, cx)?;
                let mut es = vec![self.coerce(x, &Type::Text)?, self.coerce(p, &Type::Text)?];
                es.push(self.integer(*from, cx)?);
                if let Some(n) = for_ {
                    es.push(self.integer(*n, cx)?);
                }
                let coll = self.collate(&es[..2], span, false)?;
                let e = self.op(Op::Overlay, es, Ty::Known(Type::Text), span);
                self.tree.expr_mut(e).collation = coll;
                Ok(e)
            }
            E::CurrentDatetime(k) => {
                let t = match k.text() {
                    "CURRENT_DATE" => Type::Date,
                    "CURRENT_TIME" => Type::TimeTz,
                    "CURRENT_TIMESTAMP" => Type::TimestampTz,
                    "LOCALTIME" => Type::Time,
                    _ => Type::Timestamp,
                };
                Ok(self.mk(
                    ExprKind::Op {
                        op: Op::CurrentDatetime(k.text().into()),
                        args: vec![],
                        negated: false,
                    },
                    Ty::Known(t),
                    false,
                    span,
                ))
            }
            E::Typed { ty, value } => {
                let t = match ty.text() {
                    "DATE" => Type::Date,
                    "TIME" => Type::Time,
                    "DURATION" => Type::IntervalDs,
                    _ => Type::Timestamp,
                };
                Ok(self.mk(
                    ExprKind::Op {
                        op: Op::Typed {
                            word: ty.text().into(),
                            value: value.as_ref().map(|l| self.literal_text(l)),
                        },
                        args: vec![],
                        negated: false,
                    },
                    Ty::Known(t),
                    false,
                    span,
                ))
            }
            E::Interval { value, qualifier } => {
                let ym = |k: &crossdb_crossql::keywords::Kw| matches!(k.text(), "YEAR" | "MONTH");
                let t = if ym(&qualifier.start) && qualifier.end.as_ref().is_none_or(ym) {
                    Type::IntervalYm
                } else {
                    Type::IntervalDs
                };
                Ok(self.mk(
                    ExprKind::Op {
                        op: Op::Interval {
                            value: self.literal_text(value),
                            qualifier: self.qualifier_text(qualifier),
                        },
                        args: vec![],
                        negated: false,
                    },
                    Ty::Known(t),
                    false,
                    span,
                ))
            }
            E::Exists(body) => self.exists(body, span),
            E::ValueBlock(body) => {
                let r = self.with_scope(super::Scope::default(), |b| b.gql_body(body))?;
                let t = self.one_column(r, span)?;
                Ok(self.mk(
                    ExprKind::Subquery {
                        kind: SubqueryKind::Scalar,
                        rel: r,
                        operand: None,
                    },
                    Ty::Known(t),
                    true,
                    span,
                ))
            }
            E::Default => Ok(self.mk(
                ExprKind::Op {
                    op: Op::Default,
                    args: vec![],
                    negated: false,
                },
                Ty::Unknown,
                true,
                span,
            )),
            E::Json(j) => self.json(*j, span, cx),
        }
    }

    fn negate(&mut self, e: ExprId, not: bool) {
        if let ExprKind::Op { negated, .. } = &mut self.tree.expr_mut(e).kind {
            *negated = not;
        }
    }

    /// The one column's type of a subquery used as a value.
    pub fn one_column(&self, r: crate::bound::RelId, span: Span) -> Result<Type> {
        let cols = self.columns(r);
        if cols.len() != 1 {
            return Err(self.type_error(
                span,
                format!(
                    "the subquery returns {} columns where one value is needed",
                    cols.len()
                ),
            ));
        }
        Ok(cols[0].ty.clone())
    }

    fn row(&mut self, list: &[ast::Id<ast::Expr>], span: Span, cx: Cx) -> Result<ExprId> {
        let mut es = Vec::new();
        let mut fields = Vec::new();
        for (i, x) in list.iter().enumerate() {
            let e = self.expr(*x, cx)?;
            if *self.ty(e) == Ty::Unknown {
                self.set_type(e, &Type::Text);
            }
            fields.push((format!("f{}", i + 1), self.ty(e).resolved()));
            es.push(e);
        }
        let e = self.op(Op::Row, es, Ty::Known(Type::Row(fields)), span);
        self.tree.expr_mut(e).nullable = false;
        Ok(e)
    }

    fn document_operand(&mut self, base: ast::Id<ast::Expr>, span: Span, cx: Cx) -> Result<ExprId> {
        let b = self.expr(
            base,
            Cx {
                navigate: false,
                ..cx
            },
        )?;
        match self.ty(b) {
            Ty::Known(Type::Document | Type::Json) => Ok(b),
            Ty::Unknown => {
                self.set_type(b, &Type::Document);
                Ok(b)
            }
            t => Err(self.err(
                Code::Doc0006,
                span,
                format!(
                    "NAVIGATE and HAS need a DOCUMENT or JSON operand, found {}",
                    t.name()
                ),
            )),
        }
    }

    /// The expressions inside a document path: subscript indexes, and filters bound with `@` and bare fields.
    /// A document path's expressions, in order, and its structure.
    fn document_path(
        &mut self,
        path: &ast::DocumentPath,
        cx: Cx,
    ) -> Result<(Vec<ExprId>, DocPath)> {
        let mut out = Vec::new();
        let mut steps = Vec::new();
        let plain = Cx {
            navigate: false,
            ..cx
        };
        for s in &path.steps {
            steps.push(match s {
                ast::DocumentStep::Member(m) => DocStep::Member(m.value.to_string()),
                ast::DocumentStep::Wildcard => DocStep::Wildcard,
                ast::DocumentStep::Subscript(sub) => {
                    let mut indexes = None;
                    if let Some(ix) = &sub.indexes {
                        let mut v = Vec::new();
                        for (a, b) in ix {
                            let a = self.integer(*a, plain)?;
                            out.push(a);
                            let b = match b {
                                Some(b) => {
                                    let b = self.integer(*b, plain)?;
                                    out.push(b);
                                    Some(b)
                                }
                                None => None,
                            };
                            v.push((a, b));
                        }
                        indexes = Some(v);
                    }
                    let filter = match sub.filter {
                        Some(f) => {
                            let nav = Cx {
                                navigate: true,
                                aggregates: false,
                                windows: false,
                                ..cx
                            };
                            let f = self.boolean(f, nav)?;
                            out.push(f);
                            Some(f)
                        }
                        None => None,
                    };
                    DocStep::Elements { indexes, filter }
                }
            });
        }
        let strict = path.mode.as_ref().is_some_and(|m| m.text() == "STRICT");
        Ok((out, DocPath { strict, steps }))
    }

    fn element_operand(&self, e: ExprId) -> Result<()> {
        match self.ty(e) {
            Ty::Known(Type::Node | Type::Edge) | Ty::Unknown => Ok(()),
            t => Err(self.err(
                Code::Graph0004,
                self.span_of(e),
                format!("expected a node or an edge, found {}", t.name()),
            )),
        }
    }

    fn unary(
        &mut self,
        op: UnaryOp,
        operand: ast::Id<ast::Expr>,
        span: Span,
        cx: Cx,
    ) -> Result<ExprId> {
        let x = self.expr(operand, cx)?;
        match op {
            UnaryOp::Not => {
                let x = self.require(x, &Type::Boolean)?;
                Ok(self.op(Op::Not, vec![x], Ty::Known(Type::Boolean), span))
            }
            UnaryOp::Plus | UnaryOp::Minus => {
                let t = self.ty(x).clone();
                match &t {
                    Ty::Known(k)
                        if types::is_numeric(k)
                            || matches!(k, Type::IntervalYm | Type::IntervalDs) =>
                    {
                        if op == UnaryOp::Plus {
                            Ok(x)
                        } else {
                            Ok(self.op(Op::Neg, vec![x], t, span))
                        }
                    }
                    _ => Err(self.type_error(
                        span,
                        format!("a sign needs a number or an interval, found {}", t.name()),
                    )),
                }
            }
            UnaryOp::LevelOf => {
                self.hierarchy_operand(x)?;
                Ok(self.op(Op::LevelOf, vec![x], Ty::Known(Type::Int64), span))
            }
        }
    }

    pub fn hierarchy_operand(&mut self, x: ExprId) -> Result<()> {
        match self.ty(x).clone() {
            Ty::Known(Type::Hierarchy) => Ok(()),
            Ty::Unknown => {
                self.set_type(x, &Type::Hierarchy);
                Ok(())
            }
            t => Err(self.err(
                Code::Hier0001,
                self.span_of(x),
                format!("expected a HIERARCHY value, found {}", t.name()),
            )),
        }
    }

    fn compare_check(&self, op: BinaryOp, es: &[ExprId], span: Span) -> Result<()> {
        let ordering = matches!(
            op,
            BinaryOp::Lt | BinaryOp::Gt | BinaryOp::LtEq | BinaryOp::GtEq
        );
        if let Ty::Known(t) = self.ty(es[0])
            && ordering
            && !types::orderable(t)
        {
            return Err(self.type_error(span, format!("{} values can't be ordered", t.name())));
        }
        self.collate(es, span, true)?;
        Ok(())
    }

    fn binary(
        &mut self,
        op: BinaryOp,
        left: ast::Id<ast::Expr>,
        right: ast::Id<ast::Expr>,
        span: Span,
        cx: Cx,
    ) -> Result<ExprId> {
        let l = self.expr(left, cx)?;
        let r = self.expr(right, cx)?;
        match op {
            BinaryOp::And | BinaryOp::Or | BinaryOp::Xor => {
                let l = self.require(l, &Type::Boolean)?;
                let r = self.require(r, &Type::Boolean)?;
                let o = match op {
                    BinaryOp::And => Op::And,
                    BinaryOp::Or => Op::Or,
                    _ => Op::Xor,
                };
                Ok(self.op(o, vec![l, r], Ty::Known(Type::Boolean), span))
            }
            BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::BangEq
            | BinaryOp::Lt
            | BinaryOp::Gt
            | BinaryOp::LtEq
            | BinaryOp::GtEq => {
                let (es, _) = self.unify(&[l, r], span, true)?;
                self.compare_check(op, &es, span)?;
                Ok(self.op(
                    comparison(op).expect("a comparison"),
                    es,
                    Ty::Known(Type::Boolean),
                    span,
                ))
            }
            BinaryOp::Overlaps => {
                Ok(self.op(Op::Overlaps, vec![l, r], Ty::Known(Type::Boolean), span))
            }
            BinaryOp::Concat => {
                let (lt, rt) = (self.ty(l).clone(), self.ty(r).clone());
                let t = match (&lt, &rt) {
                    (Ty::Known(Type::Binary), _) | (_, Ty::Known(Type::Binary)) => Type::Binary,
                    (Ty::Known(Type::Array(a)), Ty::Known(Type::Array(b))) => {
                        Type::Array(Box::new(types::common(a, b).ok_or_else(|| {
                            self.type_error(
                                span,
                                format!("{} and {} can't be concatenated", lt.name(), rt.name()),
                            )
                        })?))
                    }
                    _ => Type::Text,
                };
                let l = self.coerce(l, &t)?;
                let r = self.coerce(r, &t)?;
                let coll = self.collate(&[l, r], span, false)?;
                let e = self.op(Op::Concat, vec![l, r], Ty::Known(t), span);
                self.tree.expr_mut(e).collation = coll;
                Ok(e)
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
                let a = match op {
                    BinaryOp::Add => Arith::Add,
                    BinaryOp::Sub => Arith::Sub,
                    BinaryOp::Mul => Arith::Mul,
                    BinaryOp::Div => Arith::Div,
                    _ => Arith::Mod,
                };
                let (l, r) = match (self.ty(l).clone(), self.ty(r).clone()) {
                    (Ty::Unknown, Ty::Known(t)) if types::is_numeric(&t) => {
                        (self.coerce(l, &t)?, r)
                    }
                    (Ty::Known(t), Ty::Unknown) if types::is_numeric(&t) => {
                        (l, self.coerce(r, &t)?)
                    }
                    _ => (l, r),
                };
                let (lt, rt) = (self.ty(l).clone(), self.ty(r).clone());
                let t = match (&lt, &rt) {
                    (Ty::Known(x), Ty::Known(y)) => types::arithmetic(a, x, y),
                    _ => None,
                }
                .ok_or_else(|| {
                    self.type_error(
                        span,
                        format!("{} {} {} has no meaning", lt.name(), op.text(), rt.name()),
                    )
                })?;
                let o = match a {
                    Arith::Add => Op::Add,
                    Arith::Sub => Op::Sub,
                    Arith::Mul => Op::Mul,
                    Arith::Div => Op::Div,
                    Arith::Mod => Op::Mod,
                };
                Ok(self.op(o, vec![l, r], Ty::Known(t), span))
            }
        }
    }

    fn is(
        &mut self,
        x: ast::Id<ast::Expr>,
        not: bool,
        test: &IsTest,
        span: Span,
        cx: Cx,
    ) -> Result<ExprId> {
        let e = self.expr(x, cx)?;
        let b = Ty::Known(Type::Boolean);
        let out = match test {
            IsTest::Null => self.op(Op::IsNull, vec![e], b, span),
            IsTest::True | IsTest::False | IsTest::Unknown => {
                let e = self.require(e, &Type::Boolean)?;
                let o = match test {
                    IsTest::True => Op::IsTrue,
                    IsTest::False => Op::IsFalse,
                    _ => Op::IsUnknown,
                };
                self.op(o, vec![e], b, span)
            }
            IsTest::Json { kind, unique } => {
                match self.ty(e).clone() {
                    Ty::Known(Type::Text | Type::Json | Type::Document) => {}
                    Ty::Unknown => self.set_type(e, &Type::Text),
                    t => {
                        return Err(self.type_error(
                            span,
                            format!("IS JSON needs text or a document, found {}", t.name()),
                        ));
                    }
                }
                self.op(
                    Op::IsJson {
                        kind: kind.as_ref().map(|k| k.text().to_owned()),
                        unique: *unique == Some(true),
                    },
                    vec![e],
                    b,
                    span,
                )
            }
            IsTest::Labeled(l) => {
                self.element_operand(e)?;
                let text = self.text(self.ast.span(*l)).to_string();
                self.op(Op::Labeled(text), vec![e], b, span)
            }
            IsTest::Directed => {
                self.element_operand(e)?;
                self.op(Op::IsDirected, vec![e], b, span)
            }
            IsTest::Typed(t) => {
                let t = self.ast_type(*t)?;
                self.op(Op::IsTyped(t), vec![e], b, span)
            }
            IsTest::DistinctFrom(o) => {
                let o = self.expr(*o, cx)?;
                let (es, _) = self.unify(&[e, o], span, true)?;
                self.collate(&es, span, true)?;
                let r = self.op(Op::IsDistinctFrom, es, b, span);
                self.tree.expr_mut(r).nullable = false;
                r
            }
            IsTest::Of(k, o) => {
                let o = self.expr(*o, cx)?;
                match k.text() {
                    "ANCESTOR" | "DESCENDANT" => {
                        self.hierarchy_operand(e)?;
                        self.hierarchy_operand(o)?;
                        let w = if k.text() == "ANCESTOR" {
                            Op::IsAncestorOf
                        } else {
                            Op::IsDescendantOf
                        };
                        self.op(w, vec![e, o], b, span)
                    }
                    _ => {
                        self.element_operand(e)?;
                        self.element_operand(o)?;
                        let w = if k.text() == "SOURCE" {
                            Op::IsSourceOf
                        } else {
                            Op::IsDestinationOf
                        };
                        self.op(w, vec![e, o], b, span)
                    }
                }
            }
        };
        if !matches!(test, IsTest::Of(..)) {
            self.tree.expr_mut(out).nullable = false;
        }
        self.negate(out, not);
        Ok(out)
    }

    fn case(
        &mut self,
        operand: Option<ast::Id<ast::Expr>>,
        whens: &[(ast::Id<ast::Expr>, ast::Id<ast::Expr>)],
        else_: Option<ast::Id<ast::Expr>>,
        span: Span,
        cx: Cx,
    ) -> Result<ExprId> {
        let mut args = Vec::new();
        let op = match operand {
            Some(o) => {
                let o = self.expr(o, cx)?;
                let mut tests = vec![o];
                for (w, _) in whens {
                    tests.push(self.expr(*w, cx)?);
                }
                let (tests, _) = self.unify(&tests, span, true)?;
                self.collate(&tests, span, true)?;
                args.push(tests[0]);
                Some(tests)
            }
            None => None,
        };
        let mut results = Vec::new();
        let mut conds = Vec::new();
        for (i, (w, t)) in whens.iter().enumerate() {
            conds.push(match &op {
                Some(tests) => tests[i + 1],
                None => self.boolean(*w, cx)?,
            });
            results.push(self.expr(*t, cx)?);
        }
        if let Some(e) = else_ {
            results.push(self.expr(e, cx)?);
        }
        let (results, t) = self.unify(&results, span, true)?;
        let coll = self.collate(&results, span, false)?;
        for (c, r) in conds.iter().zip(&results) {
            args.push(*c);
            args.push(*r);
        }
        if else_.is_some() {
            args.push(*results.last().expect("an else"));
        }
        let nullable = else_.is_none() || results.iter().any(|r| self.tree.expr(*r).nullable);
        let e = self.op(
            Op::Case {
                operand: operand.is_some(),
                else_: else_.is_some(),
            },
            args,
            t,
            span,
        );
        let x = self.tree.expr_mut(e);
        x.nullable = nullable;
        x.collation = coll;
        Ok(e)
    }

    fn exists(&mut self, body: &ast::ExistsBody, span: Span) -> Result<ExprId> {
        let r = match body {
            ast::ExistsBody::Query(q) => self.subquery(*q)?,
            ast::ExistsBody::Matches(ms) => {
                let g = self.default_graph(span)?;
                self.with_scope(super::Scope::default(), |b| {
                    let mut rel = None;
                    for m in ms {
                        rel = Some(b.pattern_rel(&g, m.pattern, rel, false, span)?);
                    }
                    Ok(rel.expect("one MATCH at least"))
                })?
            }
            ast::ExistsBody::Pattern(p) => {
                let g = self.default_graph(span)?;
                self.with_scope(super::Scope::default(), |b| {
                    b.pattern_rel(&g, *p, None, false, span)
                })?
            }
            ast::ExistsBody::Gql(body) => {
                self.with_scope(super::Scope::default(), |b| b.gql_body(body))?
            }
        };
        Ok(self.mk(
            ExprKind::Subquery {
                kind: SubqueryKind::Exists,
                rel: r,
                operand: None,
            },
            Ty::Known(Type::Boolean),
            false,
            span,
        ))
    }

    fn sort_keys(&mut self, specs: &[ast::SortSpec], cx: Cx) -> Result<Vec<SortKey>> {
        let mut out = Vec::new();
        for s in specs {
            let e = self.expr(s.expr, cx)?;
            self.sortable(e)?;
            out.push(SortKey {
                expr: e,
                ascending: s.ascending.unwrap_or(true),
                nulls_first: s.nulls_first,
            });
        }
        Ok(out)
    }

    /// An `ORDER BY` key's type must be orderable and its collation determinate.
    pub fn sortable(&mut self, e: ExprId) -> Result<()> {
        self.sortable_at(e, self.span_of(e))
    }

    /// [`Self::sortable`], reporting at `at`: the key that names an output column.
    pub fn sortable_at(&mut self, e: ExprId, at: Span) -> Result<()> {
        if *self.ty(e) == Ty::Unknown {
            self.set_type(e, &Type::Text);
        }
        if let Ty::Known(t) = self.ty(e)
            && !types::orderable(t)
        {
            return Err(self.type_error(at, format!("{} values can't be ordered", t.name())));
        }
        self.collate(&[e], at, true)?;
        Ok(())
    }

    /// A window's specification. `aggregates`: the window's query is grouped, so its keys may aggregate (ISO SQL
    /// evaluates windows over the grouped rows).
    fn window(&mut self, over: &ast::Over, span: Span, aggregates: bool) -> Result<Window> {
        let spec = match over {
            ast::Over::Spec(s) => (**s).clone(),
            ast::Over::Named(n) => {
                let n = ident(n);
                self.windows
                    .iter()
                    .find(|(w, _)| w.matches(&n))
                    .map(|(_, s)| s.clone())
                    .ok_or_else(|| {
                        self.err(Code::Name0002, span, format!("no window is named {n}"))
                    })?
            }
        };
        let mut spec = spec;
        if let Some(base) = &spec.base {
            let n = ident(base);
            let b = self
                .windows
                .iter()
                .find(|(w, _)| w.matches(&n))
                .map(|(_, s)| s.clone())
                .ok_or_else(|| {
                    self.err(Code::Name0002, base.span, format!("no window is named {n}"))
                })?;
            if spec.partition_by.is_empty() {
                spec.partition_by = b.partition_by;
            }
            if spec.order_by.is_empty() {
                spec.order_by = b.order_by;
            }
            if spec.frame.is_none() {
                spec.frame = b.frame;
            }
        }
        let cx = Cx {
            aggregates,
            ..Cx::plain()
        };
        let mut partition_by = Vec::new();
        for p in &spec.partition_by {
            let e = self.expr(*p, cx)?;
            self.collate(&[e], span, true)?;
            partition_by.push(e);
        }
        let order_by = self.sort_keys(&spec.order_by, cx)?;
        let frame = match &spec.frame {
            Some(f) => Some(self.frame(f, &order_by, span)?),
            None => None,
        };
        Ok(Window {
            partition_by,
            order_by,
            frame,
        })
    }

    /// A frame clause, checked by PostgreSQL's rules (DB 41 decision 56): a broken rule is `CQ-QRY-0008`.
    fn frame(&mut self, f: &ast::Frame, order_by: &[SortKey], span: Span) -> Result<Frame> {
        let units = match f.units {
            Kw::Rows => FrameUnits::Rows,
            Kw::Range => FrameUnits::Range,
            _ => FrameUnits::Groups,
        };
        if units == FrameUnits::Groups && order_by.is_empty() {
            return Err(self.err(Code::Qry0008, span, "a GROUPS frame needs ORDER BY"));
        }
        let start = self.frame_bound(&f.start, units, order_by, span)?;
        let end = match &f.end {
            Some(b) => self.frame_bound(b, units, order_by, span)?,
            None => FrameBound::CurrentRow,
        };
        if start == FrameBound::UnboundedFollowing {
            return Err(self.err(
                Code::Qry0008,
                span,
                "a frame can't start at UNBOUNDED FOLLOWING",
            ));
        }
        if end == FrameBound::UnboundedPreceding {
            return Err(self.err(
                Code::Qry0008,
                span,
                "a frame can't end at UNBOUNDED PRECEDING",
            ));
        }
        if end.rank() < start.rank() {
            return Err(self.err(
                Code::Qry0008,
                span,
                "the frame's end comes before its start",
            ));
        }
        let exclude = match f.exclude {
            None | Some(Kw::No) => None,
            Some(Kw::Current) => Some(FrameExclude::CurrentRow),
            Some(Kw::Group) => Some(FrameExclude::Group),
            Some(_) => Some(FrameExclude::Ties),
        };
        Ok(Frame {
            units,
            start,
            end,
            exclude,
        })
    }

    fn frame_bound(
        &mut self,
        b: &ast::FrameBound,
        units: FrameUnits,
        order_by: &[SortKey],
        span: Span,
    ) -> Result<FrameBound> {
        let offset = |me: &mut Self, e: ast::Id<ast::Expr>| -> Result<ExprId> {
            let x = me.expr(e, Cx::plain())?;
            let at = me.span_of(x);
            if me.refers_to_rows(x) {
                return Err(me.err(
                    Code::Qry0008,
                    at,
                    "a frame offset can't refer to columns or subqueries",
                ));
            }
            if units != FrameUnits::Range {
                let x = me.integer_expr(x)?;
                return me.coerce(x, &Type::Int64);
            }
            let [key] = order_by else {
                return Err(me.err(
                    Code::Qry0008,
                    span,
                    "a RANGE frame with an offset needs exactly one ORDER BY key",
                ));
            };
            match me.ty(key.expr).clone() {
                Ty::Known(t) if types::is_numeric(&t) => me.coerce(x, &t),
                Ty::Known(Type::Date | Type::Timestamp | Type::TimestampTz) => match me.ty(x) {
                    Ty::Known(Type::IntervalYm | Type::IntervalDs) => Ok(x),
                    _ => Err(me.err(
                        Code::Qry0008,
                        at,
                        "a RANGE offset over a date or timestamp key is an INTERVAL",
                    )),
                },
                Ty::Known(Type::Time | Type::TimeTz) => match me.ty(x) {
                    Ty::Known(Type::IntervalDs) => Ok(x),
                    _ => Err(me.err(
                        Code::Qry0008,
                        at,
                        "a RANGE offset over a time key is a day-to-second INTERVAL",
                    )),
                },
                _ => Err(me.err(
                    Code::Qry0008,
                    span,
                    "a RANGE frame with an offset needs a numeric or date and time ORDER BY key",
                )),
            }
        };
        Ok(match b {
            ast::FrameBound::UnboundedPreceding => FrameBound::UnboundedPreceding,
            ast::FrameBound::UnboundedFollowing => FrameBound::UnboundedFollowing,
            ast::FrameBound::CurrentRow => FrameBound::CurrentRow,
            ast::FrameBound::Preceding(e) => FrameBound::Preceding(offset(self, *e)?),
            ast::FrameBound::Following(e) => FrameBound::Following(offset(self, *e)?),
        })
    }

    /// An already bound integer expression: unknown becomes `INT64`.
    fn integer_expr(&mut self, e: ExprId) -> Result<ExprId> {
        match self.ty(e).clone() {
            Ty::Unknown => {
                self.set_type(e, &Type::Int64);
                Ok(e)
            }
            Ty::Known(t) if types::integer(&t).is_some() => Ok(e),
            Ty::Known(t) => Err(self.type_error(
                self.span_of(e),
                format!("expected an integer, found {}", t.name()),
            )),
        }
    }

    /// Whether the expression reads a column or holds a subquery.
    fn refers_to_rows(&self, e: ExprId) -> bool {
        match &self.tree.expr(e).kind {
            ExprKind::Column { .. }
            | ExprKind::PatternColumn { .. }
            | ExprKind::Subquery { .. } => true,
            ExprKind::Op { args, .. } => args.iter().any(|a| self.refers_to_rows(*a)),
            ExprKind::Call {
                args,
                filter,
                order_by,
                within,
                ..
            } => {
                args.iter().any(|a| self.refers_to_rows(*a))
                    || filter.is_some_and(|f| self.refers_to_rows(f))
                    || order_by.iter().any(|k| self.refers_to_rows(k.expr))
                    || within.as_ref().is_some_and(|k| self.refers_to_rows(k.expr))
            }
            ExprKind::Cast { expr, .. } | ExprKind::Collate(expr) => self.refers_to_rows(*expr),
            _ => false,
        }
    }

    fn call(&mut self, c: &ast::Call, span: Span, cx: Cx) -> Result<ExprId> {
        let fname = c.name.value.to_string();
        if c.target.is_some() || !functions::exists(&fname) {
            // The span covers the (qualified) name only.
            let at = Span::new(span.start, c.name.span.end);
            return Err(self.err(
                Code::Name0004,
                at,
                format!("no function is named {}", self.text(at)),
            ));
        }
        let kind = functions::named_overloads(&fname)
            .next()
            .expect("exists")
            .kind;
        let windowed = c.over.is_some();
        match kind {
            FnKind::Window if !windowed => {
                return Err(self.err(
                    Code::Name0004,
                    span,
                    format!(
                        "{} is a window function: it needs OVER",
                        fname.to_uppercase()
                    ),
                ));
            }
            FnKind::RowPattern if !cx.rowpattern => {
                return Err(self.err(
                    Code::Name0004,
                    span,
                    format!(
                        "{} is only valid in MATCH_RECOGNIZE's MEASURES and DEFINE",
                        fname.to_uppercase()
                    ),
                ));
            }
            FnKind::Scalar if windowed => {
                return Err(self.err(
                    Code::Name0004,
                    span,
                    format!("{} isn't a window function", fname.to_uppercase()),
                ));
            }
            _ => {}
        }
        if windowed && !cx.windows {
            return Err(self.err(
                Code::Qry0004,
                span,
                "a window function is used where windows aren't allowed",
            ));
        }
        let aggregate = kind == FnKind::Aggregate && !windowed;
        if aggregate && (!cx.aggregates || cx.in_aggregate) {
            return Err(self.err(
                Code::Qry0006,
                span,
                format!(
                    "the aggregate {} is used where aggregates aren't allowed",
                    fname.to_uppercase()
                ),
            ));
        }
        let inner = Cx {
            // A window function's arguments may aggregate: it runs over the grouped rows.
            aggregates: windowed && cx.aggregates,
            windows: false,
            in_aggregate: aggregate || cx.in_aggregate,
            ..cx
        };
        let (star, distinct, arg_ids, order) = match &c.args {
            CallArgs::Star => (true, false, Vec::new(), Vec::new()),
            CallArgs::List {
                quantifier,
                args,
                order_by,
            } => (
                false,
                matches!(quantifier, Some(ast::SetQuantifier::Distinct)),
                args.clone(),
                order_by.clone(),
            ),
        };
        let mut args = Vec::new();
        for a in &arg_ids {
            // POSITION(a IN b): one argument that is an IN predicate (wiki: "Binder rules").
            if fname.eq_ignore_ascii_case("position")
                && arg_ids.len() == 1
                && let ast::Expr::In {
                    expr,
                    not: false,
                    set,
                } = &self.ast[*a]
            {
                args.push(self.expr(*expr, inner)?);
                args.push(self.expr(*set, inner)?);
                continue;
            }
            args.push(self.expr(*a, inner)?);
        }
        let within = match c.within_group.as_slice() {
            [] => None,
            [s] => Some(s.clone()),
            _ => {
                return Err(self.err(Code::Name0004, span, "WITHIN GROUP takes one ORDER BY key"));
            }
        };
        let within_e = match &within {
            Some(s) => Some(self.expr(s.expr, inner)?),
            None => None,
        };
        let tys: Vec<Ty> = args.iter().map(|a| self.ty(*a).clone()).collect();
        let wty = within_e.map(|w| self.ty(w).clone());
        let resolved = functions::resolve(&fname, &tys, wty.as_ref(), star).ok_or_else(|| {
            let shown: Vec<String> = tys.iter().map(Ty::name).collect();
            self.err(
                Code::Name0004,
                span,
                format!(
                    "no function {}({}) exists",
                    fname.to_uppercase(),
                    if star {
                        "*".to_string()
                    } else {
                        shown.join(", ")
                    }
                ),
            )
        })?;
        let mut converted = Vec::new();
        for (a, t) in args.iter().zip(&resolved.args) {
            converted.push(match t {
                Some(t) => self.coerce(*a, t)?,
                None => *a,
            });
        }
        let within_key = match (within, within_e) {
            (Some(s), Some(e)) => {
                let e = match resolved.args.get(args.len()).cloned().flatten() {
                    Some(t) => self.coerce(e, &t)?,
                    None => e,
                };
                self.sortable(e)?;
                Some(SortKey {
                    expr: e,
                    ascending: s.ascending.unwrap_or(true),
                    nulls_first: s.nulls_first,
                })
            }
            _ => None,
        };
        let order_by = self.sort_keys(&order, inner)?;
        let filter = match c.filter {
            Some(f) => Some(self.boolean(f, inner)?),
            None => None,
        };
        let over = match &c.over {
            Some(o) => Some(self.window(o, span, cx.aggregates)?),
            None => None,
        };
        if matches!(resolved.overload.name, "MIN" | "MAX") {
            self.sortable(converted[0])?;
        }
        let result = match resolved.result.clone() {
            Ty::Unknown => Ty::Known(Type::Text),
            t => t,
        };
        let text_args: Vec<ExprId> = converted.clone();
        let coll = if result == Ty::Known(Type::Text) {
            self.collate(&text_args, span, false)?
        } else {
            None
        };
        let nullable = match resolved.overload.kind {
            FnKind::Aggregate | FnKind::Window | FnKind::RowPattern => !matches!(
                resolved.overload.name,
                "COUNT" | "ROW_NUMBER" | "RANK" | "DENSE_RANK"
            ),
            FnKind::Scalar => converted.iter().any(|a| self.tree.expr(*a).nullable),
        };
        let model = converted
            .first()
            .filter(|_| matches!(resolved.overload.ret, functions::Ret::T))
            .map(|a| self.tree.expr(*a).model.clone())
            .unwrap_or_default();
        let e = self.mk(
            ExprKind::Call {
                function: resolved.overload,
                args: converted,
                distinct,
                filter,
                order_by,
                within: within_key,
                over,
            },
            result,
            nullable,
            span,
        );
        let x = self.tree.expr_mut(e);
        x.collation = coll;
        x.model = model;
        if aggregate {
            self.aggregates.push(e);
        }
        Ok(e)
    }

    /// `GROUPING(e, …)`: an aggregate of the grouping it is in (DB 42 decision 14). Its arguments must be that
    /// grouping's keys; [`Binder::check_grouping`] checks them once the keys are known.
    fn grouping_call(&mut self, args: &[ast::Id<ast::Expr>], span: Span, cx: Cx) -> Result<ExprId> {
        if !cx.aggregates || cx.in_aggregate {
            return Err(self.err(
                Code::Qry0006,
                span,
                "GROUPING is only allowed where aggregates are: the SELECT list, HAVING and ORDER BY",
            ));
        }
        if args.len() > 31 {
            return Err(self.err(
                Code::Qry0009,
                span,
                format!("GROUPING takes at most 31 arguments, not {}", args.len()),
            ));
        }
        let mut bound = Vec::with_capacity(args.len());
        for a in args {
            bound.push(self.expr(*a, Cx::plain())?);
        }
        let e = self.mk(
            ExprKind::Call {
                function: &crate::functions::GROUPING,
                args: bound,
                distinct: false,
                filter: None,
                order_by: Vec::new(),
                within: None,
                over: None,
            },
            Ty::Known(Type::Int32),
            false,
            span,
        );
        self.aggregates.push(e);
        Ok(e)
    }

    /// Checks that each `GROUPING` call among `aggs` reads only grouping keys of `keys`, and replaces each argument
    /// with the key it names, so lowering finds the key's position.
    pub fn check_grouping(&mut self, keys: &[ExprId], aggs: &[ExprId]) -> Result<()> {
        for a in aggs {
            let ExprKind::Call { function, args, .. } = &self.tree.expr(*a).kind else {
                continue;
            };
            if !std::ptr::eq(*function, &crate::functions::GROUPING) {
                continue;
            }
            let mut mapped = Vec::with_capacity(args.len());
            for x in args.clone() {
                match keys.iter().find(|k| self.same(**k, x)) {
                    Some(k) => mapped.push(*k),
                    None => {
                        return Err(self.err(
                            Code::Qry0009,
                            self.span_of(x),
                            format!(
                                "GROUPING's argument {} isn't a grouping key of its query",
                                self.text(self.span_of(x))
                            ),
                        ));
                    }
                }
            }
            if let ExprKind::Call { args, .. } = &mut self.tree.expr_mut(*a).kind {
                *args = mapped;
            }
        }
        Ok(())
    }

    fn json_output(
        &self,
        o: &Option<ast::JsonOutputType>,
        default: Type,
        span: Span,
    ) -> Result<Type> {
        match o {
            None => Ok(default),
            Some(t) => {
                let words: Vec<&str> = t.words.iter().map(|k| k.text()).collect();
                let text = words.join(" ");
                Type::parse(&text)
                    .map_err(|e| self.type_error(span, format!("{text} isn't a type: {e}")))
            }
        }
    }

    fn json_context(&mut self, c: &ast::JsonContext, cx: Cx) -> Result<ExprId> {
        let e = self.expr(c.expr, cx)?;
        match self.ty(e).clone() {
            Ty::Known(Type::Json | Type::Document | Type::Text) => Ok(e),
            Ty::Unknown => {
                self.set_type(e, &Type::Text);
                Ok(e)
            }
            Ty::Known(t) => Err(self.type_error(
                self.span_of(e),
                format!(
                    "a SQL/JSON function needs JSON, a DOCUMENT or text, found {}",
                    t.name()
                ),
            )),
        }
    }

    fn json_path_arg(&mut self, p: ast::Id<ast::Expr>, cx: Cx) -> Result<ExprId> {
        let e = self.expr(p, cx)?;
        self.coerce(e, &Type::Text)
    }

    fn passing(&mut self, ps: &[(ast::Id<ast::Expr>, ast::Ident)], cx: Cx) -> Result<Vec<ExprId>> {
        let mut out = Vec::new();
        for (e, _) in ps {
            let x = self.expr(*e, cx)?;
            if *self.ty(x) == Ty::Unknown {
                self.set_type(x, &Type::Text);
            }
            out.push(x);
        }
        Ok(out)
    }

    /// A `JSON_TABLE` path: a text literal or a parameter, as a `TEXT` expression.
    pub(crate) fn json_table_path(&mut self, p: &ast::JsonTablePath, span: Span) -> Result<ExprId> {
        let e = match p {
            ast::JsonTablePath::String(l) => {
                let at = match (l.parts.first(), l.parts.last()) {
                    (Some(a), Some(b)) => Span {
                        start: a.start,
                        end: b.end,
                    },
                    _ => span,
                };
                self.literal(l, at)?
            }
            ast::JsonTablePath::Param(prm) => {
                let i = self.param(prm, span)?;
                let ty = self.params[i].ty.clone();
                self.mk(ExprKind::Param(i), ty, true, span)
            }
        };
        self.coerce(e, &Type::Text)
    }

    /// Binds `ON EMPTY` and `ON ERROR` behaviors into `d`, returning their `DEFAULT` expressions in order.
    pub(crate) fn behaviors(
        &mut self,
        bs: &[ast::JsonBehavior],
        to: &Type,
        cx: Cx,
        d: &mut JsonDetail,
    ) -> Result<Vec<ExprId>> {
        let mut out = Vec::new();
        for b in bs {
            let on = match b.kind.text() {
                "DEFAULT" => match b.default {
                    Some(x) => {
                        let e = self.expr(x, cx)?;
                        let e = self.coerce(e, to)?;
                        out.push(e);
                        JsonOn::Default(e)
                    }
                    None => JsonOn::Null,
                },
                "NULL" => JsonOn::Null,
                "EMPTY" => match b.empty.as_ref().map(|k| k.text()) {
                    Some("OBJECT") => JsonOn::EmptyObject,
                    _ => JsonOn::EmptyArray,
                },
                "TRUE" => JsonOn::True,
                "FALSE" => JsonOn::False,
                "UNKNOWN" => JsonOn::Unknown,
                _ => JsonOn::Error,
            };
            if b.on.text() == "EMPTY" {
                d.on_empty = Some(on);
            } else {
                d.on_error = Some(on);
            }
        }
        Ok(out)
    }

    /// The `PASSING` names into `d`, and the values.
    fn passing_detail(
        &mut self,
        ps: &[(ast::Id<ast::Expr>, ast::Ident)],
        cx: Cx,
        d: &mut JsonDetail,
    ) -> Result<Vec<ExprId>> {
        d.passing = ps.iter().map(|(_, n)| n.value.to_string()).collect();
        self.passing(ps, cx)
    }

    fn json_value(&mut self, v: ast::Id<ast::Expr>, cx: Cx) -> Result<ExprId> {
        let e = self.expr(v, cx)?;
        if *self.ty(e) == Ty::Unknown {
            self.set_type(e, &Type::Text);
        }
        Ok(e)
    }

    fn json(&mut self, j: ast::Id<ast::JsonFunction>, span: Span, cx: Cx) -> Result<ExprId> {
        use ast::JsonFunction as J;
        let ast = self.ast;
        let mut d = JsonDetail::default();
        let (name, args, ty, aggregate): (&'static str, Vec<ExprId>, Type, bool) = match &ast[j] {
            J::Value {
                context,
                path,
                passing,
                returning,
                behaviors,
            } => {
                let c = self.json_context(context, cx)?;
                if context.format_json {
                    d.format_json.push(c);
                }
                let mut a = vec![c, self.json_path_arg(*path, cx)?];
                a.extend(self.passing_detail(passing, cx, &mut d)?);
                let t = match returning {
                    Some(t) => self.ast_type(*t)?,
                    None => Type::Text,
                };
                a.extend(self.behaviors(behaviors, &t, cx, &mut d)?);
                ("JSON_VALUE", a, t, false)
            }
            J::Query {
                context,
                path,
                passing,
                returning,
                wrapper,
                quotes,
                behaviors,
            } => {
                let c = self.json_context(context, cx)?;
                if context.format_json {
                    d.format_json.push(c);
                }
                let mut a = vec![c, self.json_path_arg(*path, cx)?];
                a.extend(self.passing_detail(passing, cx, &mut d)?);
                let t = self.json_output(returning, Type::Document, span)?;
                a.extend(self.behaviors(behaviors, &t, cx, &mut d)?);
                d.wrapper = wrapper.as_ref().map(wrapper_word);
                d.keep_quotes = quotes.as_ref().map(|q| q.keep);
                ("JSON_QUERY", a, t, false)
            }
            J::Exists {
                context,
                path,
                passing,
                behavior,
            } => {
                let c = self.json_context(context, cx)?;
                if context.format_json {
                    d.format_json.push(c);
                }
                let mut a = vec![c, self.json_path_arg(*path, cx)?];
                a.extend(self.passing_detail(passing, cx, &mut d)?);
                a.extend(self.behaviors(behavior.as_slice(), &Type::Boolean, cx, &mut d)?);
                ("JSON_EXISTS", a, Type::Boolean, false)
            }
            J::Object { members, options } => {
                let mut a = Vec::new();
                for m in members {
                    let k = self.expr(m.key, cx)?;
                    a.push(self.coerce(k, &Type::Text)?);
                    let v = self.json_value(m.value, cx)?;
                    if m.format_json {
                        d.format_json.push(v);
                    }
                    a.push(v);
                }
                json_options(options, &mut d);
                let t = self.json_output(&options.returning, Type::Document, span)?;
                ("JSON_OBJECT", a, t, false)
            }
            J::Array { elements, options } => {
                let mut a = Vec::new();
                for (e, f) in elements {
                    let v = self.json_value(*e, cx)?;
                    if *f {
                        d.format_json.push(v);
                    }
                    a.push(v);
                }
                json_options(options, &mut d);
                let t = self.json_output(&options.returning, Type::Document, span)?;
                ("JSON_ARRAY", a, t, false)
            }
            J::ArrayQuery { query, returning } => {
                let r = self.subquery(*query)?;
                self.one_column(r, span)?;
                let t = self.json_output(returning, Type::Document, span)?;
                return Ok(self.mk(
                    ExprKind::Subquery {
                        kind: SubqueryKind::Array,
                        rel: r,
                        operand: None,
                    },
                    Ty::Known(t),
                    false,
                    span,
                ));
            }
            J::ObjectAgg { member, options } => {
                self.json_aggregate_allowed(span, cx)?;
                let inner = Cx {
                    aggregates: false,
                    windows: false,
                    in_aggregate: true,
                    ..cx
                };
                let k = self.expr(member.key, inner)?;
                let v = self.json_value(member.value, inner)?;
                if member.format_json {
                    d.format_json.push(v);
                }
                let a = vec![self.coerce(k, &Type::Text)?, v];
                json_options(options, &mut d);
                let t = self.json_output(&options.returning, Type::Document, span)?;
                ("JSON_OBJECTAGG", a, t, true)
            }
            J::ArrayAgg {
                expr,
                format_json,
                order_by,
                options,
            } => {
                self.json_aggregate_allowed(span, cx)?;
                let inner = Cx {
                    aggregates: false,
                    windows: false,
                    in_aggregate: true,
                    ..cx
                };
                let v = self.json_value(*expr, inner)?;
                if *format_json {
                    d.format_json.push(v);
                }
                let mut a = vec![v];
                let keys = self.sort_keys(order_by, inner)?;
                a.extend(keys.iter().map(|k| k.expr));
                d.order_by = keys;
                json_options(options, &mut d);
                let t = self.json_output(&options.returning, Type::Document, span)?;
                ("JSON_ARRAYAGG", a, t, true)
            }
            J::Serialize {
                expr,
                format_json,
                returning,
            } => {
                let v = self.expr(*expr, cx)?;
                if *format_json {
                    d.format_json.push(v);
                }
                let t = self.json_output(returning, Type::Text, span)?;
                ("JSON_SERIALIZE", vec![v], t, false)
            }
            J::Scalar(e) => {
                let a = vec![self.json_value(*e, cx)?];
                ("JSON_SCALAR", a, Type::Document, false)
            }
            J::Parse {
                expr,
                format_json,
                unique_keys,
            } => {
                let e = self.expr(*expr, cx)?;
                let v = self.coerce(e, &Type::Text)?;
                if *format_json {
                    d.format_json.push(v);
                }
                d.unique_keys = *unique_keys;
                ("JSON", vec![v], Type::Document, false)
            }
        };
        let e = self.op(
            Op::Json {
                name,
                detail: Box::new(d),
            },
            args,
            Ty::Known(ty),
            span,
        );
        if aggregate {
            self.tree.expr_mut(e).nullable = true;
            self.aggregates.push(e);
        }
        Ok(e)
    }

    fn json_aggregate_allowed(&self, span: Span, cx: Cx) -> Result<()> {
        if !cx.aggregates || cx.in_aggregate {
            return Err(self.err(
                Code::Qry0006,
                span,
                "a JSON aggregate is used where aggregates aren't allowed",
            ));
        }
        Ok(())
    }
}

/// The bound comparison of an AST operator.
pub(crate) fn comparison(op: BinaryOp) -> Option<Op> {
    Some(match op {
        BinaryOp::Eq => Op::Eq,
        BinaryOp::NotEq | BinaryOp::BangEq => Op::NotEq,
        BinaryOp::Lt => Op::Lt,
        BinaryOp::Gt => Op::Gt,
        BinaryOp::LtEq => Op::LtEq,
        BinaryOp::GtEq => Op::GtEq,
        _ => return None,
    })
}

/// `WITHOUT`, `CONDITIONAL` or `UNCONDITIONAL`: `WITH ARRAY WRAPPER` alone is unconditional.
pub(crate) fn wrapper_word(w: &ast::JsonWrapper) -> String {
    match (&w.with, w.condition.as_ref().map(|k| k.text())) {
        (false, _) => "WITHOUT".into(),
        (true, Some("CONDITIONAL")) => "CONDITIONAL".into(),
        (true, _) => "UNCONDITIONAL".into(),
    }
}

fn json_options(o: &ast::JsonOptions, d: &mut JsonDetail) {
    d.null_on_null = o.null_on_null;
    d.unique_keys = o.unique_keys;
}
