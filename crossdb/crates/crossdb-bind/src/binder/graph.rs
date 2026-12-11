//! Graphs: patterns and their variables, the pipe `MATCH`, SQL/PGQ `GRAPH_TABLE`, and GQL programs.

use std::sync::Arc;

use crossdb_catalog::{ElementTable, Ident, PropertyGraph};
use crossdb_crossql::ast::{self, GqlPart, LabelExpr, PathExpr};
use crossdb_crossql::span::Span;
use crossdb_types::ty::Type;

use super::{Binder, Cx, Entry, Result, Scope, ident};
use crate::bound::{
    Column, ExprId, GraphAction, GraphItem, InsertElement, Kind, Model, Op, PatternElement, RelId,
    RelOp, SetKind,
};
use crate::error::Code;
use crate::types::Ty;

/// A pattern element while its pattern is bound.
struct Element {
    variable: Option<Ident>,
    edge: bool,
    /// Inside a quantified path: the variable is a list (a group variable).
    group: bool,
    labels: Vec<String>,
    tables: Vec<usize>,
    filler: Option<ast::ElementFiller>,
    /// Its column in the match relation.
    column: usize,
}

impl Binder<'_> {
    /// The graph a `MATCH` with no `ON` or `USE` reads: the session graph, or `CQ-GRAPH-0002` at `span`.
    pub fn default_graph(&self, span: Span) -> Result<Arc<PropertyGraph>> {
        match &self.session.graph {
            Some(g) => self.graph_named(&g.clone(), span),
            None => Err(self.err(
                Code::Graph0002,
                span,
                "MATCH has no graph: give MATCH ON, USE, or a session graph",
            )),
        }
    }

    /// Whether element table `t` satisfies label expression `le` (an unknown label matches nothing, decision 30).
    fn label_matches(&self, le: ast::Id<LabelExpr>, t: &ElementTable) -> bool {
        match &self.ast[le] {
            LabelExpr::Name(n) => t.has_label(&ident(n)),
            LabelExpr::Wildcard => true,
            LabelExpr::Not(x) => !self.label_matches(*x, t),
            LabelExpr::And(xs) => xs.iter().all(|x| self.label_matches(*x, t)),
            LabelExpr::Or(xs) => xs.iter().any(|x| self.label_matches(*x, t)),
        }
    }

    /// The labels a result column carries: the label when the pattern names exactly one.
    fn model_labels(&self, le: Option<ast::Id<LabelExpr>>) -> Vec<String> {
        match le.map(|l| &self.ast[l]) {
            Some(LabelExpr::Name(n)) => vec![n.value.to_string()],
            _ => Vec::new(),
        }
    }

    /// Collects a path expression's elements in order.
    fn elements(
        &self,
        g: &PropertyGraph,
        p: ast::Id<PathExpr>,
        group: bool,
        out: &mut Vec<Element>,
        paths: &mut Vec<(Ident, Vec<usize>, Span)>,
    ) {
        let start = out.len();
        let push =
            |b: &Self, out: &mut Vec<Element>, filler: Option<&ast::ElementFiller>, edge: bool| {
                let list = if edge { &g.edges } else { &g.vertices };
                let le = filler.and_then(|f| f.labels);
                let tables = (0..list.len())
                    .filter(|&i| le.is_none_or(|l| b.label_matches(l, &list[i])))
                    .collect();
                out.push(Element {
                    variable: filler.and_then(|f| f.variable.as_ref()).map(ident),
                    edge,
                    group,
                    labels: b.model_labels(le),
                    tables,
                    filler: filler.cloned(),
                    column: 0,
                });
            };
        match &self.ast[p] {
            PathExpr::Union { terms, .. } => terms
                .iter()
                .for_each(|t| self.elements(g, *t, group, out, paths)),
            PathExpr::Concat(xs) => xs
                .iter()
                .for_each(|t| self.elements(g, *t, group, out, paths)),
            PathExpr::Quantified { inner, .. } => self.elements(g, *inner, true, out, paths),
            PathExpr::Node(f) => push(self, out, Some(f), false),
            PathExpr::Edge { filler, .. } => push(self, out, filler.as_ref(), true),
            PathExpr::SimplifiedEdge { .. } => push(self, out, None, true),
            PathExpr::Parenthesized { variable, expr, .. } => {
                self.elements(g, *expr, group, out, paths);
                if let Some(v) = variable {
                    paths.push((ident(v), (start..out.len()).collect(), v.span));
                }
            }
        }
    }

    /// Binds a graph pattern over `g`, correlated with `input` when given. Its variables join the current scope;
    /// the relation's columns are the input's, then one per element (unnamed for anonymous ones), then the paths.
    fn match_rel(
        &mut self,
        g: &Arc<PropertyGraph>,
        pattern: ast::Id<ast::GraphPattern>,
        input: Option<RelId>,
        optional: bool,
        span: Span,
    ) -> Result<RelId> {
        let ast = self.ast;
        let gp = &ast[pattern];
        let mut cols: Vec<Column> = input.map(|r| self.columns(r).to_vec()).unwrap_or_default();
        let m = self.rel(
            RelOp::Match {
                graph: g.clone(),
                elements: Vec::new(),
                optional,
            },
            input.into_iter().collect(),
            vec![],
            vec![],
            span,
        );
        let mut elements: Vec<Element> = Vec::new();
        let mut paths: Vec<(Ident, Vec<usize>, Span)> = Vec::new();
        for pp in &gp.paths {
            let p = &ast[*pp];
            let start = elements.len();
            self.elements(g, p.expr, false, &mut elements, &mut paths);
            if let Some(v) = &p.variable {
                paths.push((ident(v), (start..elements.len()).collect(), v.span));
            }
        }
        let gname = g.name.to_string();
        // Variables: a repeated name is the same element; a name the step can already see is CQ-GRAPH-0005, unless
        // it is a graph element variable bound before (GQL's linear composition).
        let mut bound: Vec<(Ident, usize)> = Vec::new();
        for k in 0..elements.len() {
            let Some(v) = elements[k].variable.clone() else {
                let ty = if elements[k].edge {
                    Type::Edge
                } else {
                    Type::Node
                };
                elements[k].column = cols.len();
                cols.push(Column {
                    name: None,
                    qualifier: None,
                    ty,
                    nullable: optional,
                    collation: None,
                    model: Model {
                        graph: Some(gname.clone()),
                        labels: elements[k].labels.clone(),
                    },
                });
                continue;
            };
            let vspan = elements[k]
                .filler
                .as_ref()
                .and_then(|f| f.variable.as_ref())
                .map_or(span, |i| i.span);
            if let Some(&(_, first)) = bound.iter().find(|(n, _)| n.matches(&v)) {
                if elements[first].edge != elements[k].edge {
                    return Err(self.kind_clash(&v, elements[first].edge, vspan));
                }
                let keep: Vec<usize> = elements[first]
                    .tables
                    .iter()
                    .copied()
                    .filter(|t| elements[k].tables.contains(t))
                    .collect();
                elements[first].tables = keep;
                elements[k].column = elements[first].column;
                continue;
            }
            // A visible name.
            let mut earlier = None;
            for (s, scope) in self.scopes.iter().enumerate().rev() {
                if let Some(i) = scope.entries.iter().position(|e| {
                    e.name.as_ref().is_some_and(|x| x.matches(&v))
                        || e.qualifier.as_ref().is_some_and(|x| x.matches(&v))
                }) {
                    earlier = Some((s, i));
                    break;
                }
            }
            if let Some((s, i)) = earlier {
                let e = &self.scopes[s].entries[i];
                let is_element = e.name.as_ref().is_some_and(|x| x.matches(&v))
                    && matches!(e.col.ty, Type::Node | Type::Edge);
                if !is_element {
                    return Err(self.err(
                        Code::Graph0005,
                        vspan,
                        format!("the pattern variable {v} has the name of a column or alias the step can see"),
                    ));
                }
                if (e.col.ty == Type::Edge) != elements[k].edge {
                    return Err(self.kind_clash(&v, e.col.ty == Type::Edge, vspan));
                }
                if let Some((_, t)) = &e.elems {
                    let keep: Vec<usize> = elements[k]
                        .tables
                        .iter()
                        .copied()
                        .filter(|x| t.contains(x))
                        .collect();
                    elements[k].tables = keep;
                }
                // The new binding of the same element replaces the older one in the working scope.
                if s + 1 == self.scopes.len() {
                    self.scopes[s].entries.remove(i);
                }
            }
            let ty = match (elements[k].edge, elements[k].group) {
                (false, false) => Type::Node,
                (true, false) => Type::Edge,
                (false, true) => Type::Array(Box::new(Type::Node)),
                (true, true) => Type::Array(Box::new(Type::Edge)),
            };
            elements[k].column = cols.len();
            let col = Column {
                name: Some(v.clone()),
                qualifier: None,
                ty,
                nullable: optional,
                collation: None,
                model: Model {
                    graph: Some(gname.clone()),
                    labels: elements[k].labels.clone(),
                },
            };
            bound.push((v.clone(), k));
            cols.push(col);
        }
        for (v, members, vspan) in &paths {
            if bound.iter().any(|(n, _)| n.matches(v)) {
                return Err(self.err(
                    Code::Graph0004,
                    *vspan,
                    format!("{v} names both a path and an element"),
                ));
            }
            let mut labels: Vec<String> = Vec::new();
            for &k in members {
                for l in &elements[k].labels {
                    if !labels.contains(l) {
                        labels.push(l.clone());
                    }
                }
            }
            cols.push(Column {
                name: Some(v.clone()),
                qualifier: None,
                ty: Type::Path,
                nullable: optional,
                collation: None,
                model: Model {
                    graph: Some(gname.clone()),
                    labels,
                },
            });
        }
        self.tree.rel_mut(m).columns = cols.clone();
        // The variables join the scope, with the element tables they can come from.
        for (v, k) in &bound {
            let c = elements[*k].column;
            let e = Entry {
                name: Some(v.clone()),
                qualifier: None,
                rel: m,
                index: c,
                col: cols[c].clone(),
                hidden: false,
                table: None,
                elems: Some((g.clone(), elements[*k].tables.clone())),
            };
            self.scope_mut().entries.push(e);
        }
        for (i, c) in cols.iter().enumerate().skip(cols.len() - paths.len()) {
            let e = Entry {
                name: c.name.clone(),
                qualifier: None,
                rel: m,
                index: i,
                col: c.clone(),
                hidden: false,
                table: None,
                elems: None,
            };
            self.scope_mut().entries.push(e);
        }
        // Element filters: property maps and WHERE, then the pattern's WHERE.
        let mut conds = Vec::new();
        for el in &elements {
            let Some(f) = el.filler.clone() else {
                continue;
            };
            let c = el.column;
            let base = self.output_ref(m, c, span);
            if let Some(props) = &f.properties {
                for (p, v) in props {
                    let prop = self.element_property(base, g, &el.tables, el.edge, p)?;
                    let val = self.expr(*v, Cx::plain())?;
                    let pspan = p.span.to(self.span_of(val));
                    let (es, _) = self.unify(&[prop, val], pspan, true)?;
                    conds.push(self.op(Op::Eq, es, Ty::Known(Type::Boolean), pspan));
                }
            }
            if let Some(w) = f.where_ {
                conds.push(self.boolean(w, Cx::plain())?);
            }
        }
        for pp in &gp.paths {
            self.path_filters(ast[*pp].expr, &mut conds)?;
        }
        if let Some(w) = gp.where_ {
            conds.push(self.boolean(w, Cx::plain())?);
        }
        let list = elements
            .iter()
            .map(|e| PatternElement {
                variable: e.variable.clone(),
                edge: e.edge,
                labels: e.labels.clone(),
                tables: e
                    .tables
                    .iter()
                    .map(|t| {
                        if e.edge {
                            g.edges[*t].alias.clone()
                        } else {
                            g.vertices[*t].alias.clone()
                        }
                    })
                    .collect(),
            })
            .collect();
        let r = self.tree.rel_mut(m);
        r.exprs = conds;
        if let RelOp::Match { elements, .. } = &mut r.op {
            *elements = list;
        }
        Ok(m)
    }

    /// The `WHERE` of parenthesized path patterns.
    fn path_filters(&mut self, p: ast::Id<PathExpr>, conds: &mut Vec<ExprId>) -> Result<()> {
        let ast = self.ast;
        match &ast[p] {
            PathExpr::Union { terms: xs, .. } | PathExpr::Concat(xs) => {
                for x in xs {
                    self.path_filters(*x, conds)?;
                }
            }
            PathExpr::Quantified { inner, .. } => self.path_filters(*inner, conds)?,
            PathExpr::Parenthesized { expr, where_, .. } => {
                self.path_filters(*expr, conds)?;
                if let Some(w) = where_ {
                    conds.push(self.boolean(*w, Cx::plain())?);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn kind_clash(&self, v: &Ident, was_edge: bool, span: Span) -> crate::error::BindError {
        let (was, now) = if was_edge {
            ("an edge", "a node")
        } else {
            ("a node", "an edge")
        };
        self.err(
            Code::Graph0004,
            span,
            format!("{v} is bound to {was} and used as {now}"),
        )
    }

    /// `element.property` for a pattern element's property map.
    fn element_property(
        &mut self,
        base: ExprId,
        g: &Arc<PropertyGraph>,
        tables: &[usize],
        edge: bool,
        p: &ast::Ident,
    ) -> Result<ExprId> {
        let f = ident(p);
        let list = if edge { &g.edges } else { &g.vertices };
        let mut ty: Option<Type> = None;
        for &i in tables {
            if let Some(pr) = list[i].property(&f) {
                ty = Some(match ty {
                    None => pr.ty.clone(),
                    Some(t) => crate::types::common(&t, &pr.ty).unwrap_or(t),
                });
            }
        }
        let t = ty
            .ok_or_else(|| self.err(Code::Name0002, p.span, format!("no property is named {f}")))?;
        let span = p.span;
        Ok(self.op(Op::Member(f.text), vec![base], Ty::Known(t), span))
    }

    /// The pipe's `MATCH` and `EXISTS { MATCH ... }`: the input's columns and the pattern's named variables.
    pub fn pattern_rel(
        &mut self,
        g: &Arc<PropertyGraph>,
        pattern: ast::Id<ast::GraphPattern>,
        input: Option<RelId>,
        optional: bool,
        span: Span,
    ) -> Result<RelId> {
        let m = self.match_rel(g, pattern, input, optional, span)?;
        let named: Vec<usize> = self
            .columns(m)
            .iter()
            .enumerate()
            .filter(|(_, c)| c.name.is_some())
            .map(|(i, _)| i)
            .collect();
        if named.len() == self.columns(m).len() {
            return Ok(m);
        }
        let mut exprs = Vec::new();
        let mut cols = Vec::new();
        for i in named {
            exprs.push(self.output_ref(m, i, span));
            cols.push(self.columns(m)[i].clone());
        }
        Ok(self.rel(
            RelOp::Project { distinct: false },
            vec![m],
            exprs,
            cols,
            span,
        ))
    }

    /// SQL/PGQ `GRAPH_TABLE (g MATCH pattern COLUMNS (...))`.
    pub fn graph_table(&mut self, t: ast::Id<ast::GraphTable>, span: Span) -> Result<RelId> {
        let ast = self.ast;
        let gt = &ast[t];
        let g = self.graph_ref(&gt.graph)?;
        self.with_scope(Scope::default(), |b| {
            let m = b.match_rel(&g, gt.pattern, None, false, span)?;
            let mut exprs = Vec::new();
            let mut cols = Vec::new();
            for (e, alias) in &gt.columns {
                let x = b.expr(*e, Cx::plain())?;
                if *b.ty(x) == Ty::Unknown {
                    b.set_type(x, &Type::Text);
                }
                let n = alias.as_ref().map(ident).or_else(|| b.derived_name(*e));
                cols.push(b.column_of(x, n));
                exprs.push(x);
            }
            Ok(b.rel(
                RelOp::Project { distinct: false },
                vec![m],
                exprs,
                cols,
                span,
            ))
        })
    }

    // -----------------------------------------------------------------------------------------------------------
    // GQL

    /// A GQL program statement.
    pub fn gql_statement(&mut self, p: ast::Id<ast::GqlProgram>) -> Result<(Kind, Option<RelId>)> {
        let ast = self.ast;
        let prog = &ast[p];
        let changes = self.graph_changes;
        let mut graph = None;
        self.gql_bindings(&prog.bindings, &mut graph)?;
        let r = self.gql_block(&prog.block, &mut graph)?;
        let r = if prog.pipes.is_empty() {
            r
        } else {
            self.pipes(r, &prog.pipes, true, graph)?
        };
        let kind = if self.graph_changes > changes {
            Kind::Change
        } else {
            Kind::Query
        };
        Ok((kind, Some(r)))
    }

    /// `VALUE { ... }` and `EXISTS { ... }` bodies.
    pub fn gql_body(&mut self, body: &ast::GqlProcedureBody) -> Result<RelId> {
        let mut graph = None;
        self.gql_bindings(&body.bindings, &mut graph)?;
        self.gql_block(&body.block, &mut graph)
    }

    fn gql_bindings(
        &mut self,
        bindings: &[ast::BindingDefinition],
        graph: &mut Option<Arc<PropertyGraph>>,
    ) -> Result<()> {
        for b in bindings {
            match b {
                ast::BindingDefinition::Graph { graph: r, .. } => *graph = Some(self.graph_ref(r)?),
                ast::BindingDefinition::Table { body, .. } => {
                    self.gql_body(body)?;
                }
                ast::BindingDefinition::Value { ty, value, .. } => {
                    let x = self.expr(*value, Cx::plain())?;
                    if let Some(t) = ty {
                        let t = self.ast_type(*t)?;
                        self.coerce(x, &t)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn gql_block(
        &mut self,
        block: &ast::GqlBlock,
        graph: &mut Option<Arc<PropertyGraph>>,
    ) -> Result<RelId> {
        let mut input: Option<RelId> = None;
        for seg in &block.segments {
            if let Some(i) = input
                && !seg.yield_.is_empty()
            {
                input = Some(self.gql_yield(i, &seg.yield_)?);
            }
            let mut r = self.gql_linear(&seg.first, input, graph)?;
            for (conj, parts) in &seg.rest {
                let rr = self.gql_linear(parts, input, graph)?;
                let span = self.tree.rel(r).span.to(self.tree.rel(rr).span);
                let (kind, all, word) = match conj {
                    ast::QueryConjunction::Set(op, q) => (
                        match op {
                            ast::SetOp::Union => SetKind::Union,
                            ast::SetOp::Except => SetKind::Except,
                            ast::SetOp::Intersect => SetKind::Intersect,
                        },
                        matches!(q, Some(ast::SetQuantifier::All)),
                        match op {
                            ast::SetOp::Union => "UNION",
                            ast::SetOp::Except => "EXCEPT",
                            ast::SetOp::Intersect => "INTERSECT",
                        },
                    ),
                    ast::QueryConjunction::Otherwise => (SetKind::Union, true, "OTHERWISE"),
                };
                let a = self.tree.rel(r).span;
                let b = self.tree.rel(rr).span;
                let op_span = self
                    .word_between(a.end.min(b.start), b.start, word)
                    .unwrap_or(span);
                r =
                    self.set_operation(kind, all, None, None, r, rr, op_span, span, Code::Qry0002)?;
            }
            input = Some(r);
        }
        Ok(input.expect("a GQL block has a segment"))
    }

    /// `NEXT YIELD a, b AS c`: the named columns of the previous result.
    fn gql_yield(&mut self, r: RelId, items: &[(ast::Ident, Option<ast::Ident>)]) -> Result<RelId> {
        let span = self.tree.rel(r).span;
        let mut exprs = Vec::new();
        let mut cols = Vec::new();
        for (n, a) in items {
            let i = ident(n);
            let k = self
                .columns(r)
                .iter()
                .position(|c| c.name.as_ref().is_some_and(|x| x.matches(&i)))
                .ok_or_else(|| {
                    self.err(Code::Name0002, n.span, format!("no column is named {i}"))
                })?;
            exprs.push(self.output_ref(r, k, n.span));
            let mut c = self.columns(r)[k].clone();
            if let Some(a) = a {
                c.name = Some(ident(a));
            }
            cols.push(c);
        }
        Ok(self.rel(
            RelOp::Project { distinct: false },
            vec![r],
            exprs,
            cols,
            span,
        ))
    }

    /// A GQL linear query: its parts in order over a working table that starts as `input` (or one empty row).
    fn gql_linear(
        &mut self,
        parts: &[ast::Id<GqlPart>],
        input: Option<RelId>,
        graph: &mut Option<Arc<PropertyGraph>>,
    ) -> Result<RelId> {
        let span = match (parts.first(), parts.last()) {
            (Some(a), Some(b)) => self.ast.span(*a).to(self.ast.span(*b)),
            _ => Span::new(0, 0),
        };
        let scope = match input {
            Some(r) => self.pipe_scope(r),
            None => Scope::default(),
        };
        let scope = Scope {
            pipe: false,
            ..scope
        };
        self.with_scope(scope, |b| {
            let mut rel = match input {
                Some(r) => r,
                None => b.rel(RelOp::OneRow, vec![], vec![], vec![], span),
            };
            for p in parts {
                rel = b.gql_part(rel, *p, graph)?;
            }
            Ok(rel)
        })
    }

    fn graph_for(
        &self,
        graph: &Option<Arc<PropertyGraph>>,
        span: Span,
    ) -> Result<Arc<PropertyGraph>> {
        match graph {
            Some(g) => Ok(g.clone()),
            None => self.default_graph(span),
        }
    }

    /// Replaces the working scope with `r`'s columns (after `RETURN`).
    fn rescope(&mut self, r: RelId) {
        let es = self.entries(r, None, None);
        self.scope_mut().entries = es;
    }

    /// Extends `rel` with one computed column, named `n`, and adds it to the scope.
    fn extend_one(&mut self, rel: RelId, x: ExprId, n: Ident, op: RelOp, span: Span) -> RelId {
        let mut cols = self.columns(rel).to_vec();
        cols.push(self.column_of(x, Some(n)));
        let r = self.rel(op, vec![rel], vec![x], cols, span);
        let es = self.entries(r, None, None);
        if let Some(e) = es.last() {
            self.scope_mut().entries.push(e.clone());
        }
        r
    }

    fn gql_part(
        &mut self,
        rel: RelId,
        p: ast::Id<GqlPart>,
        graph: &mut Option<Arc<PropertyGraph>>,
    ) -> Result<RelId> {
        let ast = self.ast;
        let span = self.ast.span(p);
        match &ast[p] {
            GqlPart::Use(r) => {
                *graph = Some(self.graph_ref(r)?);
                Ok(rel)
            }
            GqlPart::Match(ms) => {
                let g = self.graph_for(graph, span)?;
                self.match_rel(&g, ms.pattern, Some(rel), false, span)
            }
            GqlPart::OptionalMatch(list) => {
                let g = self.graph_for(graph, span)?;
                let mut r = rel;
                for ms in list {
                    r = self.match_rel(&g, ms.pattern, Some(r), true, span)?;
                }
                Ok(r)
            }
            GqlPart::Let(defs) => {
                let mut r = rel;
                for d in defs {
                    let (n, ty, v) = match d {
                        ast::LetDefinition::Value { name, ty, value } => (name, *ty, *value),
                        ast::LetDefinition::Plain { name, value } => (name, None, *value),
                    };
                    let mut x = self.expr(v, Cx::plain())?;
                    if let Some(t) = ty {
                        let t = self.ast_type(t)?;
                        x = self.coerce(x, &t)?;
                    } else if *self.ty(x) == Ty::Unknown {
                        self.set_type(x, &Type::Text);
                    }
                    r = self.extend_one(r, x, ident(n), RelOp::Let, span);
                }
                Ok(r)
            }
            GqlPart::For { var, source, with } => {
                let x = self.expr(*source, Cx::plain())?;
                let elem = match self.ty(x).clone() {
                    Ty::Known(Type::Array(t) | Type::Multiset(t)) => *t,
                    t => {
                        return Err(self.err(
                            Code::Type0001,
                            self.span_of(x),
                            format!("FOR needs a list, found {}", t.name()),
                        ));
                    }
                };
                let mut cols = self.columns(rel).to_vec();
                cols.push(Self::column(Some(ident(var)), elem, true));
                if let Some((_, o)) = with {
                    cols.push(Self::column(Some(ident(o)), Type::Int64, false));
                }
                let r = self.rel(
                    RelOp::Unnest {
                        ordinality: with.is_some(),
                        outer: false,
                    },
                    vec![rel],
                    vec![x],
                    cols,
                    span,
                );
                let n = self.columns(rel).len();
                let es = self.entries(r, None, None);
                self.scope_mut().entries.extend(es.into_iter().skip(n));
                Ok(r)
            }
            GqlPart::Filter(e) => {
                let c = self.boolean(*e, Cx::plain())?;
                Ok(self.filter(rel, c))
            }
            GqlPart::OrderBy(specs) => {
                let mut keys = Vec::new();
                for s in specs {
                    let e = self.expr(s.expr, Cx::plain())?;
                    self.sortable(e)?;
                    keys.push((e, s.ascending.unwrap_or(true), s.nulls_first));
                }
                Ok(self.sort(rel, keys))
            }
            GqlPart::Offset(e) => self.limit(rel, None, Some(*e), false),
            GqlPart::Limit(e) => self.limit(rel, Some(*e), None, false),
            GqlPart::Return(items) => {
                let r = self.gql_return(rel, items, span)?;
                self.rescope(r);
                Ok(r)
            }
            GqlPart::Finish => Ok(self.rel(RelOp::Finish, vec![rel], vec![], vec![], span)),
            GqlPart::Remove(items) => {
                let g = self.graph_for(graph, span)?;
                let mut gi = Vec::new();
                for it in items {
                    gi.push(match it {
                        ast::RemoveItem::Property { var, prop } => GraphItem::RemoveProperty {
                            var: self.element_variable(var)?,
                            property: ident(prop),
                        },
                        ast::RemoveItem::Label { var, label } => GraphItem::RemoveLabel {
                            var: self.element_variable(var)?,
                            label: ident(label),
                        },
                    });
                }
                Ok(self.graph_change(rel, &g, GraphAction::Remove, gi, None, vec![], span))
            }
            GqlPart::Delete { detach, items } => {
                let g = self.graph_for(graph, span)?;
                let mut es = Vec::new();
                let mut gi = Vec::new();
                for e in items {
                    let x = self.expr(*e, Cx::plain())?;
                    es.push(x);
                    gi.push(GraphItem::Delete(x));
                }
                let detach = detach.as_ref().map(|k| k.text() == "DETACH");
                Ok(self.graph_change(rel, &g, GraphAction::Delete, gi, detach, es, span))
            }
            GqlPart::Set(items) => {
                let g = self.graph_for(graph, span)?;
                let mut es = Vec::new();
                let mut gi = Vec::new();
                for it in items {
                    gi.push(match it {
                        ast::SetGraphItem::Property { var, prop, value } => {
                            let base = self.element_variable(var)?;
                            let (gg, tables, edge) = self.element_of(var)?;
                            let p = self.element_property(base, &gg, &tables, edge, prop)?;
                            let v = self.expr(*value, Cx::plain())?;
                            let t = self.ty(p).resolved();
                            let v = self.coerce(v, &t)?;
                            es.push(v);
                            GraphItem::SetProperty {
                                var: base,
                                property: ident(prop),
                                value: v,
                            }
                        }
                        ast::SetGraphItem::AllProperties { var, map } => {
                            let base = self.element_variable(var)?;
                            let mut properties = Vec::new();
                            for (n, v) in map {
                                let x = self.expr(*v, Cx::plain())?;
                                if *self.ty(x) == Ty::Unknown {
                                    self.set_type(x, &Type::Text);
                                }
                                es.push(x);
                                properties.push((ident(n), x));
                            }
                            GraphItem::SetAll {
                                var: base,
                                properties,
                            }
                        }
                        ast::SetGraphItem::Label { var, label } => GraphItem::SetLabel {
                            var: self.element_variable(var)?,
                            label: ident(label),
                        },
                    });
                }
                Ok(self.graph_change(rel, &g, GraphAction::Set, gi, None, es, span))
            }
            GqlPart::Insert(paths) => {
                let g = self.graph_for(graph, span)?;
                let mut es = Vec::new();
                let mut gi = Vec::new();
                for p in paths {
                    let mut path = Vec::new();
                    // Source order: a node, then edge and node in turn.
                    let mut seq = vec![(None, &p.nodes[0])];
                    for ((d, e), n) in p.edges.iter().zip(&p.nodes[1..]) {
                        seq.push((Some(*d), e));
                        seq.push((None, n));
                    }
                    for (dir, f) in seq {
                        let edge = dir.is_some();
                        let list = if edge { &g.edges } else { &g.vertices };
                        let tables: Vec<usize> = (0..list.len())
                            .filter(|&i| f.labels.is_none_or(|l| self.label_matches(l, &list[i])))
                            .collect();
                        // An inserted element must land in an element table (user decision 35).
                        if let Some(l) = f.labels
                            && tables.is_empty()
                        {
                            let kind = if edge { "edge" } else { "node" };
                            let at = self.ast.span(l);
                            return Err(self.err(
                                Code::Graph0006,
                                at,
                                format!(
                                    "no {kind} table of graph {} has the label {}",
                                    g.name,
                                    self.text(at)
                                ),
                            ));
                        }
                        let mut properties = Vec::new();
                        for (pname, v) in f.properties.iter().flatten() {
                            let x = self.expr(*v, Cx::plain())?;
                            let pi = ident(pname);
                            let t = tables
                                .iter()
                                .find_map(|&i| list[i].property(&pi).map(|p| p.ty.clone()));
                            match t {
                                Some(t) => {
                                    let x = self.coerce(x, &t)?;
                                    es.push(x);
                                    properties.push((pi, x));
                                }
                                None => {
                                    return Err(self.err(
                                        Code::Name0002,
                                        pname.span,
                                        format!("no property is named {pi}"),
                                    ));
                                }
                            }
                        }
                        path.push(InsertElement {
                            variable: f.variable.as_ref().map(ident),
                            direction: dir,
                            labels: self.label_set_names(f.labels),
                            properties,
                        });
                    }
                    gi.push(GraphItem::InsertPath(path));
                }
                Ok(self.graph_change(rel, &g, GraphAction::Insert, gi, None, es, span))
            }
            GqlPart::Call(c) | GqlPart::OptionalCall(c) => {
                let optional = matches!(&ast[p], GqlPart::OptionalCall(_));
                let inner = self.gql_body(&c.body)?;
                let kind = if optional {
                    crate::bound::JoinKind::Left
                } else {
                    crate::bound::JoinKind::Cross
                };
                let j = self.join_rels(rel, inner, kind, true, None, span);
                let n = self.columns(rel).len();
                let es = self.entries(inner, None, None);
                let _ = n;
                self.scope_mut().entries.extend(es);
                Ok(j)
            }
            GqlPart::Nested(body) => {
                let inner = self.gql_body(body)?;
                let j = self.join_rels(rel, inner, crate::bound::JoinKind::Cross, true, None, span);
                let es = self.entries(inner, None, None);
                self.scope_mut().entries.extend(es);
                Ok(j)
            }
        }
    }

    /// An `INSERT` label set's names: one name, or `&` between names.
    fn label_set_names(&self, le: Option<ast::Id<LabelExpr>>) -> Vec<Ident> {
        match le.map(|l| &self.ast[l]) {
            Some(LabelExpr::Name(n)) => vec![ident(n)],
            Some(LabelExpr::And(v)) => v
                .iter()
                .flat_map(|l| self.label_set_names(Some(*l)))
                .collect(),
            _ => Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn graph_change(
        &mut self,
        rel: RelId,
        g: &Arc<PropertyGraph>,
        action: GraphAction,
        items: Vec<GraphItem>,
        detach: Option<bool>,
        exprs: Vec<ExprId>,
        span: Span,
    ) -> RelId {
        self.graph_changes += 1;
        self.need(
            crate::bound::ObjectRef::Graph(g.name.to_string()),
            crate::bound::Action::Update,
            vec![],
            span,
        );
        self.rel(
            RelOp::GraphChange {
                graph: g.clone(),
                action,
                items,
                detach,
            },
            vec![rel],
            exprs,
            vec![],
            span,
        )
    }

    /// A bound element variable, as an expression.
    fn element_variable(&mut self, v: &ast::Ident) -> Result<ExprId> {
        let e = match self.lookup(None, &ident(v), v.span)? {
            super::expr::Found::Expr(e) => e,
            super::expr::Found::None => {
                return Err(self.err(
                    Code::Name0002,
                    v.span,
                    format!("no variable is named {}", ident(v)),
                ));
            }
        };
        match self.ty(e) {
            Ty::Known(Type::Node | Type::Edge) => Ok(e),
            t => Err(self.err(
                Code::Graph0004,
                v.span,
                format!("{} is {}, not a node or an edge", ident(v), t.name()),
            )),
        }
    }

    /// The graph, element tables and kind of element variable `v`.
    fn element_of(&self, v: &ast::Ident) -> Result<(Arc<PropertyGraph>, Vec<usize>, bool)> {
        let n = ident(v);
        for s in self.scopes.iter().rev() {
            if let Some(e) = s
                .entries
                .iter()
                .find(|e| e.elems.is_some() && e.name.as_ref().is_some_and(|x| x.matches(&n)))
            {
                let (g, t) = e.elems.clone().expect("checked");
                return Ok((g, t, e.col.ty == Type::Edge));
            }
        }
        Err(self.err(Code::Name0002, v.span, format!("no variable is named {n}")))
    }

    /// `RETURN`: items (with `GROUP BY` over their names, decision on GQL grouping) and `DISTINCT`.
    fn gql_return(&mut self, rel: RelId, ret: &ast::ReturnItems, span: Span) -> Result<RelId> {
        let ast::ReturnItems::Items {
            quantifier,
            items,
            group_by,
        } = ret
        else {
            return Ok(self.rel(
                RelOp::Project { distinct: false },
                vec![rel],
                vec![],
                vec![],
                span,
            ));
        };
        let saved = std::mem::take(&mut self.aggregates);
        let bound: Vec<(ExprId, Option<Ident>)> = match items {
            None => {
                let star = [ast::SelectItem::Star(span)];
                self.select_items(&star, Cx::projection())?
            }
            Some(list) => {
                let mut out = Vec::new();
                for (e, a) in list {
                    let x = self.expr(*e, Cx::projection())?;
                    if *self.ty(x) == Ty::Unknown {
                        self.set_type(x, &Type::Text);
                    }
                    out.push((x, a.as_ref().map(ident).or_else(|| self.derived_name(*e))));
                }
                out
            }
        };
        let aggs = std::mem::replace(&mut self.aggregates, saved);
        let mut items = bound;
        let mut rel = rel;
        if group_by.is_some() || !aggs.is_empty() {
            let mut keys: Vec<ExprId> = Vec::new();
            if let Some(g) = group_by {
                for el in &g.elements {
                    let ast::GroupingElement::Expr(e) = el else {
                        return Err(self.err(
                            Code::Qry0001,
                            span,
                            "GQL's GROUP BY takes names and expressions",
                        ));
                    };
                    // A RETURN alias names its item's expression (GQL 14.10).
                    let x = match &self.ast[*e] {
                        ast::Expr::Name(n) => match items
                            .iter()
                            .find(|(_, a)| a.as_ref().is_some_and(|a| a.matches(&ident(n))))
                        {
                            Some((x, _)) => *x,
                            None => self.expr(*e, Cx::plain())?,
                        },
                        _ => self.expr(*e, Cx::plain())?,
                    };
                    if !keys.iter().any(|k| self.same(*k, x)) {
                        keys.push(x);
                    }
                }
            }
            let agg = self.aggregate(rel, &keys, &aggs, vec![(0..keys.len()).collect()], span);
            for it in &mut items {
                it.0 = self.regroup(it.0, &keys, &aggs, agg, Code::Qry0001)?;
            }
            rel = agg;
        }
        let cols = self.item_columns(&items);
        let distinct = matches!(quantifier, Some(ast::SetQuantifier::Distinct));
        Ok(self.rel(
            RelOp::Project { distinct },
            vec![rel],
            items.into_iter().map(|i| i.0).collect(),
            cols,
            span,
        ))
    }
}
