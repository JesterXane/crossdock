//! Graph pattern matching and graph data change (wiki: CrossDB-IR-Text-Format, "Lowering", "Graph").
//!
//! A bound `Match` keeps GQL's pattern structure, as the IR's `Match` does (DB 37 decision 30): each element and
//! path variable becomes the IR column of its bound column, and each element's property-map equalities and
//! `WHERE` become one filter.

use crossdb_bind::bound::{
    self, EdgeDirection, ExprId as BExpr, ExprKind, GraphAction as BAction, GraphItem as BItem,
    LabelTree, MatchMode as BMode, PathMode as BPathMode, PathSearch, PatternElement, PatternTerm,
    RelId,
};
use crossdb_catalog::Ident;
use crossdb_ir::expr::Arg;
use crossdb_ir::graph::{
    EdgeDir, Element, GraphAction, GraphItem, InsertElement, LabelExpr, PathMode, PathPattern,
    PathPrefix, PathTerm, Search,
};
use crossdb_ir::op::MatchMode;
use crossdb_ir::{ColId, Column, Expr, Func, NodeId, Op};
use crossdb_types::ty::Type;

use crate::{Lowerer, Result, internal, qname};

impl Lowerer<'_> {
    /// A pattern match. Its columns are the input's, then one per element and path the bound relation adds.
    pub(crate) fn match_rel(
        &mut self,
        r: RelId,
        rel: &bound::Rel,
        graph: &crossdb_catalog::PropertyGraph,
        elements: &[PatternElement],
        pattern: &bound::GraphPattern,
        optional: bool,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let (input, mut cols) = match rel.inputs.first() {
            Some(i) => (Some(self.rel(*i)?), self.cols_of(*i)),
            None => (None, Vec::new()),
        };
        for c in &rel.columns[cols.len()..] {
            cols.push(self.new_col(c, span)?);
        }
        // The filters name the pattern's own variables.
        self.cols[r.0 as usize] = Some(cols.clone());
        let mut paths = Vec::new();
        for p in &pattern.paths {
            paths.push(PathPattern {
                var: p.variable.map(|v| cols[v]),
                prefix: self.prefix(p.prefix)?,
                term: self.term(&p.term, elements, &cols)?,
            });
        }
        let keep = self.prefix(pattern.keep)?;
        let filter = pattern.filter.map(|f| self.free_expr(f)).transpose()?;
        let n = self.node(
            Op::Match {
                graph: qname(&graph.name),
                pattern: paths,
                keep,
                match_mode: pattern.match_mode.map(|m| match m {
                    BMode::RepeatableElements => MatchMode::RepeatableElements,
                    BMode::DifferentEdges => MatchMode::DifferentEdges,
                }),
                filter,
                optional,
            },
            input.into_iter().collect(),
            span,
        )?;
        Ok((n, cols))
    }

    fn prefix(&mut self, p: Option<bound::PathPrefix>) -> Result<Option<PathPrefix>> {
        let Some(p) = p else { return Ok(None) };
        let search = match p.search {
            None => None,
            Some(PathSearch::All) => Some(Search::All),
            Some(PathSearch::Any(k)) => {
                Some(Search::Any(k.map(|k| self.free_expr(k)).transpose()?))
            }
            Some(PathSearch::AllShortest) => Some(Search::AllShortest),
            Some(PathSearch::AnyShortest) => Some(Search::AnyShortest),
            Some(PathSearch::Shortest(k)) => Some(Search::Shortest(self.free_expr(k)?)),
            Some(PathSearch::ShortestGroups(k)) => Some(Search::ShortestGroups(self.free_expr(k)?)),
        };
        Ok(Some(PathPrefix {
            search,
            mode: p.mode.map(path_mode),
        }))
    }

    fn term(
        &mut self,
        t: &PatternTerm,
        elements: &[PatternElement],
        cols: &[ColId],
    ) -> Result<PathTerm> {
        let list = |l: &mut Self, ts: &[PatternTerm]| -> Result<Vec<PathTerm>> {
            ts.iter().map(|t| l.term(t, elements, cols)).collect()
        };
        Ok(match t {
            PatternTerm::Node(k) => PathTerm::Node(self.element(&elements[*k], cols)?),
            PatternTerm::Edge(k, d) => {
                PathTerm::Edge(self.element(&elements[*k], cols)?, edge_dir(*d))
            }
            PatternTerm::Concat(ts) => PathTerm::Concat(list(self, ts)?),
            PatternTerm::Union(ts) => PathTerm::Union(list(self, ts)?),
            PatternTerm::Multiset(ts) => PathTerm::Multiset(list(self, ts)?),
            PatternTerm::Quantified { term, min, max } => PathTerm::Quantified {
                term: Box::new(self.term(term, elements, cols)?),
                min: *min,
                max: *max,
            },
            PatternTerm::Paren {
                variable,
                mode,
                term,
                filter,
            } => PathTerm::Paren {
                var: variable.map(|v| cols[v]),
                mode: mode.map(path_mode),
                term: Box::new(self.term(term, elements, cols)?),
                filter: filter.map(|f| self.free_expr(f)).transpose()?,
            },
        })
    }

    fn element(&mut self, e: &PatternElement, cols: &[ColId]) -> Result<Element> {
        let mut preds = Vec::new();
        for f in &e.filter {
            preds.push(self.free_expr(*f)?);
        }
        let filter = match preds.len() {
            0 => None,
            1 => Some(preds[0]),
            _ => Some(self.ir_expr(
                Expr::Call {
                    func: Func::And,
                    ty: Type::Boolean,
                    args: preds.into_iter().map(Arg::Expr).collect(),
                },
                self.st.span,
            )?),
        };
        Ok(Element {
            col: cols[e.column],
            labels: e.label_expr.as_ref().map(label),
            filter,
        })
    }

    /// A graph data change over its input. An inserted element whose variable the input binds is that element;
    /// any other gets a new column, shared by its later mentions in the same `INSERT`.
    pub(crate) fn graph_change(
        &mut self,
        rel: &bound::Rel,
        graph: &crossdb_catalog::PropertyGraph,
        action: BAction,
        items: &[BItem],
        detach: Option<bool>,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let input = self.rel(rel.inputs[0])?;
        let in_cols = self.cols_of(rel.inputs[0]);
        let in_bound = self.st.tree.rel(rel.inputs[0]).columns.clone();
        let mut inserted: Vec<(Ident, ColId)> = Vec::new();
        let mut out = Vec::new();
        for it in items {
            out.push(match it {
                BItem::InsertPath(path) => {
                    let mut els = Vec::new();
                    for e in path {
                        let edge = e.direction.is_some();
                        let known = e.variable.as_ref().and_then(|v| {
                            inserted
                                .iter()
                                .rev()
                                .find(|(n, _)| n.matches(v))
                                .map(|x| x.1)
                                .or_else(|| {
                                    in_bound
                                        .iter()
                                        .zip(&in_cols)
                                        .rev()
                                        .find(|(c, _)| {
                                            c.name.as_ref().is_some_and(|n| n.matches(v))
                                                && matches!(c.ty, Type::Node | Type::Edge)
                                        })
                                        .map(|x| *x.1)
                                })
                        });
                        let col = match known {
                            Some(c) => c,
                            None => {
                                let ty = if edge { Type::Edge } else { Type::Node };
                                let name = e.variable.as_ref().map(|v| v.text.clone());
                                let c = self.col(
                                    Column {
                                        name: name.unwrap_or_default(),
                                        ty,
                                        nullable: false,
                                        collation: None,
                                        base: None,
                                    },
                                    span,
                                )?;
                                if let Some(v) = &e.variable {
                                    inserted.push((v.clone(), c));
                                }
                                c
                            }
                        };
                        let mut props = Vec::new();
                        for (p, x) in &e.properties {
                            props.push((p.text.clone(), self.free_expr(*x)?));
                        }
                        els.push(InsertElement {
                            col,
                            dir: e.direction.map(edge_dir),
                            labels: e.labels.iter().map(|l| l.text.clone()).collect(),
                            props,
                        });
                    }
                    GraphItem::InsertPath(els)
                }
                BItem::SetProperty {
                    var,
                    property,
                    value,
                } => GraphItem::SetProperty {
                    var: self.var_col(*var)?,
                    prop: property.text.clone(),
                    value: self.free_expr(*value)?,
                },
                BItem::SetAll { var, properties } => {
                    let var = self.var_col(*var)?;
                    let mut props = Vec::new();
                    for (p, x) in properties {
                        props.push((p.text.clone(), self.free_expr(*x)?));
                    }
                    GraphItem::SetAll { var, props }
                }
                BItem::SetLabel { var, label } => GraphItem::SetLabel {
                    var: self.var_col(*var)?,
                    label: label.text.clone(),
                },
                BItem::RemoveProperty { var, property } => GraphItem::RemoveProperty {
                    var: self.var_col(*var)?,
                    prop: property.text.clone(),
                },
                BItem::RemoveLabel { var, label } => GraphItem::RemoveLabel {
                    var: self.var_col(*var)?,
                    label: label.text.clone(),
                },
                BItem::Delete(x) => GraphItem::Delete(self.free_expr(*x)?),
            });
        }
        let action = match action {
            BAction::Insert => GraphAction::Insert,
            BAction::Set => GraphAction::Set,
            BAction::Remove => GraphAction::Remove,
            BAction::Delete => GraphAction::Delete,
        };
        let n = self.node(
            Op::GraphChange {
                graph: qname(&graph.name),
                action,
                items: out,
                detach: detach.unwrap_or(false),
            },
            vec![input],
            span,
        )?;
        Ok((n, Vec::new()))
    }

    /// The column an element variable expression names.
    fn var_col(&mut self, e: BExpr) -> Result<ColId> {
        let x = self.bexpr(e).clone();
        match x.kind {
            ExprKind::Column { rel, index, .. } => self.rel_col(rel, index, x.span),
            _ => Err(internal(x.span, "an element variable that isn't a column")),
        }
    }
}

fn path_mode(m: BPathMode) -> PathMode {
    match m {
        BPathMode::Walk => PathMode::Walk,
        BPathMode::Trail => PathMode::Trail,
        BPathMode::Simple => PathMode::Simple,
        BPathMode::Acyclic => PathMode::Acyclic,
    }
}

fn edge_dir(d: EdgeDirection) -> EdgeDir {
    match d {
        EdgeDirection::Right => EdgeDir::Right,
        EdgeDirection::Left => EdgeDir::Left,
        EdgeDirection::Undirected => EdgeDir::Undirected,
        EdgeDirection::LeftOrRight => EdgeDir::LeftOrRight,
        EdgeDirection::LeftOrUndirected => EdgeDir::LeftOrUndirected,
        EdgeDirection::UndirectedOrRight => EdgeDir::UndirectedOrRight,
        EdgeDirection::Any => EdgeDir::Any,
    }
}

fn label(l: &LabelTree) -> LabelExpr {
    match l {
        LabelTree::Name(n) => LabelExpr::Name(n.text.clone()),
        LabelTree::Wildcard => LabelExpr::Wildcard,
        LabelTree::Not(x) => LabelExpr::Not(Box::new(label(x))),
        LabelTree::And(v) => LabelExpr::And(v.iter().map(label).collect()),
        LabelTree::Or(v) => LabelExpr::Or(v.iter().map(label).collect()),
    }
}
