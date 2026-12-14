//! Graphs: patterns and their variables, the pipe `MATCH`, SQL/PGQ `GRAPH_TABLE`, and GQL programs.

use std::sync::Arc;

use crossdb_catalog::{ElementTable, Ident, PropertyGraph};
use crossdb_crossql::ast::{self, GqlPart, LabelExpr, PathExpr, Simplified};
use crossdb_crossql::keywords::Kw;
use crossdb_crossql::span::Span;
use crossdb_types::ty::Type;

use super::{Binder, Cx, Entry, Result, Scope, ident};
use crate::bound::{
    Column, EdgeDirection, ExprId, ExprKind, GraphAction, GraphItem, GraphPattern, InsertElement,
    Kind, LabelTree, MatchMode, Model, Op, PathMode, PathPattern, PathPrefix, PathSearch,
    PatternElement, PatternTerm, RelId, RelOp, SetKind,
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
    label_tree: Option<LabelTree>,
    tables: Vec<usize>,
    filler: Option<ast::ElementFiller>,
    /// Its column in the match relation.
    column: usize,
}

/// A pattern term while its pattern is bound: paths by their index in the path list, and parenthesized `WHERE`s
/// not yet bound.
enum Term {
    Node(usize),
    Edge(usize, EdgeDirection),
    Concat(Vec<Term>),
    Union(Vec<Term>),
    Multiset(Vec<Term>),
    Quantified(Box<Term>, u64, Option<u64>, Span),
    Paren {
        path: Option<usize>,
        mode: Option<PathMode>,
        term: Box<Term>,
        where_: Option<ast::Id<ast::Expr>>,
    },
}

impl Term {
    /// A quantifier goes on an edge or a parenthesized path; anything else is wrapped in parentheses.
    fn quantifiable(self) -> Term {
        match self {
            Term::Edge(..) | Term::Paren { .. } => self,
            t => Term::Paren {
                path: None,
                mode: None,
                term: Box::new(t),
                where_: None,
            },
        }
    }

    /// The first unbounded quantifier not inside a parenthesized path with a restrictive mode (TRAIL, ACYCLIC,
    /// SIMPLE): such a quantifier needs a selective or restrictive path pattern (DB 18 decision 246).
    fn unguarded_unbounded(&self) -> Option<Span> {
        match self {
            Term::Node(_) | Term::Edge(..) => None,
            Term::Concat(ts) | Term::Union(ts) | Term::Multiset(ts) => {
                ts.iter().find_map(Term::unguarded_unbounded)
            }
            Term::Quantified(t, _, max, span) => match max {
                None => Some(*span),
                Some(_) => t.unguarded_unbounded(),
            },
            Term::Paren { mode, term, .. } => match mode {
                Some(m) if restrictive(*m) => None,
                _ => term.unguarded_unbounded(),
            },
        }
    }

    /// Joins terms in a row, flattening nested rows.
    fn concat(ts: Vec<Term>) -> Term {
        let mut out = Vec::new();
        for t in ts {
            match t {
                Term::Concat(xs) => out.extend(xs),
                t => out.push(t),
            }
        }
        if out.len() == 1 {
            out.pop().expect("one")
        } else {
            Term::Concat(out)
        }
    }
}

/// A path mode that bounds the paths it covers: every one but WALK.
fn restrictive(m: PathMode) -> bool {
    !matches!(m, PathMode::Walk)
}

/// A path search that selects a finite set of paths: every one but `ALL`.
fn selective(s: &PathSearch) -> bool {
    !matches!(s, PathSearch::All)
}

/// A path mode keyword.
fn path_mode(k: Kw) -> Option<PathMode> {
    match k {
        Kw::Walk => Some(PathMode::Walk),
        Kw::Trail => Some(PathMode::Trail),
        Kw::Simple => Some(PathMode::Simple),
        Kw::Acyclic => Some(PathMode::Acyclic),
        _ => None,
    }
}

/// A simplified path's direction override (DB 37 decision 32): `None` for the two forms with no rewrite.
fn override_direction(
    prefix: Option<EdgeDirection>,
    right: bool,
    outer: EdgeDirection,
) -> Option<EdgeDirection> {
    use EdgeDirection as D;
    match (prefix, right) {
        (None, false) => Some(outer),
        (None, true) => Some(D::Right),
        (Some(D::Left), false) => Some(D::Left),
        (Some(D::Left), true) => Some(D::LeftOrRight),
        (Some(D::Undirected), false) => Some(D::Undirected),
        (Some(D::Undirected), true) => Some(D::UndirectedOrRight),
        (Some(D::LeftOrUndirected), false) => Some(D::LeftOrUndirected),
        (Some(D::Any), false) => Some(D::Any),
        _ => None,
    }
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

    /// A label expression as a tree.
    fn label_tree(&self, le: ast::Id<LabelExpr>) -> LabelTree {
        match &self.ast[le] {
            LabelExpr::Name(n) => LabelTree::Name(ident(n)),
            LabelExpr::Wildcard => LabelTree::Wildcard,
            LabelExpr::Not(x) => LabelTree::Not(Box::new(self.label_tree(*x))),
            LabelExpr::And(xs) => LabelTree::And(xs.iter().map(|x| self.label_tree(*x)).collect()),
            LabelExpr::Or(xs) => LabelTree::Or(xs.iter().map(|x| self.label_tree(*x)).collect()),
        }
    }

    /// Whether element table `t` satisfies label tree `lt` (an unknown label matches nothing, decision 30).
    fn tree_matches(lt: &LabelTree, t: &ElementTable) -> bool {
        match lt {
            LabelTree::Name(n) => t.has_label(n),
            LabelTree::Wildcard => true,
            LabelTree::Not(x) => !Self::tree_matches(x, t),
            LabelTree::And(xs) => xs.iter().all(|x| Self::tree_matches(x, t)),
            LabelTree::Or(xs) => xs.iter().any(|x| Self::tree_matches(x, t)),
        }
    }

    /// Adds an element to `out`, with the element tables its labels allow, and returns its index.
    fn push_element(
        g: &PropertyGraph,
        out: &mut Vec<Element>,
        filler: Option<&ast::ElementFiller>,
        label_tree: Option<LabelTree>,
        labels: Vec<String>,
        edge: bool,
        group: bool,
    ) -> usize {
        let list = if edge { &g.edges } else { &g.vertices };
        let tables = (0..list.len())
            .filter(|&i| {
                label_tree
                    .as_ref()
                    .is_none_or(|l| Self::tree_matches(l, &list[i]))
            })
            .collect();
        out.push(Element {
            variable: filler.and_then(|f| f.variable.as_ref()).map(ident),
            edge,
            group,
            labels,
            label_tree,
            tables,
            filler: filler.cloned(),
            column: 0,
        });
        out.len() - 1
    }

    /// A graph quantifier's bounds: `CQ-GRAPH-0008` when the lower is above the upper.
    fn quantifier_bounds(
        &self,
        q: &ast::GraphQuantifier,
        span: Span,
    ) -> Result<(u64, Option<u64>)> {
        let (min, max) = match q {
            ast::GraphQuantifier::Star => (0, None),
            ast::GraphQuantifier::Plus => (1, None),
            ast::GraphQuantifier::Question => (0, Some(1)),
            ast::GraphQuantifier::Bounds { min, comma, max } => {
                let lo = match min {
                    Some(s) => self.bound_number(*s)?,
                    None => 0,
                };
                let hi = match (max, comma) {
                    (Some(s), _) => Some(self.bound_number(*s)?),
                    (None, true) => None,
                    (None, false) => Some(lo),
                };
                (lo, hi)
            }
        };
        if max.is_some_and(|m| m < min) {
            return Err(self.err(
                Code::Graph0008,
                span,
                format!("the quantifier's lower bound {min} is greater than its upper bound"),
            ));
        }
        Ok((min, max))
    }

    fn bound_number(&self, s: Span) -> Result<u64> {
        self.text(s).replace('_', "").parse::<u64>().map_err(|_| {
            self.err(
                Code::Run0002,
                s,
                format!(
                    "the number {} is out of range for a quantifier bound",
                    self.text(s)
                ),
            )
        })
    }

    /// The `|` and `|+|` of one list: `CQ-SYN-0008` when they are mixed (DB 37 decision 33).
    fn union_of(&self, terms: Vec<Term>, multiset: &[bool], span: Span) -> Result<Term> {
        if multiset.iter().any(|m| *m) && multiset.iter().any(|m| !*m) {
            return Err(self.err(
                Code::Syn0008,
                span,
                "a path pattern mixes | and |+| without parentheses: add parentheses",
            ));
        }
        Ok(if multiset.first().copied().unwrap_or(false) {
            Term::Multiset(terms)
        } else {
            Term::Union(terms)
        })
    }

    /// Rewrites a simplified path pattern into edge patterns (DB 37 decision 32; wiki CrossDB-CrossQL-Reference,
    /// "Path patterns").
    fn simplified(
        &self,
        g: &PropertyGraph,
        x: ast::Id<Simplified>,
        dir: EdgeDirection,
        group: bool,
        out: &mut Vec<Element>,
    ) -> Result<Term> {
        let span = self.ast.span(x);
        let no_rewrite = |why: &str| {
            self.err(
                Code::Graph0007,
                span,
                format!("this simplified path pattern has no rewrite into edge patterns: {why}"),
            )
        };
        match &self.ast[x] {
            Simplified::Union { terms, multiset } => {
                let mut ts = Vec::new();
                for t in terms {
                    ts.push(self.simplified(g, *t, dir, group, out)?);
                }
                self.union_of(ts, multiset, span)
            }
            Simplified::Concat(xs) => {
                let mut ts = Vec::new();
                for t in xs {
                    ts.push(self.simplified(g, *t, dir, group, out)?);
                }
                Ok(Term::concat(ts))
            }
            Simplified::Conjunction(xs) => {
                let mut parts = Vec::new();
                for t in xs {
                    match &self.ast[*t] {
                        Simplified::Tertiary {
                            prefix: None,
                            negated,
                            label: Some(l),
                            group: None,
                            right: false,
                        } => {
                            let n = LabelTree::Name(ident(l));
                            parts.push(if *negated {
                                LabelTree::Not(Box::new(n))
                            } else {
                                n
                            });
                        }
                        _ => {
                            return Err(no_rewrite(
                                "each operand of & is a label or !label, with no direction or quantifier",
                            ));
                        }
                    }
                }
                let k = Self::push_element(
                    g,
                    out,
                    None,
                    Some(LabelTree::And(parts)),
                    vec![],
                    true,
                    group,
                );
                Ok(Term::Edge(k, dir))
            }
            Simplified::Quantified { inner, quantifier } => {
                let (min, max) = self.quantifier_bounds(quantifier, span)?;
                let t = self.simplified(g, *inner, dir, true, out)?;
                Ok(Term::Quantified(Box::new(t.quantifiable()), min, max, span))
            }
            Simplified::Tertiary {
                prefix,
                negated,
                label,
                group: inner,
                right,
            } => {
                let d = override_direction(*prefix, *right, dir)
                    .ok_or_else(|| no_rewrite("-x> and <~x> aren't direction overrides"))?;
                if let Some(l) = label {
                    let n = LabelTree::Name(ident(l));
                    let (tree, labels) = if *negated {
                        (LabelTree::Not(Box::new(n)), vec![])
                    } else {
                        (n, vec![l.value.to_string()])
                    };
                    let k = Self::push_element(g, out, None, Some(tree), labels, true, group);
                    return Ok(Term::Edge(k, d));
                }
                let inner = inner.expect("a tertiary has a label or a group");
                let start = out.len();
                let t = self.simplified(g, inner, d, group, out)?;
                if !*negated {
                    return Ok(Term::Paren {
                        path: None,
                        mode: None,
                        term: Box::new(t),
                        where_: None,
                    });
                }
                // `!(c)`: one edge, or a union of single edges in one direction.
                let edges: Vec<(usize, EdgeDirection)> = match &t {
                    Term::Edge(k, d) => vec![(*k, *d)],
                    Term::Union(ts) if ts.iter().all(|x| matches!(x, Term::Edge(..))) => ts
                        .iter()
                        .map(|x| match x {
                            Term::Edge(k, d) => (*k, *d),
                            _ => unreachable!("checked"),
                        })
                        .collect(),
                    _ => return Err(no_rewrite("! applies to one edge or a | of single edges")),
                };
                let d0 = edges[0].1;
                if edges.iter().any(|e| e.1 != d0) {
                    return Err(no_rewrite("the edges under ! go in one direction"));
                }
                let mut trees: Vec<LabelTree> = edges
                    .iter()
                    .map(|(k, _)| {
                        out[*k]
                            .label_tree
                            .clone()
                            .expect("a rewritten edge has labels")
                    })
                    .collect();
                out.truncate(start);
                let under = if trees.len() == 1 {
                    trees.pop().expect("one")
                } else {
                    LabelTree::Or(trees)
                };
                let k = Self::push_element(
                    g,
                    out,
                    None,
                    Some(LabelTree::Not(Box::new(under))),
                    vec![],
                    true,
                    group,
                );
                Ok(Term::Edge(k, d0))
            }
        }
    }

    /// The labels a result column carries: the label when the pattern names exactly one.
    fn model_labels(&self, le: Option<ast::Id<LabelExpr>>) -> Vec<String> {
        match le.map(|l| &self.ast[l]) {
            Some(LabelExpr::Name(n)) => vec![n.value.to_string()],
            _ => Vec::new(),
        }
    }

    /// Collects a path expression's elements in order, and returns its term.
    fn elements(
        &self,
        g: &PropertyGraph,
        p: ast::Id<PathExpr>,
        group: bool,
        out: &mut Vec<Element>,
        paths: &mut Vec<(Ident, Vec<usize>, Span)>,
    ) -> Result<Term> {
        let start = out.len();
        let filler_element =
            |b: &Self, out: &mut Vec<Element>, f: Option<&ast::ElementFiller>, edge: bool| {
                let le = f.and_then(|f| f.labels);
                Self::push_element(
                    g,
                    out,
                    f,
                    le.map(|l| b.label_tree(l)),
                    b.model_labels(le),
                    edge,
                    group,
                )
            };
        let span = self.ast.span(p);
        Ok(match &self.ast[p] {
            PathExpr::Union { terms, multiset } => {
                let mut ts = Vec::new();
                for t in terms {
                    ts.push(self.elements(g, *t, group, out, paths)?);
                }
                self.union_of(ts, multiset, span)?
            }
            PathExpr::Concat(xs) => {
                let mut ts = Vec::new();
                for t in xs {
                    ts.push(self.elements(g, *t, group, out, paths)?);
                }
                Term::concat(ts)
            }
            PathExpr::Quantified { inner, quantifier } => {
                let (min, max) = self.quantifier_bounds(quantifier, span)?;
                let t = self.elements(g, *inner, true, out, paths)?;
                Term::Quantified(Box::new(t.quantifiable()), min, max, span)
            }
            PathExpr::Node(f) => Term::Node(filler_element(self, out, Some(f), false)),
            PathExpr::Edge { direction, filler } => {
                Term::Edge(filler_element(self, out, filler.as_ref(), true), *direction)
            }
            PathExpr::SimplifiedEdge {
                direction,
                contents,
            } => self.simplified(g, *contents, *direction, group, out)?,
            PathExpr::Parenthesized {
                variable,
                mode,
                expr,
                where_,
            } => {
                let t = self.elements(g, *expr, group, out, paths)?;
                let path = variable.as_ref().map(|v| {
                    paths.push((ident(v), (start..out.len()).collect(), v.span));
                    paths.len() - 1
                });
                Term::Paren {
                    path,
                    mode: mode.and_then(|(m, _)| path_mode(m)),
                    term: Box::new(t),
                    where_: *where_,
                }
            }
        })
    }

    /// A path count: a number (an `INT64` literal) or a parameter (an `INT64` parameter), DB 37 decision 35.
    fn path_count(&mut self, span: Span) -> Result<ExprId> {
        let text = self.text(span).to_string();
        if text.starts_with('$') || text == "?" {
            let p = if text == "?" {
                ast::Param::Positional
            } else {
                crossdb_crossql::parse::param_of(&text)
            };
            let i = self.param(&p, span)?;
            let ty = self.params[i].ty.clone();
            let e = self.mk(ExprKind::Param(i), ty, true, span);
            return self.coerce(e, &Type::Int64);
        }
        if text.replace('_', "").parse::<i64>().is_err() {
            return Err(self.err(
                Code::Run0002,
                span,
                format!("the path count {text} is out of range for INT64"),
            ));
        }
        Ok(self.mk(ExprKind::Literal(text), Ty::Known(Type::Int64), false, span))
    }

    /// A path prefix (DB 37 decision 34: a count-less `SHORTEST` is `ALL SHORTEST`).
    fn path_prefix(&mut self, p: &ast::PathPrefix) -> Result<PathPrefix> {
        let count = match p.count {
            Some(c) => Some(self.path_count(c)?),
            None => None,
        };
        let search = match p.search {
            None => None,
            Some(Kw::All) if p.shortest => Some(PathSearch::AllShortest),
            Some(Kw::All) => Some(PathSearch::All),
            Some(Kw::Any) if p.shortest => Some(PathSearch::AnyShortest),
            Some(Kw::Any) => Some(PathSearch::Any(count)),
            Some(_) => Some(match (count, p.groups) {
                (None, _) => PathSearch::AllShortest,
                (Some(k), false) => PathSearch::Shortest(k),
                (Some(k), true) => PathSearch::ShortestGroups(k),
            }),
        };
        Ok(PathPrefix {
            search,
            mode: p.mode.and_then(path_mode),
        })
    }

    /// Shows the group variables of match `m` (columns `cols`) as the element of one iteration (`singleton`), or as
    /// their lists again. A filter inside a quantifier sees one iteration's bindings (DB 18): `x.p` there is the
    /// property of that iteration's `x`.
    fn group_view(&mut self, m: RelId, cols: &[Column], singleton: bool) {
        let tys: Vec<Type> = cols
            .iter()
            .map(|c| match &c.ty {
                Type::Array(t) if singleton && matches!(**t, Type::Node | Type::Edge) => {
                    (**t).clone()
                }
                t => t.clone(),
            })
            .collect();
        for (i, t) in tys.iter().enumerate() {
            self.tree.rel_mut(m).columns[i].ty = t.clone();
        }
        for e in &mut self.scope_mut().entries {
            if e.rel == m && e.index < tys.len() {
                e.col.ty = tys[e.index].clone();
            }
        }
    }

    /// An element's property-map equalities and `WHERE`, bound into `mine`.
    fn element_filters(
        &mut self,
        el: &Element,
        m: RelId,
        g: &Arc<PropertyGraph>,
        span: Span,
        mine: &mut Vec<ExprId>,
    ) -> Result<()> {
        let Some(f) = el.filler.clone() else {
            return Ok(());
        };
        let base = self.output_ref(m, el.column, span);
        if let Some(props) = &f.properties {
            for (p, v) in props {
                let prop = self.element_property(base, g, &el.tables, el.edge, p)?;
                let val = self.expr(*v, Cx::plain())?;
                let pspan = p.span.to(self.span_of(val));
                let (es, _) = self.unify(&[prop, val], pspan, true)?;
                mine.push(self.op(Op::Eq, es, Ty::Known(Type::Boolean), pspan));
            }
        }
        if let Some(w) = f.where_ {
            mine.push(self.boolean(w, Cx::plain())?);
        }
        Ok(())
    }

    /// Binds a term's parenthesized `WHERE`s, inner ones first, and gives paths their columns. `quantified` is
    /// whether the term is inside a quantifier; `m` and `cols` are the match and its columns.
    fn finish_term(
        &mut self,
        t: Term,
        path_base: usize,
        conds: &mut Vec<ExprId>,
        quantified: bool,
        m: RelId,
        cols: &[Column],
    ) -> Result<PatternTerm> {
        let all =
            |b: &mut Self, ts: Vec<Term>, conds: &mut Vec<ExprId>| -> Result<Vec<PatternTerm>> {
                ts.into_iter()
                    .map(|t| b.finish_term(t, path_base, conds, quantified, m, cols))
                    .collect()
            };
        Ok(match t {
            Term::Node(k) => PatternTerm::Node(k),
            Term::Edge(k, d) => PatternTerm::Edge(k, d),
            Term::Concat(ts) => PatternTerm::Concat(all(self, ts, conds)?),
            Term::Union(ts) => PatternTerm::Union(all(self, ts, conds)?),
            Term::Multiset(ts) => PatternTerm::Multiset(all(self, ts, conds)?),
            Term::Quantified(t, min, max, _) => PatternTerm::Quantified {
                term: Box::new(self.finish_term(*t, path_base, conds, true, m, cols)?),
                min,
                max,
            },
            Term::Paren {
                path,
                mode,
                term,
                where_,
            } => {
                let term =
                    Box::new(self.finish_term(*term, path_base, conds, quantified, m, cols)?);
                let filter = match where_ {
                    Some(w) => {
                        if quantified {
                            self.group_view(m, cols, true);
                        }
                        let c = self.boolean(w, Cx::plain());
                        if quantified {
                            self.group_view(m, cols, false);
                        }
                        let c = c?;
                        conds.push(c);
                        Some(c)
                    }
                    None => None,
                };
                PatternTerm::Paren {
                    variable: path.map(|i| path_base + i),
                    mode,
                    term,
                    filter,
                }
            }
        })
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
        let input_len = cols.len();
        let m = self.rel(
            RelOp::Match {
                graph: g.clone(),
                elements: Vec::new(),
                pattern: Box::default(),
                optional,
            },
            input.into_iter().collect(),
            vec![],
            vec![],
            span,
        );
        let mut elements: Vec<Element> = Vec::new();
        let mut paths: Vec<(Ident, Vec<usize>, Span)> = Vec::new();
        let mut terms = Vec::new();
        for pp in &gp.paths {
            let p = &ast[*pp];
            let start = elements.len();
            let t = self.elements(g, p.expr, false, &mut elements, &mut paths)?;
            let path = p.variable.as_ref().map(|v| {
                paths.push((ident(v), (start..elements.len()).collect(), v.span));
                paths.len() - 1
            });
            terms.push((path, t));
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
                // A variable of the input is the input's column (wiki CrossDB-IR-Text-Format, "Graph"): the
                // pattern binds the element the input row holds.
                if let Some(c) = cols[..input_len].iter().position(|c| {
                    c.name.as_ref().is_some_and(|x| x.matches(&v))
                        && matches!(c.ty, Type::Node | Type::Edge)
                }) {
                    elements[k].column = c;
                    bound.push((v.clone(), k));
                    continue;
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
        let path_base = cols.len();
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
                pattern_var: None,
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
                pattern_var: None,
            };
            self.scope_mut().entries.push(e);
        }
        // Element filters: property maps and WHERE, then the pattern's WHERE.
        let mut conds = Vec::new();
        let mut filters = Vec::new();
        for el in &elements {
            let mut mine = Vec::new();
            if el.group {
                self.group_view(m, &cols, true);
            }
            let bound_filters = self.element_filters(el, m, g, span, &mut mine);
            if el.group {
                self.group_view(m, &cols, false);
            }
            bound_filters?;
            conds.extend(mine.iter().copied());
            filters.push(mine);
        }
        let mut pattern = GraphPattern {
            match_mode: gp.match_mode.map(|(k, _)| {
                if k == Kw::Repeatable {
                    MatchMode::RepeatableElements
                } else {
                    MatchMode::DifferentEdges
                }
            }),
            ..GraphPattern::default()
        };
        let keep = match &gp.keep {
            Some(k) => Some(self.path_prefix(k)?),
            None => None,
        };
        let guarded = |p: &Option<PathPrefix>| {
            p.as_ref().is_some_and(|p| {
                p.search.as_ref().is_some_and(selective) || p.mode.is_some_and(restrictive)
            })
        };
        for (pp, (path, t)) in gp.paths.iter().zip(terms) {
            let prefix = match &ast[*pp].prefix {
                Some(x) => Some(self.path_prefix(x)?),
                None => None,
            };
            if !guarded(&prefix)
                && !guarded(&keep)
                && let Some(span) = t.unguarded_unbounded()
            {
                return Err(self.err(
                    Code::Graph0009,
                    span,
                    "an unbounded quantifier needs a selective path search (ANY, SHORTEST) or a restrictive \
                     path mode (TRAIL, ACYCLIC, SIMPLE), so that the pattern has finitely many matches"
                        .to_string(),
                ));
            }
            let term = self.finish_term(t, path_base, &mut conds, false, m, &cols)?;
            pattern.paths.push(PathPattern {
                variable: path.map(|i| path_base + i),
                prefix,
                term,
            });
        }
        pattern.keep = keep;
        if let Some(w) = gp.where_ {
            let c = self.boolean(w, Cx::plain())?;
            conds.push(c);
            pattern.filter = Some(c);
        }
        let list = elements
            .iter()
            .zip(filters)
            .map(|(e, filter)| PatternElement {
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
                column: e.column,
                label_expr: e.label_tree.clone(),
                filter,
            })
            .collect();
        let r = self.tree.rel_mut(m);
        r.exprs = conds;
        if let RelOp::Match {
            elements,
            pattern: p,
            ..
        } = &mut r.op
        {
            *elements = list;
            **p = pattern;
        }
        Ok(m)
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
            self.check_grouping(&keys, &aggs)?;
            self.check_grouping(&keys, &aggs)?;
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
