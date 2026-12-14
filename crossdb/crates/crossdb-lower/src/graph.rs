//! Graph steps and graph writes (wiki: CrossDB-IR-Text-Format, "Lowering", "Graph").
//!
//! `MATCH`, `FOLLOW` and `REACH` lower to the IR's `NodeScan`, `Expand` and `PathSearch`. A graph write lowers to
//! `Insert`, `Update` or `Delete` on the mapped tables, one per table (JAM-1057, decision 25bj); `element` builds
//! the element a row is and `element_key` reads an element's key column back (decision 25bn).

use std::sync::Arc;

use crossdb_bind::bound::{
    self, Count, Direction as BDir, EdgeTest, ExprId as BExpr, GraphWrite, LabelTree, NodeTest,
    PathMode as BMode, PathSelect as BSelect, RelId, RelOp, Repeat,
};
use crossdb_bind::collation::Coll;
use crossdb_catalog::{PropertyGraph, Table};
use crossdb_crossql::span::Span;
use crossdb_ir::expr::Arg;
use crossdb_ir::graph::{LabelExpr, PathMode};
use crossdb_ir::op::{
    Direction, Hop, HopCount, JoinKind, OutItem, PathSelect, QName, RepeatUnit, SetKind, SetMap,
};
use crossdb_ir::{ColId, Column, Expr, ExprId, Func, NodeId, Op};
use crossdb_types::ty::Type;

use crate::{Lowerer, Result, internal, qname};

impl Lowerer<'_> {
    /// The IR column of `PathSearch` relation `rel`'s local column `index` (decision 25am).
    pub(crate) fn local_col(&self, rel: RelId, index: usize, span: Span) -> Result<ColId> {
        self.locals
            .iter()
            .rev()
            .find(|l| l.0 == rel)
            .and_then(|l| l.1.get(index).copied())
            .ok_or_else(|| internal(span, "a REACH local outside its PathSearch"))
    }

    /// `x IS LABELED tree`: `is_labeled` per label name, under `and`, `or` and `not`; `%` is any element.
    pub(crate) fn labeled(&mut self, x: ExprId, tree: &LabelTree, at: BExpr) -> Result<ExprId> {
        match tree {
            LabelTree::Name(n) => self.call(
                Func::IsLabeled,
                Type::Boolean,
                vec![Arg::Expr(x), Arg::Name(n.text.clone())],
                at,
            ),
            LabelTree::Wildcard => {
                self.call(Func::IsNotNull, Type::Boolean, vec![Arg::Expr(x)], at)
            }
            LabelTree::Not(t) => {
                let a = self.labeled(x, t, at)?;
                self.call(Func::Not, Type::Boolean, vec![Arg::Expr(a)], at)
            }
            LabelTree::And(ts) | LabelTree::Or(ts) => {
                let mut a = Vec::new();
                for t in ts {
                    a.push(Arg::Expr(self.labeled(x, t, at)?));
                }
                let f = if matches!(tree, LabelTree::And(_)) {
                    Func::And
                } else {
                    Func::Or
                };
                self.call(f, Type::Boolean, a, at)
            }
        }
    }

    /// The input's node and columns, then fresh columns for the rest of the relation's columns.
    fn graph_input(
        &mut self,
        r: RelId,
        rel: &bound::Rel,
        fresh: usize,
    ) -> Result<(Option<NodeId>, Vec<ColId>)> {
        let (input, mut cols) = match rel.inputs.first() {
            Some(i) => (Some(self.rel(*i)?), self.cols_of(*i)),
            None => (None, Vec::new()),
        };
        let start = rel.columns.len() - fresh;
        for c in &rel.columns[start..] {
            cols.push(self.new_col(c, rel.span)?);
        }
        // Filters name the step's own variables.
        self.cols[r.0 as usize] = Some(cols.clone());
        Ok((input, cols))
    }

    fn opt_expr(&mut self, e: Option<BExpr>) -> Result<Option<ExprId>> {
        e.map(|e| self.free_expr(e)).transpose()
    }

    /// `MATCH x [IS labels] [WHERE ...]`.
    pub(crate) fn node_scan(
        &mut self,
        r: RelId,
        rel: &bound::Rel,
        graph: &PropertyGraph,
        node: &NodeTest,
        optional: bool,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let (input, cols) = self.graph_input(r, rel, 1)?;
        let filter = self.opt_expr(node.filter)?;
        let n = self.node(
            Op::NodeScan {
                graph: qname(&graph.name),
                node: *cols.last().expect("the node column"),
                labels: node.labels.as_ref().map(label),
                filter,
                optional,
            },
            input.into_iter().collect(),
            rel.span,
        )?;
        Ok((n, cols))
    }

    /// `FOLLOW dir labels [AS e] [WHERE ...] TO m ...`. A hop back to a node the input binds reuses its column.
    pub(crate) fn expand(
        &mut self,
        r: RelId,
        rel: &bound::Rel,
        graph: &PropertyGraph,
        (from, edge, via, edge_where): (usize, &EdgeTest, bool, Option<BExpr>),
        (to, to_node): (Option<usize>, &NodeTest),
        optional: bool,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let fresh = usize::from(via) + usize::from(to.is_none());
        let (input, cols) = self.graph_input(r, rel, fresh)?;
        let in_len = cols.len() - fresh;
        let via_col = via.then(|| cols[in_len]);
        let to_col = match to {
            Some(k) => cols[k],
            None => *cols.last().expect("the node column"),
        };
        let edge_where = self.opt_expr(edge_where)?;
        let to_where = self.opt_expr(to_node.filter)?;
        let input = input.ok_or_else(|| internal(rel.span, "FOLLOW without an input"))?;
        let n = self.node(
            Op::Expand {
                graph: qname(&graph.name),
                from: cols[from],
                label: label(&edge.labels),
                dir: direction(edge.direction),
                to: to_col,
                via: via_col,
                edge_where,
                to_labels: to_node.labels.as_ref().map(label),
                to_where,
                optional,
            },
            vec![input],
            rel.span,
        )?;
        Ok((n, cols))
    }

    /// `REACH ...`: the input's columns, then the node reached and the path. The repetition's own columns are
    /// local to the `PathSearch` (decision 25am).
    pub(crate) fn path_search(
        &mut self,
        r: RelId,
        rel: &bound::Rel,
        graph: &PropertyGraph,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let RelOp::PathSearch {
            from,
            unit,
            min,
            max,
            mode,
            select,
            to_node,
            each_edge,
            each_node,
            locals,
            optional,
            ..
        } = &rel.op
        else {
            return Err(internal(rel.span, "a PathSearch that isn't one"));
        };
        let (input, cols) = self.graph_input(r, rel, 2)?;
        let input = input.ok_or_else(|| internal(rel.span, "REACH without an input"))?;
        let mut local = Vec::new();
        for c in locals {
            local.push(self.new_col(c, rel.span)?);
        }
        self.locals.push((r, local.clone()));
        let unit = match unit {
            Repeat::Edge(e) => RepeatUnit::Edge(label(&e.labels), direction(e.direction)),
            Repeat::Hops(hops) => {
                let mut out = Vec::new();
                for h in hops {
                    out.push(Hop {
                        label: label(&h.edge.labels),
                        dir: direction(h.edge.direction),
                        to: local[h.to],
                        via: h.via.map(|v| local[v]),
                        edge_where: self.opt_expr(h.edge_where)?,
                        to_labels: h.to_node.labels.as_ref().map(label),
                        to_where: self.opt_expr(h.to_node.filter)?,
                    });
                }
                RepeatUnit::Steps(out)
            }
        };
        let each = |l: &mut Self, v: &[(usize, BExpr)]| -> Result<Vec<(ColId, ExprId)>> {
            v.iter()
                .map(|(k, f)| Ok((local[*k], l.free_expr(*f)?)))
                .collect()
        };
        let each_edge = each(self, each_edge)?;
        let each_node = each(self, each_node)?;
        let min_hops = self.hop_count(*min)?;
        let max_hops = max.map(|m| self.hop_count(m)).transpose()?;
        let select = match select {
            BSelect::All => PathSelect::All,
            BSelect::Any => PathSelect::Any,
            BSelect::AnyK(k) => PathSelect::AnyK(self.free_expr(*k)?),
            BSelect::Shortest(k) => PathSelect::Shortest(self.free_expr(*k)?),
            BSelect::AllShortest => PathSelect::AllShortest,
        };
        let filter = self.opt_expr(to_node.filter)?;
        self.locals.pop();
        let n = self.node(
            Op::PathSearch {
                graph: qname(&graph.name),
                from: cols[*from],
                unit,
                min_hops,
                max_hops,
                mode: match mode {
                    BMode::Walk => PathMode::Walk,
                    BMode::Trail => PathMode::Trail,
                    BMode::Acyclic => PathMode::Acyclic,
                },
                select,
                to: cols[cols.len() - 2],
                path: cols[cols.len() - 1],
                to_labels: to_node.labels.as_ref().map(label),
                filter,
                each_edge,
                each_node,
                optional: *optional,
            },
            vec![input],
            rel.span,
        )?;
        Ok((n, cols))
    }

    fn hop_count(&mut self, c: Count) -> Result<HopCount> {
        Ok(match c {
            Count::Lit(n) => HopCount::Lit(n),
            Count::Param(e) => HopCount::Expr(self.free_expr(e)?),
        })
    }

    /// A graph write: `Insert`, `Update` or `Delete` on the mapped tables (decision 25bj). The output is the
    /// bound relation's columns: the input's, then any new element.
    pub(crate) fn graph_write(
        &mut self,
        rel: &bound::Rel,
        graph: &PropertyGraph,
        write: &GraphWrite,
        tables: &[Arc<Table>],
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let input = self.rel(rel.inputs[0])?;
        let in_cols = self.cols_of(rel.inputs[0]);
        let g = qname(&graph.name);
        match write {
            GraphWrite::AddNode {
                table,
                columns,
                values,
            } => {
                let et = &graph.vertices[*table];
                let given = self.given(columns, values, &mut input.clone(), span)?;
                self.insert_element(rel, &g, (et, &tables[0]), given, (input, &in_cols), true)
            }
            GraphWrite::Connect {
                table,
                from,
                to,
                columns,
                values,
                alias,
            } => {
                let et = &graph.edges[*table];
                let mut given = self.given(columns, values, &mut input.clone(), span)?;
                if let Some((src, dst)) = &et.endpoints {
                    for (end, var, vt) in [(src, *from, &tables[1]), (dst, *to, &tables[2])] {
                        for (c, r) in end.columns.iter().zip(&end.referenced) {
                            let x = self.ir_expr(Expr::Col(in_cols[var]), span)?;
                            let k = self.element_key(x, vt, *r, span)?;
                            given.retain(|(k2, _)| k2 != c);
                            given.push((*c, k));
                        }
                    }
                }
                self.insert_element(rel, &g, (et, &tables[0]), given, (input, &in_cols), *alias)
            }
            GraphWrite::Change {
                var,
                edge,
                tables: idx,
                set,
            } => {
                let list = if *edge { &graph.edges } else { &graph.vertices };
                let mut branches = Vec::new();
                for (i, t) in idx.iter().zip(tables) {
                    let et = &list[*i];
                    let (mut n, rowid, tcols) =
                        self.element_rows(input, in_cols[*var], et, t, span)?;
                    let mut items = Vec::new();
                    for (p, v) in set {
                        let c = et
                            .property(p)
                            .and_then(|pr| pr.column)
                            .ok_or_else(|| internal(span, "CHANGE of a property with no column"))?;
                        let x = self.expr(*v, &mut n)?;
                        let x = self.cast_into(x, &t.columns[c].ty, span)?;
                        items.push((t.columns[c].name.text.clone(), x));
                    }
                    let _ = tcols;
                    let returning = self.pass_on(&in_cols, idx.len() > 1, span)?;
                    let u = self.node(
                        Op::Update {
                            table: qname(&t.name),
                            rowid,
                            set: items,
                            returning: returning.clone(),
                        },
                        vec![n],
                        span,
                    )?;
                    branches.push((u, returning));
                }
                self.union_branches(branches, &in_cols, rel, span)
            }
            GraphWrite::Disconnect { var, tables: idx }
            | GraphWrite::RemoveNode { var, tables: idx } => {
                let edge = matches!(write, GraphWrite::Disconnect { .. });
                let list = if edge { &graph.edges } else { &graph.vertices };
                let mut branches = Vec::new();
                for (i, t) in idx.iter().zip(tables) {
                    let (n, rowid, _) =
                        self.element_rows(input, in_cols[*var], &list[*i], t, span)?;
                    let returning = self.pass_on(&in_cols, idx.len() > 1, span)?;
                    let d = self.node(
                        Op::Delete {
                            table: qname(&t.name),
                            rowid,
                            returning: returning.clone(),
                        },
                        vec![n],
                        span,
                    )?;
                    branches.push((d, returning));
                }
                self.union_branches(branches, &in_cols, rel, span)
            }
        }
    }

    /// `WITH (p = v, ...)`: each table column and its value over the input's rows.
    fn given(
        &mut self,
        columns: &[usize],
        values: &[BExpr],
        input: &mut NodeId,
        _span: Span,
    ) -> Result<Vec<(usize, ExprId)>> {
        let mut out = Vec::new();
        for (c, v) in columns.iter().zip(values) {
            out.push((*c, self.expr(*v, input)?));
        }
        Ok(out)
    }

    /// `x` cast to `ty` when it is of another type.
    fn cast_into(&mut self, x: ExprId, ty: &Type, span: Span) -> Result<ExprId> {
        if self.ir.expr_type(x) == *ty {
            return Ok(x);
        }
        self.ir_expr(
            Expr::Cast {
                arg: x,
                ty: ty.clone(),
            },
            span,
        )
    }

    /// `element_key<T>(x, 'table', 'column')`: key column `k` of table `t` read from element `x`.
    fn element_key(&mut self, x: ExprId, t: &Table, k: usize, span: Span) -> Result<ExprId> {
        self.ir_expr(
            Expr::Call {
                func: Func::ElementKey,
                ty: t.columns[k].ty.clone(),
                args: vec![
                    Arg::Expr(x),
                    Arg::Name(qname(&t.name).to_string()),
                    Arg::Name(t.columns[k].name.text.clone()),
                ],
            },
            span,
        )
    }

    /// The rows of table `t` behind the input's element column `var`: the input joined with the table's scan on
    /// the element's key. Returns the join, the row id column and the table's columns.
    fn element_rows(
        &mut self,
        input: NodeId,
        var: ColId,
        et: &crossdb_catalog::ElementTable,
        t: &Arc<Table>,
        span: Span,
    ) -> Result<(NodeId, ColId, Vec<ColId>)> {
        let rel = table_rel(t, span);
        let mut rowid = None;
        let (scan, tcols) = self.scan(t, &rel, Some(&mut rowid))?;
        let rowid = rowid.ok_or_else(|| internal(span, "a scan without its row id"))?;
        let mut conj = Vec::new();
        for &k in &et.key {
            let x = self.ir_expr(Expr::Col(var), span)?;
            let key = self.element_key(x, t, k, span)?;
            let c = self.ir_expr(Expr::Col(tcols[k]), span)?;
            conj.push(self.ir_expr(
                Expr::Call {
                    func: Func::Eq,
                    ty: Type::Boolean,
                    args: vec![Arg::Expr(c), Arg::Expr(key)],
                },
                span,
            )?);
        }
        let on = match conj.len() {
            0 => return Err(internal(span, "an element table with no key")),
            1 => conj[0],
            _ => self.ir_expr(
                Expr::Call {
                    func: Func::And,
                    ty: Type::Boolean,
                    args: conj.into_iter().map(Arg::Expr).collect(),
                },
                span,
            )?,
        };
        let n = self.node(
            Op::Join {
                kind: JoinKind::Inner,
                on: Some(on),
            },
            vec![input, scan],
            span,
        )?;
        Ok((n, rowid, tcols))
    }

    /// The input's columns as a change's `returning`: themselves, or fresh copies when the change is one branch
    /// of several (each branch then defines its own columns for the union).
    fn pass_on(&mut self, in_cols: &[ColId], copy: bool, span: Span) -> Result<Vec<OutItem>> {
        let mut out = Vec::new();
        for &c in in_cols {
            if !copy {
                out.push(OutItem { col: c, expr: None });
                continue;
            }
            let col = self.ir.column(c).clone();
            let f = self.col(Column { base: None, ..col }, span)?;
            let x = self.ir_expr(Expr::Col(c), span)?;
            out.push(OutItem {
                col: f,
                expr: Some(x),
            });
        }
        Ok(out)
    }

    /// One change per mapped table: a single branch is the result; several are unioned (`UNION ALL`).
    pub(crate) fn union_branches(
        &mut self,
        branches: Vec<(NodeId, Vec<OutItem>)>,
        in_cols: &[ColId],
        rel: &bound::Rel,
        span: Span,
    ) -> Result<(NodeId, Vec<ColId>)> {
        if branches.len() == 1 {
            let (n, out) = branches.into_iter().next().expect("one branch");
            return Ok((n, out.iter().map(|o| o.col).collect()));
        }
        let mut map = Vec::new();
        for (i, b) in rel.columns.iter().enumerate().take(in_cols.len()) {
            let target = self.new_col(b, span)?;
            map.push(SetMap {
                sources: branches.iter().map(|(_, out)| out[i].col).collect(),
                target,
            });
        }
        let cols = map.iter().map(|m| m.target).collect();
        let n = self.node(
            Op::SetOp {
                kind: SetKind::Union,
                all: true,
                map,
            },
            branches.into_iter().map(|b| b.0).collect(),
            span,
        )?;
        Ok((n, cols))
    }

    /// `ADD NODE` or `CONNECT`: one row into the element table per input row. A `Project` gives each written
    /// column its value, and each key column with no value its default, so `returning` can read the key as
    /// written and build the new element with `element`.
    fn insert_element(
        &mut self,
        rel: &bound::Rel,
        g: &QName,
        (et, t): (&crossdb_catalog::ElementTable, &Arc<Table>),
        mut given: Vec<(usize, ExprId)>,
        (input, in_cols): (NodeId, &[ColId]),
        new_element: bool,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let table = qname(&t.name);
        for &k in &et.key {
            if !given.iter().any(|(c, _)| *c == k) {
                let d = self.ir_expr(
                    Expr::Call {
                        func: Func::Default,
                        ty: t.columns[k].ty.clone(),
                        args: vec![],
                    },
                    span,
                )?;
                given.push((k, d));
            }
        }
        let mut out: Vec<OutItem> = in_cols
            .iter()
            .map(|c| OutItem {
                col: *c,
                expr: None,
            })
            .collect();
        let mut written = Vec::new();
        for (k, x) in &given {
            let c = &t.columns[*k];
            let col = self.col(
                Column {
                    name: c.name.text.clone(),
                    ty: c.ty.clone(),
                    nullable: c.nullable,
                    collation: None,
                    base: Some((table.clone(), c.name.text.clone())),
                },
                span,
            )?;
            out.push(OutItem {
                col,
                expr: Some(*x),
            });
            written.push((*k, col));
        }
        let p = self.node(Op::Project { out }, vec![input], span)?;
        let map = written
            .iter()
            .map(|(k, c)| (*c, t.columns[*k].name.text.clone()))
            .collect();
        let mut returning: Vec<OutItem> = in_cols
            .iter()
            .map(|c| OutItem {
                col: *c,
                expr: None,
            })
            .collect();
        let mut cols = in_cols.to_vec();
        if new_element {
            let mut args = vec![Arg::Name(g.to_string()), Arg::Name(table.to_string())];
            for &k in &et.key {
                let c = written
                    .iter()
                    .find(|w| w.0 == k)
                    .map(|w| w.1)
                    .ok_or_else(|| internal(span, "a key column with no value"))?;
                args.push(Arg::Expr(self.ir_expr(Expr::Col(c), span)?));
            }
            let b = rel
                .columns
                .last()
                .ok_or_else(|| internal(span, "a graph write with no element column"))?;
            let x = self.ir_expr(
                Expr::Call {
                    func: Func::Element,
                    ty: b.ty.clone(),
                    args,
                },
                span,
            )?;
            let col = self.new_col(b, span)?;
            returning.push(OutItem { col, expr: Some(x) });
            cols.push(col);
        }
        let n = self.node(
            Op::Insert {
                table,
                map,
                returning,
            },
            vec![p],
            span,
        )?;
        Ok((n, cols))
    }
}

/// A bound table relation for `t`'s scan: every column, with its name, type and collation.
pub(crate) fn table_rel(t: &Arc<Table>, span: Span) -> bound::Rel {
    bound::Rel {
        op: RelOp::Table(t.clone()),
        inputs: Vec::new(),
        exprs: Vec::new(),
        columns: t
            .columns
            .iter()
            .map(|c| bound::Column {
                name: Some(c.name.clone()),
                qualifier: None,
                ty: c.ty.clone(),
                nullable: c.nullable,
                collation: (c.ty == Type::Text).then(|| match &c.collation {
                    Some(k) => Coll::Implicit(k.clone()),
                    None => Coll::Default,
                }),
                model: bound::Model::default(),
            })
            .collect(),
        span,
    }
}

fn direction(d: BDir) -> Direction {
    match d {
        BDir::Out => Direction::Out,
        BDir::In => Direction::In,
        BDir::Either => Direction::Any,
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
