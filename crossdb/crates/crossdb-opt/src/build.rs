//! The access-path planner (DB 46 decisions 1, 13, 15 and 32; wiki CrossDB-CrossQL-Reference, "Access paths"):
//! walks a statement's IR from its roots and builds the [`Plan`] tree.
//!
//! On the way down it carries a [`Ctx`]: the conjuncts that may restrict the reads below (from `Filter` nodes and
//! join conditions, through the nodes that let them pass), and the columns whose values are known before a read
//! (an `Apply`'s outer columns, the outer input of an index nested-loop join, a `Match`'s input).

use std::fmt;
use std::sync::Arc;

use crossdb_catalog::{Catalog, ElementTable, Ident, Name, PropertyGraph, Table};
use crossdb_ir::expr::Arg;
use crossdb_ir::graph::{EdgeDir, Element, LabelExpr, PathTerm};
use crossdb_ir::op::{JoinKind, QName};
use crossdb_ir::{ColId, ColSet, Expr, ExprId, Func, Ir, NodeId, Op};

use crate::access::{Chosen, Usable, choose, conjuncts};
use crate::plan::{Access, Plan, PlanId, PlanNode, PlanOp, ScanCheck};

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
        limit,
    };
    let roots = ir
        .returns()
        .ok_or_else(|| internal("the IR has no return list"))?
        .to_vec();
    for r in roots {
        let id = b.walk(r, Ctx::default())?;
        b.plan.roots.push(id);
    }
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
        }
    }
}

struct Builder<'a> {
    ir: &'a Ir,
    cat: &'a dyn Catalog,
    plan: Plan,
    /// [`MAX_PLAN_NODES`], or less in a test.
    limit: usize,
}

fn catalog_name(q: &QName) -> Name {
    Name::new(q.0.iter().map(|p| Ident::quoted(p.clone())).collect())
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
                self.push(PlanOp::Logical(n), vec![i])
            }
            Op::Project { .. } => {
                let i = self.walk(node.inputs[0], ctx.into(ir, node.inputs[0]))?;
                self.push(PlanOp::Logical(n), vec![i])
            }
            Op::Scan { .. } => {
                let chosen = self.scan_access(n, &ctx)?;
                self.push(
                    PlanOp::Scan {
                        ir: n,
                        access: chosen.access,
                    },
                    Vec::new(),
                )
            }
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
            _ => {
                let mut ins = Vec::with_capacity(node.inputs.len());
                for i in node.inputs.clone() {
                    ins.push(self.walk(i, ctx.barrier())?);
                }
                self.push(PlanOp::Logical(n), ins)
            }
        }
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
        let li = self.walk(l, lc.into(ir, l))?;
        let ri = self.walk(r, rc.into(ir, r))?;
        self.push(PlanOp::Logical(n), vec![li, ri])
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
        let g = self
            .cat
            .graph(&catalog_name(graph))
            .ok_or_else(|| internal(format!("the catalog has no graph {graph}")))?;
        let mut match_conjs = Vec::new();
        if let Some(f) = filter {
            conjuncts(ir, *f, &mut match_conjs);
        }
        for p in pattern {
            let mut items = Vec::new();
            flatten(&p.term, &mut items, &mut match_conjs);
            if self.reverse(&g, &items, &match_conjs, &known)? {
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
            self.items(n, &g, &items, Prev::Start, &match_conjs, &known, &mut ins)?;
        }
        self.push(PlanOp::Logical(n), ins)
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
        ins: &mut Vec<PlanId>,
    ) -> Result<(), PlanError> {
        let id = self.push(
            PlanOp::ElementScan {
                ir: n,
                element: e.col,
                access,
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
                        self.element_scan(n, e, a.access, ins)?;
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
                            self.element_scan(n, e, a.access, ins)?;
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
    use crossdb_crossql::lex::Dialect;

    use super::*;

    /// Each level of the WITH chain references the one before twice, so the plan doubles per level.
    #[test]
    fn a_plan_over_the_node_limit_is_refused() {
        let src = "CREATE TABLE t (id BIGINT PRIMARY KEY);
WITH a AS (SELECT id FROM t WHERE id = 1),
  b AS (SELECT x.id FROM a x JOIN a y ON x.id = y.id),
  c AS (SELECT x.id FROM b x JOIN b y ON x.id = y.id),
  d AS (SELECT x.id FROM c x JOIN c y ON x.id = y.id)
SELECT x.id FROM d x JOIN d y ON x.id = y.id";
        let mut cat = MemoryCatalog::new();
        let mut session = Session::default();
        let mut sts = bind_script(
            src,
            Dialect::CrossQl1,
            &mut cat,
            &mut session,
            &[],
            &AllowAll,
        )
        .unwrap();
        let st = sts.pop().unwrap();
        let ir = crossdb_lower::lower(&st, Dialect::CrossQl1).unwrap();
        let full = plan(&ir, &cat).unwrap();
        assert!(full.node_count() > 64, "{}", full.node_count());
        assert!(full.node_count() > ir.node_count());
        let e = plan_limited(&ir, &cat, 64).unwrap_err();
        assert_eq!((e.code, e.sqlstate), ("CQ-PLAN-0002", "54001"));
        assert!(e.message.contains("more than 64 nodes"), "{}", e.message);
    }
}
