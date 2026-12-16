//! Running a plan (DB 41 decisions 14, 22 and 23): DB 46's physical plan is lowered node by node into pipelines.
//!
//! Each plan node becomes a [`Flow`] whose layout names the IR column at each batch position. Scans become table
//! sources with their access path; filters and projections become streaming steps; the hash join, the hash
//! aggregation, `DISTINCT`, the sort, top-N, `LIMIT` and the set operations are pipeline breakers that run their
//! inputs and hand on materialized rows. The index nested-loop join and `Apply` run their inner side once per
//! outer row, with the outer row's columns as constants (decision 23).
//!
//! An operator the executor doesn't run yet is `CQ-EXEC-0003`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crossdb_ir::expr::Arg;
use crossdb_ir::op::{
    ApplyKind, FrameUnits, JoinKind, MergeAction, MergeWhen, Op, OutItem, QName, SetKind, SortKey,
};
use crossdb_ir::{ColId, Expr, ExprId, Func, Ir, NodeId};
use crossdb_opt::{Method, OrdCol, Order, Plan, PlanId, PlanOp};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::agg::AggDef;
use crate::cancel::CancelToken;
use crate::dml::{TableRules, rows_of};
use crate::error::{At, ExecError, Result};
use crate::eval::expr::{self, Env, Program, collation_of, column_collation};
use crate::grant::QueryMemory;
use crate::hashagg::{AggInput, AggSource, AggSpec, hash_aggregate};
use crate::join::{JoinSpec, hash_join};
use crate::keys::SortCol;
use crate::mergejoin::{MergeSpec, merge_join};
use crate::mr::{MatchParts, MatchSpec, match_recognize};
use crate::pipeline::{Flow, Item, RowSpool, Rows, Shared, Source, Step, collect};
use crate::progress::{Progress, QueryStats};
use crate::sched::{ThreadWorkers, Workers};
use crate::sort::{SortSpec, TopN, sort, top_n};
use crate::sortagg::sorted_aggregate;
use crate::source::{Changes, IndexRead, ROWID, RangeEnd, Row, RowId, Seek, TableSink, Tables};
use crate::spill::SpillDir;
use crate::vector::{BatchBuilder, ColumnMeta};
use crate::window::{Bound, Offset, WinFrame, WinFunc, WindowSpec, window};

/// The most rows top-N keeps (`OFFSET` plus `LIMIT`); a larger limit sorts in full (which can spill).
pub const TOP_N_MAX: u64 = 32 * 1024;

/// How a query runs.
pub struct Options {
    pub memory: Arc<QueryMemory>,
    pub spill: SpillDir,
    pub cancel: CancelToken,
    pub progress: Arc<Progress>,
    pub stats: Arc<QueryStats>,
    /// `SCAN POLICY FORBID`: a plan with a refused full scan doesn't run (`CQ-PLAN-0001`).
    pub forbid_scans: bool,
    /// `EXPLAIN ANALYZE`: counters for the rows each plan node produces (DB 46b), sized by the plan's node count.
    pub analyze: Option<Arc<crate::progress::NodeCounts>>,
}

/// One statement's result.
#[derive(Debug)]
pub struct QueryResult {
    pub columns: Vec<ColumnMeta>,
    pub rows: Rows,
    /// For a data change: the rows it inserted, updated or deleted.
    pub affected: Option<u64>,
}

/// The values of an outer row: its columns, their types and values.
type Outer = Arc<Vec<(ColId, Type, Option<Value>)>>;

type Fut<'a> = Pin<Box<dyn Future<Output = Result<Flow>> + 'a>>;

/// Where a node is lowered: the outer row's values, the workers and whether pipelines are listed.
#[derive(Clone)]
struct Cx<'w> {
    outer: Outer,
    workers: &'w dyn Workers,
    shared: Shared,
}

struct Exec<'a> {
    ir: &'a Ir,
    plan: &'a Plan,
    tables: &'a dyn Tables,
    /// The rows the last data change touched, for its result.
    affected: Mutex<Option<u64>>,
    /// `EXPLAIN ANALYZE`'s per-node counters.
    counts: Option<Arc<crate::progress::NodeCounts>>,
    /// The rows each running `RecursiveUnion` gives its `WorkTable` (the work columns, then the rows), innermost
    /// last.
    work: Mutex<Vec<(Vec<ColId>, Arc<Rows>)>>,
    /// The graphs the plan reads (DB 18 decision 245), when it reads any.
    graphs: Option<Arc<crate::graph::PlanGraphs>>,
}

mod graph;

/// Runs every root of `plan`, in order.
pub async fn execute(
    ir: &Ir,
    plan: &Plan,
    tables: &dyn Tables,
    env: Env,
    workers: &dyn Workers,
    opts: Options,
) -> Result<Vec<QueryResult>> {
    if opts.forbid_scans
        && let Some(e) = plan.refusal()
    {
        return Err(ExecError {
            code: e.code,
            sqlstate: e.sqlstate,
            message: e.message,
            at: None,
        });
    }
    let mut env = env;
    let graphs = if plan.graphs().is_empty() {
        None
    } else {
        let g = Arc::new(crate::graph::PlanGraphs::new(
            plan,
            tables,
            Arc::clone(&env.graph),
        )?);
        env.graph = g.clone();
        Some(g)
    };
    let shared = Shared {
        env: Arc::new(env),
        memory: opts.memory,
        spill: opts.spill,
        cancel: opts.cancel,
        progress: opts.progress,
        stats: opts.stats,
        quiet: false,
        workers: workers.count(),
    };
    let ex = Exec {
        ir,
        plan,
        tables,
        affected: Mutex::new(None),
        counts: opts.analyze,
        work: Mutex::new(Vec::new()),
        graphs,
    };
    let cx = Cx {
        outer: Arc::new(Vec::new()),
        workers,
        shared,
    };
    let mut out = Vec::new();
    for root in plan.roots() {
        let n = ex.ir_node(*root);
        let flow = ex.node(*root, &cx).await?;
        let outputs = ir.node(n).props.outputs.clone();
        let flow = ex.select(flow, &outputs)?;
        let rows = collect(flow, &cx.shared, workers, "result", None).await?;
        let columns = outputs
            .iter()
            .map(|c| {
                let col = ir.column(*c);
                ColumnMeta::new(col.name.clone(), col.ty.clone(), col.nullable)
            })
            .collect();
        let affected = ex.affected.lock().unwrap_or_else(|p| p.into_inner()).take();
        out.push(QueryResult {
            columns,
            rows,
            affected,
        });
    }
    Ok(out)
}

/// `EXPLAIN ANALYZE` (DB 46b): runs every root of `plan` as [`execute`] does, discards the rows they return, and
/// gives the plan's rows with `actual_rows` filled: the rows each node produced, summed over its runs, or NULL for a
/// node that never ran (decisions 4 and 7). A data change is applied (decision 2), and a plan with a refused full scan
/// is refused when `opts.forbid_scans` is set, as the statement alone would be (decision 3).
pub async fn explain_analyze(
    ir: &Ir,
    plan: &Plan,
    tables: &dyn Tables,
    env: Env,
    workers: &dyn Workers,
    mut opts: Options,
) -> Result<Vec<crossdb_opt::PlanRow>> {
    let counts = crate::progress::NodeCounts::new(plan.node_count());
    opts.analyze = Some(Arc::clone(&counts));
    execute(ir, plan, tables, env, workers, opts).await?;
    Ok(plan.analyzed_rows(ir, &|id| counts.rows(id.index())))
}

/// The row id at position `p` of an input row.
fn row_id(row: &Row, p: usize) -> Result<RowId> {
    match row.get(p) {
        Some(Some(Value::Int64(id))) => Ok(*id),
        _ => Err(ExecError::internal("a data change's input has no row id")),
    }
}

fn row_ids(rows: &[Row], p: usize) -> Result<Vec<RowId>> {
    rows.iter().map(|r| row_id(r, p)).collect()
}

fn not_supported(what: impl Into<String>) -> ExecError {
    ExecError::not_supported(format!("{} is not supported yet", what.into()))
}

/// Splits a predicate at `and`.
fn conjuncts(ir: &Ir, e: ExprId, out: &mut Vec<ExprId>) {
    if let Expr::Call {
        func: Func::And,
        args,
        ..
    } = ir.expr(e)
    {
        for a in args.iter().filter_map(Arg::expr) {
            conjuncts(ir, a, out);
        }
    } else {
        out.push(e);
    }
}

impl<'a> Exec<'a> {
    /// The IR node a plan node computes.
    fn ir_node(&self, id: PlanId) -> NodeId {
        match &self.plan.node(id).op {
            PlanOp::Logical(n) => *n,
            PlanOp::Scan { ir, .. }
            | PlanOp::IndexNestedLoopJoin { ir, .. }
            | PlanOp::MergeJoin { ir, .. }
            | PlanOp::SortedAggregate { ir }
            | PlanOp::ChainJoin { ir, .. }
            | PlanOp::ElementScan { ir, .. } => *ir,
        }
    }

    fn outputs(&self, n: NodeId) -> &'a [ColId] {
        &self.ir.node(n).props.outputs
    }

    fn card(&self, n: NodeId) -> (u64, Option<u64>) {
        let c = self.ir.node(n).props.card;
        (c.min, c.max)
    }

    fn compile(&self, e: ExprId, layout: &[ColId]) -> Result<Program> {
        expr::compile(self.ir, e, &|c| layout.iter().position(|x| *x == c))
    }

    /// Evaluates `e` over the outer row only (a constant, a parameter or an outer column).
    fn constant(&self, e: ExprId, cx: &Cx<'_>) -> Result<Option<Value>> {
        let layout: Vec<ColId> = cx.outer.iter().map(|(c, _, _)| *c).collect();
        let row: Vec<Option<Value>> = cx.outer.iter().map(|(_, _, v)| v.clone()).collect();
        self.compile(e, &layout)?.eval(&row, &cx.shared.env)
    }

    /// Appends the outer row's columns the flow doesn't carry.
    fn with_outer(&self, mut flow: Flow, cx: &Cx<'_>) -> Flow {
        let missing: Vec<&(ColId, Type, Option<Value>)> = cx
            .outer
            .iter()
            .filter(|(c, _, _)| flow.pos(*c).is_none())
            .collect();
        if !missing.is_empty() {
            flow.steps.push(Step::Append(
                missing
                    .iter()
                    .map(|(_, t, v)| (t.clone(), v.clone()))
                    .collect(),
            ));
            for (c, t, _) in missing {
                flow.layout.push(*c);
                flow.types.push(t.clone());
            }
        }
        flow
    }

    /// Projects the flow to `cols`.
    fn select(&self, mut flow: Flow, cols: &[ColId]) -> Result<Flow> {
        let mut pos = Vec::with_capacity(cols.len());
        for c in cols {
            pos.push(flow.pos(*c).ok_or_else(|| {
                ExecError::internal(format!("column #{} isn't in its input", c.index() + 1))
            })?);
        }
        flow.select(&pos);
        Ok(flow)
    }

    /// Materializes a flow, keeping its layout.
    async fn materialize(
        &self,
        flow: Flow,
        cx: &Cx<'_>,
        name: &str,
    ) -> Result<(Arc<Rows>, Vec<ColId>, bool)> {
        let layout = flow.layout.clone();
        let ordered = flow.ordered;
        let rows = collect(flow, &cx.shared, cx.workers, name, None).await?;
        Ok((Arc::new(rows), layout, ordered))
    }

    /// Lowers plan node `id` to a flow; under `EXPLAIN ANALYZE` the flow counts the rows the node produces.
    fn node<'b>(&'b self, id: PlanId, cx: &'b Cx<'b>) -> Fut<'b> {
        Box::pin(async move {
            let mut flow = self.node_flow(id, cx).await?;
            if let Some(c) = &self.counts {
                flow.steps.push(Step::Count(Arc::clone(c), id.index()));
            }
            Ok(flow)
        })
    }

    fn node_flow<'b>(&'b self, id: PlanId, cx: &'b Cx<'b>) -> Fut<'b> {
        Box::pin(async move {
            cx.shared.cancel.check()?;
            let pn = self.plan.node(id);
            match &pn.op {
                PlanOp::Scan { ir: n, access } => self.scan(*n, access, cx),
                PlanOp::IndexNestedLoopJoin { ir: n, inner } => {
                    self.inl_join(*n, pn.inputs[0], pn.inputs[1], *inner, cx)
                        .await
                }
                PlanOp::MergeJoin { ir: n, keys, dirs } => {
                    let left = self.node(pn.inputs[0], cx).await?;
                    let right = self.node(pn.inputs[1], cx).await?;
                    self.merge_join(*n, keys, dirs, left, right, cx).await
                }
                PlanOp::SortedAggregate { ir: n } => {
                    let Op::Aggregate { group, aggs, .. } = &self.ir.node(*n).op else {
                        return Err(ExecError::internal(
                            "a sorted aggregation over another operator",
                        ));
                    };
                    let flow = self.node(pn.inputs[0], cx).await?;
                    self.sorted_aggregate(*n, group, aggs, flow, cx).await
                }
                PlanOp::ChainJoin {
                    ir: n,
                    conjs,
                    lookup,
                } => {
                    if *lookup {
                        self.inl_join_on(
                            *n,
                            JoinKind::Inner,
                            conjs,
                            pn.inputs[0],
                            pn.inputs[1],
                            1,
                            cx,
                        )
                        .await
                    } else {
                        let size = |p: PlanId| {
                            self.ir
                                .node(self.ir_node(p))
                                .props
                                .card
                                .max
                                .unwrap_or(u64::MAX)
                        };
                        let build_left = size(pn.inputs[0]) < size(pn.inputs[1]);
                        let left = self.node(pn.inputs[0], cx).await?;
                        let right = self.node(pn.inputs[1], cx).await?;
                        let outer: Vec<ColId> = cx.outer.iter().map(|(c, _, _)| *c).collect();
                        let lout: Vec<ColId> = left
                            .layout
                            .iter()
                            .copied()
                            .filter(|c| !outer.contains(c))
                            .collect();
                        let rout: Vec<ColId> = right
                            .layout
                            .iter()
                            .copied()
                            .filter(|c| !outer.contains(c))
                            .collect();
                        let mut f = self
                            .hash_join_on(
                                JoinKind::Inner,
                                conjs.clone(),
                                (&lout, &rout),
                                build_left,
                                left,
                                right,
                                cx,
                            )
                            .await?;
                        // A chain join's estimate is the whole chain's; its rows are known once joined.
                        f.card = (0, None);
                        Ok(f)
                    }
                }
                PlanOp::ElementScan { .. } => Err(ExecError::internal(
                    "an element scan outside its graph match",
                )),
                PlanOp::Logical(n) => self.logical(*n, &pn.inputs, cx).await,
            }
        })
    }

    fn scan(&self, n: NodeId, access: &crossdb_opt::Access, cx: &Cx<'_>) -> Result<Flow> {
        let Op::Scan {
            table, cols, rowid, ..
        } = &self.ir.node(n).op
        else {
            return Err(ExecError::internal(
                "a scan plan node over another operator",
            ));
        };
        let outputs = self.outputs(n);
        let src = self.tables.source(table).ok_or_else(|| {
            ExecError::internal(format!("the table {} has no source", table.0.join(".")))
        })?;
        let mut positions = Vec::with_capacity(outputs.len());
        let mut types = Vec::with_capacity(outputs.len());
        for c in outputs {
            positions.push(if Some(*c) == *rowid {
                ROWID
            } else {
                cols.iter()
                    .position(|x| x == c)
                    .ok_or_else(|| ExecError::internal("a scan outputs a column it doesn't read"))?
            });
            types.push(self.ir.column(*c).ty.clone());
        }
        let table_types = src.types();
        let read = self.index_read(access, cols, &table_types, cx)?;
        // An index read delivers its rows in the index's key order (decision 17): ascending, NULLs first.
        let mut sorted = crossdb_opt::Order::new();
        if read.is_some() {
            for p in &access.index_columns {
                match cols.get(*p) {
                    Some(c) if outputs.contains(c) => sorted.push(crossdb_opt::OrdCol {
                        col: *c,
                        desc: false,
                        nulls_first: true,
                    }),
                    _ => break,
                }
            }
        }
        let flow = Flow {
            source: Source::Table {
                table: src,
                cols: positions,
                read: read.map(Box::new),
            },
            steps: Vec::new(),
            layout: outputs.to_vec(),
            types,
            ordered: !sorted.is_empty(),
            sorted,
            card: self.card(n),
        };
        let mut flow = self.with_outer(flow, cx);
        // DB 42 decision 25: the conjuncts the planner found this read can apply, applied as it reads. One whose
        // known values aren't here is left to the Filter above, which applies every conjunct anyway.
        for &c in &access.filter {
            if let Ok(p) = self.compile(c, &flow.layout) {
                flow.steps.push(Step::Filter(p));
            }
        }
        Ok(flow)
    }

    /// The index read of an access path, from its conjuncts' known sides; `None` (a full scan, which the filters
    /// above narrow) when the access is a full scan or a known side can't be evaluated here.
    fn index_read(
        &self,
        access: &crossdb_opt::Access,
        cols: &[ColId],
        table_types: &[Type],
        cx: &Cx<'_>,
    ) -> Result<Option<IndexRead>> {
        let ir = self.ir;
        let col_pos = |e: ExprId| match ir.expr(e) {
            Expr::Col(c) => cols.iter().position(|x| x == c),
            _ => None,
        };
        self.index_read_by(access, &col_pos, table_types, cx)
    }

    /// [`Exec::index_read`] with `col_pos` giving the table position an expression reads (a column, or a graph
    /// element's property).
    fn index_read_by(
        &self,
        access: &crossdb_opt::Access,
        col_pos: &dyn Fn(ExprId) -> Option<usize>,
        table_types: &[Type],
        cx: &Cx<'_>,
    ) -> Result<Option<IndexRead>> {
        if access.method == Method::IndexScan {
            return Ok(Some(IndexRead {
                columns: access.index_columns.clone(),
                index: access.index_columns.clone(),
                equal: Vec::new(),
                range: None,
                name: None,
                seeks: Vec::new(),
            }));
        }
        if let Some(d) = &access.doc {
            return self.doc_read(access, d, col_pos, table_types, cx);
        }
        if access.method == Method::FullScan || access.seek_columns.is_empty() {
            return Ok(None);
        }
        let ir = self.ir;
        // The known side's value, cast to the column's type when `exact` allows it.
        let known = |e: ExprId, col: usize, exact: bool| -> Option<Option<Value>> {
            let v = self.constant(e, cx).ok()?;
            let from = ir.expr_type(e);
            let to = &table_types[col];
            match v {
                None => Some(None),
                Some(v) if from == *to => Some(Some(v)),
                Some(_) if exact => None,
                Some(v) => crate::eval::cast::cast(&v, &from, to, &cx.shared.env.cast_env())
                    .ok()
                    .map(Some),
            }
        };
        let n = access.seek_columns.len();
        let ranged = access.method == Method::IndexRange;
        let eqs = if ranged { n - 1 } else { n };
        let mut equal = Vec::with_capacity(eqs);
        'cols: for &col in &access.seek_columns[..eqs] {
            for &c in &access.predicate {
                if let Expr::Call {
                    func: Func::Eq,
                    args,
                    ..
                } = ir.expr(c)
                {
                    let vals: Vec<ExprId> = args.iter().filter_map(Arg::expr).collect();
                    if let [a, b] = vals.as_slice() {
                        let side = if col_pos(*a) == Some(col) {
                            Some(*b)
                        } else if col_pos(*b) == Some(col) {
                            Some(*a)
                        } else {
                            None
                        };
                        if let Some(k) = side
                            && let Some(v) = known(k, col, false)
                        {
                            equal.push(v);
                            continue 'cols;
                        }
                    }
                }
            }
            return Ok(None);
        }
        let mut range = None;
        if ranged {
            let col = access.seek_columns[n - 1];
            let mut lo = RangeEnd::Unbounded;
            let mut hi = RangeEnd::Unbounded;
            for &c in &access.predicate {
                let Expr::Call { func, args, .. } = ir.expr(c) else {
                    continue;
                };
                let vals: Vec<ExprId> = args.iter().filter_map(Arg::expr).collect();
                match (func, vals.as_slice()) {
                    (Func::Lt | Func::Le | Func::Gt | Func::Ge, [a, b]) => {
                        // Normalize to `col op value`.
                        let (k, f) = if col_pos(*a) == Some(col) {
                            (*b, func.clone())
                        } else if col_pos(*b) == Some(col) {
                            let flipped = match func {
                                Func::Lt => Func::Gt,
                                Func::Le => Func::Ge,
                                Func::Gt => Func::Lt,
                                _ => Func::Le,
                            };
                            (*a, flipped)
                        } else {
                            continue;
                        };
                        let Some(v) = known(k, col, true) else {
                            continue;
                        };
                        let Some(v) = v else {
                            // A comparison with NULL matches nothing.
                            return Ok(Some(IndexRead {
                                columns: access.seek_columns.clone(),
                                index: access.index_columns.clone(),
                                equal: vec![None],
                                range: None,
                                name: None,
                                seeks: Vec::new(),
                            }));
                        };
                        match f {
                            Func::Lt => hi = RangeEnd::Excluded(v),
                            Func::Le => hi = RangeEnd::Included(v),
                            Func::Gt => lo = RangeEnd::Excluded(v),
                            _ => lo = RangeEnd::Included(v),
                        }
                    }
                    (Func::Between, [x, a, b]) if col_pos(*x) == Some(col) => {
                        if let Some(Some(v)) = known(*a, col, true) {
                            lo = RangeEnd::Included(v);
                        }
                        if let Some(Some(v)) = known(*b, col, true) {
                            hi = RangeEnd::Included(v);
                        }
                    }
                    _ => {}
                }
            }
            range = Some((lo, hi));
        }
        Ok(Some(IndexRead {
            columns: access.seek_columns.clone(),
            index: access.index_columns.clone(),
            equal,
            range,
            name: None,
            seeks: Vec::new(),
        }))
    }

    /// The read of a path or inverted index (DB 18 decisions 280 to 282 and 287): equalities on its column parts,
    /// then its document key part sought with the value of the conjunct the planner matched. `None` (a full scan,
    /// which the filters above narrow) when a value can't be evaluated here or converted to the key's type.
    ///
    /// A `JSON_EXISTS` literal compares as JSON, so a path index's range on it is widened to include its ends (the
    /// conversion to the key's type may round), and an inverted index seeks a number range in both the `DECIMAL`
    /// and the `FLOAT64` key groups its leaves can be in. Every row the conjunct can be true for is read; the
    /// `Filter` above decides.
    fn doc_read(
        &self,
        access: &crossdb_opt::Access,
        d: &crossdb_opt::DocSeek,
        col_pos: &dyn Fn(ExprId) -> Option<usize>,
        table_types: &[Type],
        cx: &Cx<'_>,
    ) -> Result<Option<IndexRead>> {
        use crossdb_opt::DocValue;
        use crossdb_opt::docindex::Op;
        use crossdb_types::document::Document;
        let ir = self.ir;
        let env = cx.shared.env.cast_env();
        // The column parts: each an equality conjunct's known side, cast to the column's type.
        let mut equal = Vec::with_capacity(access.seek_columns.len());
        'cols: for &col in &access.seek_columns {
            for &c in &access.predicate {
                let Expr::Call {
                    func: Func::Eq,
                    args,
                    ..
                } = ir.expr(c)
                else {
                    continue;
                };
                let vals: Vec<ExprId> = args.iter().filter_map(Arg::expr).collect();
                let [a, b] = vals.as_slice() else { continue };
                let k = if col_pos(*a) == Some(col) {
                    *b
                } else if col_pos(*b) == Some(col) {
                    *a
                } else {
                    continue;
                };
                let Ok(v) = self.constant(k, cx) else {
                    return Ok(None);
                };
                let from = ir.expr_type(k);
                let v = match v {
                    Some(v) if from != table_types[col] => {
                        match crate::eval::cast::cast(&v, &from, &table_types[col], &env) {
                            Ok(v) => Some(v),
                            Err(_) => return Ok(None),
                        }
                    }
                    v => v,
                };
                equal.push(v);
                continue 'cols;
            }
            return Ok(None);
        }
        let range = |op: Op, v: Value, widen: bool| -> (RangeEnd, RangeEnd) {
            let end = |strict: bool| {
                if strict && !widen {
                    RangeEnd::Excluded(v.clone())
                } else {
                    RangeEnd::Included(v.clone())
                }
            };
            match op {
                Op::Lt => (RangeEnd::Unbounded, end(true)),
                Op::Le | Op::Eq => (RangeEnd::Unbounded, end(false)),
                Op::Gt => (end(true), RangeEnd::Unbounded),
                Op::Ge => (end(false), RangeEnd::Unbounded),
            }
        };
        let mut seeks = Vec::new();
        if d.paths.is_empty() {
            // A path index: the value converted to the key part's type, as its entries are.
            let DocValue::Expr(e) = &d.value;
            let Ok(v) = self.constant(*e, cx) else {
                return Ok(None);
            };
            let from = ir.expr_type(*e);
            let (v, widen) = match v {
                Some(v) if from != d.ty => match crate::eval::cast::cast(&v, &from, &d.ty, &env) {
                    Ok(v) => (Some(v), d.op == Op::Eq),
                    Err(_) => return Ok(None),
                },
                v => (v, false),
            };
            // A comparison with NULL is true for no row.
            if let Some(v) = v {
                if d.op == Op::Eq {
                    let mut eq = equal.clone();
                    eq.push(Some(v));
                    seeks.push(Seek {
                        equal: eq,
                        range: None,
                    });
                } else {
                    seeks.push(Seek {
                        equal: equal.clone(),
                        range: Some(range(d.op, v, widen)),
                    });
                }
            }
        } else {
            // A `HAS P[* WHERE @ = 'text']` filter (decision 25dl): an item converted to TEXT equals 'text' when it
            // is that string, a number whose JSON text it is, or the boolean it names, so each of those keys is
            // sought.
            let DocValue::Expr(e) = &d.value;
            let Ok(Some(Value::Text(text))) = self.constant(*e, cx) else {
                return Ok(None);
            };
            let leaf = |doc: &Document| {
                crate::pathkey::leaf_value(doc).map_err(|e| match e {
                    crate::filter::FilterError::Exec(e) => e,
                    other => ExecError::internal(other.to_string()),
                })
            };
            let mut values = Vec::new();
            values.extend(leaf(&Document::String(text.clone()))?);
            if let Ok(Document::Number(n)) = crate::eval::doc::parse(&text, false)
                && n.to_text() == text
            {
                values.extend(leaf(&Document::Number(n))?);
            }
            match text.as_str() {
                "true" => values.extend(leaf(&Document::Bool(true))?),
                "false" => values.extend(leaf(&Document::Bool(false))?),
                _ => {}
            }
            let values: Vec<(Value, bool)> = values.into_iter().map(|v| (v, false)).collect();
            for p in &d.paths {
                for (v, widen) in &values {
                    let mut eq = equal.clone();
                    eq.push(Some(Value::Text(p.clone())));
                    if d.op == Op::Eq {
                        eq.push(Some(v.clone()));
                        seeks.push(Seek {
                            equal: eq,
                            range: None,
                        });
                    } else {
                        seeks.push(Seek {
                            equal: eq,
                            range: Some(range(d.op, v.clone(), *widen)),
                        });
                    }
                }
            }
        }
        Ok(Some(IndexRead {
            columns: Vec::new(),
            index: Vec::new(),
            equal: Vec::new(),
            range: None,
            name: access.index.clone(),
            seeks,
        }))
    }

    async fn logical(&self, n: NodeId, inputs: &[PlanId], cx: &Cx<'_>) -> Result<Flow> {
        let node = self.ir.node(n);
        match &node.op {
            Op::Filter { pred } => {
                let mut flow = self.node(inputs[0], cx).await?;
                let p = self.compile(*pred, &flow.layout)?;
                flow.steps.push(Step::Filter(p));
                flow.card = self.card(n);
                Ok(flow)
            }
            Op::Project { .. } => {
                let flow = self.node(inputs[0], cx).await?;
                self.project(n, flow, cx)
            }
            Op::Values { cols, rows } => self.values(n, cols, rows, cx),
            Op::Join { kind, on } => {
                let left = self.node(inputs[0], cx).await?;
                let right = self.node(inputs[1], cx).await?;
                self.join(n, *kind, *on, left, right, cx).await
            }
            Op::Apply {
                kind, params, out, ..
            } => self.apply(n, *kind, params, *out, inputs, cx).await,
            Op::Aggregate {
                group,
                sets,
                grouping,
                aggs,
            } => {
                let flow = self.node(inputs[0], cx).await?;
                match sets {
                    Some(sets) => {
                        self.grouping_sets(n, group, sets, *grouping, aggs, flow, cx)
                            .await
                    }
                    None => self.aggregate(n, group, aggs, flow, cx).await,
                }
            }
            Op::Distinct { on: Some(on) } => {
                let flow = self.node(inputs[0], cx).await?;
                self.distinct_on(n, on, flow, cx).await
            }
            Op::Distinct { on: None } => {
                let flow = self.node(inputs[0], cx).await?;
                let cols = self.outputs(self.ir_node(inputs[0])).to_vec();
                self.aggregate(n, &cols, &[], flow, cx).await
            }
            Op::Sort { keys } => {
                let flow = self.node(inputs[0], cx).await?;
                let spec = self.sort_spec(keys, &flow)?;
                let layout = flow.layout.clone();
                let rows = sort(spec, flow, &cx.shared, cx.workers).await?;
                let mut f = Flow::rows(Arc::new(rows), layout, true);
                f.sorted = keys
                    .iter()
                    .map(|k| crossdb_opt::OrdCol {
                        col: k.col,
                        desc: k.desc,
                        nulls_first: k.nulls_first,
                    })
                    .collect();
                Ok(self.with_outer(f, cx))
            }
            Op::Limit {
                count,
                offset,
                ties,
            } => self.limit(n, *count, *offset, *ties, inputs[0], cx).await,
            Op::SetOp { kind, all, map } => self.set_op(n, *kind, *all, map, inputs, cx).await,
            Op::Window { funcs } => {
                let flow = self.node(inputs[0], cx).await?;
                self.window(n, funcs, flow, cx).await
            }
            Op::MatchRecognize { .. } => {
                let flow = self.node(inputs[0], cx).await?;
                self.match_recognize(n, flow, cx).await
            }
            Op::Insert {
                table,
                map,
                returning,
            } => {
                let input = match self.direct_values(self.ir_node(inputs[0]), cx)? {
                    Some(d) => d,
                    None => {
                        let flow = self.node(inputs[0], cx).await?;
                        Direct::of(self.change_input(flow, cx).await?)
                    }
                };
                self.insert(n, table, map, returning, input, cx)
            }
            Op::Update {
                table,
                rowid,
                set,
                returning,
            } => {
                let flow = self.node(inputs[0], cx).await?;
                self.update(n, table, *rowid, set, returning, flow, cx)
                    .await
            }
            Op::Delete {
                table,
                rowid,
                returning,
            } => {
                let flow = self.node(inputs[0], cx).await?;
                self.delete(n, table, *rowid, returning, flow, cx).await
            }
            Op::Merge {
                table,
                rowid,
                on,
                when,
                returning,
            } => {
                let target = self.node(inputs[0], cx).await?;
                let source = match self.direct_values(self.ir_node(inputs[1]), cx)? {
                    Some(d) => d,
                    None => {
                        let flow = self.node(inputs[1], cx).await?;
                        Direct::of(self.change_input(flow, cx).await?)
                    }
                };
                self.merge(n, table, *rowid, *on, when, returning, target, source, cx)
                    .await
            }
            Op::Truncate { tables } => self.truncate(tables, cx),
            Op::Assert { cond, payload } => {
                let flow = self.node(inputs[0], cx).await?;
                self.assert(n, *cond, payload, flow, cx).await
            }
            Op::Choose { when, map } => self.choose(n, when, map, inputs, cx).await,
            Op::Unnest {
                src,
                elem,
                ordinality,
                outer,
            } => {
                let flow = self.node(inputs[0], cx).await?;
                self.unnest(n, *src, *elem, *ordinality, *outer, flow, cx)
                    .await
            }
            Op::RecursiveUnion {
                all,
                work,
                map,
                search,
                cycle,
            } => {
                if search.is_some() || cycle.is_some() {
                    return Err(not_supported("SEARCH and CYCLE on a recursive union"));
                }
                self.recursive_union(n, *all, work, map, inputs, cx).await
            }
            Op::WorkTable { cols } => self.work_table(n, cols, cx),
            Op::Match { .. } => self.graph_match(n, inputs, cx).await,
            Op::NodeScan { .. } => self.node_scan(n, inputs, cx).await,
            Op::Expand { .. } => self.expand(n, inputs, cx).await,
            Op::PathSearch { .. } => self.path_search(n, inputs, cx).await,
            other => Err(not_supported(format!("the {} operator", other.name()))),
        }
    }

    /// `TRUNCATE` (decisions 25cl and 25cm): every row of each table is deleted, and the count is the rows removed.
    /// The binder has refused a table another table's foreign key references.
    fn truncate(&self, tables: &[QName], cx: &Cx<'_>) -> Result<Flow> {
        let mut total = 0;
        for table in tables {
            let (sink, _) = self.target(table)?;
            let src = self.tables.source(table).ok_or_else(|| {
                ExecError::internal(format!("the table {} has no source", table.0.join(".")))
            })?;
            let mut ids = Vec::with_capacity(src.row_count());
            for m in 0..src.morsels() {
                cx.shared.cancel.check()?;
                for b in src.scan(m, &[ROWID])? {
                    for r in b.live() {
                        match b.value(0, r)? {
                            Some(Value::Int64(id)) => ids.push(id),
                            _ => {
                                return Err(ExecError::internal(
                                    "a scan gave a row with no row id",
                                ));
                            }
                        }
                    }
                }
            }
            total += ids.len();
            self.write(
                sink,
                table,
                Changes {
                    delete: ids,
                    ..Changes::default()
                },
                cx,
            )?;
        }
        self.set_affected(total);
        Ok(Flow::rows(
            Arc::new(rows_of(Vec::new(), &[])?),
            Vec::new(),
            false,
        ))
    }

    /// `ASSERT cond [, payload, ...]`: the input passes through when `cond` is true for every row; a row where it is
    /// FALSE or NULL is `CQ-PIPE-0004`, with the payload values joined by spaces as the message, or `assertion
    /// failed` with no payload.
    async fn assert(
        &self,
        n: NodeId,
        cond: ExprId,
        payload: &[ExprId],
        flow: Flow,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let (rows, layout, ordered) = self.materialize(flow, cx, "assert").await?;
        let test = self.compile(cond, &layout)?;
        let mut parts = Vec::with_capacity(payload.len());
        for e in payload {
            parts.push(self.compile(*e, &layout)?);
        }
        for row in rows.values()? {
            cx.shared.cancel.check()?;
            if test.eval(&row, &cx.shared.env)? != Some(Value::Boolean(true)) {
                let message = if parts.is_empty() {
                    "assertion failed".to_string()
                } else {
                    let mut words = Vec::with_capacity(parts.len());
                    for p in &parts {
                        words.push(match p.eval(&row, &cx.shared.env)? {
                            Some(v) => crate::eval::cast::text_of(&v),
                            None => "NULL".to_string(),
                        });
                    }
                    words.join(" ")
                };
                return Err(ExecError::assert_failed(message).at(At::Node(n)));
            }
        }
        let mut f = Flow::rows(rows, layout, ordered);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    /// `IF` (the IR's `Choose`): the first input whose condition is TRUE runs, its columns mapped to the targets; with
    /// one input more than conditions, the last is the else. The conditions are constants (TRUE, FALSE, a BOOLEAN
    /// parameter or NOT of one), so only the chosen input runs.
    async fn choose(
        &self,
        n: NodeId,
        when: &[ExprId],
        map: &[crossdb_ir::op::SetMap],
        inputs: &[PlanId],
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let mut chosen = None;
        for (i, e) in when.iter().enumerate() {
            if self.constant(*e, cx)? == Some(Value::Boolean(true)) {
                chosen = Some(i);
                break;
            }
        }
        let chosen = match chosen {
            Some(i) => i,
            None if inputs.len() > when.len() => inputs.len() - 1,
            None => return Err(ExecError::internal("IF has no branch to run")),
        };
        let targets: Vec<ColId> = map.iter().map(|m| m.target).collect();
        let ttypes: Vec<Type> = targets
            .iter()
            .map(|c| self.ir.column(*c).ty.clone())
            .collect();
        let f = self.node(inputs[chosen], cx).await?;
        let srcs: Vec<ColId> = map.iter().map(|m| m.sources[chosen]).collect();
        let mut f = self.select(f, &srcs)?;
        let casts: Vec<(usize, Type)> = f
            .types
            .iter()
            .zip(&ttypes)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, (_, b))| (i, b.clone()))
            .collect();
        if !casts.is_empty() {
            f.steps.push(Step::Cast(casts));
            f.types = ttypes;
        }
        f.layout = targets;
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    /// `[OUTER] UNNEST expr AS x [WITH ORDINALITY AS n]` (decisions 25aj, 25cj and 25co): one row per element of the
    /// array or document array, after the input's columns, with its position from 1. An empty or NULL array drops
    /// the row, or keeps it with NULLs under `OUTER`; a document that is not an array is `CQ-DOC-0004`.
    #[allow(clippy::too_many_arguments)]
    async fn unnest(
        &self,
        n: NodeId,
        src: ExprId,
        elem: ColId,
        ordinality: Option<ColId>,
        outer: bool,
        flow: Flow,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let (rows, mut layout, _) = self.materialize(flow, cx, "unnest").await?;
        let prog = self.compile(src, &layout)?;
        let mut types = rows.types.clone();
        types.push(self.ir.column(elem).ty.clone());
        layout.push(elem);
        if let Some(o) = ordinality {
            types.push(Type::Int64);
            layout.push(o);
        }
        let mut out = RowSpool::new(types.clone(), &cx.shared, "unnest");
        for row in rows.values()? {
            cx.shared.cancel.check()?;
            let elems: Vec<Option<Value>> = match prog.eval(&row, &cx.shared.env)? {
                None => Vec::new(),
                Some(Value::Array(xs) | Value::Multiset(xs)) => xs,
                Some(Value::Document(d)) => document_elements(d)?,
                Some(Value::Json(text)) => document_elements(
                    crossdb_types::document::Document::parse(&text)
                        .map_err(|e| ExecError::json_invalid(e.to_string()))?,
                )?,
                Some(v) => {
                    return Err(ExecError::internal(format!(
                        "UNNEST over a {} value",
                        v.kind()
                    )));
                }
            };
            if elems.is_empty() {
                if outer {
                    let mut r = row.clone();
                    r.push(None);
                    if ordinality.is_some() {
                        r.push(None);
                    }
                    out.push_values(&r)?;
                }
                continue;
            }
            for (i, e) in elems.into_iter().enumerate() {
                let mut r = row.clone();
                // The binder typed the element as the array's element type, so no cast is needed.
                r.push(e);
                if ordinality.is_some() {
                    r.push(Some(Value::Int64(i as i64 + 1)));
                }
                out.push_values(&r)?;
            }
        }
        let mut f = Flow::rows(Arc::new(out.into_rows()?), layout, false);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    /// `RECURSIVE UNION ALL | DISTINCT (...)` (decisions 25m and 25cn): the first input is the seed; the second reads
    /// the rows the last round added through `WorkTable` and runs again until a round adds none. `DISTINCT` drops a
    /// row equal to one already given (under its columns' collations). Nothing else bounds the rounds: the
    /// statement's deadline, cancellation and memory grant stop a recursion that never ends.
    async fn recursive_union(
        &self,
        n: NodeId,
        all: bool,
        work: &[ColId],
        map: &[crossdb_ir::op::SetMap],
        inputs: &[PlanId],
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let targets: Vec<ColId> = map.iter().map(|m| m.target).collect();
        let ttypes: Vec<Type> = targets
            .iter()
            .map(|c| self.ir.column(*c).ty.clone())
            .collect();
        let mut colls = Vec::with_capacity(targets.len());
        for c in &targets {
            colls.push(column_collation(self.ir, *c)?);
        }
        let mut seen = std::collections::HashSet::new();
        let mut result = RowSpool::new(ttypes.clone(), &cx.shared, "recursive union");
        // This recursion's entry in the work tables, which each round replaces.
        let slot = {
            let mut w = self.work.lock().unwrap_or_else(|p| p.into_inner());
            w.push((work.to_vec(), Arc::new(rows_of(ttypes.clone(), &[])?)));
            w.len() - 1
        };
        let mut side = 0;
        let run = async {
            loop {
                cx.shared.cancel.check()?;
                let f = self.node(inputs[side], cx).await?;
                let srcs: Vec<ColId> = map.iter().map(|m| m.sources[side]).collect();
                let mut f = self.select(f, &srcs)?;
                let casts: Vec<(usize, Type)> = f
                    .types
                    .iter()
                    .zip(&ttypes)
                    .enumerate()
                    .filter(|(_, (a, b))| a != b)
                    .map(|(i, (_, b))| (i, b.clone()))
                    .collect();
                if !casts.is_empty() {
                    f.steps.push(Step::Cast(casts));
                    f.types = ttypes.clone();
                }
                let got = collect(f, &cx.shared, cx.workers, "recursive union", None).await?;
                let mut added = RowSpool::new(ttypes.clone(), &cx.shared, "recursive union");
                let mut count = 0usize;
                for row in got.values()? {
                    if !all {
                        let k = crate::keys::eq_key(&row, &colls, true)?.unwrap_or_default();
                        if !seen.insert(k) {
                            continue;
                        }
                    }
                    added.push_values(&row)?;
                    result.push_values(&row)?;
                    count += 1;
                }
                if count == 0 {
                    return Ok(());
                }
                let round = Arc::new(added.into_rows()?);
                self.work.lock().unwrap_or_else(|p| p.into_inner())[slot].1 = round;
                side = 1;
            }
        };
        let done: Result<()> = run.await;
        self.work
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .truncate(slot);
        done?;
        let mut f = Flow::rows(Arc::new(result.into_rows()?), targets, false);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    /// The rows the running `RecursiveUnion` with these work columns added in its last round.
    fn work_table(&self, n: NodeId, cols: &[ColId], cx: &Cx<'_>) -> Result<Flow> {
        let rows = self
            .work
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .rev()
            .find(|(c, _)| c == cols)
            .map(|(_, r)| Arc::clone(r))
            .ok_or_else(|| ExecError::internal("a work table outside its recursive union"))?;
        let mut f = Flow::rows(rows, cols.to_vec(), false);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    /// The write side and the compiled rules of a data change's table.
    fn target(&self, table: &QName) -> Result<(&'a dyn TableSink, TableRules)> {
        let sink = self
            .tables
            .sink()
            .ok_or_else(|| ExecError::internal("the tables are read-only"))?;
        let def = sink.definition(table).ok_or_else(|| {
            ExecError::internal(format!("the table {} has no definition", table.0.join(".")))
        })?;
        Ok((
            sink,
            TableRules::compile(table, &def, &sink.json_schemas())?,
        ))
    }

    /// A data change's input rows, with their layout and types.
    async fn change_input(
        &self,
        flow: Flow,
        cx: &Cx<'_>,
    ) -> Result<(Vec<Row>, Vec<ColId>, Vec<Type>)> {
        let layout = flow.layout.clone();
        let types = flow.types.clone();
        let rows = collect(flow, &cx.shared, cx.workers, "change", None).await?;
        Ok((rows.values()?, layout, types))
    }

    /// Whether `e` is `default`, cast or not (JAM-1057 decision 25cz).
    fn is_default(&self, e: ExprId) -> bool {
        match self.ir.expr(e) {
            Expr::Call {
                func: Func::Default,
                ..
            } => true,
            Expr::Cast { arg, .. } => self.is_default(*arg),
            _ => false,
        }
    }

    /// The input column `e` passes, cast or not.
    fn passed(&self, e: ExprId) -> Option<ColId> {
        match self.ir.expr(e) {
            Expr::Col(c) => Some(*c),
            Expr::Cast { arg, .. } => self.passed(*arg),
            _ => None,
        }
    }

    /// A value a change gives a column: `default`, or `e` compiled over `layout` with the position of the input
    /// column it passes, if it passes one.
    fn set_value(&self, e: ExprId, layout: &[ColId]) -> Result<SetValue> {
        if self.is_default(e) {
            return Ok(SetValue::Default);
        }
        let at = self
            .passed(e)
            .and_then(|c| layout.iter().position(|x| *x == c));
        Ok(SetValue::Expr(Box::new(self.compile(e, layout)?), at))
    }

    /// Column `p`'s value from `v` for `row`, cast to the column's type; `None` when the column takes its default:
    /// `v` is `default`, or it passes an input column that `defaults` marks (decision 25da).
    fn set_column(
        &self,
        rules: &TableRules,
        p: usize,
        v: &SetValue,
        row: &Row,
        defaults: Option<&[bool]>,
        cx: &Cx<'_>,
    ) -> Result<Option<Option<Value>>> {
        match v {
            SetValue::Default => Ok(None),
            SetValue::Expr(_, Some(at)) if defaults.is_some_and(|d| d[*at]) => Ok(None),
            SetValue::Expr(prog, _) => {
                let v = prog.eval(row, &cx.shared.env)?;
                Ok(Some(rules.to_column(p, v, prog.ty(), &cx.shared.env)?))
            }
        }
    }

    /// Decisions 25da and 25dc: the rows of a change's input, read straight from the IR, when they come from a
    /// `Values` node through `Project`s that pass or cast its columns. Each row also says which columns it leaves
    /// to their default, and each column which `Values` column it passes, so a refused row or value is located.
    /// `None` when the input isn't such a node.
    fn direct_values(&self, node: NodeId, cx: &Cx<'_>) -> Result<Option<Direct>> {
        let mut projects = Vec::new();
        let mut at = node;
        let (cols, cells) = loop {
            let n = self.ir.node(at);
            match &n.op {
                Op::Project { out } => {
                    projects.push(out);
                    at = n.inputs[0];
                }
                Op::Values { cols, rows } => break (cols, rows),
                _ => return Ok(None),
            }
        };
        let mut layout = cols.clone();
        let mut origin: Vec<Option<usize>> = (0..cols.len()).map(Some).collect();
        let mut types: Vec<Type> = cols.iter().map(|c| self.ir.column(*c).ty.clone()).collect();
        let mut rows = Vec::with_capacity(cells.len());
        let mut defaults = Vec::with_capacity(cells.len());
        for row in cells {
            let mut vals = Vec::with_capacity(row.len());
            let mut mask = Vec::with_capacity(row.len());
            for (c, e) in row.iter().enumerate() {
                if self.is_default(*e) {
                    vals.push(None);
                    mask.push(true);
                } else {
                    let r = rows.len();
                    vals.push(self.constant(*e, cx).map_err(|x| {
                        x.at(At::Cell {
                            node: at,
                            row: r,
                            col: c,
                        })
                    })?);
                    mask.push(false);
                }
            }
            rows.push(vals);
            defaults.push(mask);
        }
        for out in projects.into_iter().rev() {
            let mut next_rows = vec![Vec::with_capacity(out.len()); rows.len()];
            let mut next_defaults = vec![Vec::with_capacity(out.len()); rows.len()];
            for item in out {
                let (prog, from) = match item.expr {
                    None => (None, layout.iter().position(|c| *c == item.col)),
                    Some(e) => (
                        Some(self.compile(e, &layout)?),
                        self.passed(e)
                            .and_then(|c| layout.iter().position(|x| *x == c)),
                    ),
                };
                for (r, row) in rows.iter().enumerate() {
                    let default = from.is_some_and(|i| defaults[r][i]);
                    let v = match (&prog, from) {
                        _ if default => None,
                        (Some(p), _) => p.eval(row, &cx.shared.env).map_err(|x| {
                            match from.and_then(|i| origin[i]) {
                                Some(col) => x.at(At::Cell {
                                    node: at,
                                    row: r,
                                    col,
                                }),
                                None => x.at(At::Row { node: at, row: r }),
                            }
                        })?,
                        (None, Some(i)) => row[i].clone(),
                        (None, None) => {
                            return Err(ExecError::internal(
                                "a projected column isn't in the input",
                            ));
                        }
                    };
                    next_rows[r].push(v);
                    next_defaults[r].push(default);
                }
            }
            origin = out
                .iter()
                .map(|item| {
                    let from = match item.expr {
                        None => layout.iter().position(|c| *c == item.col),
                        Some(e) => self
                            .passed(e)
                            .and_then(|c| layout.iter().position(|x| *x == c)),
                    };
                    from.and_then(|i| origin[i])
                })
                .collect();
            layout = out.iter().map(|i| i.col).collect();
            types = layout
                .iter()
                .map(|c| self.ir.column(*c).ty.clone())
                .collect();
            rows = next_rows;
            defaults = next_defaults;
        }
        Ok(Some(Direct {
            rows,
            defaults,
            layout,
            types,
            values: Some(at),
            origin,
        }))
    }

    /// RETURNING (decision 20): evaluated over the input row, with the target table's columns replaced by the
    /// row as written (the new values, or the deleted row for a delete).
    #[allow(clippy::too_many_arguments)]
    fn returning(
        &self,
        n: NodeId,
        table: &QName,
        rules: &TableRules,
        items: &[OutItem],
        layout: &[ColId],
        types: &[Type],
        rows: Vec<(Row, Row)>,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let outputs = self.outputs(n).to_vec();
        let out_types: Vec<Type> = outputs
            .iter()
            .map(|c| self.ir.column(*c).ty.clone())
            .collect();
        if items.is_empty() {
            let rows = rows_of(out_types, &[])?;
            return Ok(Flow::rows(Arc::new(rows), outputs, false));
        }
        // Each input position that holds a column of the target table, and its table position.
        let mut base = Vec::new();
        for (i, c) in layout.iter().enumerate() {
            if let Some((t, col)) = &self.ir.column(*c).base
                && t == table
                && col != "rowid"
                && let Ok(p) = rules.position(col)
            {
                base.push((i, p));
            }
        }
        let mut progs = Vec::with_capacity(items.len());
        for o in items {
            progs.push(match o.expr {
                Some(e) => Some(self.compile(e, layout)?),
                None => None,
            });
        }
        let mut out = Vec::with_capacity(rows.len());
        for (mut input, written) in rows {
            for (i, p) in &base {
                let v = written[*p].clone();
                input[*i] = match v {
                    Some(v) if types[*i] != rules.types()[*p] => Some(crate::eval::cast::cast(
                        &v,
                        &rules.types()[*p],
                        &types[*i],
                        &cx.shared.env.cast_env(),
                    )?),
                    v => v,
                };
            }
            let mut row = Vec::with_capacity(items.len());
            for (o, prog) in items.iter().zip(&progs) {
                row.push(match prog {
                    Some(p) => p.eval(&input, &cx.shared.env)?,
                    None => {
                        let i = layout.iter().position(|c| *c == o.col).ok_or_else(|| {
                            ExecError::internal("a returned column isn't in the input")
                        })?;
                        input[i].clone()
                    }
                });
            }
            out.push(row);
        }
        let layout: Vec<ColId> = items.iter().map(|o| o.col).collect();
        let rows = rows_of(out_types, &out)?;
        Ok(Flow::rows(Arc::new(rows), layout, false))
    }

    /// Applies a statement's changes and counts the rows written (decision 24's `crossql.exec.written`).
    fn write(
        &self,
        sink: &dyn TableSink,
        table: &QName,
        changes: Changes,
        cx: &Cx<'_>,
    ) -> Result<Vec<RowId>> {
        let counts = [
            ("insert", changes.insert.len()),
            ("update", changes.update.len()),
            ("delete", changes.delete.len()),
        ];
        let ids = sink.write(table, changes)?;
        for (change, n) in counts {
            if n > 0 {
                cx.shared.stats.wrote(change, n as u64);
            }
        }
        Ok(ids)
    }

    /// Adds `n` to the statement's changed rows. A statement has one change node, except a chain of graph writes
    /// and a graph write on a label mapped by several tables, whose nodes are one change together (decision 25t).
    fn set_affected(&self, n: usize) {
        let mut a = self.affected.lock().unwrap_or_else(|p| p.into_inner());
        *a = Some(a.unwrap_or(0) + n as u64);
    }

    fn insert(
        &self,
        n: NodeId,
        table: &QName,
        map: &[(ColId, String)],
        returning: &[OutItem],
        input: Direct,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let (sink, rules) = self.target(table)?;
        let d = input;
        let (input, defaults, layout, types) = (&d.rows, &d.defaults, &d.layout, &d.types);
        let mut mapped = Vec::with_capacity(map.len());
        for (c, name) in map {
            let i = layout
                .iter()
                .position(|x| x == c)
                .ok_or_else(|| ExecError::internal("an inserted column isn't in the input"))?;
            mapped.push((i, rules.position(name)?));
        }
        let env = &cx.shared.env;
        let mut new = Vec::with_capacity(input.len());
        for (r, row) in input.iter().enumerate() {
            let mut given: Vec<Option<Option<Value>>> = vec![None; rules.types().len()];
            for (i, p) in &mapped {
                if defaults.get(r).is_some_and(|d| d[*i]) {
                    continue;
                }
                given[*p] = Some(
                    rules
                        .to_column(*p, row[*i].clone(), &types[*i], env)
                        .map_err(|e| d.locate(e, r, Some(*i)))?,
                );
            }
            // Decision 25dc: a NULL the row gives a NOT NULL column is about that value; any other refusal is
            // about the row.
            let null_given = rules
                .first_null_violation(&given)
                .and_then(|p| mapped.iter().find(|(_, q)| *q == p).map(|(i, _)| *i));
            new.push(
                rules
                    .insert(sink, given, env)
                    .map_err(|e| d.locate(e, r, null_given))?,
            );
        }
        self.write(
            sink,
            table,
            Changes {
                insert: new.clone(),
                ..Changes::default()
            },
            cx,
        )
        .map_err(|e| d.written(e))?;
        self.set_affected(new.len());
        let pairs = input.iter().cloned().zip(new).collect();
        self.returning(n, table, &rules, returning, layout, types, pairs, cx)
    }

    #[allow(clippy::too_many_arguments)]
    async fn update(
        &self,
        n: NodeId,
        table: &QName,
        rowid: ColId,
        set: &[(String, ExprId)],
        returning: &[OutItem],
        flow: Flow,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let (sink, rules) = self.target(table)?;
        let (input, layout, types) = self.change_input(flow, cx).await?;
        let rid = layout
            .iter()
            .position(|c| *c == rowid)
            .ok_or_else(|| ExecError::internal("the row id isn't in the input"))?;
        let mut sets = Vec::with_capacity(set.len());
        for (name, e) in set {
            sets.push((rules.position(name)?, self.set_value(*e, &layout)?));
        }
        let ids = row_ids(&input, rid)?;
        let old = sink.rows(table, &ids)?;
        let mut update = Vec::with_capacity(input.len());
        for ((row, old), id) in input.iter().zip(old).zip(&ids) {
            let mut vals = Vec::with_capacity(sets.len());
            for (p, v) in &sets {
                vals.push((*p, self.set_column(&rules, *p, v, row, None, cx)?));
            }
            update.push((*id, rules.update(sink, old, vals, &cx.shared.env)?));
        }
        let new: Vec<Row> = update.iter().map(|(_, r)| r.clone()).collect();
        self.write(
            sink,
            table,
            Changes {
                update,
                ..Changes::default()
            },
            cx,
        )?;
        self.set_affected(new.len());
        let pairs = input.into_iter().zip(new).collect();
        self.returning(n, table, &rules, returning, &layout, &types, pairs, cx)
    }

    #[allow(clippy::too_many_arguments)]
    async fn delete(
        &self,
        n: NodeId,
        table: &QName,
        rowid: ColId,
        returning: &[OutItem],
        flow: Flow,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let (sink, rules) = self.target(table)?;
        let (input, layout, types) = self.change_input(flow, cx).await?;
        let rid = layout
            .iter()
            .position(|c| *c == rowid)
            .ok_or_else(|| ExecError::internal("the row id isn't in the input"))?;
        // A row a join reaches twice is deleted, and returned, once.
        let mut seen = std::collections::HashSet::new();
        let mut kept = Vec::new();
        let mut ids = Vec::new();
        for row in input {
            let id = row_id(&row, rid)?;
            if seen.insert(id) {
                ids.push(id);
                kept.push(row);
            }
        }
        let old = sink.rows(table, &ids)?;
        self.write(
            sink,
            table,
            Changes {
                delete: ids,
                ..Changes::default()
            },
            cx,
        )?;
        self.set_affected(kept.len());
        let pairs = kept.into_iter().zip(old).collect();
        self.returning(n, table, &rules, returning, &layout, &types, pairs, cx)
    }

    /// MERGE (decision 9): each source row matches the target rows `on` is true for. A matched pair takes the
    /// first `WHEN MATCHED` clause whose condition holds; an unmatched source row takes the first `WHEN NOT
    /// MATCHED` clause. A target row matched by two source rows is `CQ-DML-0006`.
    #[allow(clippy::too_many_arguments)]
    async fn merge(
        &self,
        n: NodeId,
        table: &QName,
        rowid: ColId,
        on: ExprId,
        when: &[MergeWhen],
        returning: &[OutItem],
        target: Flow,
        source: Direct,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        enum Act {
            Update(Vec<(usize, SetValue)>),
            Delete,
            Insert(Vec<(usize, SetValue)>),
        }
        struct Clause {
            matched: bool,
            cond: Option<Program>,
            action: Act,
        }
        /// What one row of the merge does, in order, until the target rows it changes are read.
        enum Step {
            Update(RowId, Vec<(usize, Option<Option<Value>>)>, Row),
            Delete(RowId, Row),
            Insert(Row, Row),
        }
        let (sink, rules) = self.target(table)?;
        let (trows, tlayout, ttypes) = self.change_input(target, cx).await?;
        let Direct {
            rows: srows,
            defaults: sdefaults,
            layout: slayout,
            types: stypes,
            ..
        } = source;
        // Which columns of a merge row (target, then source) a source row leaves to their default (decision 25da).
        let mask = |si: usize| -> Option<Vec<bool>> {
            sdefaults.get(si).map(|d| {
                std::iter::repeat_n(false, tlayout.len())
                    .chain(d.iter().copied())
                    .collect()
            })
        };
        let layout: Vec<ColId> = tlayout.iter().chain(&slayout).copied().collect();
        let types: Vec<Type> = ttypes.iter().chain(&stypes).cloned().collect();
        let rid = tlayout
            .iter()
            .position(|c| *c == rowid)
            .ok_or_else(|| ExecError::internal("the row id isn't in the target"))?;
        let env = &cx.shared.env;
        let on = self.compile(on, &layout)?;
        let compile_set = |set: &[(String, ExprId)]| -> Result<Vec<(usize, SetValue)>> {
            set.iter()
                .map(|(name, e)| Ok((rules.position(name)?, self.set_value(*e, &layout)?)))
                .collect()
        };
        let mut clauses = Vec::with_capacity(when.len());
        for w in when {
            clauses.push(Clause {
                matched: w.matched,
                cond: w.cond.map(|c| self.compile(c, &layout)).transpose()?,
                action: match &w.action {
                    MergeAction::Update(set) => Act::Update(compile_set(set)?),
                    MergeAction::Delete => Act::Delete,
                    MergeAction::Insert(set) => Act::Insert(compile_set(set)?),
                },
            });
        }
        let holds = |p: &Option<Program>, row: &Row| -> Result<bool> {
            Ok(match p {
                None => true,
                Some(p) => p.eval(row, env)? == Some(Value::Boolean(true)),
            })
        };
        let mut matched_by: HashMap<usize, usize> = HashMap::new();
        let mut steps = Vec::new();
        for (si, s) in srows.iter().enumerate() {
            let mut any = false;
            for (ti, t) in trows.iter().enumerate() {
                let row: Row = t.iter().chain(s).cloned().collect();
                if on.eval(&row, env)? != Some(Value::Boolean(true)) {
                    continue;
                }
                any = true;
                if matched_by.insert(ti, si).is_some() {
                    // Decision 25dc: the merge node's span is its source's, whose rows matched twice.
                    return Err(ExecError::merge_many(
                        "MERGE matched one target row with more than one source row",
                    )
                    .at(At::Node(n)));
                }
                for c in clauses.iter().filter(|c| c.matched) {
                    if !holds(&c.cond, &row)? {
                        continue;
                    }
                    let id = row_id(t, rid)?;
                    match &c.action {
                        Act::Update(set) => {
                            let m = mask(si);
                            let mut vals = Vec::with_capacity(set.len());
                            for (p, v) in set {
                                vals.push((
                                    *p,
                                    self.set_column(&rules, *p, v, &row, m.as_deref(), cx)?,
                                ));
                            }
                            steps.push(Step::Update(id, vals, row));
                        }
                        Act::Delete => steps.push(Step::Delete(id, row)),
                        Act::Insert(_) => {
                            return Err(ExecError::internal("a WHEN MATCHED clause inserts"));
                        }
                    }
                    break;
                }
            }
            if any {
                continue;
            }
            let row: Row = std::iter::repeat_n(None, tlayout.len())
                .chain(s.iter().cloned())
                .collect();
            for c in clauses.iter().filter(|c| !c.matched) {
                if !holds(&c.cond, &row)? {
                    continue;
                }
                let Act::Insert(set) = &c.action else {
                    return Err(ExecError::internal(
                        "a WHEN NOT MATCHED clause doesn't insert",
                    ));
                };
                let m = mask(si);
                let mut given: Vec<Option<Option<Value>>> = vec![None; rules.types().len()];
                for (p, v) in set {
                    given[*p] = self.set_column(&rules, *p, v, &row, m.as_deref(), cx)?;
                }
                let new = rules.insert(sink, given, env)?;
                steps.push(Step::Insert(row, new));
                break;
            }
        }
        // Read the target rows the matched clauses change, then complete the updated ones.
        let ids: Vec<RowId> = steps
            .iter()
            .filter_map(|s| match s {
                Step::Update(id, _, _) | Step::Delete(id, _) => Some(*id),
                Step::Insert(..) => None,
            })
            .collect();
        let mut old = sink.rows(table, &ids)?.into_iter();
        let mut changes = Changes::default();
        let mut pairs = Vec::with_capacity(steps.len());
        for s in steps {
            match s {
                Step::Update(id, vals, row) => {
                    let o = old
                        .next()
                        .ok_or_else(|| ExecError::internal("a missing target row"))?;
                    let new = rules.update(sink, o, vals, env)?;
                    changes.update.push((id, new.clone()));
                    pairs.push((row, new));
                }
                Step::Delete(id, row) => {
                    let o = old
                        .next()
                        .ok_or_else(|| ExecError::internal("a missing target row"))?;
                    changes.delete.push(id);
                    pairs.push((row, o));
                }
                Step::Insert(row, new) => {
                    changes.insert.push(new.clone());
                    pairs.push((row, new));
                }
            }
        }
        self.write(sink, table, changes, cx)?;
        self.set_affected(pairs.len());
        self.returning(n, table, &rules, returning, &layout, &types, pairs, cx)
    }

    fn project(&self, n: NodeId, mut flow: Flow, cx: &Cx<'_>) -> Result<Flow> {
        let Op::Project { out } = &self.ir.node(n).op else {
            return Err(ExecError::internal("a project over another operator"));
        };
        let mut items = Vec::with_capacity(out.len());
        let mut layout = Vec::with_capacity(out.len());
        let mut types = Vec::with_capacity(out.len());
        for o in out {
            match o.expr {
                None => {
                    let p = flow.pos(o.col).ok_or_else(|| {
                        ExecError::internal("a projected column isn't in its input")
                    })?;
                    items.push(Item::Col(p));
                    types.push(flow.types[p].clone());
                }
                Some(e) => {
                    let p = self.compile(e, &flow.layout)?;
                    types.push(p.ty().clone());
                    items.push(Item::Expr(p));
                }
            }
            layout.push(o.col);
        }
        for (c, t, _) in cx.outer.iter() {
            if !layout.contains(c)
                && let Some(p) = flow.pos(*c)
            {
                items.push(Item::Col(p));
                layout.push(*c);
                types.push(t.clone());
            }
        }
        flow.steps.push(Step::Project(items));
        flow.layout = layout;
        flow.types = types;
        flow.keep_sorted();
        flow.card = self.card(n);
        Ok(flow)
    }

    fn values(&self, n: NodeId, cols: &[ColId], rows: &[Vec<ExprId>], cx: &Cx<'_>) -> Result<Flow> {
        let types: Vec<Type> = cols.iter().map(|c| self.ir.column(*c).ty.clone()).collect();
        let mut batches = Vec::new();
        let mut b = BatchBuilder::new(&types);
        for row in rows {
            let mut vals = Vec::with_capacity(row.len());
            for e in row {
                vals.push(self.constant(*e, cx)?);
            }
            if types.is_empty() {
                batches.push(crate::vector::Batch::rows_only(1));
                continue;
            }
            b.push_values(&vals)?;
            if b.is_full() {
                batches.push(b.finish());
            }
        }
        if let Some(last) = b.take() {
            batches.push(last);
        }
        let flow = Flow {
            source: Source::Batches(Arc::new(batches)),
            steps: Vec::new(),
            layout: cols.to_vec(),
            types,
            ordered: false,
            sorted: crossdb_opt::Order::new(),
            card: self.card(n),
        };
        Ok(self.with_outer(flow, cx))
    }

    async fn join(
        &self,
        n: NodeId,
        kind: JoinKind,
        on: Option<ExprId>,
        left: Flow,
        right: Flow,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let ir = self.ir;
        let node = ir.node(n);
        let (ln, rn) = (node.inputs[0], node.inputs[1]);
        let mut conjs = Vec::new();
        if let Some(e) = on {
            conjuncts(ir, e, &mut conjs);
        }
        // Decision 14: the smaller side by DB 37's cardinality is the build side.
        let size = |x: NodeId| ir.node(x).props.card.max.unwrap_or(u64::MAX);
        let build_left = size(ln) < size(rn);
        let mut f = self
            .hash_join_on(
                kind,
                conjs,
                (self.outputs(ln), self.outputs(rn)),
                build_left,
                left,
                right,
                cx,
            )
            .await?;
        f.card = self.card(n);
        Ok(f)
    }

    /// A hash join of `left` and `right` on `conjs`: the equalities between the sides (`lout` and `rout`, plus
    /// outer columns) are its keys, the rest its residual.
    #[allow(clippy::too_many_arguments)]
    async fn hash_join_on(
        &self,
        kind: JoinKind,
        conjs: Vec<ExprId>,
        (lout, rout): (&[ColId], &[ColId]),
        build_left: bool,
        left: Flow,
        right: Flow,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let ir = self.ir;
        let outer: Vec<ColId> = cx.outer.iter().map(|(c, _, _)| *c).collect();
        let side = |e: ExprId, mine: &[ColId]| {
            let cs = ir.expr_cols(e);
            let mut any = false;
            for c in cs.iter() {
                if mine.contains(&c) {
                    any = true;
                } else if !outer.contains(&c) {
                    return false;
                }
            }
            any
        };
        let (mut lk, mut rk, mut colls, mut residual) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut combined = left.layout.clone();
        combined.extend(right.layout.iter().copied());
        for c in conjs {
            if let Expr::Call {
                func: Func::Eq,
                args,
                ..
            } = ir.expr(c)
            {
                let vals: Vec<ExprId> = args.iter().filter_map(Arg::expr).collect();
                if let [a, b] = vals.as_slice()
                    && ir.expr_type(*a) == ir.expr_type(*b)
                {
                    let pair = if side(*a, lout) && side(*b, rout) {
                        Some((*a, *b))
                    } else if side(*b, lout) && side(*a, rout) {
                        Some((*b, *a))
                    } else {
                        None
                    };
                    if let Some((l, r)) = pair {
                        lk.push(self.compile(l, &left.layout)?);
                        rk.push(self.compile(r, &right.layout)?);
                        colls.push(collation_of(ir, &[*a, *b])?);
                        continue;
                    }
                }
            }
            residual.push(self.compile(c, &combined)?);
        }
        let mut layout = left.layout.clone();
        if !matches!(kind, JoinKind::Semi | JoinKind::Anti) {
            layout.extend(right.layout.iter().copied());
        }
        let spec = JoinSpec {
            kind,
            build_left,
            left_keys: lk,
            right_keys: rk,
            colls,
            residual,
            left_types: left.types.clone(),
            right_types: right.types.clone(),
        };
        let rows = hash_join(spec, left, right, &cx.shared, cx.workers).await?;
        Ok(Flow::rows(Arc::new(rows), layout, false))
    }

    /// Runs `inner` for an outer row: the outer row's columns join the context.
    async fn run_inner(
        &self,
        inner: PlanId,
        cols: &[ColId],
        types: &[Type],
        vals: Vec<Option<Value>>,
        cx: &Cx<'_>,
        stop_after: Option<u64>,
    ) -> Result<Rows> {
        let mut outer: Vec<(ColId, Type, Option<Value>)> = cx.outer.as_ref().clone();
        for ((c, t), v) in cols.iter().zip(types).zip(vals) {
            if !outer.iter().any(|(x, _, _)| x == c) {
                outer.push((*c, t.clone(), v));
            }
        }
        let one = ThreadWorkers(1);
        let mut shared = cx.shared.clone();
        shared.quiet = true;
        shared.workers = 1;
        let icx = Cx {
            outer: Arc::new(outer),
            workers: &one,
            shared,
        };
        let flow = self.node(inner, &icx).await?;
        let flow = self.select(flow, self.outputs(self.ir_node(inner)))?;
        collect(flow, &icx.shared, &one, "nested side", stop_after).await
    }

    async fn inl_join(
        &self,
        n: NodeId,
        left_id: PlanId,
        right_id: PlanId,
        inner: usize,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let Op::Join { kind, on } = &self.ir.node(n).op else {
            return Err(ExecError::internal(
                "an index nested-loop join over another operator",
            ));
        };
        let mut conjs = Vec::new();
        if let Some(e) = on {
            conjuncts(self.ir, *e, &mut conjs);
        }
        self.inl_join_on(n, *kind, &conjs, left_id, right_id, inner, cx)
            .await
    }

    /// An index nested-loop join of `left_id` and `right_id` on `conjs`: the `inner` input (0 or 1) runs once per
    /// row of the other, with that row's columns known.
    #[allow(clippy::too_many_arguments)]
    async fn inl_join_on(
        &self,
        n: NodeId,
        kind: JoinKind,
        conjs: &[ExprId],
        left_id: PlanId,
        right_id: PlanId,
        inner: usize,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let (outer_id, inner_id) = if inner == 1 {
            (left_id, right_id)
        } else {
            (right_id, left_id)
        };
        let outer_flow = self.node(outer_id, cx).await?;
        let (orows, olayout, _) = self
            .materialize(outer_flow, cx, "index nested-loop join outer")
            .await?;
        let ilayout = self.outputs(self.ir_node(inner_id)).to_vec();
        let itypes: Vec<Type> = ilayout
            .iter()
            .map(|c| self.ir.column(*c).ty.clone())
            .collect();
        let (llayout, ltypes, rlayout, rtypes) = if inner == 1 {
            (
                olayout.clone(),
                orows.types.clone(),
                ilayout.clone(),
                itypes.clone(),
            )
        } else {
            (
                ilayout.clone(),
                itypes.clone(),
                olayout.clone(),
                orows.types.clone(),
            )
        };
        let mut combined = llayout.clone();
        combined.extend(rlayout.iter().copied());
        let mut conds = Vec::new();
        for &c in conjs {
            conds.push(self.compile(c, &combined)?);
        }
        let semi_anti = matches!(kind, JoinKind::Semi | JoinKind::Anti);
        let mut out_types = ltypes.clone();
        let mut out_layout = llayout.clone();
        if !semi_anti {
            out_types.extend(rtypes.iter().cloned());
            out_layout.extend(rlayout.iter().copied());
        }
        // The outer side is the preserved one for outer joins (DB 46 picks the inner side that way).
        let keep_unmatched = matches!(kind, JoinKind::Left | JoinKind::Right | JoinKind::Anti);
        let mut out = RowSpool::new(out_types, &cx.shared, "index nested-loop join");
        let env = Arc::clone(&cx.shared.env);
        for b in orows.batches()? {
            for r in b.live() {
                cx.shared.cancel.check()?;
                let ovals: Vec<Option<Value>> = (0..b.columns.len())
                    .map(|c| b.value(c, r))
                    .collect::<Result<_>>()?;
                let irows = self
                    .run_inner(inner_id, &olayout, &orows.types, ovals.clone(), cx, None)
                    .await?;
                let mut matched = false;
                for ivals in irows.values()? {
                    let (lv, rv) = if inner == 1 {
                        (&ovals, &ivals)
                    } else {
                        (&ivals, &ovals)
                    };
                    let mut row = lv.clone();
                    row.extend(rv.iter().cloned());
                    let mut ok = true;
                    for p in &conds {
                        if p.test(&row, &env)? != Some(true) {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        continue;
                    }
                    matched = true;
                    if semi_anti {
                        break;
                    }
                    out.push_values(&row)?;
                }
                match kind {
                    JoinKind::Semi if matched => out.push_values(&ovals)?,
                    JoinKind::Anti if !matched => out.push_values(&ovals)?,
                    JoinKind::Left | JoinKind::Right if !matched && keep_unmatched => {
                        let nulls = vec![None; itypes.len()];
                        let row: Vec<Option<Value>> = if inner == 1 {
                            ovals.iter().cloned().chain(nulls).collect()
                        } else {
                            nulls.into_iter().chain(ovals.iter().cloned()).collect()
                        };
                        out.push_values(&row)?;
                    }
                    _ => {}
                }
            }
        }
        let mut f = Flow::rows(Arc::new(out.into_rows()?), out_layout, false);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    async fn apply(
        &self,
        n: NodeId,
        kind: ApplyKind,
        params: &[ColId],
        out: Option<ColId>,
        inputs: &[PlanId],
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        if kind == ApplyKind::Mark {
            return self.mark_apply(n, params, out, inputs, cx).await;
        }
        let left = self.node(inputs[0], cx).await?;
        let (lrows, llayout, ordered) = self.materialize(left, cx, "apply outer").await?;
        let mut ppos = Vec::with_capacity(params.len());
        let mut ptypes = Vec::with_capacity(params.len());
        for p in params {
            let i = llayout
                .iter()
                .position(|c| c == p)
                .ok_or_else(|| ExecError::internal("an Apply parameter isn't in its left input"))?;
            ppos.push(i);
            ptypes.push(lrows.types[i].clone());
        }
        let ilayout = self.outputs(self.ir_node(inputs[1])).to_vec();
        let itypes: Vec<Type> = ilayout
            .iter()
            .map(|c| self.ir.column(*c).ty.clone())
            .collect();
        let mut out_layout = llayout.clone();
        let mut out_types = lrows.types.clone();
        match kind {
            ApplyKind::Inner | ApplyKind::Left => {
                out_layout.extend(ilayout.iter().copied());
                out_types.extend(itypes.iter().cloned());
            }
            ApplyKind::Scalar => {
                let c =
                    out.ok_or_else(|| ExecError::internal("a scalar Apply without a column"))?;
                out_layout.push(c);
                out_types.push(self.ir.column(c).ty.clone());
            }
            _ => {}
        }
        let stop = match kind {
            ApplyKind::Semi | ApplyKind::Anti => Some(1),
            ApplyKind::Scalar => Some(2),
            _ => None,
        };
        let mut spool = RowSpool::new(out_types, &cx.shared, "apply");
        for b in lrows.batches()? {
            for r in b.live() {
                cx.shared.cancel.check()?;
                let lv: Vec<Option<Value>> = (0..b.columns.len())
                    .map(|c| b.value(c, r))
                    .collect::<Result<_>>()?;
                let pv: Vec<Option<Value>> = ppos.iter().map(|i| lv[*i].clone()).collect();
                let irows = self
                    .run_inner(inputs[1], params, &ptypes, pv, cx, stop)
                    .await?;
                let ivals = irows.values()?;
                match kind {
                    ApplyKind::Inner | ApplyKind::Left => {
                        if ivals.is_empty() && kind == ApplyKind::Left {
                            let mut row = lv.clone();
                            row.extend(std::iter::repeat_n(None, itypes.len()));
                            spool.push_values(&row)?;
                        }
                        for iv in ivals {
                            let mut row = lv.clone();
                            row.extend(iv);
                            spool.push_values(&row)?;
                        }
                    }
                    ApplyKind::Semi if !ivals.is_empty() => spool.push_values(&lv)?,
                    ApplyKind::Anti if ivals.is_empty() => spool.push_values(&lv)?,
                    ApplyKind::Scalar => {
                        if ivals.len() > 1 {
                            return Err(ExecError::scalar_many_rows(
                                "a scalar subquery returned more than one row",
                            )
                            .at(At::Node(n)));
                        }
                        let v = ivals
                            .into_iter()
                            .next()
                            .and_then(|mut r| if r.is_empty() { None } else { r.swap_remove(0) });
                        let mut row = lv.clone();
                        row.push(v);
                        spool.push_values(&row)?;
                    }
                    _ => {}
                }
            }
        }
        let mut f = Flow::rows(Arc::new(spool.into_rows()?), out_layout, ordered);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    /// A mark Apply (DB 42 decision 4): each left row gains a BOOLEAN that is the ISO three-valued OR of the
    /// condition over the inner rows: TRUE when some inner row makes it TRUE, else NULL when some makes it NULL,
    /// else FALSE (no inner rows give FALSE). This is what `IN`, `= ANY`, `NOT IN` and `EXISTS` in an expression
    /// need. An inner side with no parameters runs once.
    async fn mark_apply(
        &self,
        n: NodeId,
        params: &[ColId],
        out: Option<ColId>,
        inputs: &[PlanId],
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let Op::Apply { on: Some(on), .. } = &self.ir.node(n).op else {
            return Err(ExecError::internal("a mark Apply without a condition"));
        };
        let mark = out.ok_or_else(|| ExecError::internal("a mark Apply without a column"))?;
        let left = self.node(inputs[0], cx).await?;
        let (lrows, llayout, ordered) = self.materialize(left, cx, "mark apply outer").await?;
        let mut ppos = Vec::with_capacity(params.len());
        let mut ptypes = Vec::with_capacity(params.len());
        for p in params {
            let i = llayout
                .iter()
                .position(|c| c == p)
                .ok_or_else(|| ExecError::internal("an Apply parameter isn't in its left input"))?;
            ppos.push(i);
            ptypes.push(lrows.types[i].clone());
        }
        let ilayout = self.outputs(self.ir_node(inputs[1])).to_vec();
        let mut combined = llayout.clone();
        combined.extend(ilayout.iter().copied());
        let cond = self.compile(*on, &combined)?;
        let mut out_layout = llayout.clone();
        out_layout.push(mark);
        let mut out_types = lrows.types.clone();
        out_types.push(Type::Boolean);
        let fixed = if params.is_empty() {
            Some(
                self.run_inner(inputs[1], &[], &[], Vec::new(), cx, None)
                    .await?
                    .values()?,
            )
        } else {
            None
        };
        let env = Arc::clone(&cx.shared.env);
        let mut spool = RowSpool::new(out_types, &cx.shared, "mark apply");
        for b in lrows.batches()? {
            for r in b.live() {
                cx.shared.cancel.check()?;
                let lv: Vec<Option<Value>> = (0..b.columns.len())
                    .map(|c| b.value(c, r))
                    .collect::<Result<_>>()?;
                let owned;
                let inner: &[Vec<Option<Value>>] = match &fixed {
                    Some(rows) => rows,
                    None => {
                        let pv: Vec<Option<Value>> = ppos.iter().map(|i| lv[*i].clone()).collect();
                        owned = self
                            .run_inner(inputs[1], params, &ptypes, pv, cx, None)
                            .await?
                            .values()?;
                        &owned
                    }
                };
                let mut result = Some(false);
                let mut row = lv.clone();
                for iv in inner {
                    row.truncate(lv.len());
                    row.extend(iv.iter().cloned());
                    match cond.test(&row, &env)? {
                        Some(true) => {
                            result = Some(true);
                            break;
                        }
                        None => result = None,
                        Some(false) => {}
                    }
                }
                let mut o = lv;
                o.push(result.map(Value::Boolean));
                spool.push_values(&o)?;
            }
        }
        let mut f = Flow::rows(Arc::new(spool.into_rows()?), out_layout, ordered);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    /// `flow` with its rows in an order that starts with `want`: as it is when it is known to be (decision 17), or
    /// sorted.
    async fn ordered_by(&self, flow: Flow, want: &[OrdCol], cx: &Cx<'_>) -> Result<Flow> {
        if flow.sorted_on(want) {
            return Ok(flow);
        }
        let mut keys = Vec::with_capacity(want.len());
        for o in want {
            let p = flow
                .pos(o.col)
                .ok_or_else(|| ExecError::internal("an order column isn't in its input"))?;
            keys.push((
                p,
                SortCol {
                    ty: flow.types[p].clone(),
                    desc: o.desc,
                    nulls_first: o.nulls_first,
                    coll: column_collation(self.ir, o.col)?,
                },
            ));
        }
        let layout = flow.layout.clone();
        let types = flow.types.clone();
        let rows = sort(SortSpec { keys, types }, flow, &cx.shared, cx.workers).await?;
        let mut f = Flow::rows(Arc::new(rows), layout, true);
        f.sorted = want.to_vec();
        Ok(f)
    }

    /// A `MergeJoin` (decisions 1 and 17): both inputs ordered on the key pairs, as the planner found them; an
    /// input that turns out not to be (an index read that fell back to a scan) is sorted first.
    async fn merge_join(
        &self,
        n: NodeId,
        keys: &[(ColId, ColId)],
        dirs: &[(bool, bool)],
        left: Flow,
        right: Flow,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let ir = self.ir;
        let Op::Join { kind, on } = &ir.node(n).op else {
            return Err(ExecError::internal("a merge join over another operator"));
        };
        let kind = *kind;
        let want = |side: usize| -> Order {
            keys.iter()
                .zip(dirs)
                .map(|(k, (desc, nulls_first))| OrdCol {
                    col: if side == 0 { k.0 } else { k.1 },
                    desc: *desc,
                    nulls_first: *nulls_first,
                })
                .collect()
        };
        let left = self.ordered_by(left, &want(0), cx).await?;
        let right = self.ordered_by(right, &want(1), cx).await?;
        let left_sorted = left.sorted.clone();
        let (lrows, llayout, _) = self.materialize(left, cx, "merge join left").await?;
        let (rrows, rlayout, _) = self.materialize(right, cx, "merge join right").await?;
        let pos = |layout: &[ColId], c: ColId| {
            layout
                .iter()
                .position(|x| *x == c)
                .ok_or_else(|| ExecError::internal("a merge join key isn't in its input"))
        };
        let (mut lk, mut rk, mut cols) = (Vec::new(), Vec::new(), Vec::new());
        for ((l, r), (desc, nulls_first)) in keys.iter().zip(dirs) {
            let lp = pos(&llayout, *l)?;
            lk.push(lp);
            rk.push(pos(&rlayout, *r)?);
            cols.push(SortCol {
                ty: lrows.types[lp].clone(),
                desc: *desc,
                nulls_first: *nulls_first,
                coll: column_collation(ir, *l)?,
            });
        }
        let mut combined = llayout.clone();
        combined.extend(rlayout.iter().copied());
        let mut conjs = Vec::new();
        if let Some(e) = on {
            conjuncts(ir, *e, &mut conjs);
        }
        let mut residual = Vec::new();
        for c in conjs {
            let is_key = match ir.expr(c) {
                Expr::Call {
                    func: Func::Eq,
                    args,
                    ..
                } => {
                    let vals: Vec<&Expr> = args
                        .iter()
                        .filter_map(Arg::expr)
                        .map(|e| ir.expr(e))
                        .collect();
                    matches!(vals.as_slice(), [Expr::Col(a), Expr::Col(b)]
                        if keys.iter().any(|k| *k == (*a, *b) || *k == (*b, *a)))
                }
                _ => false,
            };
            if !is_key {
                residual.push(self.compile(c, &combined)?);
            }
        }
        let spec = MergeSpec {
            kind,
            left_keys: lk,
            right_keys: rk,
            cols,
            residual,
            left_types: lrows.types.clone(),
            right_types: rrows.types.clone(),
        };
        let (rows, _) = merge_join(&spec, &lrows, &rrows, &cx.shared)?;
        let mut layout = llayout;
        if !matches!(kind, JoinKind::Semi | JoinKind::Anti) {
            layout.extend(rlayout);
        }
        // Inner, left, semi and anti joins emit in the left input's order.
        let keeps = matches!(
            kind,
            JoinKind::Inner | JoinKind::Left | JoinKind::Semi | JoinKind::Anti
        );
        let mut f = Flow::rows(Arc::new(rows), layout, keeps);
        if keeps {
            f.sorted = left_sorted;
            f.keep_sorted();
        }
        f.card = self.card(n);
        Ok(f)
    }

    /// A `SortedAggregate` (decisions 1 and 17): the input ordered on the grouping columns, in the order the
    /// planner found, or sorted on them first.
    async fn sorted_aggregate(
        &self,
        n: NodeId,
        group: &[ColId],
        aggs: &[crossdb_ir::op::AggCall],
        flow: Flow,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let g = group.len();
        let covered = flow.ordered
            && flow.sorted.len() >= g
            && flow.sorted[..g].iter().all(|o| group.contains(&o.col))
            && group
                .iter()
                .all(|c| flow.sorted[..g].iter().any(|o| o.col == *c));
        let want: Order = if covered {
            flow.sorted[..g].to_vec()
        } else {
            group
                .iter()
                .map(|c| OrdCol {
                    col: *c,
                    desc: false,
                    nulls_first: true,
                })
                .collect()
        };
        let flow = self.ordered_by(flow, &want, cx).await?;
        let rows = self
            .aggregate_with(group, aggs, flow, cx, false, true)
            .await?;
        let mut layout = group.to_vec();
        layout.extend(aggs.iter().map(|a| a.col));
        let mut f = Flow::rows(Arc::new(rows), layout, true);
        f.sorted = want;
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    async fn aggregate(
        &self,
        n: NodeId,
        group: &[ColId],
        aggs: &[crossdb_ir::op::AggCall],
        flow: Flow,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let rows = self.aggregate_by(group, aggs, flow, cx, false).await?;
        let mut layout = group.to_vec();
        layout.extend(aggs.iter().map(|a| a.col));
        let mut f = Flow::rows(Arc::new(rows), layout, false);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    /// Aggregates `flow` by `group`: rows of the group columns, then the aggregates. With no group columns there is
    /// one row even for no input when there are aggregates or `global` is set.
    async fn aggregate_by(
        &self,
        group: &[ColId],
        aggs: &[crossdb_ir::op::AggCall],
        flow: Flow,
        cx: &Cx<'_>,
        global: bool,
    ) -> Result<Rows> {
        self.aggregate_with(group, aggs, flow, cx, global, false)
            .await
    }

    /// As [`Exec::aggregate_by`], by hash or, with `sorted`, over a flow whose groups' rows are adjacent.
    async fn aggregate_with(
        &self,
        group: &[ColId],
        aggs: &[crossdb_ir::op::AggCall],
        flow: Flow,
        cx: &Cx<'_>,
        global: bool,
        sorted: bool,
    ) -> Result<Rows> {
        let ir = self.ir;
        let mut gpos = Vec::with_capacity(group.len());
        let mut gtypes = Vec::with_capacity(group.len());
        let mut colls = Vec::with_capacity(group.len());
        for c in group {
            let p = flow
                .pos(*c)
                .ok_or_else(|| ExecError::internal("a group column isn't in its input"))?;
            gpos.push(p);
            gtypes.push(flow.types[p].clone());
            colls.push(column_collation(ir, *c)?);
        }
        let mut defs = Vec::with_capacity(aggs.len());
        let mut inputs = Vec::with_capacity(aggs.len());
        for a in aggs {
            let mut args = Vec::new();
            let mut arg_tys = Vec::new();
            let mut words = Vec::new();
            let mut first: Option<ExprId> = None;
            for x in &a.args {
                match x {
                    Arg::Expr(e) => {
                        first.get_or_insert(*e);
                        args.push(self.compile(*e, &flow.layout)?);
                        arg_tys.push(ir.expr_type(*e));
                    }
                    Arg::Word(w) => words.push(w.clone()),
                    _ => {}
                }
            }
            let mut order = Vec::with_capacity(a.order.len());
            for k in &a.order {
                let p = flow.pos(k.col).ok_or_else(|| {
                    ExecError::internal("an aggregate's ORDER BY column isn't in its input")
                })?;
                order.push((p, self.sort_col(k, &flow, p)?));
            }
            let func = a.func.to_ascii_lowercase();
            let within_group = matches!(
                func.as_str(),
                "mode" | "percentile_cont" | "percentile_disc"
            );
            if within_group && let Some((p, _)) = order.first() {
                arg_tys.push(flow.types[*p].clone());
            }
            let coll = match first {
                Some(e) => collation_of(ir, &[e])?,
                None => None,
            };
            defs.push(AggDef {
                func,
                ty: ir.column(a.col).ty.clone(),
                arg_tys,
                words,
                distinct: a.distinct,
                ordered: !a.order.is_empty(),
                coll,
                col: Some(a.col),
            });
            let filter = match a.filter {
                Some(f) => Some(self.compile(f, &flow.layout)?),
                None => None,
            };
            inputs.push(Some(AggInput {
                args,
                filter,
                order,
                within_group,
            }));
        }
        let spec = AggSpec {
            group_types: gtypes,
            colls,
            defs,
            global: group.is_empty() && (global || !aggs.is_empty()),
        };
        if sorted {
            let source = AggSource {
                flow,
                group: gpos,
                aggs: inputs,
            };
            return Ok(sorted_aggregate(spec, source, &cx.shared, cx.workers)
                .await?
                .0);
        }
        hash_aggregate(
            spec,
            vec![AggSource {
                flow,
                group: gpos,
                aggs: inputs,
            }],
            &cx.shared,
            cx.workers,
        )
        .await
    }

    /// `GROUPING SETS`, `ROLLUP` and `CUBE` (DB 42 decisions 4 and 14): one aggregation per grouping set, in the
    /// listed order (a set listed twice gives its groups twice, as ISO says). A group column the set leaves out is
    /// NULL in that set's rows. The grouping column, when the IR has one, is an `INT64` bitmask over `group`: bit
    /// `len - 1 - i` is 1 when the set leaves out group column `i`, so `GROUPING(c, …)` is read from it with ISO's
    /// bit order. An empty set aggregates every row into one, even when there are none.
    #[allow(clippy::too_many_arguments)]
    async fn grouping_sets(
        &self,
        n: NodeId,
        group: &[ColId],
        sets: &[Vec<ColId>],
        grouping: Option<ColId>,
        aggs: &[crossdb_ir::op::AggCall],
        flow: Flow,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let (input, layout, _) = self.materialize(flow, cx, "grouping sets input").await?;
        let mut out_layout = group.to_vec();
        out_layout.extend(grouping.iter().copied());
        out_layout.extend(aggs.iter().map(|a| a.col));
        let mut out_types: Vec<Type> = group
            .iter()
            .map(|c| self.ir.column(*c).ty.clone())
            .collect();
        if grouping.is_some() {
            out_types.push(Type::Int64);
        }
        out_types.extend(aggs.iter().map(|a| self.ir.column(a.col).ty.clone()));
        let mut out = RowSpool::new(out_types, &cx.shared, "grouping sets");
        for set in sets {
            let mut f = Flow::rows(Arc::clone(&input), layout.clone(), false);
            f = self.with_outer(f, cx);
            let agg = self.aggregate_by(set, aggs, f, cx, set.is_empty()).await?;
            let mut mask = 0i64;
            for (i, c) in group.iter().enumerate() {
                if !set.contains(c) {
                    mask |= 1i64 << (group.len() - 1 - i);
                }
            }
            for row in agg.values()? {
                cx.shared.cancel.check()?;
                let mut o = Vec::with_capacity(out_layout.len());
                for c in group {
                    o.push(match set.iter().position(|x| x == c) {
                        Some(p) => row[p].clone(),
                        None => None,
                    });
                }
                if grouping.is_some() {
                    o.push(Some(Value::Int64(mask)));
                }
                o.extend(row[set.len()..].iter().cloned());
                out.push_values(&o)?;
            }
        }
        let mut f = Flow::rows(Arc::new(out.into_rows()?), out_layout, false);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    /// `DISTINCT ON (cols)` (DB 42 decision 15): the first row of each group of equal `cols` values, in the input's
    /// order (a sort below makes "first" well defined; with none, any row of the group). NULLs are equal here, as in
    /// `DISTINCT`.
    async fn distinct_on(&self, n: NodeId, on: &[ColId], flow: Flow, cx: &Cx<'_>) -> Result<Flow> {
        let mut pos = Vec::with_capacity(on.len());
        let mut colls = Vec::with_capacity(on.len());
        for c in on {
            pos.push(
                flow.pos(*c).ok_or_else(|| {
                    ExecError::internal("a DISTINCT ON column isn't in its input")
                })?,
            );
            colls.push(column_collation(self.ir, *c)?);
        }
        let (rows, layout, ordered) = self.materialize(flow, cx, "distinct on").await?;
        let mut seen = std::collections::HashSet::new();
        let mut out = RowSpool::new(rows.types.clone(), &cx.shared, "distinct on");
        for b in rows.batches()? {
            for r in b.live() {
                cx.shared.cancel.check()?;
                let key: Vec<Option<Value>> =
                    pos.iter().map(|p| b.value(*p, r)).collect::<Result<_>>()?;
                let k = crate::keys::eq_key(&key, &colls, true)?.unwrap_or_default();
                if seen.insert(k) {
                    out.push_row_from(&b, r)?;
                }
            }
        }
        let mut f = Flow::rows(Arc::new(out.into_rows()?), layout, ordered);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    /// The Window operator: one pass per run of functions that share a partitioning and an order.
    async fn window(
        &self,
        n: NodeId,
        funcs: &[crossdb_ir::op::WinCall],
        mut flow: Flow,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let ir = self.ir;
        let mut at = 0;
        while at < funcs.len() {
            let first = &funcs[at];
            let mut end = at + 1;
            while end < funcs.len()
                && funcs[end].partition == first.partition
                && funcs[end].order == first.order
            {
                end += 1;
            }
            let mut partition = Vec::with_capacity(first.partition.len());
            for c in &first.partition {
                let p = flow
                    .pos(*c)
                    .ok_or_else(|| ExecError::internal("a partition column isn't in its input"))?;
                partition.push((
                    p,
                    SortCol {
                        ty: flow.types[p].clone(),
                        desc: false,
                        nulls_first: false,
                        coll: column_collation(ir, *c)?,
                    },
                ));
            }
            let mut order = Vec::with_capacity(first.order.len());
            for k in &first.order {
                let p = flow.pos(k.col).ok_or_else(|| {
                    ExecError::internal("a window ORDER BY key isn't in its input")
                })?;
                order.push((p, self.sort_col(k, &flow, p)?));
            }
            let mut wfuncs = Vec::with_capacity(end - at);
            for w in &funcs[at..end] {
                let func = w.func.to_ascii_lowercase();
                let mut args = Vec::with_capacity(w.args.len());
                for a in &w.args {
                    args.push(self.compile(*a, &flow.layout)?);
                }
                let ty = ir.column(w.col).ty.clone();
                let agg = if crate::window::is_window_function(&func) {
                    None
                } else {
                    Some(AggDef {
                        func: func.clone(),
                        ty: ty.clone(),
                        arg_tys: w.args.iter().map(|a| ir.expr_type(*a)).collect(),
                        words: Vec::new(),
                        distinct: false,
                        ordered: false,
                        coll: match w.args.first() {
                            Some(e) => collation_of(ir, &[*e])?,
                            None => None,
                        },
                        col: Some(w.col),
                    })
                };
                let frame = match &w.frame {
                    None => WinFrame::default_frame(),
                    Some(f) => WinFrame {
                        units: f.units,
                        start: self.frame_bound(&f.start, f.units, cx)?,
                        end: self.frame_bound(&f.end, f.units, cx)?,
                        exclude: f.exclude,
                    },
                };
                wfuncs.push(WinFunc {
                    func,
                    args,
                    ty,
                    frame,
                    agg,
                });
            }
            let mut layout = flow.layout.clone();
            layout.extend(funcs[at..end].iter().map(|w| w.col));
            let spec = WindowSpec {
                partition,
                order,
                funcs: wfuncs,
                types: flow.types.clone(),
            };
            let rows = window(spec, flow, &cx.shared, cx.workers).await?;
            flow = Flow::rows(Arc::new(rows), layout, false);
            at = end;
        }
        flow.card = self.card(n);
        Ok(flow)
    }

    /// `MATCH_RECOGNIZE` (decisions 58 to 60).
    async fn match_recognize(&self, n: NodeId, flow: Flow, cx: &Cx<'_>) -> Result<Flow> {
        let ir = self.ir;
        let Op::MatchRecognize {
            partition,
            order,
            measures,
            rows,
            skip,
            mode,
            pattern,
            subsets,
            define,
        } = &ir.node(n).op
        else {
            return Err(ExecError::internal(
                "a MATCH_RECOGNIZE over another operator",
            ));
        };
        if mode.is_some() {
            return Err(not_supported("INITIAL and SEEK in MATCH_RECOGNIZE"));
        }
        let mut pcols = Vec::with_capacity(partition.len());
        for c in partition {
            let p = flow
                .pos(*c)
                .ok_or_else(|| ExecError::internal("a partition column isn't in its input"))?;
            pcols.push((
                p,
                SortCol {
                    ty: flow.types[p].clone(),
                    desc: false,
                    nulls_first: false,
                    coll: column_collation(ir, *c)?,
                },
            ));
        }
        let mut ocols = Vec::with_capacity(order.len());
        for k in order {
            let p = flow.pos(k.col).ok_or_else(|| {
                ExecError::internal("a MATCH_RECOGNIZE ORDER BY key isn't in its input")
            })?;
            ocols.push((p, self.sort_col(k, &flow, p)?));
        }
        let mut layout = if rows.all() {
            flow.layout.clone()
        } else {
            partition.clone()
        };
        layout.extend(measures.iter().map(|(c, _)| *c));
        let spec = MatchSpec::new(MatchParts {
            ir,
            layout: &flow.layout,
            types: flow.types.clone(),
            partition: pcols,
            order: ocols,
            measures: measures
                .iter()
                .map(|(c, e)| (ir.column(*c).ty.clone(), *e))
                .collect(),
            rows: *rows,
            skip,
            pattern,
            subsets,
            define,
        })?;
        let rows = match_recognize(spec, flow, &cx.shared, cx.workers).await?;
        let mut f = Flow::rows(Arc::new(rows), layout, false);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }

    /// A frame bound with its offset evaluated (decisions 56 and 57).
    fn frame_bound(
        &self,
        b: &crossdb_ir::op::FrameBound,
        units: FrameUnits,
        cx: &Cx<'_>,
    ) -> Result<Bound> {
        use crossdb_ir::op::FrameBound as F;
        let offset = |e: ExprId| -> Result<Offset> {
            let Some(v) = self.constant(e, cx)? else {
                return Err(ExecError::null_frame_offset(
                    "a window frame's offset must not be NULL",
                ));
            };
            let negative = match &v {
                Value::IntervalYm(i) => i.0 < 0,
                Value::IntervalDs(i) => i.0 < 0,
                v => crate::eval::num::cmp(v, &Value::Int64(0)) == Some(std::cmp::Ordering::Less),
            };
            if negative {
                return Err(ExecError::negative_frame_offset(
                    "a window frame's offset must not be negative",
                ));
            }
            Ok(match units {
                FrameUnits::Range => Offset::Range(v),
                _ => {
                    Offset::Count(crate::eval::num::to_i64(&v).ok_or_else(|| {
                        ExecError::out_of_range("the frame offset is out of range")
                    })? as u64)
                }
            })
        };
        Ok(match b {
            F::UnboundedPreceding => Bound::UnboundedPreceding,
            F::Preceding(e) => Bound::Preceding(offset(*e)?),
            F::CurrentRow => Bound::CurrentRow,
            F::Following(e) => Bound::Following(offset(*e)?),
            F::UnboundedFollowing => Bound::UnboundedFollowing,
        })
    }

    fn sort_col(&self, k: &SortKey, flow: &Flow, p: usize) -> Result<SortCol> {
        Ok(SortCol {
            ty: flow.types[p].clone(),
            desc: k.desc,
            nulls_first: k.nulls_first,
            coll: column_collation(self.ir, k.col)?,
        })
    }

    fn sort_spec(&self, keys: &[SortKey], flow: &Flow) -> Result<SortSpec> {
        let mut ks = Vec::with_capacity(keys.len());
        for k in keys {
            let p = flow
                .pos(k.col)
                .ok_or_else(|| ExecError::internal("a sort key isn't in its input"))?;
            ks.push((p, self.sort_col(k, flow, p)?));
        }
        Ok(SortSpec {
            keys: ks,
            types: flow.types.clone(),
        })
    }

    /// A `LIMIT` or `OFFSET` value.
    fn limit_value(&self, e: Option<ExprId>, cx: &Cx<'_>, what: &str) -> Result<Option<u64>> {
        let Some(e) = e else {
            return Ok(None);
        };
        match self.constant(e, cx)? {
            None => Ok(None),
            Some(v) => {
                let i = crate::eval::num::to_i64(&v)
                    .ok_or_else(|| ExecError::out_of_range(format!("{what} is out of range")))?;
                if i < 0 {
                    return Err(ExecError::invalid_limit(format!(
                        "{what} must not be negative"
                    )));
                }
                Ok(Some(i as u64))
            }
        }
    }

    async fn limit(
        &self,
        n: NodeId,
        count: Option<ExprId>,
        offset: Option<ExprId>,
        ties: bool,
        input: PlanId,
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let count_v = self.limit_value(count, cx, "LIMIT")?;
        let offset_v = self.limit_value(offset, cx, "OFFSET")?.unwrap_or(0);
        // Top-N: LIMIT over projections over a sort.
        let mut projects = Vec::new();
        let mut at = input;
        let sort_node = loop {
            match &self.plan.node(at).op {
                PlanOp::Logical(x) => match &self.ir.node(*x).op {
                    Op::Project { .. } => {
                        projects.push(*x);
                        at = self.plan.node(at).inputs[0];
                    }
                    Op::Sort { keys } => break Some((at, keys.clone())),
                    _ => break None,
                },
                _ => break None,
            }
        };
        if let (Some(c), Some((sid, keys))) = (count_v, &sort_node)
            && (ties || offset_v.saturating_add(c) <= TOP_N_MAX)
        {
            let flow = self.node(self.plan.node(*sid).inputs[0], cx).await?;
            let spec = self.sort_spec(keys, &flow)?;
            let layout = flow.layout.clone();
            let top = TopN {
                offset: offset_v,
                count: c,
                ties,
            };
            let rows = top_n(spec, top, flow, &cx.shared, cx.workers).await?;
            let mut f = self.with_outer(Flow::rows(Arc::new(rows), layout, true), cx);
            for p in projects.iter().rev() {
                f = self.project(*p, f, cx)?;
            }
            f.card = self.card(n);
            return Ok(f);
        }
        // WITH TIES with no ORDER BY (DB 42 decision 4): ISO makes every row a peer of every other, so once one row
        // is taken all the rest tie with it. A count of 0 takes none.
        let count_v = if ties && count_v != Some(0) {
            None
        } else {
            count_v
        };
        let flow = self.node(input, cx).await?;
        let layout = flow.layout.clone();
        let ordered = flow.ordered;
        let stop = count_v.map(|c| c.saturating_add(offset_v));
        let rows = collect(flow, &cx.shared, cx.workers, "limit", stop).await?;
        let mut out = RowSpool::new(rows.types.clone(), &cx.shared, "limit");
        let mut skipped = 0u64;
        let mut taken = 0u64;
        'all: for b in rows.batches()? {
            for r in b.live() {
                if skipped < offset_v {
                    skipped += 1;
                    continue;
                }
                if count_v.is_some_and(|c| taken >= c) {
                    break 'all;
                }
                out.push_row_from(&b, r)?;
                taken += 1;
            }
        }
        let mut f = Flow::rows(Arc::new(out.into_rows()?), layout, ordered);
        f.card = self.card(n);
        Ok(f)
    }

    async fn set_op(
        &self,
        n: NodeId,
        kind: SetKind,
        all: bool,
        map: &[crossdb_ir::op::SetMap],
        inputs: &[PlanId],
        cx: &Cx<'_>,
    ) -> Result<Flow> {
        let targets: Vec<ColId> = map.iter().map(|m| m.target).collect();
        let ttypes: Vec<Type> = targets
            .iter()
            .map(|c| self.ir.column(*c).ty.clone())
            .collect();
        let mut flows = Vec::with_capacity(inputs.len());
        for (i, id) in inputs.iter().enumerate() {
            let f = self.node(*id, cx).await?;
            let srcs: Vec<ColId> = map.iter().map(|m| m.sources[i]).collect();
            let mut f = self.select(f, &srcs)?;
            let casts: Vec<(usize, Type)> = f
                .types
                .iter()
                .zip(&ttypes)
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .map(|(i, (_, b))| (i, b.clone()))
                .collect();
            if !casts.is_empty() {
                f.steps.push(Step::Cast(casts));
                f.types = ttypes.clone();
            }
            f.layout = targets.clone();
            flows.push(f);
        }
        if kind == SetKind::Union && all {
            let mut all_rows = Vec::new();
            for f in flows {
                all_rows.push(collect(f, &cx.shared, cx.workers, "union all", None).await?);
            }
            let mut f = Flow::rows(Arc::new(Rows::concat(ttypes, all_rows)), targets, false);
            f.card = self.card(n);
            return Ok(self.with_outer(f, cx));
        }
        // Count each input's rows per distinct row.
        let k = flows.len();
        let count_def = AggDef {
            func: "count".into(),
            ty: Type::Int64,
            arg_tys: Vec::new(),
            words: Vec::new(),
            distinct: false,
            ordered: false,
            coll: None,
            col: None,
        };
        let mut colls = Vec::with_capacity(targets.len());
        for c in &targets {
            colls.push(column_collation(self.ir, *c)?);
        }
        let spec = AggSpec {
            group_types: ttypes.clone(),
            colls,
            defs: vec![count_def; k],
            global: false,
        };
        let w = targets.len();
        let sources = flows
            .into_iter()
            .enumerate()
            .map(|(i, flow)| AggSource {
                flow,
                group: (0..w).collect(),
                aggs: (0..k)
                    .map(|j| {
                        (j == i).then(|| AggInput {
                            args: Vec::new(),
                            filter: None,
                            order: Vec::new(),
                            within_group: false,
                        })
                    })
                    .collect(),
            })
            .collect();
        let counted = hash_aggregate(spec, sources, &cx.shared, cx.workers).await?;
        let mut out = RowSpool::new(ttypes, &cx.shared, "set operation");
        for row in counted.values()? {
            let counts: Vec<i64> = row[w..]
                .iter()
                .map(|v| match v {
                    Some(Value::Int64(x)) => *x,
                    _ => 0,
                })
                .collect();
            let copies: i64 = match (kind, all) {
                (SetKind::Union, _) => 1,
                (SetKind::Intersect, false) => i64::from(counts.iter().all(|c| *c > 0)),
                (SetKind::Intersect, true) => counts.iter().copied().min().unwrap_or(0),
                (SetKind::Except, false) => {
                    i64::from(counts[0] > 0 && counts[1..].iter().all(|c| *c == 0))
                }
                (SetKind::Except, true) => counts[0] - counts[1..].iter().sum::<i64>(),
            };
            for _ in 0..copies.max(0) {
                cx.shared.cancel.check()?;
                out.push_values(&row[..w])?;
            }
        }
        let mut f = Flow::rows(Arc::new(out.into_rows()?), targets, false);
        f.card = self.card(n);
        Ok(self.with_outer(f, cx))
    }
}

/// The elements of a document array, each a `DOCUMENT` (decision 25co: any other document is `CQ-DOC-0004`).
fn document_elements(d: crossdb_types::document::Document) -> Result<Vec<Option<Value>>> {
    match d {
        crossdb_types::document::Document::Array(xs) => {
            Ok(xs.into_iter().map(|x| Some(Value::Document(x))).collect())
        }
        _ => Err(ExecError::doc_not_scalar(
            "UNNEST needs a document array, and this document isn't one",
        )),
    }
}

/// A change's input rows, with the columns each leaves to their default (JAM-1057 decision 25da).
struct Direct {
    rows: Vec<Row>,
    /// Per row, per column of `layout`: `true` where the row's `Values` cell is `default`. Empty when the input
    /// isn't a `Values` node.
    defaults: Vec<Vec<bool>>,
    layout: Vec<ColId>,
    types: Vec<Type>,
    /// The `Values` node the rows are, row for row (decision 25dc).
    values: Option<NodeId>,
    /// Per column of `layout`, the `Values` column it passes.
    origin: Vec<Option<usize>>,
}

impl Direct {
    fn of((rows, layout, types): (Vec<Row>, Vec<ColId>, Vec<Type>)) -> Direct {
        Direct {
            rows,
            defaults: Vec::new(),
            origin: vec![None; layout.len()],
            layout,
            types,
            values: None,
        }
    }

    /// An error about row `r`, or about its value for input column `i` when the error is about one value.
    fn locate(&self, e: ExecError, r: usize, i: Option<usize>) -> ExecError {
        let Some(node) = self.values else { return e };
        match i.and_then(|i| self.origin[i]) {
            Some(col) => e.at(At::Cell { node, row: r, col }),
            None => e.at(At::Row { node, row: r }),
        }
    }

    /// A row store's error about the `k`-th row written (inserts only), as the row it came from.
    fn written(&self, e: ExecError) -> ExecError {
        match e.at {
            Some(At::Changed(k)) => {
                let e = ExecError { at: None, ..e };
                self.locate(e, k, None)
            }
            _ => e,
        }
    }
}

/// A value a change gives a column: `default`, or an expression with the position of the input column it passes.
enum SetValue {
    Default,
    Expr(Box<Program>, Option<usize>),
}
