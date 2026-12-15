//! Running `Match`, `Expand` and `PathSearch` (DB 18 decisions 235 and 240 to 249): the plan's element scans give
//! each path pattern's start nodes for each input row; [`crate::graph`] searches from them.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crossdb_catalog::Ident;
use crossdb_ir::expr::Arg;
use crossdb_ir::graph::{EdgeDir, LabelExpr, PathPrefix, Search as IrSearch};
use crossdb_ir::op::{Direction, MatchMode, Op, PathSelect};
use crossdb_ir::{ColId, Expr, ExprId, Func, NodeId};
use crossdb_opt::{PlanId, PlanOp};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use super::{Cx, Exec};
use crate::dml::rows_of;
use crate::error::{ExecError, Result};
use crate::graph::nfa::Nfa;
use crate::graph::run::{self, MatchPlan, PathPlan};
use crate::graph::search::Sel;
use crate::graph::{ElemRef, GraphDef, PlanGraphs};
use crate::pipeline::{Flow, collect};
use crate::source::{AdjDir, ROWID, Row};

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

    pub(super) async fn expand(&self, n: NodeId, inputs: &[PlanId], cx: &Cx<'_>) -> Result<Flow> {
        let Op::Expand {
            graph,
            from,
            label,
            dir,
            to,
            via,
        } = &self.ir.node(n).op
        else {
            return Err(ExecError::internal("expand on another operator"));
        };
        let graphs = Arc::clone(self.plan_graphs()?);
        let g = graphs.graph(graph)?;
        let input = self.graph_input(n, inputs, cx).await?;
        let fp = input
            .layout
            .iter()
            .position(|c| c == from)
            .ok_or_else(|| ExecError::internal("Expand's from column isn't in its input"))?;
        let tables = g.matching(Some(&LabelExpr::Name(label.clone())), true);
        let dirs: &[AdjDir] = match dir {
            Direction::Out => &[AdjDir::Out],
            Direction::In => &[AdjDir::In],
            Direction::Any => &[AdjDir::Out, AdjDir::In],
        };
        let mut rows = Vec::new();
        for row in &input.rows {
            cx.shared.cancel.check()?;
            let Some(at) = Self::from_node(&graphs, g, &row[fp])? else {
                continue;
            };
            let mut cands = BTreeSet::new();
            for &et in &tables {
                for &d in dirs {
                    cands.extend(graphs.neighbours(g, et, d, at)?);
                }
            }
            for (other, edge) in cands {
                let mut extra = vec![(*to, run::element_value(&graphs, g, other)?)];
                if let Some(v) = via {
                    extra.push((*v, run::element_value(&graphs, g, edge)?));
                }
                rows.push(self.graph_row(n, &input, row, &extra));
            }
        }
        self.graph_flow(n, &rows, cx)
    }

    pub(super) async fn path_search(
        &self,
        n: NodeId,
        inputs: &[PlanId],
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let Op::PathSearch {
            graph,
            from,
            label,
            dir,
            min_hops,
            max_hops,
            mode,
            select,
            to,
            path,
        } = &self.ir.node(n).op
        else {
            return Err(ExecError::internal("path_search on another operator"));
        };
        let graphs = Arc::clone(self.plan_graphs()?);
        let g = graphs.graph(graph)?;
        let sel = match select {
            PathSelect::All => Sel::All,
            PathSelect::Any => Sel::Any(1),
            PathSelect::Shortest(k) => Sel::Shortest(self.path_count(*k, cx)?),
        };
        if sel == Sel::All && max_hops.is_none() && *mode == crossdb_ir::graph::PathMode::Walk {
            return Err(ExecError::internal(
                "an unbounded WALK path search needs a selection (ANY or SHORTEST)",
            ));
        }
        let edir = match dir {
            Direction::Out => EdgeDir::Right,
            Direction::In => EdgeDir::Left,
            Direction::Any => EdgeDir::Any,
        };
        let nfa = Nfa::hops(
            g,
            Some(label),
            edir,
            u64::from(*min_hops),
            max_hops.map(u64::from),
            *to,
        );
        let input = self.graph_input(n, inputs, cx).await?;
        let fp =
            input.layout.iter().position(|c| c == from).ok_or_else(|| {
                ExecError::internal("PathSearch's from column isn't in its input")
            })?;
        let mut rows = Vec::new();
        for row in &input.rows {
            cx.shared.cancel.check()?;
            let Some(at) = Self::from_node(&graphs, g, &row[fp])? else {
                continue;
            };
            for f in run::hop_search(
                g,
                &graphs,
                &cx.shared.env,
                &cx.shared.cancel,
                &nfa,
                *mode,
                sel,
                at,
            )? {
                let (end, p) = run::hop_values(&graphs, g, &f)?;
                rows.push(self.graph_row(n, &input, row, &[(*to, end), (*path, p)]));
            }
        }
        self.graph_flow(n, &rows, cx)
    }
}
