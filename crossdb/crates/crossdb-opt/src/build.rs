//! The access-path planner (DB 46 decisions 1, 13, 15 and 32; wiki CrossDB-CrossQL-Reference, "Access paths"):
//! walks a statement's IR from its roots and builds the [`Plan`] tree.
//!
//! On the way down it carries a [`Ctx`]: the conjuncts that may restrict the reads below (from `Filter` nodes and
//! join conditions, through the nodes that let them pass), and the columns whose values are known before a read
//! (an `Apply`'s outer columns, the outer input of an index nested-loop join, a `Match`'s input).
//!
//! On the way back up it records the [`Order`] each plan node delivers its rows in (DB 42 decision 17), and turns a
//! `Join` into a `MergeJoin` and an `Aggregate` into a `SortedAggregate` when their inputs are ordered on their keys
//! (wiki CrossDB-CrossQL-Reference, "Access paths", "Order", "Merge joins" and "Sorted aggregation").

use std::fmt;
use std::sync::Arc;

use crossdb_catalog::{Catalog, ElementTable, Ident, Name, PropertyGraph, Table};
use crossdb_ir::expr::Arg;
use crossdb_ir::graph::{EdgeDir, Element, LabelExpr, PathTerm};
use crossdb_ir::op::{Direction, Hop, JoinKind, QName, RepeatUnit};
use crossdb_ir::{ColId, ColSet, Expr, ExprId, Func, Ir, NodeId, Op};

use crate::access::{Chosen, Usable, choose, conjuncts, plain_candidates};
use crate::plan::{Access, Method, Plan, PlanGraph, PlanId, PlanNode, PlanOp, ScanCheck};

/// One column of an [`Order`]: the column, compared under its collation, in a direction with a NULL placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrdCol {
    pub col: ColId,
    pub desc: bool,
    pub nulls_first: bool,
}

/// The order a plan node delivers its rows in: by its first column, then its second, and so on. Empty: no order.
pub type Order = Vec<OrdCol>;

/// The order an index's key gives: ascending, NULLs first (`row-key/1`, wiki CrossDB-Storage-Format).
fn key_col(col: ColId) -> OrdCol {
    OrdCol {
        col,
        desc: false,
        nulls_first: true,
    }
}

/// Whether `order` starts with every column of `group`, in any order of them.
fn covers(group: &[ColId], order: &[OrdCol]) -> bool {
    order.len() >= group.len()
        && order[..group.len()].iter().all(|o| group.contains(&o.col))
        && group
            .iter()
            .all(|g| order[..group.len()].iter().any(|o| o.col == *g))
}

/// Key pairs lined up with both inputs' orders: (left column, right column) pairs, and each pair's (descending,
/// NULLs first).
type LinedUp = (Vec<(ColId, ColId)>, Vec<(bool, bool)>);

/// A `Scan`'s table, and its columns as (IR column, table position).
type ScanColumns = (Arc<Table>, Vec<(ColId, usize)>);

/// Lines the equality `pairs` up with the start of both orders: the pairs in the order both inputs are sorted by,
/// with each pair's direction and NULL placement, if they line up.
fn line_up(pairs: &[(ColId, ColId)], left: &[OrdCol], right: &[OrdCol]) -> Option<LinedUp> {
    let k = pairs.len();
    if k == 0 || left.len() < k || right.len() < k {
        return None;
    }
    let mut used = vec![false; k];
    let mut keys = Vec::with_capacity(k);
    let mut dirs = Vec::with_capacity(k);
    for i in 0..k {
        let (l, r) = (left[i], right[i]);
        if (l.desc, l.nulls_first) != (r.desc, r.nulls_first) {
            return None;
        }
        let j = (0..k).find(|&j| !used[j] && pairs[j] == (l.col, r.col))?;
        used[j] = true;
        keys.push(pairs[j]);
        dirs.push((l.desc, l.nulls_first));
    }
    Some((keys, dirs))
}

/// The most nodes a plan may have (decision 32): more is `CQ-PLAN-0002`.
pub const MAX_PLAN_NODES: usize = 1_000_000;

/// Why a statement can't be planned or run (the `plan` stage of the error catalogue).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanError {
    /// `CQ-PLAN-0001`, `CQ-PLAN-0002`, or `XX000` for an internal error.
    pub code: &'static str,
    pub sqlstate: &'static str,
    pub message: String,
    /// For `CQ-PLAN-0001`: the table refused.
    pub table: Option<String>,
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.code, self.sqlstate, self.message)
    }
}

impl std::error::Error for PlanError {}

fn internal(m: impl Into<String>) -> PlanError {
    PlanError {
        code: "XX000",
        sqlstate: "XX000",
        message: m.into(),
        table: None,
    }
}

/// Plans `ir` against `catalog`. The plan holds every access, whatever the scan policy; [`Plan::refusal`] says
/// what `SCAN POLICY FORBID` refuses.
pub fn plan(ir: &Ir, catalog: &dyn Catalog) -> Result<Plan, PlanError> {
    plan_limited(ir, catalog, MAX_PLAN_NODES)
}

fn plan_limited(ir: &Ir, catalog: &dyn Catalog, limit: usize) -> Result<Plan, PlanError> {
    let mut b = Builder {
        ir,
        cat: catalog,
        plan: Plan::default(),
        orders: Vec::new(),
        limit,
        scan_path: (0, false),
    };
    let roots = ir
        .returns()
        .ok_or_else(|| internal("the IR has no return list"))?
        .to_vec();
    for r in roots {
        let id = b.walk(r, Ctx::default())?;
        b.plan.roots.push(id);
    }
    // A graph write's new element, `element('graph', 'table', k1, …)`, names its graph even when no graph step
    // reads it (`ADD NODE`): the plan keeps that graph too, so the executor can build the element's value.
    let named: Vec<QName> = ir
        .exprs()
        .filter_map(|e| match e {
            Expr::Call {
                func: Func::Element,
                args,
                ..
            } => match args.first() {
                Some(Arg::Name(g)) => QName::parse(g),
                _ => None,
            },
            _ => None,
        })
        .collect();
    for g in named {
        b.keep_graph(&g)?;
    }
    b.plan.orders = b.orders;
    Ok(b.plan)
}

impl Plan {
    /// The `CQ-PLAN-0001` error for the first access in pre-order that `SCAN POLICY FORBID` refuses, if any.
    pub fn refusal(&self) -> Option<PlanError> {
        let a = self
            .accesses()
            .into_iter()
            .find(|a| a.check == ScanCheck::Refused)?;
        let table = a.table.join(".");
        let need = if a.equality_names.is_empty() {
            "the query restricts no column of it with an equality or a range, so no index can serve it: \
             restrict an indexed column, or declare an exempt PATH ... ALLOW SCAN"
                .to_owned()
        } else {
            format!(
                "no index or key leads with ({}): create one, or declare an exempt PATH ... ALLOW SCAN",
                a.equality_names.join(", ")
            )
        };
        Some(PlanError {
            code: "CQ-PLAN-0001",
            sqlstate: "42Z01",
            message: format!("SCAN POLICY FORBID refuses a full scan of {table}: {need}"),
            table: Some(table),
        })
    }
}

/// What reaches a node from above.
#[derive(Clone, Default)]
struct Ctx {
    /// Conjuncts that may restrict the reads below.
    conjs: Vec<ExprId>,
    /// Columns whose values are known before a read below.
    known: ColSet,
    /// The columns of the other input of the join being planned as an index nested-loop join.
    lookup: ColSet,
    /// The order a merge join or sorted aggregation above wants: a full scan below may become an index scan to
    /// deliver it. It passes `Filter` and `Project` nodes only.
    want: Option<Order>,
}

impl Ctx {
    /// The context for the input `n`: only the conjuncts whose columns `n` outputs or are known reach it, so a
    /// conjunct never passes a node that renames or computes its columns.
    fn into(mut self, ir: &Ir, n: NodeId) -> Ctx {
        let visible = outputs(ir, n).union(&self.known);
        self.conjs.retain(|c| ir.expr_cols(*c).is_subset(&visible));
        self
    }

    /// The context of an input no conjunct reaches.
    fn barrier(&self) -> Ctx {
        Ctx {
            conjs: Vec::new(),
            known: self.known.clone(),
            lookup: ColSet::new(),
            want: None,
        }
    }
}

struct Builder<'a> {
    ir: &'a Ir,
    cat: &'a dyn Catalog,
    plan: Plan,
    /// The order each plan node delivers, by [`PlanId`].
    orders: Vec<Order>,
    /// [`MAX_PLAN_NODES`], or less in a test.
    limit: usize,
    /// The path pattern a `Match`'s element scans are pushed for, and whether it is read reversed.
    scan_path: (usize, bool),
}

fn catalog_name(q: &QName) -> Name {
    Name::new(q.0.iter().map(|p| Ident::quoted(p.clone())).collect())
}

/// The inputs of a chain of inner and cross joins under `n`, in written order, and their `ON` conjuncts.
fn flatten_joins(ir: &Ir, n: NodeId, leaves: &mut Vec<NodeId>, conjs: &mut Vec<ExprId>) {
    let node = ir.node(n);
    match &node.op {
        Op::Join {
            kind: JoinKind::Inner | JoinKind::Cross,
            on,
        } => {
            if let Some(e) = on {
                conjuncts(ir, *e, conjs);
            }
            flatten_joins(ir, node.inputs[0], leaves, conjs);
            flatten_joins(ir, node.inputs[1], leaves, conjs);
        }
        _ => leaves.push(n),
    }
}

/// Whether `c` is an equality with one side over `a` (and known values) and the other over `b`, each side reading
/// at least one column of its own input: a hash-join key between them.
fn equality_between(
    ir: &Ir,
    c: ExprId,
    a: &ColSet,
    b: &ColSet,
    a_own: &ColSet,
    b_own: &ColSet,
) -> bool {
    let Expr::Call {
        func: Func::Eq,
        args,
        ..
    } = ir.expr(c)
    else {
        return false;
    };
    let vals: Vec<ExprId> = args.iter().filter_map(Arg::expr).collect();
    let [x, y] = vals.as_slice() else {
        return false;
    };
    let (cx, cy) = (ir.expr_cols(*x), ir.expr_cols(*y));
    let side =
        |s: &ColSet, set: &ColSet, own: &ColSet| s.is_subset(set) && !s.intersect(own).is_empty();
    (side(&cx, a, a_own) && side(&cy, b, b_own)) || (side(&cy, a, a_own) && side(&cx, b, b_own))
}

fn outputs(ir: &Ir, n: NodeId) -> ColSet {
    ColSet::from_cols(ir.node(n).props.outputs.iter().copied())
}

/// One item of a path pattern, flattened (wiki CrossDB-CrossQL-Reference, "Access paths", "Graphs").
enum Item<'a> {
    Node(&'a Element),
    Edge(&'a Element, EdgeDir),
    Alt(Vec<Vec<Item<'a>>>),
}

fn flatten<'a>(t: &'a PathTerm, out: &mut Vec<Item<'a>>, filters: &mut Vec<ExprId>) {
    match t {
        PathTerm::Node(e) => out.push(Item::Node(e)),
        PathTerm::Edge(e, d) => out.push(Item::Edge(e, *d)),
        PathTerm::Concat(ts) => ts.iter().for_each(|x| flatten(x, out, filters)),
        PathTerm::Union(ts) | PathTerm::Multiset(ts) => {
            let branches = ts
                .iter()
                .map(|x| {
                    let mut b = Vec::new();
                    flatten(x, &mut b, filters);
                    b
                })
                .collect();
            out.push(Item::Alt(branches));
        }
        PathTerm::Quantified { term, .. } => flatten(term, out, filters),
        PathTerm::Paren { term, filter, .. } => {
            filters.extend(filter);
            flatten(term, out, filters);
        }
    }
}

fn label_matches(et: &ElementTable, l: &LabelExpr) -> bool {
    match l {
        LabelExpr::Name(n) => et.has_label(&Ident::new(n.clone())),
        LabelExpr::Wildcard => !et.labels.is_empty(),
        LabelExpr::Not(x) => !label_matches(et, x),
        LabelExpr::And(xs) => xs.iter().all(|x| label_matches(et, x)),
        LabelExpr::Or(xs) => xs.iter().any(|x| label_matches(et, x)),
    }
}

/// What came before an item of a path: nothing, a node, or an edge.
#[derive(Clone, Copy)]
enum Prev {
    Start,
    Node,
    Edge,
}

impl Builder<'_> {
    fn push(&mut self, op: PlanOp, inputs: Vec<PlanId>) -> Result<PlanId, PlanError> {
        self.push_ordered(op, inputs, Order::new())
    }

    fn push_ordered(
        &mut self,
        op: PlanOp,
        inputs: Vec<PlanId>,
        order: Order,
    ) -> Result<PlanId, PlanError> {
        if self.plan.nodes.len() >= self.limit {
            return Err(PlanError {
                code: "CQ-PLAN-0002",
                sqlstate: "54001",
                message: format!(
                    "the statement's plan would have more than {} nodes: a WITH query shared by many references \
                     is planned once per reference",
                    self.limit
                ),
                table: None,
            });
        }
        self.plan.nodes.push(PlanNode { op, inputs });
        self.orders.push(order);
        Ok(PlanId((self.plan.nodes.len() - 1) as u32))
    }

    fn table(&self, q: &Name) -> Result<Arc<Table>, PlanError> {
        self.cat
            .table(q)
            .ok_or_else(|| internal(format!("the catalog has no table {q}")))
    }

    fn walk(&mut self, n: NodeId, ctx: Ctx) -> Result<PlanId, PlanError> {
        let ir = self.ir;
        let node = ir.node(n);
        match &node.op {
            Op::Filter { pred } => {
                let mut c = ctx;
                conjuncts(ir, *pred, &mut c.conjs);
                let i = self.walk(node.inputs[0], c.into(ir, node.inputs[0]))?;
                let order = self.orders[i.index()].clone();
                self.push_ordered(PlanOp::Logical(n), vec![i], order)
            }
            Op::Project { .. } => {
                let i = self.walk(node.inputs[0], ctx.into(ir, node.inputs[0]))?;
                let order = self.truncate(&self.orders[i.index()], n);
                self.push_ordered(PlanOp::Logical(n), vec![i], order)
            }
            Op::Scan { .. } => {
                let mut access = self.scan_access(n, &ctx)?.access;
                if access.method == Method::FullScan
                    && let Some(want) = &ctx.want
                    && let Some(a) = self.index_scan(n, &access, want)?
                {
                    access = a;
                }
                // Decision 25: the conjuncts this read can apply as it reads, beyond those its seek applies.
                let visible = outputs(ir, n).union(&ctx.known);
                for &c in &ctx.conjs {
                    if !access.predicate.contains(&c)
                        && !access.filter.contains(&c)
                        && ir.expr_cols(c).is_subset(&visible)
                    {
                        access.filter.push(c);
                    }
                }
                let order = self.scan_order(n, &access)?;
                self.push_ordered(PlanOp::Scan { ir: n, access }, Vec::new(), order)
            }
            Op::Sort { keys } => {
                let i = self.walk(node.inputs[0], ctx.barrier())?;
                let order = keys
                    .iter()
                    .map(|k| OrdCol {
                        col: k.col,
                        desc: k.desc,
                        nulls_first: k.nulls_first,
                    })
                    .collect();
                self.push_ordered(PlanOp::Logical(n), vec![i], order)
            }
            Op::Aggregate {
                group, sets: None, ..
            } if !group.is_empty() => self.aggregate(n, group, ctx),
            Op::Join { kind, on } => self.join(n, *kind, *on, ctx),
            Op::Apply { .. } => {
                // An Apply keeps or drops each left row whole, so a conjunct on the left columns may pass.
                let left = self.walk(node.inputs[0], ctx.clone().into(ir, node.inputs[0]))?;
                let mut rc = ctx.barrier();
                rc.known = rc.known.union(&outputs(ir, node.inputs[0]));
                let right = self.walk(node.inputs[1], rc)?;
                self.push(PlanOp::Logical(n), vec![left, right])
            }
            Op::Match { .. } => self.graph_match(n, ctx),
            Op::NodeScan { .. } | Op::Expand { .. } | Op::PathSearch { .. } => {
                self.graph_step(n, ctx)
            }
            _ => {
                let mut ins = Vec::with_capacity(node.inputs.len());
                for i in node.inputs.clone() {
                    ins.push(self.walk(i, ctx.barrier())?);
                }
                self.push(PlanOp::Logical(n), ins)
            }
        }
    }

    /// `order` cut at the first column the node `n` doesn't output.
    fn truncate(&self, order: &[OrdCol], n: NodeId) -> Order {
        let outs = outputs(self.ir, n);
        order
            .iter()
            .take_while(|o| outs.contains(o.col))
            .copied()
            .collect()
    }

    /// The `Scan` `n`'s columns by table position: (IR column, table position).
    fn scan_positions(&self, n: NodeId) -> Result<ScanColumns, PlanError> {
        let ir = self.ir;
        let Op::Scan { table, cols, .. } = &ir.node(n).op else {
            return Err(internal("scan_positions on a node that isn't a Scan"));
        };
        let t = self.table(&catalog_name(table))?;
        let mut pos = Vec::new();
        for c in cols {
            if let Some((_, name)) = &ir.column(*c).base
                && let Some(p) = t.column(&Ident::quoted(name.clone()))
            {
                pos.push((*c, p));
            }
        }
        Ok((t, pos))
    }

    /// The order a read of the `Scan` `n` through the index on the table positions `index` delivers: the index's
    /// columns, up to the first one the `Scan` doesn't output.
    fn index_order(&self, n: NodeId, pos: &[(ColId, usize)], index: &[usize]) -> Order {
        let outs = outputs(self.ir, n);
        let mut order = Order::new();
        for p in index {
            match pos.iter().find(|(c, x)| x == p && outs.contains(*c)) {
                Some((c, _)) => order.push(key_col(*c)),
                None => break,
            }
        }
        order
    }

    /// The order the `Scan` `n` read with `access` delivers.
    fn scan_order(&self, n: NodeId, access: &Access) -> Result<Order, PlanError> {
        if access.method == Method::FullScan {
            return Ok(Order::new());
        }
        let (_, pos) = self.scan_positions(n)?;
        Ok(self.index_order(n, &pos, &access.index_columns))
    }

    /// The `Scan` `n`'s full scan `access` as an index scan of the first candidate whose order starts with `want`.
    fn index_scan(
        &self,
        n: NodeId,
        access: &Access,
        want: &[OrdCol],
    ) -> Result<Option<Access>, PlanError> {
        let (t, pos) = self.scan_positions(n)?;
        let indexes = self.cat.indexes_on(&t.name);
        for (cand, columns) in plain_candidates(&t, &indexes) {
            let order = self.index_order(n, &pos, &columns);
            if order.len() >= want.len() && order[..want.len()] == *want {
                let mut a = access.clone();
                a.method = Method::IndexScan;
                a.index = Some(cand.label.clone());
                a.seek_names = columns
                    .iter()
                    .map(|c| t.columns[*c].name.text.clone())
                    .collect();
                a.seek_columns = columns.clone();
                a.index_columns = columns;
                return Ok(Some(a));
            }
        }
        Ok(None)
    }

    /// The orders the subtree `n`, read with `ctx`, can deliver without a sort: a `Sort`'s keys, or, through
    /// `Filter` and `Project` nodes, a `Scan`'s index order, or each candidate's order when it would be a full scan.
    fn options(&self, top: NodeId, ctx: &Ctx) -> Result<Vec<Order>, PlanError> {
        let ir = self.ir;
        let mut n = top;
        let mut c = ctx.clone().into(ir, n);
        let found: Vec<Order> = loop {
            let node = ir.node(n);
            match &node.op {
                Op::Filter { pred } => {
                    conjuncts(ir, *pred, &mut c.conjs);
                    n = node.inputs[0];
                    c = c.into(ir, n);
                }
                Op::Project { .. } => {
                    n = node.inputs[0];
                    c = c.into(ir, n);
                }
                Op::Sort { keys } => {
                    break vec![
                        keys.iter()
                            .map(|k| OrdCol {
                                col: k.col,
                                desc: k.desc,
                                nulls_first: k.nulls_first,
                            })
                            .collect(),
                    ];
                }
                Op::Scan { .. } => {
                    let access = self.scan_access(n, &c)?.access;
                    let (t, pos) = self.scan_positions(n)?;
                    if access.method != Method::FullScan {
                        break vec![self.index_order(n, &pos, &access.index_columns)];
                    }
                    let indexes = self.cat.indexes_on(&t.name);
                    break plain_candidates(&t, &indexes)
                        .iter()
                        .map(|(_, columns)| self.index_order(n, &pos, columns))
                        .collect();
                }
                _ => break Vec::new(),
            }
        };
        Ok(found
            .iter()
            .map(|o| self.truncate(o, top))
            .filter(|o| !o.is_empty())
            .collect())
    }

    /// An `Aggregate` with grouping columns and no grouping sets: a `SortedAggregate` when its input delivers an
    /// order that starts with its grouping columns, asking a full scan below for an index scan where that helps.
    fn aggregate(&mut self, n: NodeId, group: &[ColId], ctx: Ctx) -> Result<PlanId, PlanError> {
        let ir = self.ir;
        let input = ir.node(n).inputs[0];
        let mut ic = ctx.barrier().into(ir, input);
        ic.want = self
            .options(input, &ic)?
            .into_iter()
            .find(|o| covers(group, o))
            .map(|o| o[..group.len()].to_vec());
        let i = self.walk(input, ic)?;
        let order = &self.orders[i.index()];
        if covers(group, order) {
            let kept: Order = order
                .iter()
                .take_while(|o| group.contains(&o.col))
                .copied()
                .collect();
            return self.push_ordered(PlanOp::SortedAggregate { ir: n }, vec![i], kept);
        }
        self.push(PlanOp::Logical(n), vec![i])
    }

    /// The `eq(a, b)` conjuncts between a column of `l` and a column of `r` of the same type and collation, as
    /// (left column, right column).
    fn eq_pairs(&self, conjs: &[ExprId], l: NodeId, r: NodeId) -> Vec<(ColId, ColId)> {
        let ir = self.ir;
        let (lo, ro) = (outputs(ir, l), outputs(ir, r));
        let mut out = Vec::new();
        for &c in conjs {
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
            let (Expr::Col(a), Expr::Col(b)) = (ir.expr(*a), ir.expr(*b)) else {
                continue;
            };
            let pair = if lo.contains(*a) && ro.contains(*b) {
                (*a, *b)
            } else if lo.contains(*b) && ro.contains(*a) {
                (*b, *a)
            } else {
                continue;
            };
            let (x, y) = (ir.column(pair.0), ir.column(pair.1));
            if x.ty == y.ty && x.collation == y.collation && !out.contains(&pair) {
                out.push(pair);
            }
        }
        out
    }

    /// The access path of the `Scan` `n` with the conjuncts and known columns of `ctx`.
    fn scan_access(&self, n: NodeId, ctx: &Ctx) -> Result<Chosen, PlanError> {
        let ir = self.ir;
        let Op::Scan { table, cols, .. } = &ir.node(n).op else {
            return Err(internal("scan_access on a node that isn't a Scan"));
        };
        let t = self.table(&catalog_name(table))?;
        let mut pos: Vec<(ColId, usize)> = Vec::new();
        for c in cols {
            if let Some((_, name)) = &ir.column(*c).base
                && let Some(p) = t.column(&Ident::quoted(name.clone()))
            {
                pos.push((*c, p));
            }
        }
        let col_of = |e: ExprId| match ir.expr(e) {
            Expr::Col(c) => pos.iter().find(|(x, _)| x == c).map(|(_, p)| *p),
            _ => None,
        };
        let u = Usable::new(ir, &ctx.conjs, &col_of, &ctx.known, &ctx.lookup);
        let indexes = self.cat.indexes_on(&t.name);
        Ok(choose(&t, &indexes, &u))
    }

    /// Whether reading the subtree `n` with `ctx` is a lookup on `ctx.lookup`: `n` reaches a `Scan` through
    /// `Filter` and `Project` nodes only, and that `Scan`'s access uses the lookup columns.
    fn is_lookup(&self, n: NodeId, ctx: &Ctx) -> Result<bool, PlanError> {
        Ok(self.path_scan(n, ctx)?.is_some_and(|c| c.lookup))
    }

    /// Whether the subtree `n`, read with `ctx`, is a full scan: it reaches a `Scan` through `Filter` and `Project`
    /// nodes only, and that `Scan` is read whole. Any other subtree counts as not a full scan.
    fn is_full_scan(&self, n: NodeId, ctx: &Ctx) -> Result<bool, PlanError> {
        Ok(self
            .path_scan(n, ctx)?
            .is_some_and(|c| c.access.method == crate::plan::Method::FullScan))
    }

    /// The access of the `Scan` that `n` reaches through `Filter` and `Project` nodes only, if it does.
    fn path_scan(&self, mut n: NodeId, ctx: &Ctx) -> Result<Option<Chosen>, PlanError> {
        let mut c = ctx.clone().into(self.ir, n);
        loop {
            let node = self.ir.node(n);
            match &node.op {
                Op::Filter { pred } => {
                    conjuncts(self.ir, *pred, &mut c.conjs);
                    n = node.inputs[0];
                    c = c.into(self.ir, n);
                }
                Op::Project { .. } => {
                    n = node.inputs[0];
                    c = c.into(self.ir, n);
                }
                Op::Scan { .. } => return Ok(Some(self.scan_access(n, &c)?)),
                _ => return Ok(None),
            }
        }
    }

    fn join(
        &mut self,
        n: NodeId,
        kind: JoinKind,
        on: Option<ExprId>,
        ctx: Ctx,
    ) -> Result<PlanId, PlanError> {
        let ir = self.ir;
        if matches!(kind, JoinKind::Inner | JoinKind::Cross)
            && let Some(id) = self.chain(n, kind, &ctx)?
        {
            return Ok(id);
        }
        let (l, r) = (ir.node(n).inputs[0], ir.node(n).inputs[1]);
        let mut on_conjs = Vec::new();
        if let Some(e) = on {
            conjuncts(ir, e, &mut on_conjs);
        }
        use JoinKind as K;
        let pass_left = matches!(kind, K::Inner | K::Cross | K::Left | K::Semi | K::Anti);
        let pass_right = matches!(kind, K::Inner | K::Cross | K::Right);
        let mut lc = ctx.barrier();
        let mut rc = ctx.barrier();
        if pass_left {
            lc.conjs.extend(&ctx.conjs);
        }
        if pass_right {
            rc.conjs.extend(&ctx.conjs);
        }
        match kind {
            K::Inner | K::Cross => {
                lc.conjs.extend(&on_conjs);
                rc.conjs.extend(&on_conjs);
            }
            K::Left | K::Semi | K::Anti => rc.conjs.extend(&on_conjs),
            K::Right => lc.conjs.extend(&on_conjs),
            K::Full => {}
        }
        let sides: &[usize] = match kind {
            K::Inner | K::Cross => &[1, 0],
            K::Left | K::Semi | K::Anti => &[1],
            K::Right => &[0],
            K::Full => &[],
        };
        // The lookups possible, in the order tried: the right input as the inner side, then the left. The first
        // whose outer input isn't a full scan wins; failing that, the first.
        let mut options = Vec::new();
        for &inner in sides {
            let (inner_n, outer_n) = if inner == 1 { (r, l) } else { (l, r) };
            let outer_cols = outputs(ir, outer_n);
            let mut ic = if inner == 1 { rc.clone() } else { lc.clone() };
            ic.known = ic.known.union(&outer_cols);
            ic.lookup = outer_cols;
            let ic = ic.into(ir, inner_n);
            if self.is_lookup(inner_n, &ic)? {
                let oc = if inner == 1 { lc.clone() } else { rc.clone() }.into(ir, outer_n);
                let full = self.is_full_scan(outer_n, &oc)?;
                options.push((inner, inner_n, outer_n, ic, oc, full));
            }
        }
        let pick = options
            .iter()
            .position(|o| !o.5)
            .or((!options.is_empty()).then_some(0));
        if let Some(i) = pick {
            let (inner, inner_n, outer_n, ic, oc, _) = options.swap_remove(i);
            let (li, ri) = if inner == 1 {
                let o = self.walk(outer_n, oc)?;
                (o, self.walk(inner_n, ic)?)
            } else {
                let i = self.walk(inner_n, ic)?;
                (i, self.walk(outer_n, oc)?)
            };
            return self.push(PlanOp::IndexNestedLoopJoin { ir: n, inner }, vec![li, ri]);
        }
        let mut lc = lc.into(ir, l);
        let mut rc = rc.into(ir, r);
        let pairs = if kind == K::Cross {
            Vec::new()
        } else {
            self.eq_pairs(&on_conjs, l, r)
        };
        if !pairs.is_empty() {
            let lopts = self.options(l, &lc)?;
            let ropts = self.options(r, &rc)?;
            'find: for lo in &lopts {
                for ro in &ropts {
                    if line_up(&pairs, lo, ro).is_some() {
                        lc.want = Some(lo[..pairs.len()].to_vec());
                        rc.want = Some(ro[..pairs.len()].to_vec());
                        break 'find;
                    }
                }
            }
        }
        let li = self.walk(l, lc)?;
        let ri = self.walk(r, rc)?;
        if let Some((keys, dirs)) =
            line_up(&pairs, &self.orders[li.index()], &self.orders[ri.index()])
        {
            let order = match kind {
                K::Inner | K::Left | K::Semi | K::Anti => self.orders[li.index()].clone(),
                _ => Order::new(),
            };
            let order = self.truncate(&order, n);
            return self.push_ordered(PlanOp::MergeJoin { ir: n, keys, dirs }, vec![li, ri], order);
        }
        self.push(PlanOp::Logical(n), vec![li, ri])
    }

    /// DB 42 decision 26: a chain of inner and cross joins with three or more inputs, or a cross join whose inputs
    /// a conjunct from above links, planned as a whole. The chain is flattened; the first input is one read through
    /// an index (or failing that one a conjunct restricts, or failing that the first); then each next input is one an
    /// equality links to those already joined (one it can look up through an index first), and only when none is
    /// linked the next in written order (a cross product). Each join applies the conjuncts its two inputs first
    /// provide the columns of, so every `ON` conjunct is applied; the `Filter` above still applies its own. `None`
    /// leaves the join to the two-input rules.
    fn chain(&mut self, n: NodeId, kind: JoinKind, ctx: &Ctx) -> Result<Option<PlanId>, PlanError> {
        let ir = self.ir;
        let mut leaves = Vec::new();
        let mut all = Vec::new();
        flatten_joins(ir, n, &mut leaves, &mut all);
        for c in &ctx.conjs {
            if !all.contains(c) {
                all.push(*c);
            }
        }
        let cols: Vec<ColSet> = leaves.iter().map(|l| outputs(ir, *l)).collect();
        let known = ctx.known.clone();
        let links = |a: &ColSet, b: &ColSet| {
            all.iter()
                .any(|c| equality_between(ir, *c, &a.union(&known), &b.union(&known), a, b))
        };
        if leaves.len() < 3 && !(kind == JoinKind::Cross && links(&cols[0], &cols[1])) {
            return Ok(None);
        }
        let leaf_ctx = |i: usize| {
            let mut c = ctx.barrier();
            c.conjs = all.clone();
            c.into(ir, leaves[i])
        };
        let mut start = None;
        for (i, &leaf) in leaves.iter().enumerate() {
            if let Some(ch) = self.path_scan(leaf, &leaf_ctx(i))?
                && ch.access.method != Method::FullScan
            {
                start = Some(i);
                break;
            }
        }
        let start = start.unwrap_or_else(|| {
            (0..leaves.len())
                .find(|&i| {
                    all.iter().any(|c| {
                        let cs = ir.expr_cols(*c);
                        cs.is_subset(&cols[i].union(&known)) && !cs.intersect(&cols[i]).is_empty()
                    })
                })
                .unwrap_or(0)
        });
        let mut done = vec![false; leaves.len()];
        done[start] = true;
        let mut joined = cols[start].clone();
        let mut applied = vec![false; all.len()];
        let mut cur = self.walk(leaves[start], leaf_ctx(start))?;
        for _ in 1..leaves.len() {
            let lookup_ctx = |i: usize, joined: &ColSet| {
                let mut c = ctx.barrier();
                c.conjs = all.clone();
                c.known = c.known.union(joined);
                c.lookup = joined.clone();
                c.into(ir, leaves[i])
            };
            let mut pick: Option<(usize, bool)> = None;
            for i in 0..leaves.len() {
                if done[i] || !links(&joined, &cols[i]) {
                    continue;
                }
                if self.is_lookup(leaves[i], &lookup_ctx(i, &joined))? {
                    pick = Some((i, true));
                    break;
                }
                if pick.is_none() {
                    pick = Some((i, false));
                }
            }
            let (i, lookup) = match pick {
                Some(p) => p,
                None => match (0..leaves.len()).find(|&i| !done[i]) {
                    Some(i) => (i, false),
                    None => break,
                },
            };
            let visible = joined.union(&cols[i]).union(&known);
            let mut here = Vec::new();
            for (k, c) in all.iter().enumerate() {
                if !applied[k] && ir.expr_cols(*c).is_subset(&visible) {
                    applied[k] = true;
                    here.push(*c);
                }
            }
            let ri = if lookup {
                self.walk(leaves[i], lookup_ctx(i, &joined))?
            } else {
                self.walk(leaves[i], leaf_ctx(i))?
            };
            cur = self.push(
                PlanOp::ChainJoin {
                    ir: n,
                    conjs: here,
                    lookup,
                },
                vec![cur, ri],
            )?;
            joined = joined.union(&cols[i]);
            done[i] = true;
        }
        Ok(Some(cur))
    }

    fn graph_match(&mut self, n: NodeId, ctx: Ctx) -> Result<PlanId, PlanError> {
        let ir = self.ir;
        let node = ir.node(n);
        let Op::Match {
            graph,
            pattern,
            filter,
            optional,
            ..
        } = &node.op
        else {
            return Err(internal("graph_match on a node that isn't a Match"));
        };
        let mut ins = Vec::new();
        let mut known = ctx.known.clone();
        if let Some(&input) = node.inputs.first() {
            let mut c = ctx.barrier();
            if !optional {
                c.conjs.extend(&ctx.conjs);
            }
            ins.push(self.walk(input, c.into(ir, input))?);
            known = known.union(&outputs(ir, input));
        }
        let g = self.keep_graph(graph)?;
        let mut match_conjs = Vec::new();
        if let Some(f) = filter {
            conjuncts(ir, *f, &mut match_conjs);
        }
        for (path_index, p) in pattern.iter().enumerate() {
            let mut items = Vec::new();
            flatten(&p.term, &mut items, &mut match_conjs);
            let reversed = self.reverse(&g, &items, &match_conjs, &known)?;
            self.scan_path.1 = reversed;
            if reversed {
                items.reverse();
                for it in &mut items {
                    if let Item::Edge(_, d) = it {
                        *d = match *d {
                            EdgeDir::Right => EdgeDir::Left,
                            EdgeDir::Left => EdgeDir::Right,
                            EdgeDir::LeftOrUndirected => EdgeDir::UndirectedOrRight,
                            EdgeDir::UndirectedOrRight => EdgeDir::LeftOrUndirected,
                            other => other,
                        };
                    }
                }
            }
            self.scan_path.0 = path_index;
            self.items(n, &g, &items, Prev::Start, &match_conjs, &known, &mut ins)?;
        }
        self.push(PlanOp::Logical(n), ins)
    }

    /// A CrossQL graph step (crossdb-plan 3, decision 25bs): `NodeScan`, `Expand` or `PathSearch`, with one
    /// `ElementScan` under it per element table it reads, after its input. A step is read from the node its query
    /// gives it, never backwards.
    fn graph_step(&mut self, n: NodeId, ctx: Ctx) -> Result<PlanId, PlanError> {
        let ir = self.ir;
        let node = ir.node(n);
        let graph = match &node.op {
            Op::NodeScan { graph, .. }
            | Op::Expand { graph, .. }
            | Op::PathSearch { graph, .. } => graph,
            _ => return Err(internal("graph_step on a node that isn't a graph step")),
        };
        let mut ins = Vec::new();
        let mut known = ctx.known.clone();
        if let Some(&input) = node.inputs.first() {
            let optional = matches!(
                node.op,
                Op::NodeScan { optional: true, .. }
                    | Op::Expand { optional: true, .. }
                    | Op::PathSearch { optional: true, .. }
            );
            let mut c = ctx.barrier();
            if !optional {
                c.conjs.extend(&ctx.conjs);
            }
            ins.push(self.walk(input, c.into(ir, input))?);
            known = known.union(&outputs(ir, input));
        }
        let g = self.keep_graph(graph)?;
        // A graph step's element scans belong to no `MATCH` path.
        self.scan_path = (0, false);
        match &node.op {
            Op::NodeScan {
                node: col,
                labels,
                filter,
                ..
            } => {
                let e = Element {
                    col: *col,
                    labels: labels.clone(),
                    filter: *filter,
                };
                for et in self.element_tables(&g, &e, false) {
                    let a = self.element_access(et, &e, &[], &known, &[])?;
                    self.element_scan(n, &e, a.access, true, &mut ins)?;
                }
            }
            Op::Expand {
                label,
                dir,
                to,
                via,
                edge_where,
                to_labels,
                to_where,
                ..
            } => {
                let hop = Hop {
                    label: label.clone(),
                    dir: *dir,
                    to: *to,
                    via: *via,
                    edge_where: *edge_where,
                    to_labels: to_labels.clone(),
                    to_where: *to_where,
                };
                let new_node = !known.contains(*to);
                self.hop(n, &g, &hop, new_node, &known, &mut ins)?;
            }
            Op::PathSearch {
                unit,
                to,
                to_labels,
                ..
            } => match unit {
                RepeatUnit::Edge(label, dir) => {
                    let hop = Hop {
                        label: label.clone(),
                        dir: *dir,
                        to: *to,
                        via: None,
                        edge_where: None,
                        to_labels: to_labels.clone(),
                        to_where: None,
                    };
                    self.hop(n, &g, &hop, true, &known, &mut ins)?;
                }
                RepeatUnit::Steps(hops) => {
                    for h in hops {
                        self.hop(n, &g, h, true, &known, &mut ins)?;
                    }
                }
            },
            _ => {}
        }
        self.push(PlanOp::Logical(n), ins)
    }

    /// One hop's reads: each matching edge table, looked up on the endpoint the hop starts from (both endpoints for
    /// `any`), then, when the hop binds a new node, each node table that edge's far endpoint references and whose
    /// labels match, looked up on its key.
    fn hop(
        &mut self,
        n: NodeId,
        g: &PropertyGraph,
        h: &Hop,
        new_node: bool,
        known: &ColSet,
        ins: &mut Vec<PlanId>,
    ) -> Result<(), PlanError> {
        // Without `via` the edge has no column, and no filter can name it.
        let edge = Element {
            col: h.via.unwrap_or(h.to),
            labels: Some(h.label.clone()),
            filter: if h.via.is_some() { h.edge_where } else { None },
        };
        let mut far = Vec::new();
        for et in self.element_tables(g, &edge, true) {
            let Some((src, dst)) = &et.endpoints else {
                continue;
            };
            let ends: Vec<(&[usize], &Ident)> = match h.dir {
                Direction::Out => vec![(&src.columns, &dst.vertex)],
                Direction::In => vec![(&dst.columns, &src.vertex)],
                Direction::Any => vec![(&src.columns, &dst.vertex), (&dst.columns, &src.vertex)],
            };
            for (cols, vertex) in ends {
                let a = self.element_access(et, &edge, &[], known, cols)?;
                self.element_scan(n, &edge, a.access, false, ins)?;
                if !far.contains(&vertex) {
                    far.push(vertex);
                }
            }
        }
        if !new_node {
            return Ok(());
        }
        let target = Element {
            col: h.to,
            labels: h.to_labels.clone(),
            filter: h.to_where,
        };
        for et in self.element_tables(g, &target, false) {
            if !far.iter().any(|v| v.matches(&et.alias)) {
                continue;
            }
            let a = self.element_access(et, &target, &[], known, &et.key)?;
            self.element_scan(n, &target, a.access, false, ins)?;
        }
        Ok(())
    }

    /// The catalog's graph `name`, kept in the plan as the catalog held it when it was planned (DB 18 decision 245).
    fn keep_graph(&mut self, name: &QName) -> Result<Arc<PropertyGraph>, PlanError> {
        let cn = catalog_name(name);
        let g = self
            .cat
            .graph(&cn)
            .ok_or_else(|| internal(format!("the catalog has no graph {name}")))?;
        let id = self
            .cat
            .graph_id(&cn)
            .ok_or_else(|| internal(format!("the catalog has no ID for graph {name}")))?;
        if self.plan.graph(name).is_none() {
            let mut columns = Vec::new();
            for et in g.vertices.iter().chain(&g.edges) {
                let t = self.cat.table(&et.table).ok_or_else(|| {
                    internal(format!(
                        "the catalog has no table {} for graph {name}",
                        et.table
                    ))
                })?;
                columns.push(t.columns.iter().map(|c| c.name.text.clone()).collect());
            }
            self.plan.graphs.push(PlanGraph {
                name: name.clone(),
                id,
                graph: g.clone(),
                columns,
            });
        }
        Ok(g)
    }

    /// Whether a path is read from its last element: its first node gets no seek, and its last node does.
    fn reverse(
        &self,
        g: &PropertyGraph,
        items: &[Item],
        conjs: &[ExprId],
        known: &ColSet,
    ) -> Result<bool, PlanError> {
        if items.len() < 2 || items.iter().any(|i| matches!(i, Item::Alt(_))) {
            return Ok(false);
        }
        let (Some(Item::Node(first)), Some(Item::Node(last))) = (items.first(), items.last())
        else {
            return Ok(false);
        };
        let seeks = |e: &Element| -> Result<bool, PlanError> {
            let mut any = false;
            for et in self.element_tables(g, e, false) {
                let a = self.element_access(et, e, conjs, known, &[])?;
                if a.access.method == crate::plan::Method::FullScan {
                    return Ok(false);
                }
                any = true;
            }
            Ok(any)
        };
        Ok(!seeks(first)? && seeks(last)?)
    }

    fn element_tables<'g>(
        &self,
        g: &'g PropertyGraph,
        e: &Element,
        edge: bool,
    ) -> Vec<&'g ElementTable> {
        let list = if edge { &g.edges } else { &g.vertices };
        list.iter()
            .filter(|et| e.labels.as_ref().is_none_or(|l| label_matches(et, l)))
            .collect()
    }

    /// The access path of one element table read for the element `e`, with `implicit` equality columns.
    fn element_access(
        &self,
        et: &ElementTable,
        e: &Element,
        match_conjs: &[ExprId],
        known: &ColSet,
        implicit: &[usize],
    ) -> Result<Chosen, PlanError> {
        let ir = self.ir;
        let t = self.table(&et.table)?;
        let mut conjs = Vec::new();
        if let Some(f) = e.filter {
            conjuncts(ir, f, &mut conjs);
        }
        conjs.extend_from_slice(match_conjs);
        let col_of = |x: ExprId| -> Option<usize> {
            let Expr::Call {
                func: Func::Member,
                args,
                ..
            } = ir.expr(x)
            else {
                return None;
            };
            let (Some(Arg::Expr(v)), Some(Arg::Name(p))) = (args.first(), args.get(1)) else {
                return None;
            };
            if *ir.expr(*v) != Expr::Col(e.col) {
                return None;
            }
            et.property(&Ident::new(p.clone()))?.column
        };
        let mut u = Usable::new(ir, &conjs, &col_of, known, &ColSet::new());
        u.add_implicit(implicit);
        let indexes = self.cat.indexes_on(&t.name);
        Ok(choose(&t, &indexes, &u))
    }

    fn element_scan(
        &mut self,
        n: NodeId,
        e: &Element,
        access: Access,
        start: bool,
        ins: &mut Vec<PlanId>,
    ) -> Result<(), PlanError> {
        let id = self.push(
            PlanOp::ElementScan {
                ir: n,
                element: e.col,
                access,
                path: self.scan_path.0,
                start,
                reversed: self.scan_path.1,
            },
            Vec::new(),
        )?;
        ins.push(id);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn items(
        &mut self,
        n: NodeId,
        g: &PropertyGraph,
        items: &[Item],
        mut prev: Prev,
        conjs: &[ExprId],
        known: &ColSet,
        ins: &mut Vec<PlanId>,
    ) -> Result<Prev, PlanError> {
        for it in items {
            prev = match it {
                Item::Node(e) => {
                    for et in self.element_tables(g, e, false) {
                        let implicit: &[usize] = match prev {
                            Prev::Start => &[],
                            Prev::Node | Prev::Edge => &et.key,
                        };
                        let a = self.element_access(et, e, conjs, known, implicit)?;
                        self.element_scan(n, e, a.access, matches!(prev, Prev::Start), ins)?;
                    }
                    Prev::Node
                }
                Item::Edge(e, dir) => {
                    for et in self.element_tables(g, e, true) {
                        let Some((src, dst)) = &et.endpoints else {
                            continue;
                        };
                        let ends: Vec<&[usize]> = match (prev, dir) {
                            (Prev::Start, _) => vec![&[]],
                            (_, EdgeDir::Right) => vec![&src.columns],
                            (_, EdgeDir::Left) => vec![&dst.columns],
                            _ => vec![&src.columns, &dst.columns],
                        };
                        for cols in ends {
                            let a = self.element_access(et, e, conjs, known, cols)?;
                            self.element_scan(n, e, a.access, matches!(prev, Prev::Start), ins)?;
                        }
                    }
                    Prev::Edge
                }
                Item::Alt(branches) => {
                    let mut after = prev;
                    for (i, b) in branches.iter().enumerate() {
                        let p = self.items(n, g, b, prev, conjs, known, ins)?;
                        if i == 0 {
                            after = p;
                        }
                    }
                    after
                }
            };
        }
        Ok(prev)
    }
}

#[cfg(test)]
mod tests {
    use crossdb_bind::Session;
    use crossdb_bind::auth::AllowAll;
    use crossdb_bind::script::bind_script;
    use crossdb_catalog::MemoryCatalog;

    use super::*;

    /// Each level of the WITH chain references the one before twice, so the plan doubles per level.
    #[test]
    fn a_plan_over_the_node_limit_is_refused() {
        let src = "CREATE TABLE t (id BIGINT PRIMARY KEY);
WITH a AS (FROM t |> WHERE id = 1 |> SELECT id),
  b AS (FROM a x |> JOIN a y ON x.id = y.id |> SELECT x.id),
  c AS (FROM b x |> JOIN b y ON x.id = y.id |> SELECT x.id),
  d AS (FROM c x |> JOIN c y ON x.id = y.id |> SELECT x.id)
FROM d x |> JOIN d y ON x.id = y.id |> SELECT x.id";
        let mut cat = MemoryCatalog::new();
        let mut session = Session::default();
        let mut sts = bind_script(src, &mut cat, &mut session, &[], &AllowAll).unwrap();
        let st = sts.pop().unwrap();
        let ir = crossdb_lower::lower(&st).unwrap();
        let full = plan(&ir, &cat).unwrap();
        assert!(full.node_count() > 64, "{}", full.node_count());
        assert!(full.node_count() > ir.node_count());
        let e = plan_limited(&ir, &cat, 64).unwrap_err();
        assert_eq!((e.code, e.sqlstate), ("CQ-PLAN-0002", "54001"));
        assert!(e.message.contains("more than 64 nodes"), "{}", e.message);
    }
}
