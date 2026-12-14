//! Graphs: CrossQL's graph steps (`MATCH`, `FOLLOW`, `REACH`), `GRAPH_TABLE` and the graph writes (decisions 24
//! and 25).

use std::sync::Arc;

use crossdb_catalog::{ElementTable, Ident, PropertyGraph, Table};
use crossdb_crossql::ast::{self, LabelExpr};
use crossdb_crossql::span::Span;
use crossdb_types::ty::Type;

use super::{Binder, Cx, Entry, Result, Scope, ident, name};
use crate::bound::{
    Action, Column, Count, EdgeTest, ExprId, ExprKind, GraphWrite, HopStep, LabelTree, Model,
    NodeTest, ObjectRef, PathMode, PathSelect, RelId, RelOp, Repeat,
};
use crate::error::Code;
use crate::types::Ty;

/// What `REACH`'s repeat unit was bound to, before its relation is finished.
struct Unit {
    repeat: Repeat,
    /// The node tables the unit can end on.
    ends: Vec<usize>,
    /// The edge tables it can cross.
    edges: Vec<usize>,
    labels: Vec<String>,
}

impl Binder<'_> {
    /// The graph a step reads: its `ON`, else the graph `|> USE` set, else `CQ-GRAPH-0002` (decision 24q).
    fn step_graph(
        &self,
        on: Option<&ast::Name>,
        span: Span,
        word: &str,
    ) -> Result<Arc<PropertyGraph>> {
        if let Some(n) = on {
            return self.graph_named(&name(n), n.span);
        }
        self.use_graph.clone().ok_or_else(|| {
            self.err(
                Code::Graph0002,
                span,
                format!("{word} has no graph: give {word} ON or |> USE before it"),
            )
        })
    }

    /// A label expression as a tree (decision 24h).
    pub fn label_tree(&self, le: ast::Id<LabelExpr>) -> LabelTree {
        match &self.ast[le] {
            LabelExpr::Name(n) => LabelTree::Name(ident(n)),
            LabelExpr::Any => LabelTree::Wildcard,
            LabelExpr::Parenthesized(x) => self.label_tree(*x),
            LabelExpr::Not(x) => LabelTree::Not(Box::new(self.label_tree(*x))),
            LabelExpr::And(xs) => LabelTree::And(xs.iter().map(|x| self.label_tree(*x)).collect()),
            LabelExpr::Or(xs) => LabelTree::Or(xs.iter().map(|x| self.label_tree(*x)).collect()),
        }
    }

    /// Whether element table `t` satisfies label tree `lt` (an unknown label matches nothing, DB 37 decision 30).
    fn tree_matches(lt: &LabelTree, t: &ElementTable) -> bool {
        match lt {
            LabelTree::Name(n) => t.has_label(n),
            LabelTree::Wildcard => true,
            LabelTree::Not(x) => !Self::tree_matches(x, t),
            LabelTree::And(xs) => xs.iter().all(|x| Self::tree_matches(x, t)),
            LabelTree::Or(xs) => xs.iter().any(|x| Self::tree_matches(x, t)),
        }
    }

    /// The vertex (or edge) tables of `g` that `lt` allows, out of `among`.
    fn tables_of_labels(
        g: &PropertyGraph,
        edge: bool,
        lt: Option<&LabelTree>,
        among: impl Iterator<Item = usize>,
    ) -> Vec<usize> {
        let list = if edge { &g.edges } else { &g.vertices };
        among
            .filter(|&i| lt.is_none_or(|l| Self::tree_matches(l, &list[i])))
            .collect()
    }

    /// The labels a result column carries: the label when the expression is exactly one name.
    fn model_labels(&self, le: Option<ast::Id<LabelExpr>>) -> Vec<String> {
        match le.map(|l| &self.ast[l]) {
            Some(LabelExpr::Name(n)) => vec![n.value.to_string()],
            Some(LabelExpr::Parenthesized(x)) => self.model_labels(Some(*x)),
            _ => Vec::new(),
        }
    }

    /// For a node or edge column of a known graph: the graph and the element tables it can come from.
    pub fn elems_of(&self, c: &Column) -> Option<(Arc<PropertyGraph>, Vec<usize>)> {
        if !matches!(c.ty, Type::Node | Type::Edge) {
            return None;
        }
        let g = self
            .catalog
            .graph(&crossdb_catalog::Name::new(vec![Ident::new(
                c.model.graph.clone()?,
            )]))?;
        Some((g, c.model.tables.clone()))
    }

    /// A node or edge column of graph `g`.
    fn element_column(
        g: &PropertyGraph,
        name: Option<Ident>,
        edge: bool,
        tables: Vec<usize>,
        labels: Vec<String>,
        nullable: bool,
    ) -> Column {
        Column {
            name,
            qualifier: None,
            ty: if edge { Type::Edge } else { Type::Node },
            nullable,
            collation: None,
            model: Model {
                graph: Some(g.name.to_string()),
                labels,
                tables,
            },
        }
    }

    /// `CQ-GRAPH-0005` when a new variable has the name of a column or alias the step can see, or `CQ-GRAPH-0004`
    /// when that name is already a graph variable (a node used as an edge, or the other way round).
    fn fresh(&self, v: &Ident, span: Span) -> Result<()> {
        let mut clash = None;
        for e in self.scopes.iter().flat_map(|s| &s.entries) {
            if e.name.as_ref().is_some_and(|x| x.matches(v)) {
                clash = Some(Some(e.col.ty.clone()));
                break;
            }
            if e.qualifier.as_ref().is_some_and(|x| x.matches(v)) {
                clash = Some(None);
            }
        }
        if let Some(Some(t @ (Type::Node | Type::Edge))) = &clash {
            let what = if *t == Type::Node {
                "a node"
            } else {
                "an edge"
            };
            return Err(self.err(
                Code::Graph0004,
                span,
                format!("{v} is already bound to {what}: a graph variable names one element"),
            ));
        }
        if clash.is_some() {
            return Err(self.err(
                Code::Graph0005,
                span,
                format!("the variable {v} has the name of a column or alias the step can see"),
            ));
        }
        Ok(())
    }

    /// Makes column `c` of `rel` visible in the working scope, as a graph variable when it is one. `local`: a
    /// [`RelOp::PathSearch`] local column (decision 25am).
    fn bind_var(&mut self, rel: RelId, c: usize, col: Column, local: bool) {
        let elems = self.elems_of(&col);
        self.scope_mut().entries.push(Entry {
            name: col.name.clone(),
            qualifier: None,
            rel,
            index: c,
            col,
            hidden: false,
            table: None,
            elems,
            pattern_var: None,
            local,
        });
    }

    /// A filter's `WHERE`, bound in the working scope; it is also one of `rel`'s expressions.
    fn step_filter(&mut self, rel: RelId, w: Option<ast::Id<ast::Expr>>) -> Result<Option<ExprId>> {
        let Some(w) = w else { return Ok(None) };
        let c = self.boolean(w, Cx::plain())?;
        self.tree.rel_mut(rel).exprs.push(c);
        Ok(Some(c))
    }

    // -----------------------------------------------------------------------------------------------------------
    // Reads

    /// A query that starts `MATCH ON g NODE n ...` (decision 24x).
    pub fn match_start(&mut self, m: &ast::MatchStep) -> Result<RelId> {
        let s = Scope {
            pipe: true,
            ..Scope::default()
        };
        self.with_scope(s, |b| b.node_scan(None, false, m, m.span))
    }

    /// `|> [OPTIONAL] MATCH ...`.
    pub fn match_step(
        &mut self,
        rel: RelId,
        optional: bool,
        m: &ast::MatchStep,
        span: Span,
    ) -> Result<RelId> {
        self.in_step(rel, |b| b.node_scan(Some(rel), optional, m, span))
    }

    fn node_scan(
        &mut self,
        input: Option<RelId>,
        optional: bool,
        m: &ast::MatchStep,
        span: Span,
    ) -> Result<RelId> {
        let g = self.step_graph(m.graph.as_ref(), m.span, "MATCH")?;
        let v = ident(&m.node);
        self.fresh(&v, m.node.span)?;
        let labels = m.filter.labels.map(|l| self.label_tree(l));
        let tables = Self::tables_of_labels(&g, false, labels.as_ref(), 0..g.vertices.len());
        let mut cols: Vec<Column> = input.map(|r| self.columns(r).to_vec()).unwrap_or_default();
        let col = Self::element_column(
            &g,
            Some(v.clone()),
            false,
            tables.clone(),
            self.model_labels(m.filter.labels),
            optional,
        );
        let c = cols.len();
        cols.push(col.clone());
        let r = self.rel(
            RelOp::NodeScan {
                graph: g,
                node: NodeTest {
                    labels,
                    tables,
                    filter: None,
                },
                optional,
            },
            input.into_iter().collect(),
            vec![],
            cols,
            span,
        );
        self.bind_var(r, c, col, false);
        let f = self.step_filter(r, m.filter.where_)?;
        if let RelOp::NodeScan { node, .. } = &mut self.tree.rel_mut(r).op {
            node.filter = f;
        }
        self.current = Some(v);
        Ok(r)
    }

    /// The current node's column in `rel` and its graph and tables, or `CQ-GRAPH-0011` (decisions 25bk, 25bl).
    fn current_node(
        &self,
        rel: RelId,
        span: Span,
        word: &str,
    ) -> Result<(usize, Arc<PropertyGraph>, Vec<usize>)> {
        let Some(v) = self.current.clone() else {
            return Err(self.err(
                Code::Graph0011,
                span,
                format!("{word} starts at the node the last graph step bound, and no graph step comes before it"),
            ));
        };
        let found =
            self.columns(rel).iter().enumerate().find(|(_, c)| {
                c.ty == Type::Node && c.name.as_ref().is_some_and(|n| n.matches(&v))
            });
        match found.and_then(|(i, c)| self.elems_of(c).map(|(g, t)| (i, g, t))) {
            Some(x) => Ok(x),
            None => Err(self.err(
                Code::Graph0011,
                span,
                format!("{word} starts at the current node {v}, and a step before it dropped or renamed {v}"),
            )),
        }
    }

    /// An edge test, and the node tables its far end can be when it leaves from one of `from`.
    fn edge_test(
        &self,
        g: &PropertyGraph,
        dir: ast::Direction,
        labels: ast::Id<LabelExpr>,
        from: &[usize],
    ) -> (EdgeTest, Vec<usize>) {
        let lt = self.label_tree(labels);
        let alias = |v: &Ident| g.vertices.iter().position(|x| x.alias.matches(v));
        let mut tables = Vec::new();
        let mut ends = Vec::new();
        for i in Self::tables_of_labels(g, true, Some(&lt), 0..g.edges.len()) {
            let Some((src, dst)) = &g.edges[i].endpoints else {
                continue;
            };
            let (s, d) = (alias(&src.vertex), alias(&dst.vertex));
            let mut reach = Vec::new();
            if matches!(dir, ast::Direction::Out | ast::Direction::Either)
                && s.is_some_and(|s| from.contains(&s))
            {
                reach.extend(d);
            }
            if matches!(dir, ast::Direction::In | ast::Direction::Either)
                && d.is_some_and(|d| from.contains(&d))
            {
                reach.extend(s);
            }
            if !reach.is_empty() {
                tables.push(i);
                for x in reach {
                    if !ends.contains(&x) {
                        ends.push(x);
                    }
                }
            }
        }
        ends.sort_unstable();
        (
            EdgeTest {
                labels: lt,
                direction: dir,
                tables,
            },
            ends,
        )
    }

    /// `|> [OPTIONAL] FOLLOW hop`: one `Expand` from the current node (decision 24e).
    pub fn follow_step(
        &mut self,
        rel: RelId,
        optional: bool,
        hop: &ast::Hop,
        span: Span,
    ) -> Result<RelId> {
        self.in_step(rel, |b| b.expand(rel, optional, hop, span))
    }

    fn expand(&mut self, rel: RelId, optional: bool, hop: &ast::Hop, span: Span) -> Result<RelId> {
        let (from, g, from_tables) = self.current_node(rel, hop.span, "FOLLOW")?;
        let (edge, ends) = self.edge_test(&g, hop.direction, hop.labels, &from_tables);
        let to_labels = hop.to_filter.labels.map(|l| self.label_tree(l));
        let v = ident(&hop.to);
        // FOLLOW to a node already bound closes a cycle (decision 24e).
        let bound = self
            .columns(rel)
            .iter()
            .position(|c| c.name.as_ref().is_some_and(|n| n.matches(&v)));
        let mut to_tables = Self::tables_of_labels(&g, false, to_labels.as_ref(), ends.into_iter());
        if let Some(k) = bound {
            let c = self.columns(rel)[k].clone();
            if c.ty != Type::Node {
                return Err(self.err(
                    Code::Graph0004,
                    hop.to.span,
                    format!("{v} isn't a node: FOLLOW ends at a node"),
                ));
            }
            to_tables.retain(|t| c.model.tables.contains(t));
        }
        let mut cols = self.columns(rel).to_vec();
        let via = hop.edge.is_some();
        let edge_col = match &hop.edge {
            Some(e) => {
                let n = ident(e);
                self.fresh(&n, e.span)?;
                if n.matches(&v) {
                    return Err(self.err(
                        Code::Graph0004,
                        e.span,
                        format!("{n} names both the edge and the node it reaches"),
                    ));
                }
                let col = Self::element_column(
                    &g,
                    Some(n),
                    true,
                    edge.tables.clone(),
                    self.model_labels(Some(hop.labels)),
                    optional,
                );
                cols.push(col.clone());
                Some((cols.len() - 1, col))
            }
            None => None,
        };
        let to_col = match bound {
            Some(_) => None,
            None => {
                self.fresh(&v, hop.to.span)?;
                let col = Self::element_column(
                    &g,
                    Some(v.clone()),
                    false,
                    to_tables.clone(),
                    self.model_labels(hop.to_filter.labels),
                    optional,
                );
                cols.push(col.clone());
                Some((cols.len() - 1, col))
            }
        };
        let r = self.rel(
            RelOp::Expand {
                graph: g,
                from,
                edge,
                via,
                edge_where: None,
                to: bound,
                to_node: NodeTest {
                    labels: to_labels,
                    tables: to_tables,
                    filter: None,
                },
                optional,
            },
            vec![rel],
            vec![],
            cols,
            span,
        );
        if let Some((c, col)) = edge_col {
            self.bind_var(r, c, col, false);
        }
        let ew = self.step_filter(r, hop.edge_where)?;
        if let Some((c, col)) = to_col {
            self.bind_var(r, c, col, false);
        }
        let tw = self.step_filter(r, hop.to_filter.where_)?;
        if let RelOp::Expand {
            edge_where,
            to_node,
            ..
        } = &mut self.tree.rel_mut(r).op
        {
            *edge_where = ew;
            to_node.filter = tw;
        }
        self.current = Some(v);
        Ok(r)
    }

    /// A `REACH` hop count: a number up to 2^32 - 1, or an `INT64` parameter.
    fn hop_count(&mut self, c: &ast::Count) -> Result<Count> {
        match c {
            ast::Count::Number(s) => {
                let text = self.text(*s);
                text.replace('_', "")
                    .parse::<u32>()
                    .map(Count::Lit)
                    .map_err(|_| {
                        self.err(
                            Code::Run0002,
                            *s,
                            format!("the hop count {text} is out of range: the most is 4294967295"),
                        )
                    })
            }
            ast::Count::Param(s, p) => Ok(Count::Param(self.int64_param(p, *s)?)),
        }
    }

    /// A path count (`ANY k`, `SHORTEST k`): an `INT64` literal or parameter.
    fn path_count(&mut self, c: &ast::Count) -> Result<ExprId> {
        match c {
            ast::Count::Param(s, p) => self.int64_param(p, *s),
            ast::Count::Number(s) => {
                let text = self.text(*s).to_string();
                if text.replace('_', "").parse::<i64>().is_err() {
                    return Err(self.err(
                        Code::Run0002,
                        *s,
                        format!("the path count {text} is out of range for INT64"),
                    ));
                }
                Ok(self.mk(ExprKind::Literal(text), Ty::Known(Type::Int64), false, *s))
            }
        }
    }

    fn int64_param(&mut self, p: &ast::Param, span: Span) -> Result<ExprId> {
        let i = self.param(p, span)?;
        let ty = self.params[i].ty.clone();
        let e = self.mk(ExprKind::Param(i), ty, true, span);
        self.coerce(e, &Type::Int64)
    }

    /// `|> [OPTIONAL] REACH ...`: one `PathSearch` from the current node (decisions 24e, 24j, 24k, 24m, 24n,
    /// 25am).
    pub fn reach_step(
        &mut self,
        rel: RelId,
        optional: bool,
        st: &ast::ReachStep,
        span: Span,
    ) -> Result<RelId> {
        self.in_step(rel, |b| b.path_search(rel, optional, st, span))
    }

    fn path_search(
        &mut self,
        rel: RelId,
        optional: bool,
        st: &ast::ReachStep,
        span: Span,
    ) -> Result<RelId> {
        let (from, g, from_tables) = self.current_node(rel, st.span, "REACH")?;
        let mode = match st.repetition {
            None | Some(ast::PathRepetition::NoRepeatedNodes) => PathMode::Acyclic,
            Some(ast::PathRepetition::NoRepeatedEdges) => PathMode::Trail,
            Some(ast::PathRepetition::RepeatsAllowed) => PathMode::Walk,
        };
        let select = match &st.selection {
            None | Some(ast::PathSelection::AllPaths) => PathSelect::All,
            Some(ast::PathSelection::AllShortestPaths) => PathSelect::AllShortest,
            Some(ast::PathSelection::AnyPath) => PathSelect::Any,
            Some(ast::PathSelection::AnyPaths(k)) => PathSelect::AnyK(self.path_count(k)?),
            Some(ast::PathSelection::ShortestPath) => {
                let one = self.mk(
                    ExprKind::Literal("1".into()),
                    Ty::Known(Type::Int64),
                    false,
                    st.span,
                );
                PathSelect::Shortest(one)
            }
            Some(ast::PathSelection::ShortestPaths(k)) => PathSelect::Shortest(self.path_count(k)?),
        };
        let min = self.hop_count(&st.bounds.min)?;
        let max = match &st.bounds.max {
            ast::BoundMax::Same => Some(min),
            ast::BoundMax::To(c) => Some(self.hop_count(c)?),
            ast::BoundMax::OrMore => None,
        };
        if let (Count::Lit(lo), Some(Count::Lit(hi))) = (min, max)
            && hi < lo
        {
            return Err(self.err(
                Code::Graph0008,
                st.bounds.span,
                format!("REACH's lower bound {lo} is greater than its upper bound {hi}"),
            ));
        }
        if mode == PathMode::Walk && max.is_none() && select == PathSelect::All {
            return Err(self.err(
                Code::Graph0009,
                st.span,
                "REPEATS ALLOWED with no upper bound could run forever: give an upper bound (n TO m TIMES) or a SHORTEST or ANY selection",
            ));
        }
        // The relation first, so the unit's filters can name its locals.
        let r = self.rel(
            RelOp::PathSearch {
                graph: g.clone(),
                from,
                unit: Repeat::Hops(Vec::new()),
                min,
                max,
                mode,
                select,
                to_node: NodeTest {
                    labels: None,
                    tables: Vec::new(),
                    filter: None,
                },
                each_edge: Vec::new(),
                each_node: Vec::new(),
                locals: Vec::new(),
                optional,
            },
            vec![rel],
            vec![],
            vec![],
            span,
        );
        // Locals are visible only while the unit's own filters are bound (decision 25am).
        let mark = self.scope().entries.len();
        let mut locals: Vec<Column> = Vec::new();
        let unit = self.repeat_unit(r, &g, &st.unit, &from_tables, &mut locals);
        let unit = match unit {
            Ok(u) => u,
            Err(e) => {
                self.scope_mut().entries.truncate(mark);
                return Err(e);
            }
        };
        let each = self.each_filters(r, &g, st, &unit, &from_tables, &mut locals);
        self.scope_mut().entries.truncate(mark);
        let (each_edge, each_node) = each?;
        // The target and the path.
        let to = ident(&st.to);
        self.fresh(&to, st.to.span)?;
        let to_labels = st.to_labels.map(|l| self.label_tree(l));
        let to_tables =
            Self::tables_of_labels(&g, false, to_labels.as_ref(), unit.ends.iter().copied());
        let mut cols = self.columns(rel).to_vec();
        let to_col = Self::element_column(
            &g,
            Some(to.clone()),
            false,
            to_tables.clone(),
            self.model_labels(st.to_labels),
            optional,
        );
        let path_name = match &st.path {
            Some(p) => {
                let n = ident(p);
                self.fresh(&n, p.span)?;
                if n.matches(&to) {
                    return Err(self.err(
                        Code::Graph0004,
                        p.span,
                        format!("{n} names both the path and the node it reaches"),
                    ));
                }
                Some(n)
            }
            None => None,
        };
        let mut labels: Vec<String> = Vec::new();
        for l in self.columns(rel)[from]
            .model
            .labels
            .iter()
            .chain(&unit.labels)
            .chain(&to_col.model.labels)
        {
            if !labels.contains(l) {
                labels.push(l.clone());
            }
        }
        let path_col = Column {
            name: path_name.clone(),
            qualifier: None,
            ty: Type::Path,
            nullable: optional,
            collation: None,
            model: Model {
                graph: Some(g.name.to_string()),
                labels,
                tables: Vec::new(),
            },
        };
        let tc = cols.len();
        cols.push(to_col.clone());
        cols.push(path_col.clone());
        self.tree.rel_mut(r).columns = cols;
        self.bind_var(r, tc, to_col, false);
        if path_name.is_some() {
            self.bind_var(r, tc + 1, path_col, false);
        }
        let f = self.step_filter(r, st.where_)?;
        if let RelOp::PathSearch {
            unit: u,
            to_node,
            each_edge: ee,
            each_node: en,
            locals: l,
            ..
        } = &mut self.tree.rel_mut(r).op
        {
            *u = unit.repeat;
            *to_node = NodeTest {
                labels: to_labels,
                tables: to_tables,
                filter: f,
            };
            *ee = each_edge;
            *en = each_node;
            *l = locals;
        }
        self.current = Some(to);
        Ok(r)
    }

    /// Adds a local column to `r` and makes it visible.
    fn local(&mut self, r: RelId, locals: &mut Vec<Column>, col: Column) -> usize {
        locals.push(col.clone());
        let k = locals.len() - 1;
        if col.name.is_some() {
            self.bind_var(r, k, col, true);
        }
        k
    }

    fn repeat_unit(
        &mut self,
        r: RelId,
        g: &Arc<PropertyGraph>,
        unit: &ast::RepeatUnit,
        from: &[usize],
        locals: &mut Vec<Column>,
    ) -> Result<Unit> {
        match unit {
            ast::RepeatUnit::Edge { direction, labels } => {
                // The search repeats from each node it reaches, so its ends are a fixpoint over the edges.
                let mut reach = from.to_vec();
                let (mut edge, mut ends) = self.edge_test(g, *direction, *labels, &reach);
                loop {
                    let before = reach.len();
                    for e in &ends {
                        if !reach.contains(e) {
                            reach.push(*e);
                        }
                    }
                    if reach.len() == before {
                        break;
                    }
                    (edge, ends) = self.edge_test(g, *direction, *labels, &reach);
                }
                Ok(Unit {
                    edges: edge.tables.clone(),
                    repeat: Repeat::Edge(edge),
                    ends,
                    labels: self.model_labels(Some(*labels)),
                })
            }
            ast::RepeatUnit::Hops(hops) => {
                let mut at: Vec<usize> = from.to_vec();
                let mut steps = Vec::new();
                let mut edges: Vec<usize> = Vec::new();
                let mut labels: Vec<String> = Vec::new();
                for hop in hops {
                    let (edge, ends) = self.edge_test(g, hop.direction, hop.labels, &at);
                    for t in &edge.tables {
                        if !edges.contains(t) {
                            edges.push(*t);
                        }
                    }
                    labels.extend(self.model_labels(Some(hop.labels)));
                    let via = match &hop.edge {
                        Some(e) => {
                            let n = ident(e);
                            self.fresh(&n, e.span)?;
                            let col = Self::element_column(
                                g,
                                Some(n),
                                true,
                                edge.tables.clone(),
                                self.model_labels(Some(hop.labels)),
                                false,
                            );
                            Some(self.local(r, locals, col))
                        }
                        None => None,
                    };
                    let edge_where = self.step_filter(r, hop.edge_where)?;
                    let v = ident(&hop.to);
                    self.fresh(&v, hop.to.span)?;
                    let to_labels = hop.to_filter.labels.map(|l| self.label_tree(l));
                    let to_tables =
                        Self::tables_of_labels(g, false, to_labels.as_ref(), ends.into_iter());
                    labels.extend(self.model_labels(hop.to_filter.labels));
                    let col = Self::element_column(
                        g,
                        Some(v),
                        false,
                        to_tables.clone(),
                        self.model_labels(hop.to_filter.labels),
                        false,
                    );
                    let to = self.local(r, locals, col);
                    let filter = self.step_filter(r, hop.to_filter.where_)?;
                    at = to_tables.clone();
                    steps.push(HopStep {
                        edge,
                        via,
                        edge_where,
                        to,
                        to_node: NodeTest {
                            labels: to_labels,
                            tables: to_tables,
                            filter,
                        },
                    });
                }
                Ok(Unit {
                    repeat: Repeat::Hops(steps),
                    ends: at,
                    edges,
                    labels,
                })
            }
        }
    }

    /// `EACH EDGE e WHERE ...` and `EACH NODE n WHERE ...` (decision 24n): each variable is a local.
    #[allow(clippy::type_complexity)]
    fn each_filters(
        &mut self,
        r: RelId,
        g: &Arc<PropertyGraph>,
        st: &ast::ReachStep,
        unit: &Unit,
        from: &[usize],
        locals: &mut Vec<Column>,
    ) -> Result<(Vec<(usize, ExprId)>, Vec<(usize, ExprId)>)> {
        let mut nodes: Vec<usize> = from.to_vec();
        for t in &unit.ends {
            if !nodes.contains(t) {
                nodes.push(*t);
            }
        }
        if let Repeat::Hops(hops) = &unit.repeat {
            for h in hops {
                for t in &h.to_node.tables {
                    if !nodes.contains(t) {
                        nodes.push(*t);
                    }
                }
            }
        }
        nodes.sort_unstable();
        let mut each_edge = Vec::new();
        let mut each_node = Vec::new();
        for f in &st.each {
            let v = ident(&f.var);
            self.fresh(&v, f.var.span)?;
            let tables = if f.edge {
                unit.edges.clone()
            } else {
                nodes.clone()
            };
            let col = Self::element_column(g, Some(v), f.edge, tables, Vec::new(), false);
            let k = self.local(r, locals, col);
            let c = self.boolean(f.where_, Cx::plain())?;
            self.tree.rel_mut(r).exprs.push(c);
            if f.edge {
                each_edge.push((k, c));
            } else {
                each_node.push((k, c));
            }
            // An EACH variable is visible only in its own WHERE.
            self.scope_mut().entries.pop();
        }
        Ok((each_edge, each_node))
    }

    /// `GRAPH_TABLE (g MATCH NODE n ... |> steps COLUMNS (...))` (decisions 24f, 24l, 24aa).
    pub fn graph_table(&mut self, t: ast::Id<ast::GraphTable>, span: Span) -> Result<RelId> {
        let ast = self.ast;
        let gt = &ast[t];
        let g = self.graph_named(&name(&gt.graph), gt.graph.span)?;
        let saved_graph = self.use_graph.replace(g);
        let saved_current = self.current.take();
        let s = Scope {
            pipe: true,
            ..Scope::default()
        };
        let r = self.with_scope(s, |b| {
            let m = b.node_scan(None, false, &gt.start, gt.start.span)?;
            let m = b.pipes(m, &gt.pipes, false)?;
            let scope = b.pipe_scope(m);
            b.with_scope(scope, |b| {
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
        });
        self.use_graph = saved_graph;
        self.current = saved_current;
        r
    }

    // -----------------------------------------------------------------------------------------------------------
    // Writes

    /// A statement that starts `ADD NODE` (decision 25ak): one row with no columns feeds it.
    pub fn add_node_start(&mut self, n: &ast::AddNode, span: Span) -> Result<RelId> {
        self.change = Some((span, true));
        let one = self.rel(RelOp::OneRow, vec![], vec![], vec![], span);
        let s = Scope {
            pipe: true,
            ..Scope::default()
        };
        self.with_scope(s, |b| b.add_node(one, n, span))
    }

    /// `|> ADD NODE`, `|> CONNECT`, `|> CHANGE`, `|> DISCONNECT`, `|> REMOVE NODE` (decisions 24t-24w).
    pub fn graph_write(&mut self, rel: RelId, w: &ast::GraphWrite, span: Span) -> Result<RelId> {
        self.in_step(rel, |b| match w {
            ast::GraphWrite::AddNode(n) => b.add_node(rel, n, span),
            ast::GraphWrite::Connect {
                from,
                to,
                label,
                table,
                properties,
                alias,
            } => b.connect(
                rel,
                (from, to),
                label,
                table.as_ref(),
                properties.as_deref(),
                alias.as_ref(),
                span,
            ),
            ast::GraphWrite::Change { var, set } => b.change_element(rel, var, set, span),
            ast::GraphWrite::Disconnect(v) => b.delete_element(rel, v, true, span),
            ast::GraphWrite::RemoveNode(v) => b.delete_element(rel, v, false, span),
        })
    }

    /// The one element table `label` names in `g` (with `IN TABLE t`, the one over `t`), or `CQ-GRAPH-0006` or
    /// `CQ-GRAPH-0010` (decision 24v).
    fn write_table(
        &self,
        g: &PropertyGraph,
        edge: bool,
        label: &ast::Ident,
        table: Option<&ast::Name>,
    ) -> Result<usize> {
        let l = ident(label);
        let list = if edge { &g.edges } else { &g.vertices };
        let kind = if edge { "edge" } else { "node" };
        let mut hits: Vec<usize> = (0..list.len()).filter(|&i| list[i].has_label(&l)).collect();
        if hits.is_empty() {
            return Err(self.err(
                Code::Graph0006,
                label.span,
                format!("no {kind} table of graph {} has the label {l}", g.name),
            ));
        }
        if let Some(t) = table {
            let tn = name(t);
            hits.retain(|&i| list[i].table.matches(&tn));
            if hits.is_empty() {
                return Err(self.err(
                    Code::Graph0006,
                    t.span,
                    format!(
                        "the label {l} isn't on {kind} table {tn} of graph {}",
                        g.name
                    ),
                ));
            }
        }
        if hits.len() > 1 {
            let names: Vec<String> = hits.iter().map(|&i| list[i].table.to_string()).collect();
            return Err(self.err(
                Code::Graph0010,
                label.span,
                format!(
                    "the label {l} is on {kind} tables {}: name one with IN TABLE",
                    names.join(", ")
                ),
            ));
        }
        Ok(hits[0])
    }

    /// The catalog table behind element table `t`, or `CQ-NAME-0001`.
    fn catalog_table(&self, t: &ElementTable, span: Span) -> Result<Arc<Table>> {
        self.catalog.table(&t.table).ok_or_else(|| {
            self.err(
                Code::Name0001,
                span,
                format!("no table is named {}", t.table),
            )
        })
    }

    /// The table column property `p` of element table `t` writes, or `CQ-NAME-0002`.
    fn property_column(&self, t: &ElementTable, p: &ast::Ident) -> Result<usize> {
        let f = ident(p);
        match t.property(&f) {
            Some(pr) => pr.column.ok_or_else(|| {
                self.err(
                    Code::Name0002,
                    p.span,
                    format!(
                        "property {f} of {} is computed, not a column: it can't be written",
                        t.alias
                    ),
                )
            }),
            None => Err(self.err(
                Code::Name0002,
                p.span,
                format!("{} has no property {f}", t.alias),
            )),
        }
    }

    /// `WITH (p = v, ...)`: the columns and their values, converted for storing (decision 24z).
    fn write_properties(
        &mut self,
        t: &ElementTable,
        props: Option<&[(ast::Ident, ast::Id<ast::Expr>)]>,
    ) -> Result<(Vec<usize>, Vec<ExprId>)> {
        let table = self.catalog_table(t, Span::default())?;
        let mut columns = Vec::new();
        let mut values = Vec::new();
        for (p, v) in props.unwrap_or_default() {
            let k = self.property_column(t, p)?;
            let x = self.expr(*v, Cx::plain())?;
            let x = self.assign(x, &table.columns[k].ty)?;
            columns.push(k);
            values.push(x);
        }
        Ok((columns, values))
    }

    fn add_node(&mut self, rel: RelId, n: &ast::AddNode, span: Span) -> Result<RelId> {
        let g = self.step_graph(n.graph.as_ref(), span, "ADD NODE")?;
        let k = self.write_table(&g, false, &n.label, n.table.as_ref())?;
        let v = ident(&n.var);
        self.fresh(&v, n.var.span)?;
        let t = g.vertices[k].clone();
        let (columns, values) = self.write_properties(&t, n.properties.as_deref())?;
        self.need(
            ObjectRef::Table(t.table.to_string()),
            Action::Insert,
            vec![],
            span,
        );
        let mut cols = self.columns(rel).to_vec();
        cols.push(Self::element_column(
            &g,
            Some(v),
            false,
            vec![k],
            vec![n.label.value.to_string()],
            false,
        ));
        let tables = vec![self.catalog_table(&t, span)?];
        Ok(self.rel(
            RelOp::GraphWrite {
                graph: g,
                tables,
                write: GraphWrite::AddNode {
                    table: k,
                    columns,
                    values: values.clone(),
                },
            },
            vec![rel],
            values,
            cols,
            span,
        ))
    }

    /// The input's column bound to element variable `v`, its graph and its tables; `CQ-NAME-0002` when there is
    /// none, `CQ-GRAPH-0004` when it is the other kind.
    fn write_var(
        &self,
        rel: RelId,
        v: &ast::Ident,
        edge: bool,
    ) -> Result<(usize, Arc<PropertyGraph>, Vec<usize>)> {
        let n = ident(v);
        let Some(k) = self
            .columns(rel)
            .iter()
            .position(|c| c.name.as_ref().is_some_and(|x| x.matches(&n)))
        else {
            return Err(self.err(Code::Name0002, v.span, format!("no variable is named {n}")));
        };
        let c = &self.columns(rel)[k];
        let want = if edge { Type::Edge } else { Type::Node };
        if c.ty != want {
            let what = if edge { "an edge" } else { "a node" };
            return Err(self.err(Code::Graph0004, v.span, format!("{n} isn't {what}")));
        }
        let (g, tables) = self.elems_of(c).ok_or_else(|| {
            self.err(
                Code::Graph0004,
                v.span,
                format!("{n} isn't an element of a graph"),
            )
        })?;
        Ok((k, g, tables))
    }

    #[allow(clippy::too_many_arguments)]
    fn connect(
        &mut self,
        rel: RelId,
        (from, to): (&ast::Ident, &ast::Ident),
        label: &ast::Ident,
        table: Option<&ast::Name>,
        props: Option<&[(ast::Ident, ast::Id<ast::Expr>)]>,
        alias: Option<&ast::Ident>,
        span: Span,
    ) -> Result<RelId> {
        let (f, g, f_tables) = self.write_var(rel, from, false)?;
        let (t, g2, t_tables) = self.write_var(rel, to, false)?;
        if g2.name != g.name {
            return Err(self.err(
                Code::Graph0004,
                to.span,
                format!(
                    "{} and {} are nodes of different graphs",
                    ident(from),
                    ident(to)
                ),
            ));
        }
        let k = self.write_table(&g, true, label, table)?;
        let e = g.edges[k].clone();
        if let Some((src, dst)) = &e.endpoints {
            for (var, tables, end, word) in [
                (from, &f_tables, src, "source"),
                (to, &t_tables, dst, "destination"),
            ] {
                let ok = tables
                    .iter()
                    .any(|&i| g.vertices[i].alias.matches(&end.vertex));
                if !ok {
                    return Err(self.err(
                        Code::Type0001,
                        var.span,
                        format!(
                            "{} can't be the {word} of {}: its {word} is a {} node",
                            ident(var),
                            e.alias,
                            end.vertex
                        ),
                    ));
                }
            }
        }
        let (columns, values) = self.write_properties(&e, props)?;
        self.need(
            ObjectRef::Table(e.table.to_string()),
            Action::Insert,
            vec![],
            span,
        );
        let mut cols = self.columns(rel).to_vec();
        if let Some(a) = alias {
            let n = ident(a);
            self.fresh(&n, a.span)?;
            cols.push(Self::element_column(
                &g,
                Some(n),
                true,
                vec![k],
                vec![label.value.to_string()],
                false,
            ));
        }
        let mut tables = vec![self.catalog_table(&e, span)?];
        if let Some((src, dst)) = &e.endpoints {
            for end in [src, dst] {
                let v = g
                    .vertices
                    .iter()
                    .find(|v| v.alias.matches(&end.vertex))
                    .ok_or_else(|| {
                        self.err(
                            Code::Name0001,
                            span,
                            format!("graph {} has no node table {}", g.name, end.vertex),
                        )
                    })?;
                tables.push(self.catalog_table(v, span)?);
            }
        }
        Ok(self.rel(
            RelOp::GraphWrite {
                graph: g,
                tables,
                write: GraphWrite::Connect {
                    table: k,
                    from: f,
                    to: t,
                    columns,
                    values: values.clone(),
                    alias: alias.is_some(),
                },
            },
            vec![rel],
            values,
            cols,
            span,
        ))
    }

    /// `CHANGE x SET p = v, ...` (decisions 24t, 24z): every table `x` can come from must have each property as a
    /// column.
    fn change_element(
        &mut self,
        rel: RelId,
        var: &ast::Ident,
        set: &[(ast::Ident, ast::Id<ast::Expr>)],
        span: Span,
    ) -> Result<RelId> {
        let edge = self
            .columns(rel)
            .iter()
            .any(|c| c.ty == Type::Edge && c.name.as_ref().is_some_and(|n| n.matches(&ident(var))));
        let (k, g, tables) = self.write_var(rel, var, edge)?;
        let mut items = Vec::new();
        let mut exprs = Vec::new();
        for (p, v) in set {
            let mut ty: Option<Type> = None;
            for &i in &tables {
                let et = if edge { &g.edges[i] } else { &g.vertices[i] };
                let c = self.property_column(et, p)?;
                let t = self
                    .catalog
                    .table(&et.table)
                    .map(|t| t.columns[c].ty.clone());
                if ty.is_none() {
                    ty = t;
                }
                self.need(
                    ObjectRef::Table(et.table.to_string()),
                    Action::Update,
                    vec![],
                    span,
                );
            }
            let x = self.expr(*v, Cx::plain())?;
            let x = match &ty {
                Some(t) => self.assign(x, t)?,
                None => x,
            };
            exprs.push(x);
            items.push((ident(p), x));
        }
        let cols = self.columns(rel).to_vec();
        let cat = self.element_tables(&g, edge, &tables, span)?;
        Ok(self.rel(
            RelOp::GraphWrite {
                graph: g,
                tables: cat,
                write: GraphWrite::Change {
                    var: k,
                    edge,
                    tables,
                    set: items,
                },
            },
            vec![rel],
            exprs,
            cols,
            span,
        ))
    }

    /// The catalog tables of graph `g`'s node or edge tables `idx`.
    fn element_tables(
        &self,
        g: &PropertyGraph,
        edge: bool,
        idx: &[usize],
        span: Span,
    ) -> Result<Vec<Arc<Table>>> {
        let list = if edge { &g.edges } else { &g.vertices };
        idx.iter()
            .map(|&i| self.catalog_table(&list[i], span))
            .collect()
    }

    /// `DISCONNECT e` (`edge`) or `REMOVE NODE x` (decisions 24t, 24u).
    fn delete_element(
        &mut self,
        rel: RelId,
        var: &ast::Ident,
        edge: bool,
        span: Span,
    ) -> Result<RelId> {
        let (k, g, tables) = self.write_var(rel, var, edge)?;
        for &i in &tables {
            let et = if edge { &g.edges[i] } else { &g.vertices[i] };
            self.need(
                ObjectRef::Table(et.table.to_string()),
                Action::Delete,
                vec![],
                span,
            );
        }
        let cat = self.element_tables(&g, edge, &tables, span)?;
        let write = if edge {
            GraphWrite::Disconnect { var: k, tables }
        } else {
            GraphWrite::RemoveNode { var: k, tables }
        };
        let cols = self.columns(rel).to_vec();
        Ok(self.rel(
            RelOp::GraphWrite {
                graph: g,
                write,
                tables: cat,
            },
            vec![rel],
            vec![],
            cols,
            span,
        ))
    }
}
