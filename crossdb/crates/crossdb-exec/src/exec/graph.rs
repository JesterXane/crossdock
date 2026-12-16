//! Running `Match`, `Expand` and `PathSearch` (DB 18 decisions 235 and 240 to 249): the plan's element scans give
//! each path pattern's start nodes for each input row; [`crate::graph`] searches from them.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crossdb_catalog::Ident;
use crossdb_ir::expr::Arg;
use crossdb_ir::graph::PathMode;
use crossdb_ir::graph::{EdgeDir, LabelExpr, PathPrefix, Search as IrSearch};
use crossdb_ir::op::{Direction, HopCount, MatchMode, Op, PathSelect, RepeatUnit};
use crossdb_ir::{ColId, Expr, ExprId, Func, NodeId};
use crossdb_opt::{PlanId, PlanOp};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use super::{Cx, Exec};
use crate::dml::rows_of;
use crate::error::{At, ExecError, Result};
use crate::graph::nfa::{Elem, Nfa, StepHop};
use crate::graph::run::{self, MatchPlan, PathPlan, StepChecks};
use crate::graph::search::{Found, Sel};
use crate::graph::{ElemRef, GraphDef, PlanGraphs};
use crate::pipeline::{Flow, collect};
use crate::source::{AdjDir, ROWID, Row};

/// How a graph step finds its start elements for one input row.
type StartsFn<'a, E> =
    dyn Fn(&E, &GraphDef, &PlanGraphs, &Input, &Row, &Cx<'_>) -> Result<Vec<ElemRef>> + Sync + 'a;
/// The extra output columns a graph step derives from one found path.
type ExtraFn<'a> =
    dyn Fn(&PlanGraphs, &GraphDef, &Found) -> Result<Vec<(ColId, Option<Value>)>> + Sync + 'a;

/// A materialized input: its layout, types and rows.
struct Input {
    layout: Vec<ColId>,
    types: Vec<Type>,
    rows: Vec<Row>,
}

impl Exec<'_> {
    fn plan_graphs(&self) -> Result<&Arc<PlanGraphs>> {
        self.graphs
            .as_ref()
            .ok_or_else(|| ExecError::internal("a graph operator in a plan that reads no graph"))
    }

    /// The node's input, with the outer row's columns; with no input, the outer row alone.
    async fn graph_input(&self, n: NodeId, inputs: &[PlanId], cx: &Cx<'_>) -> Result<Input> {
        if self.ir.node(n).inputs.is_empty() {
            return Ok(Input {
                layout: cx.outer.iter().map(|(c, _, _)| *c).collect(),
                types: cx.outer.iter().map(|(_, t, _)| t.clone()).collect(),
                rows: vec![cx.outer.iter().map(|(_, _, v)| v.clone()).collect()],
            });
        }
        let flow = self.node(inputs[0], cx).await?;
        let flow = self.with_outer(flow, cx);
        let layout = flow.layout.clone();
        let types = flow.types.clone();
        let rows = collect(flow, &cx.shared, cx.workers, "graph", None).await?;
        Ok(Input {
            layout,
            types,
            rows: rows.values()?,
        })
    }

    /// `cx` with one input row's columns as outer values, for the element scans' seeks.
    fn row_cx<'w>(&self, cx: &Cx<'w>, input: &Input, row: &Row) -> Cx<'w> {
        let mut outer = (*cx.outer).clone();
        for (i, c) in input.layout.iter().enumerate() {
            if !outer.iter().any(|(x, _, _)| x == c) {
                outer.push((*c, input.types[i].clone(), row[i].clone()));
            }
        }
        Cx {
            outer: Arc::new(outer),
            workers: cx.workers,
            shared: cx.shared.clone(),
        }
    }

    /// The flow of a graph operator's output rows.
    fn graph_flow(&self, n: NodeId, rows: &[Row], cx: &Cx<'_>) -> Result<Flow> {
        let outputs = self.outputs(n).to_vec();
        let types: Vec<Type> = outputs
            .iter()
            .map(|c| self.ir.column(*c).ty.clone())
            .collect();
        let mut f = Flow::rows(Arc::new(rows_of(types, rows)?), outputs, false);
        f.card = (rows.len() as u64, Some(rows.len() as u64));
        Ok(self.with_outer(f, cx))
    }

    /// A path search count (`ANY k`, `SHORTEST k`): `CQ-RUN-0022` when it is NULL or negative (decision 249).
    fn path_count(&self, e: ExprId, cx: &Cx<'_>) -> Result<u64> {
        let v = self.constant(e, cx)?;
        let k = v.as_ref().and_then(crate::eval::num::to_i64);
        match (v, k) {
            (None, _) => Err(ExecError::path_count(
                "a path search count must not be NULL",
            )),
            (Some(_), Some(k)) if k >= 0 => Ok(k as u64),
            (Some(_), Some(k)) => Err(ExecError::path_count(format!(
                "a path search count must not be negative: {k}"
            ))),
            (Some(_), None) => Err(ExecError::internal("a path search count isn't an integer")),
        }
    }

    fn selection(&self, p: Option<&PathPrefix>, cx: &Cx<'_>) -> Result<Sel> {
        Ok(match p.and_then(|p| p.search) {
            None | Some(IrSearch::All) => Sel::All,
            Some(IrSearch::Any(None)) => Sel::Any(1),
            Some(IrSearch::Any(Some(k))) => Sel::Any(self.path_count(k, cx)?),
            Some(IrSearch::AnyShortest) => Sel::AnyShortest,
            Some(IrSearch::AllShortest) => Sel::AllShortest,
            Some(IrSearch::Shortest(k)) => Sel::Shortest(self.path_count(k, cx)?),
            Some(IrSearch::ShortestGroups(k)) => Sel::Groups(self.path_count(k, cx)?),
        })
    }

    /// The nodes an element scan gives as start candidates: the rows it reads, or for an edge the nodes at both of
    /// its ends. The search checks each candidate against the pattern.
    fn element_starts(
        &self,
        g: &GraphDef,
        graphs: &PlanGraphs,
        element: ColId,
        access: &crossdb_opt::Access,
        cx: &Cx<'_>,
    ) -> Result<BTreeSet<ElemRef>> {
        let ir = self.ir;
        let edge = ir.column(element).ty == Type::Edge;
        let mut out = BTreeSet::new();
        for (pos, t) in g.tables.iter().enumerate() {
            let name: Vec<String> = t.def.table.parts.iter().map(|p| p.text.clone()).collect();
            if t.edge != edge || name != access.table {
                continue;
            }
            let col_pos = |e: ExprId| -> Option<usize> {
                let Expr::Call {
                    func: Func::Member,
                    args,
                    ..
                } = ir.expr(e)
                else {
                    return None;
                };
                let (Some(Arg::Expr(v)), Some(Arg::Name(p))) = (args.first(), args.get(1)) else {
                    return None;
                };
                if *ir.expr(*v) != Expr::Col(element) {
                    return None;
                }
                t.def.property(&Ident::new(p.clone()))?.column
            };
            let read = self.index_read_by(access, &col_pos, &t.types, cx)?;
            let batches = match read {
                Some(r) => t.source.read(&r, &[ROWID])?,
                None => {
                    let mut all = Vec::new();
                    for m in 0..t.source.morsels() {
                        all.extend(t.source.scan(m, &[ROWID])?);
                    }
                    all
                }
            };
            for b in batches {
                for r in b.rows()? {
                    let Some(Some(Value::Int64(id))) = r.first() else {
                        return Err(ExecError::internal("an element read gave no row id"));
                    };
                    let at = ElemRef {
                        table: pos as u32,
                        row: *id,
                    };
                    if edge {
                        for d in [AdjDir::Out, AdjDir::In] {
                            out.extend(graphs.endpoint(g, at, d)?);
                        }
                    } else {
                        out.insert(at);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Every node of the graph: the start candidates of a path pattern the plan gave no start scan.
    fn all_nodes(&self, g: &GraphDef) -> Result<BTreeSet<ElemRef>> {
        let mut out = BTreeSet::new();
        for (pos, t) in g.tables.iter().enumerate().filter(|(_, t)| !t.edge) {
            for m in 0..t.source.morsels() {
                for b in t.source.scan(m, &[ROWID])? {
                    for r in b.rows()? {
                        if let Some(Some(Value::Int64(id))) = r.first() {
                            out.insert(ElemRef {
                                table: pos as u32,
                                row: *id,
                            });
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    pub(super) async fn graph_match(
        &self,
        n: NodeId,
        inputs: &[PlanId],
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let ir = self.ir;
        let node = ir.node(n);
        let Op::Match {
            graph,
            pattern,
            keep,
            match_mode,
            filter,
            optional,
        } = &node.op
        else {
            return Err(ExecError::internal("graph_match on another operator"));
        };
        let graphs = Arc::clone(self.plan_graphs()?);
        let g = graphs.graph(graph)?;
        let input = self.graph_input(n, inputs, cx).await?;
        // The element scans: per path pattern, its start scans and whether it is read reversed.
        let first_scan = usize::from(!node.inputs.is_empty());
        let mut starts: Vec<Vec<(ColId, &crossdb_opt::Access)>> = vec![Vec::new(); pattern.len()];
        let mut reversed = vec![false; pattern.len()];
        for id in &inputs[first_scan.min(inputs.len())..] {
            if let PlanOp::ElementScan {
                element,
                access,
                path,
                start,
                reversed: r,
                ..
            } = &self.plan.node(*id).op
                && *path < pattern.len()
            {
                reversed[*path] = *r;
                if *start {
                    starts[*path].push((*element, access));
                }
            }
        }
        // The pattern's columns, by path pattern.
        let mut own: Vec<Vec<ColId>> = Vec::new();
        let mut pcols: Vec<ColId> = Vec::new();
        for p in pattern {
            let mut cols: Vec<ColId> = p.var.into_iter().collect();
            p.term.cols(&mut cols);
            for c in &cols {
                if !pcols.contains(c) && !input.layout.contains(c) {
                    pcols.push(*c);
                }
            }
            own.push(cols);
        }
        let mut eval_layout = input.layout.clone();
        eval_layout.extend(pcols.iter().copied());
        let outputs = self.outputs(n).to_vec();
        let out_types: Vec<Type> = outputs.iter().map(|c| ir.column(*c).ty.clone()).collect();
        let mut out_layout = outputs.clone();
        out_layout.extend(input.layout.iter().copied());
        let mut filters = HashMap::new();
        let mut deferred = HashSet::new();
        let mut deferred_filters = Vec::new();
        for (i, p) in pattern.iter().enumerate() {
            let mut exprs = Vec::new();
            p.term.exprs(&mut exprs);
            for e in exprs {
                let refs = ir.expr_cols(e);
                let foreign = pcols
                    .iter()
                    .any(|c| refs.contains(*c) && !own[i].contains(c));
                if foreign {
                    deferred.insert(e);
                    deferred_filters.push(self.compile(e, &out_layout)?);
                } else {
                    filters.insert(e, self.compile(e, &eval_layout)?);
                }
            }
        }
        let mut paths = Vec::with_capacity(pattern.len());
        for (i, p) in pattern.iter().enumerate() {
            paths.push(PathPlan {
                nfa: Nfa::compile(ir, g, &p.term, reversed[i]),
                var: p.var,
                mode: p.prefix.and_then(|x| x.mode),
                sel: self.selection(p.prefix.as_ref(), cx)?,
            });
        }
        let keep = match keep {
            Some(k) => Some((k.mode, self.selection(Some(k), cx)?)),
            None => None,
        };
        let plan = MatchPlan {
            g,
            graphs: &graphs,
            env: &cx.shared.env,
            cancel: &cx.shared.cancel,
            paths,
            keep,
            different_edges: *match_mode != Some(MatchMode::RepeatableElements),
            eval_layout,
            input_len: input.layout.len(),
            filters,
            deferred,
            deferred_filters,
            outputs,
            out_types,
            filter: match filter {
                Some(f) => Some(self.compile(*f, &out_layout)?),
                None => None,
            },
            optional: *optional,
        };
        let mut rows = Vec::new();
        for row in &input.rows {
            cx.shared.cancel.check()?;
            let rcx = self.row_cx(cx, &input, row);
            let mut path_starts = Vec::with_capacity(pattern.len());
            for scans in &starts {
                let set = if scans.is_empty() {
                    self.all_nodes(g)?
                } else {
                    let mut set = BTreeSet::new();
                    for (element, access) in scans {
                        set.extend(self.element_starts(g, &graphs, *element, access, &rcx)?);
                    }
                    set
                };
                path_starts.push(set.into_iter().collect::<Vec<_>>());
            }
            rows.extend(plan.rows(&input.layout, row, &path_starts)?);
        }
        self.graph_flow(n, &rows, cx)
    }

    /// The node an input row's `from` column names, in graph `g`.
    fn from_node(graphs: &PlanGraphs, g: &GraphDef, v: &Option<Value>) -> Result<Option<ElemRef>> {
        let Some(Value::Node(ge)) = v else {
            return Ok(None);
        };
        if ge.graph != g.id {
            return Ok(None);
        }
        Ok(graphs.resolve(ge)?.map(|(_, r, _)| r))
    }

    /// One output row: the input's columns and the values `extra` gives.
    fn graph_row(
        &self,
        n: NodeId,
        input: &Input,
        row: &Row,
        extra: &[(ColId, Option<Value>)],
    ) -> Row {
        self.outputs(n)
            .iter()
            .map(|c| match input.layout.iter().position(|x| x == c) {
                Some(p) => row[p].clone(),
                None => extra
                    .iter()
                    .find(|(x, _)| x == c)
                    .and_then(|(_, v)| v.clone()),
            })
            .collect()
    }

    /// The plan's start scans of graph step `n`: the element scans after its input that read start nodes.
    fn step_start_scans<'p>(
        &'p self,
        n: NodeId,
        inputs: &[PlanId],
    ) -> Vec<(ColId, &'p crossdb_opt::Access)> {
        let first_scan = usize::from(!self.ir.node(n).inputs.is_empty());
        let mut out = Vec::new();
        for id in &inputs[first_scan.min(inputs.len())..] {
            if let PlanOp::ElementScan {
                element,
                access,
                start: true,
                ..
            } = &self.plan.node(*id).op
            {
                out.push((*element, access));
            }
        }
        out
    }

    /// An automaton element over the tables of `g` that `labels` matches, binding `col`. Its conditions are kept
    /// beside it; `filter` only marks that it has some.
    fn step_elem(
        &self,
        g: &GraphDef,
        col: Option<ColId>,
        labels: Option<&LabelExpr>,
        edge: bool,
        group: bool,
        conds: &[(Option<ColId>, ExprId)],
    ) -> Elem {
        Elem {
            col,
            named: col.is_some_and(|c| !self.ir.column(c).name.is_empty()),
            edge,
            tables: g.matching(labels, edge),
            filter: conds.first().map(|c| c.1),
            group,
        }
    }

    /// Runs a graph step's automaton for each input row and makes its output rows. `starts` gives a row's start
    /// nodes; `extra` a match's values for the step's own columns; `post` a condition applied to each match's
    /// output row (the step's columns, then the input's).
    #[allow(clippy::too_many_arguments)]
    async fn run_step(
        &self,
        n: NodeId,
        inputs: &[PlanId],
        cx: &Cx<'_>,
        graph: &crossdb_ir::op::QName,
        nfa: Nfa,
        conds: Vec<Vec<(Option<ColId>, ExprId)>>,
        mode: Option<PathMode>,
        sel: Sel,
        optional: bool,
        starts: &StartsFn<'_, Self>,
        extra: &ExtraFn<'_>,
        post: Option<ExprId>,
    ) -> Result<Flow> {
        let graphs = Arc::clone(self.plan_graphs()?);
        let g = graphs.graph(graph)?;
        let input = self.graph_input(n, inputs, cx).await?;
        let mut eval_layout = input.layout.clone();
        for (el, cs) in nfa.elems.iter().zip(&conds) {
            for c in el.col.into_iter().chain(cs.iter().filter_map(|c| c.0)) {
                if !eval_layout.contains(&c) {
                    eval_layout.push(c);
                }
            }
        }
        let mut programs = Vec::with_capacity(conds.len());
        for cs in &conds {
            let mut ps = Vec::with_capacity(cs.len());
            for (var, e) in cs {
                ps.push((*var, self.compile(*e, &eval_layout)?));
            }
            programs.push(ps);
        }
        let outputs = self.outputs(n).to_vec();
        let mut post_layout: Vec<ColId> = outputs.clone();
        post_layout.extend(input.layout.iter().copied());
        let post = match post {
            Some(e) => Some(self.compile(e, &post_layout)?),
            None => None,
        };
        let mut rows = Vec::new();
        for row in &input.rows {
            cx.shared.cancel.check()?;
            let mut fixed = HashMap::new();
            for el in &nfa.elems {
                let Some(c) = el.col else { continue };
                let Some(p) = input.layout.iter().position(|x| *x == c) else {
                    continue;
                };
                let at = match &row[p] {
                    Some(Value::Node(ge) | Value::Edge(ge)) if ge.graph == g.id => {
                        graphs.resolve(ge)?.map(|(_, r, _)| r)
                    }
                    _ => None,
                };
                fixed.insert(c, at);
            }
            let st = starts(self, g, &graphs, &input, row, cx)?;
            let checks = StepChecks {
                g,
                graphs: &graphs,
                env: &cx.shared.env,
                cancel: &cx.shared.cancel,
                eval_layout: &eval_layout,
                input: row,
                conds: &programs,
                fixed: &fixed,
            };
            let mut any = false;
            for f in run::step_search(&checks, &nfa, mode, sel, &st)? {
                let out = self.graph_row(n, &input, row, &extra(&graphs, g, &f)?);
                if let Some(p) = &post {
                    let mut full = out.clone();
                    full.extend(row.iter().cloned());
                    if p.test(&full, &cx.shared.env)? != Some(true) {
                        continue;
                    }
                }
                any = true;
                rows.push(out);
            }
            if !any && optional {
                rows.push(self.graph_row(n, &input, row, &[]));
            }
        }
        self.graph_flow(n, &rows, cx)
    }

    /// The start node an input row's `from` column names, if any.
    fn from_start(
        g: &GraphDef,
        graphs: &PlanGraphs,
        input: &Input,
        row: &Row,
        from: ColId,
    ) -> Result<Vec<ElemRef>> {
        let fp = input
            .layout
            .iter()
            .position(|c| *c == from)
            .ok_or_else(|| ExecError::internal("a graph step's from column isn't in its input"))?;
        Ok(Self::from_node(graphs, g, &row[fp])?.into_iter().collect())
    }

    /// `NodeScan` (CrossQL's `MATCH`): the nodes the plan's start scans read, or every node, that pass its labels
    /// and `where`; once for each input row.
    pub(super) async fn node_scan(
        &self,
        n: NodeId,
        inputs: &[PlanId],
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let Op::NodeScan {
            graph,
            node,
            labels,
            filter,
            optional,
        } = &self.ir.node(n).op
        else {
            return Err(ExecError::internal("node_scan on another operator"));
        };
        let graphs = Arc::clone(self.plan_graphs()?);
        let g = graphs.graph(graph)?;
        let cs: Vec<(Option<ColId>, ExprId)> = filter.iter().map(|f| (Some(*node), *f)).collect();
        let start = self.step_elem(g, Some(*node), labels.as_ref(), false, false, &cs);
        let nfa = Nfa::steps(Some(start), Vec::new(), None, None);
        let scans = self.step_start_scans(n, inputs);
        let node = *node;
        let starts = |ex: &Self,
                      g: &GraphDef,
                      graphs: &PlanGraphs,
                      input: &Input,
                      row: &Row,
                      cx: &Cx<'_>| {
            let set = if scans.is_empty() {
                ex.all_nodes(g)?
            } else {
                let rcx = ex.row_cx(cx, input, row);
                let mut set = BTreeSet::new();
                for (element, access) in &scans {
                    set.extend(ex.element_starts(g, graphs, *element, access, &rcx)?);
                }
                set
            };
            Ok(set.into_iter().collect())
        };
        let extra = |graphs: &PlanGraphs, g: &GraphDef, f: &Found| {
            Ok(vec![(node, run::element_value(graphs, g, f.path[0])?)])
        };
        self.run_step(
            n,
            inputs,
            cx,
            graph,
            nfa,
            vec![cs],
            None,
            Sel::All,
            *optional,
            &starts,
            &extra,
            None,
        )
        .await
    }

    pub(super) async fn expand(&self, n: NodeId, inputs: &[PlanId], cx: &Cx<'_>) -> Result<Flow> {
        let Op::Expand {
            graph,
            from,
            label,
            dir,
            to,
            via,
            edge_where,
            to_labels,
            to_where,
            optional,
        } = &self.ir.node(n).op
        else {
            return Err(ExecError::internal("expand on another operator"));
        };
        let graphs = Arc::clone(self.plan_graphs()?);
        let g = graphs.graph(graph)?;
        let edge_cs: Vec<(Option<ColId>, ExprId)> = edge_where.iter().map(|f| (*via, *f)).collect();
        let to_cs: Vec<(Option<ColId>, ExprId)> =
            to_where.iter().map(|f| (Some(*to), *f)).collect();
        let hop = StepHop {
            edge: self.step_elem(g, *via, Some(label), true, false, &edge_cs),
            dir: edge_dir(*dir),
            node: self.step_elem(g, Some(*to), to_labels.as_ref(), false, false, &to_cs),
        };
        let nfa = Nfa::steps(None, vec![hop], None, None);
        let (from, to, via) = (*from, *to, *via);
        let starts =
            |_: &Self, g: &GraphDef, graphs: &PlanGraphs, input: &Input, row: &Row, _: &Cx<'_>| {
                Self::from_start(g, graphs, input, row, from)
            };
        let extra = |graphs: &PlanGraphs, g: &GraphDef, f: &Found| {
            let mut v = vec![(to, run::element_value(graphs, g, f.path[2])?)];
            if let Some(e) = via {
                v.push((e, run::element_value(graphs, g, f.path[1])?));
            }
            Ok(v)
        };
        self.run_step(
            n,
            inputs,
            cx,
            graph,
            nfa,
            vec![edge_cs, to_cs],
            None,
            Sel::All,
            *optional,
            &starts,
            &extra,
            None,
        )
        .await
    }

    /// A REACH bound (decision 25am): a number, or a parameter that must be a count; a NULL or negative one is
    /// `CQ-RUN-0022` (decision 25di).
    fn hop_bound(&self, c: &HopCount, cx: &Cx<'_>) -> Result<u64> {
        let e = match c {
            HopCount::Lit(k) => return Ok(u64::from(*k)),
            HopCount::Expr(e) => *e,
        };
        let v = self.constant(e, cx)?;
        let k = v.as_ref().and_then(crate::eval::num::to_i64);
        match (v, k) {
            (None, _) => Err(ExecError::path_count("a REACH bound must not be NULL")),
            (Some(_), Some(k)) if k >= 0 => Ok(k as u64),
            (Some(_), Some(k)) => Err(ExecError::path_count(format!(
                "a REACH bound must not be negative: {k}"
            ))),
            (Some(_), None) => Err(ExecError::internal("a REACH bound isn't an integer")),
        }
        .map_err(|err| err.at(At::Expr(e)))
    }

    pub(super) async fn path_search(
        &self,
        n: NodeId,
        inputs: &[PlanId],
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let ir = self.ir;
        let Op::PathSearch {
            graph,
            from,
            unit,
            min_hops,
            max_hops,
            mode,
            select,
            to,
            path,
            to_labels,
            filter,
            each_edge,
            each_node,
            optional,
        } = &ir.node(n).op
        else {
            return Err(ExecError::internal("path_search on another operator"));
        };
        let graphs = Arc::clone(self.plan_graphs()?);
        let g = graphs.graph(graph)?;
        let sel = match select {
            PathSelect::All => Sel::All,
            PathSelect::Any => Sel::Any(1),
            PathSelect::AnyK(k) => Sel::Any(self.path_count(*k, cx)?),
            PathSelect::Shortest(k) => Sel::Shortest(self.path_count(*k, cx)?),
            PathSelect::AllShortest => Sel::AllShortest,
        };
        let min = self.hop_bound(min_hops, cx)?;
        let max = match max_hops {
            Some(c) => Some(self.hop_bound(c, cx)?),
            None => None,
        };
        // Bind refuses literal bounds out of order (CQ-GRAPH-0008); parameters are checked here (decision 25dj).
        if let Some(hi) = max
            && hi < min
        {
            return Err(ExecError::path_count(format!(
                "REACH's lower bound {min} is greater than its upper bound {hi}"
            ))
            .at(At::Node(n)));
        }
        if sel == Sel::All && max.is_none() && *mode == PathMode::Walk {
            return Err(ExecError::internal(
                "an unbounded REPEATS ALLOWED path search needs a selection (ANY or SHORTEST)",
            ));
        }
        let ee: Vec<(Option<ColId>, ExprId)> =
            each_edge.iter().map(|(c, e)| (Some(*c), *e)).collect();
        let en: Vec<(Option<ColId>, ExprId)> =
            each_node.iter().map(|(c, e)| (Some(*c), *e)).collect();
        let mut conds: Vec<Vec<(Option<ColId>, ExprId)>> = Vec::new();
        // Every node of the path meets EACH NODE's conditions, its first one included.
        let start = if en.is_empty() {
            None
        } else {
            conds.push(en.clone());
            Some(self.step_elem(g, None, None, false, false, &en))
        };
        let mut hops = Vec::new();
        match unit {
            RepeatUnit::Edge(labels, dir) => {
                conds.push(ee.clone());
                conds.push(en.clone());
                hops.push(StepHop {
                    edge: self.step_elem(g, None, Some(labels), true, true, &ee),
                    dir: edge_dir(*dir),
                    node: self.step_elem(g, None, None, false, true, &en),
                });
            }
            RepeatUnit::Steps(steps) => {
                for h in steps {
                    let mut ecs: Vec<(Option<ColId>, ExprId)> =
                        h.edge_where.iter().map(|f| (h.via, *f)).collect();
                    ecs.extend(ee.iter().copied());
                    let mut ncs: Vec<(Option<ColId>, ExprId)> =
                        h.to_where.iter().map(|f| (Some(h.to), *f)).collect();
                    ncs.extend(en.iter().copied());
                    hops.push(StepHop {
                        edge: self.step_elem(g, h.via, Some(&h.label), true, true, &ecs),
                        dir: edge_dir(h.dir),
                        node: self.step_elem(
                            g,
                            Some(h.to),
                            h.to_labels.as_ref(),
                            false,
                            true,
                            &ncs,
                        ),
                    });
                    conds.push(ecs);
                    conds.push(ncs);
                }
            }
        }
        // The step's WHERE filters the last node as the search goes; one that names the path is applied to each
        // path found, after the selection.
        let names_path = filter.is_some_and(|f| ir.expr_cols(f).contains(*path));
        let last_cs: Vec<(Option<ColId>, ExprId)> = if names_path {
            Vec::new()
        } else {
            filter.iter().map(|f| (Some(*to), *f)).collect()
        };
        let last = self.step_elem(g, Some(*to), to_labels.as_ref(), false, false, &last_cs);
        conds.push(last_cs);
        let nfa = Nfa::steps(start, hops, Some((min, max)), Some(last));
        let (from, to, path) = (*from, *to, *path);
        let starts =
            |_: &Self, g: &GraphDef, graphs: &PlanGraphs, input: &Input, row: &Row, _: &Cx<'_>| {
                Self::from_start(g, graphs, input, row, from)
            };
        let extra = |graphs: &PlanGraphs, g: &GraphDef, f: &Found| {
            let (end, p) = run::hop_values(graphs, g, f)?;
            Ok(vec![(to, end), (path, p)])
        };
        self.run_step(
            n,
            inputs,
            cx,
            graph,
            nfa,
            conds,
            Some(*mode),
            sel,
            *optional,
            &starts,
            &extra,
            if names_path { *filter } else { None },
        )
        .await
    }
}

/// The automaton direction of a graph step's direction.
fn edge_dir(d: Direction) -> EdgeDir {
    match d {
        Direction::Out => EdgeDir::Right,
        Direction::In => EdgeDir::Left,
        Direction::Any => EdgeDir::Any,
    }
}
