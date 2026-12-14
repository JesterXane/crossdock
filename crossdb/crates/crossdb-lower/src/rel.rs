//! Queries and pipe steps (wiki: CrossDB-IR-Text-Format, "Lowering", "Queries").

use crossdb_bind::bound::{
    self, ExprId as BExpr, ExprKind, JoinKind as BJoin, Op as BOp, RelId, RelOp, SetKind as BSet,
    SubqueryKind,
};
use crossdb_ir::expr::Arg;
use crossdb_ir::op::{
    Frame, FrameBound, FrameExclude, FrameUnits, JoinKind, OutItem, RecCycle, RecSearch, SetKind,
    SetMap, WinCall,
};
use crossdb_ir::{ColId, ColSet, Column, Expr, ExprId, Func, NodeId, Op};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::{Lowerer, Result, internal, qname};

impl Lowerer<'_> {
    pub fn root(&mut self, r: RelId) -> Result<NodeId> {
        self.rel(r)
    }

    /// The node for bound relation `r`, lowered once.
    pub fn rel(&mut self, r: RelId) -> Result<NodeId> {
        if let Some(n) = self.nodes[r.0 as usize] {
            return Ok(n);
        }
        let rel = self.st.tree.rel(r).clone();
        let (node, cols) = self.lower_rel(r, &rel)?;
        self.nodes[r.0 as usize] = Some(node);
        self.cols[r.0 as usize] = Some(cols);
        Ok(node)
    }

    /// The IR columns of a lowered relation.
    pub fn cols_of(&self, r: RelId) -> Vec<ColId> {
        self.cols[r.0 as usize].clone().unwrap_or_default()
    }

    fn lower_rel(&mut self, r: RelId, rel: &bound::Rel) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        match &rel.op {
            RelOp::Table(t) => self.scan(t, rel, None),
            RelOp::OneRow => {
                let n = self.node(
                    Op::Values {
                        cols: vec![],
                        rows: vec![vec![]],
                    },
                    vec![],
                    span,
                )?;
                Ok((n, vec![]))
            }
            RelOp::Values { rows, spans } => self.values(rel, *rows, spans),
            RelOp::Filter => {
                let mut input = self.rel(rel.inputs[0])?;
                let cols = self.cols_of(rel.inputs[0]);
                let before = self.outputs(input);
                self.filter(rel.exprs[0], &mut input)?;
                // A window or subquery in the condition adds columns below the filter; they are not its output.
                if self.outputs(input) != before {
                    let out = before
                        .iter()
                        .map(|c| OutItem {
                            col: *c,
                            expr: None,
                        })
                        .collect();
                    input = self.node(Op::Project { out }, vec![input], span)?;
                }
                Ok((input, cols))
            }
            RelOp::Project { distinct } => {
                let mut input = self.rel(rel.inputs[0])?;
                let (n, cols) = self.project(&rel.exprs, rel, &mut input)?;
                if *distinct {
                    // DISTINCT doesn't keep its input's order; an ORDER BY below it (on selected columns, as ISO
                    // requires with DISTINCT) is applied again above it.
                    let order: Vec<crossdb_ir::op::SortKey> = self
                        .ir
                        .node(n)
                        .props
                        .order
                        .iter()
                        .take_while(|k| cols.contains(&k.col))
                        .cloned()
                        .collect();
                    let mut d = self.node(Op::Distinct { on: None }, vec![n], span)?;
                    self.keep_order(order, &mut d, span)?;
                    return Ok((d, cols));
                }
                Ok((n, cols))
            }
            RelOp::Extend => self.extend(rel),
            RelOp::Join { kind, lateral } => self.join(rel, *kind, *lateral),
            RelOp::Aggregate { keys, sets } => self.aggregate(rel, *keys, sets),
            RelOp::Sort(_) => self.sort(rel),
            RelOp::Limit {
                limit,
                offset,
                with_ties,
            } => {
                let input = self.rel(rel.inputs[0])?;
                let cols = self.cols_of(rel.inputs[0]);
                let mut es = rel.exprs.iter();
                let count = match limit {
                    true => Some(self.free_expr(*es.next().expect("a limit"))?),
                    false => None,
                };
                let offset = match offset {
                    true => Some(self.free_expr(*es.next().expect("an offset"))?),
                    false => None,
                };
                let n = self.node(
                    Op::Limit {
                        count,
                        offset,
                        ties: *with_ties,
                    },
                    vec![input],
                    span,
                )?;
                Ok((n, cols))
            }
            RelOp::SetOp {
                kind, all, pairs, ..
            } => self.setop(rel, *kind, *all, pairs),
            RelOp::Cte {
                recursive: false, ..
            } => {
                let n = self.rel(rel.inputs[0])?;
                Ok((n, self.cols_of(rel.inputs[0])))
            }
            RelOp::CteRef => self.cte_ref(rel),
            RelOp::Cte {
                recursive: true, ..
            } => self.recursive(r, rel),
            RelOp::Unnest { ordinality, outer } => self.unnest(rel, *ordinality, *outer),
            RelOp::Pivot { aggs, group } => self.pivot(rel, *aggs, group),
            RelOp::Unpivot {
                include_nulls,
                kept,
                groups,
            } => self.unpivot(rel, *include_nulls, kept, groups),
            RelOp::MatchRecognize(d) => self.match_recognize(rel, d),
            RelOp::Hierarchy {
                ancestors,
                inclusive,
                depth,
            } => self.hierarchy(rel, *ancestors, *inclusive, *depth),
            RelOp::Sample { method } => self.sample(rel, method),
            RelOp::Assert => self.assert(rel),
            RelOp::Describe => self.describe(rel),
            RelOp::Tee => {
                let n = self.rel(rel.inputs[0])?;
                Ok((n, self.cols_of(rel.inputs[0])))
            }
            RelOp::Finish => {
                let n = self.rel(rel.inputs[0])?;
                let p = self.node(Op::Project { out: vec![] }, vec![n], span)?;
                Ok((p, vec![]))
            }
            RelOp::If => self.choose(rel),
            RelOp::Insert { table, columns } => self.insert(rel, table, columns),
            RelOp::Update { table, set } => self.update(rel, table, set),
            RelOp::Delete { table } => self.delete(rel, table),
            RelOp::Truncate { table } => self.truncate(rel, table),
            RelOp::Merge { table, on, whens } => self.merge(rel, table, *on, whens),
            RelOp::Upsert {
                table,
                columns,
                key,
            } => self.upsert(rel, table, columns, key),
            RelOp::NodeScan {
                graph,
                node,
                optional,
            } => self.node_scan(r, rel, graph, node, *optional),
            RelOp::Expand {
                graph,
                from,
                edge,
                via,
                edge_where,
                to,
                to_node,
                optional,
            } => self.expand(
                r,
                rel,
                graph,
                (*from, edge, *via, *edge_where),
                (*to, to_node),
                *optional,
            ),
            RelOp::PathSearch { graph, .. } => self.path_search(r, rel, graph),
            RelOp::GraphWrite {
                graph,
                write,
                tables,
            } => self.graph_write(rel, graph, write, tables),
            other => Err(internal(
                span,
                format!("lowering {} isn't built yet", op_word(other)),
            )),
        }
    }

    /// A reference to a `WITH` query: its shared node, the first time; after that the node through a `Project`
    /// that defines fresh columns, so each reference's columns are its own (DB 37 decision 49).
    fn cte_ref(&mut self, rel: &bound::Rel) -> Result<(NodeId, Vec<ColId>)> {
        let cte = rel.inputs[0];
        let n = self.rel(cte)?;
        let cols = self.cols_of(cte);
        if !std::mem::replace(&mut self.referenced[cte.0 as usize], true) {
            return Ok((n, cols));
        }
        let mut out = Vec::new();
        let mut fresh = Vec::new();
        for (c, b) in cols.iter().zip(&rel.columns) {
            let x = self
                .ir
                .add_expr(Expr::Col(*c))
                .map_err(|e| self.ir_err(e, rel.span))?;
            let f = self.new_col(b, rel.span)?;
            fresh.push(f);
            out.push(OutItem {
                col: f,
                expr: Some(x),
            });
        }
        let p = self.node(Op::Project { out }, vec![n], rel.span)?;
        Ok((p, fresh))
    }

    /// `WITH RECURSIVE`: the union under the query's `ORDER BY` and paging is a `RecursiveUnion`, and the
    /// query's references to itself in the recursive part read its `WorkTable`.
    fn recursive(&mut self, r: RelId, rel: &bound::Rel) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        // The union: the body, or under the body's Sort and Limit.
        let mut u = rel.inputs[0];
        while let RelOp::Sort(_) | RelOp::Limit { .. } = self.st.tree.rel(u).op {
            u = self.st.tree.rel(u).inputs[0];
        }
        let union = self.st.tree.rel(u).clone();
        let RelOp::SetOp { all, pairs, .. } = &union.op else {
            return Err(internal(span, "WITH RECURSIVE without a UNION"));
        };
        let (all, pairs) = (*all, pairs.clone());
        let RelOp::Cte { search, cycle, .. } = &rel.op else {
            unreachable!()
        };
        let anchor = self.rel(union.inputs[0])?;
        let anchor_cols = self.cols_of(union.inputs[0]);
        // The references to the query in the recursive part read the WorkTable.
        let mut work = Vec::new();
        for c in &union.columns {
            work.push(self.new_col(c, span)?);
        }
        let wt = self.node(Op::WorkTable { cols: work.clone() }, vec![], span)?;
        self.nodes[r.0 as usize] = Some(wt);
        self.cols[r.0 as usize] = Some(work.clone());
        let step = self.rel(union.inputs[1])?;
        let step_cols = self.cols_of(union.inputs[1]);
        // The step's references read the WorkTable; the query's own node is not referenced yet.
        self.referenced[r.0 as usize] = false;
        let mut targets = Vec::new();
        let mut map = Vec::new();
        for (c, p) in union.columns.iter().zip(&pairs) {
            let (Some(a), Some(b)) = *p else {
                return Err(internal(
                    span,
                    "a recursive union's column missing on one side",
                ));
            };
            let t = self.new_col(c, span)?;
            targets.push(t);
            map.push(SetMap {
                sources: vec![anchor_cols[a], step_cols[b]],
                target: t,
            });
        }
        // SEARCH and CYCLE define the query's columns after the union's (DB 37 decision 50).
        let mut extra = rel.columns[union.columns.len()..].iter();
        let mut next_col = |l: &mut Self| -> Result<ColId> {
            let c = extra
                .next()
                .ok_or_else(|| internal(span, "a SEARCH or CYCLE column missing"))?;
            l.new_col(c, span)
        };
        let search = match search {
            Some(s) => Some(RecSearch {
                depth_first: s.depth_first,
                by: s.by.iter().map(|i| targets[*i]).collect(),
                set: next_col(self)?,
            }),
            None => None,
        };
        let cycle = match cycle {
            Some(c) => {
                let set = next_col(self)?;
                let using = next_col(self)?;
                let mark = match c.mark {
                    Some((v, d)) => Some((self.free_expr(v)?, self.free_expr(d)?)),
                    None => None,
                };
                Some(RecCycle {
                    by: c.by.iter().map(|i| targets[*i]).collect(),
                    set,
                    mark,
                    using,
                })
            }
            None => None,
        };
        let mut all_cols = targets;
        all_cols.extend(search.iter().map(|s| s.set));
        if let Some(c) = &cycle {
            all_cols.extend([c.set, c.using]);
        }
        let ru = self.node(
            Op::RecursiveUnion {
                all,
                work,
                map,
                search,
                cycle,
            },
            vec![anchor, step],
            span,
        )?;
        // The Sort and Limit above the union, if any, lower over the RecursiveUnion and pass its SEARCH and
        // CYCLE columns on.
        self.nodes[u.0 as usize] = Some(ru);
        self.cols[u.0 as usize] = Some(all_cols);
        let n = self.rel(rel.inputs[0])?;
        Ok((n, self.cols_of(rel.inputs[0])))
    }

    /// A base table's `Scan`: its keys are the primary key and the unique and business keys whose columns are all
    /// NOT NULL, its `fds` the declared functional dependencies (DB 37 decision 48). `rowid` adds the row id.
    pub fn scan(
        &mut self,
        t: &crossdb_catalog::Table,
        rel: &bound::Rel,
        rowid: Option<&mut Option<ColId>>,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let table = qname(&t.name);
        let mut cols = Vec::new();
        for (c, b) in t.columns.iter().zip(&rel.columns) {
            let id = self.col(
                Column {
                    name: b.name.as_ref().map(|n| n.text.clone()).unwrap_or_default(),
                    ty: b.ty.clone(),
                    nullable: c.nullable,
                    collation: b
                        .collation
                        .as_ref()
                        .and_then(|x| x.name())
                        .map(str::to_owned),
                    base: Some((table.clone(), c.name.text.clone())),
                },
                span,
            )?;
            cols.push(id);
        }
        let set = |idx: &[usize]| ColSet::from_cols(idx.iter().map(|i| cols[*i]));
        let mut keys: Vec<ColSet> = Vec::new();
        let mut push = |k: ColSet| {
            if !keys.contains(&k) {
                keys.push(k);
            }
        };
        if let Some(pk) = &t.primary_key {
            push(set(&pk.columns));
        }
        for k in t.unique.iter().chain(&t.rule5.business_keys) {
            if k.columns.iter().all(|i| !t.columns[*i].nullable) {
                push(set(&k.columns));
            }
        }
        let fds = t
            .rule5
            .functional
            .iter()
            .map(|(a, b)| (set(a), set(b)))
            .collect();
        let rid = match rowid {
            Some(slot) => {
                let id = self.col(
                    Column {
                        name: "rowid".into(),
                        ty: Type::Int64,
                        nullable: false,
                        collation: None,
                        base: Some((table.clone(), "rowid".into())),
                    },
                    span,
                )?;
                *slot = Some(id);
                Some(id)
            }
            None => None,
        };
        let n = self.node(
            Op::Scan {
                table,
                cols: cols.clone(),
                rowid: rid,
                keys,
                fds,
            },
            vec![],
            span,
        )?;
        Ok((n, cols))
    }

    fn values(
        &mut self,
        rel: &bound::Rel,
        rows: usize,
        spans: &[crate::Span],
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let width = rel.columns.len();
        if rel.exprs.iter().any(|e| self.has_subquery(*e)) {
            return self.values_with_subqueries(rel, rows);
        }
        let mut cols = Vec::new();
        for c in &rel.columns {
            cols.push(self.new_col(c, span)?);
        }
        let mut out = Vec::new();
        for r in 0..rows {
            let mut row = Vec::new();
            for e in &rel.exprs[r * width..(r + 1) * width] {
                row.push(self.free_expr(*e)?);
            }
            out.push(row);
        }
        let n = self.node(
            Op::Values {
                cols: cols.clone(),
                rows: out,
            },
            vec![],
            span,
        )?;
        for (r, s) in spans.iter().enumerate() {
            self.spans.rows.insert((n, r), *s);
        }
        Ok((n, cols))
    }

    /// `VALUES` whose rows hold a subquery: each row is a `Project` over a one-row, no-column `Values`, so its
    /// subqueries become `Apply`s over that row, and the rows are a `UNION ALL`.
    fn values_with_subqueries(
        &mut self,
        rel: &bound::Rel,
        rows: usize,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let width = rel.columns.len();
        let mut branches = Vec::new();
        for r in 0..rows {
            let mut input = self.node(
                Op::Values {
                    cols: vec![],
                    rows: vec![vec![]],
                },
                vec![],
                span,
            )?;
            let mut out = Vec::new();
            for (e, c) in rel.exprs[r * width..(r + 1) * width]
                .iter()
                .zip(&rel.columns)
            {
                let x = self.expr(*e, &mut input)?;
                let col = self.new_col(c, span)?;
                out.push(OutItem { col, expr: Some(x) });
            }
            let p = self.node(Op::Project { out: out.clone() }, vec![input], span)?;
            branches.push((p, out));
        }
        let in_cols: Vec<ColId> = branches[0].1.iter().map(|o| o.col).collect();
        self.union_branches(branches, &in_cols, rel, span)
    }

    /// `WHERE`: a top-level `EXISTS`, `NOT EXISTS` or `IN` conjunct is a `semi` or `anti` `Apply`; the other
    /// conjuncts are one `Filter` above them.
    pub fn filter(&mut self, pred: BExpr, input: &mut NodeId) -> Result<()> {
        let span = self.bexpr(pred).span;
        let mut conjuncts = Vec::new();
        self.conjuncts(pred, &mut conjuncts);
        let mut rest = Vec::new();
        for c in conjuncts {
            if !self.semi_join(c, input)? {
                rest.push(c);
            }
        }
        let mut preds = Vec::new();
        for c in rest {
            preds.push(self.expr(c, input)?);
        }
        let pred = match preds.len() {
            0 => return Ok(()),
            1 => preds[0],
            _ => self.add(
                Expr::Call {
                    func: Func::And,
                    ty: Type::Boolean,
                    args: preds.into_iter().map(Arg::Expr).collect(),
                },
                pred,
            )?,
        };
        *input = self.node(Op::Filter { pred }, vec![*input], span)?;
        Ok(())
    }

    fn conjuncts(&self, e: BExpr, out: &mut Vec<BExpr>) {
        match &self.bexpr(e).kind {
            ExprKind::Op {
                op: BOp::And,
                args,
                negated: false,
            } => args.iter().for_each(|a| self.conjuncts(*a, out)),
            _ => out.push(e),
        }
    }

    /// A conjunct that is `EXISTS`, `NOT EXISTS` or `IN` as a `semi` or `anti` `Apply`; false for any other.
    fn semi_join(&mut self, c: BExpr, input: &mut NodeId) -> Result<bool> {
        use crossdb_ir::op::ApplyKind;
        let span = self.bexpr(c).span;
        let (kind, sub) = match &self.bexpr(c).kind {
            ExprKind::Subquery { .. } => (ApplyKind::Semi, c),
            ExprKind::Op {
                op: BOp::Not,
                args,
                negated: false,
            } if matches!(
                self.bexpr(args[0]).kind,
                ExprKind::Subquery {
                    kind: SubqueryKind::Exists,
                    ..
                }
            ) =>
            {
                (ApplyKind::Anti, args[0])
            }
            _ => return Ok(false),
        };
        let ExprKind::Subquery {
            kind: sk,
            rel,
            operand,
        } = self.bexpr(sub).kind.clone()
        else {
            return Ok(false);
        };
        let inner = match sk {
            SubqueryKind::Exists => self.rel(rel)?,
            SubqueryKind::In => {
                let mut inner = self.rel(rel)?;
                let c0 = *self
                    .outputs(inner)
                    .first()
                    .ok_or_else(|| internal(span, "IN over no column"))?;
                let x = operand.ok_or_else(|| internal(span, "IN with no operand"))?;
                let lhs = self.expr(x, &mut inner)?;
                let rhs = self.add(Expr::Col(c0), sub)?;
                // The binder unified the operand with the subquery's column; cast the column to that type.
                let want = self.ir.expr_type(lhs);
                let rhs = if self.ir.column(c0).ty == want {
                    rhs
                } else {
                    self.add(Expr::Cast { arg: rhs, ty: want }, sub)?
                };
                let pred = self.add(
                    Expr::Call {
                        func: Func::Eq,
                        ty: Type::Boolean,
                        args: vec![Arg::Expr(lhs), Arg::Expr(rhs)],
                    },
                    sub,
                )?;
                self.node(Op::Filter { pred }, vec![inner], span)?
            }
            _ => return Ok(false),
        };
        self.apply(kind, None, None, inner, input, span)?;
        Ok(true)
    }

    /// The expressions as output columns: a column of the input that isn't listed yet passes through, anything
    /// else is defined.
    fn project(
        &mut self,
        exprs: &[BExpr],
        rel: &bound::Rel,
        input: &mut NodeId,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let order = self.ir.node(*input).props.order.clone();
        let mut lowered = Vec::new();
        for e in exprs {
            lowered.push(self.expr(*e, input)?);
        }
        self.keep_order(order, input, rel.span)?;
        self.project_lowered(lowered, &rel.columns, *input, rel.span)
    }

    /// Sorts `input` again by `order` when the window calls and subqueries lowered over it lost that order: a
    /// `Window` or an `Apply` doesn't promise to keep it.
    fn keep_order(
        &mut self,
        order: Vec<crossdb_ir::op::SortKey>,
        input: &mut NodeId,
        span: crate::Span,
    ) -> Result<()> {
        if !order.is_empty() && !self.ir.node(*input).props.order.starts_with(&order) {
            *input = self.node(Op::Sort { keys: order }, vec![*input], span)?;
        }
        Ok(())
    }

    fn project_lowered(
        &mut self,
        lowered: Vec<ExprId>,
        columns: &[bound::Column],
        input: NodeId,
        span: crate::Span,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let visible = ColSet::from_cols(self.outputs(input));
        let mut out: Vec<OutItem> = Vec::new();
        let mut cols = Vec::new();
        for (i, x) in lowered.into_iter().enumerate() {
            // A column passes through under its own name; an alias defines a new column (`#b := #a`), so the
            // result's column names are the statement's.
            let name = columns[i]
                .name
                .as_ref()
                .map(|n| n.text.as_str())
                .unwrap_or("");
            let pass = match self.ir.expr(x) {
                Expr::Col(c)
                    if visible.contains(*c)
                        && !out.iter().any(|o| o.col == *c)
                        && self.ir.column(*c).name == name =>
                {
                    Some(*c)
                }
                _ => None,
            };
            let item = match pass {
                Some(c) => OutItem { col: c, expr: None },
                None => OutItem {
                    col: self.new_col(&columns[i], span)?,
                    expr: Some(x),
                },
            };
            cols.push(item.col);
            out.push(item);
        }
        // A change's target row id passes through every projection over its scan, up to the change.
        let mut through = cols.clone();
        for r in self.rowids.clone() {
            if visible.contains(r) && !through.contains(&r) {
                out.push(OutItem { col: r, expr: None });
                through.push(r);
            }
        }
        // A projection that passes its input's columns through in order is the input: a pipe's `FROM` and
        // `SELECT *` add none.
        if out.iter().all(|o| o.expr.is_none()) && through == self.outputs(input) {
            return Ok((input, cols));
        }
        let n = self.node(Op::Project { out }, vec![input], span)?;
        Ok((n, cols))
    }

    /// `EXTEND`: the input's columns, then the expressions, as one `Project`.
    fn extend(&mut self, rel: &bound::Rel) -> Result<(NodeId, Vec<ColId>)> {
        let mut input = self.rel(rel.inputs[0])?;
        let mut lowered = Vec::new();
        for c in self.cols_of(rel.inputs[0]) {
            lowered.push(
                self.ir
                    .add_expr(Expr::Col(c))
                    .map_err(|e| self.ir_err(e, rel.span))?,
            );
        }
        let order = self.ir.node(input).props.order.clone();
        for e in &rel.exprs {
            lowered.push(self.expr(*e, &mut input)?);
        }
        self.keep_order(order, &mut input, rel.span)?;
        self.project_lowered(lowered, &rel.columns, input, rel.span)
    }

    /// A window call as its own `Window` over `input`; `input` is that `Window` afterwards.
    pub fn window_call(&mut self, e: BExpr, input: &mut NodeId) -> Result<ColId> {
        let x = self.bexpr(e).clone();
        let ExprKind::Call {
            function,
            args,
            over: Some(w),
            ..
        } = &x.kind
        else {
            return Err(internal(x.span, "a window call that isn't one"));
        };
        let mut a = Vec::new();
        for y in args {
            a.push(self.expr(*y, input)?);
        }
        let mut partition = Vec::new();
        for p in &w.partition_by {
            partition.push(self.as_column(*p, input)?);
        }
        let keys: Vec<&bound::SortKey> = w.order_by.iter().collect();
        let order = self.sort_keys(&keys, input)?;
        let frame = match &w.frame {
            None => None,
            Some(f) => {
                let mut bound = |b: &bound::FrameBound| -> Result<FrameBound> {
                    Ok(match b {
                        bound::FrameBound::UnboundedPreceding => FrameBound::UnboundedPreceding,
                        bound::FrameBound::Preceding(e) => {
                            FrameBound::Preceding(self.expr(*e, input)?)
                        }
                        bound::FrameBound::CurrentRow => FrameBound::CurrentRow,
                        bound::FrameBound::Following(e) => {
                            FrameBound::Following(self.expr(*e, input)?)
                        }
                        bound::FrameBound::UnboundedFollowing => FrameBound::UnboundedFollowing,
                    })
                };
                let start = bound(&f.start)?;
                let end = bound(&f.end)?;
                Some(Frame {
                    units: match f.units {
                        bound::FrameUnits::Rows => FrameUnits::Rows,
                        bound::FrameUnits::Range => FrameUnits::Range,
                        bound::FrameUnits::Groups => FrameUnits::Groups,
                    },
                    start,
                    end,
                    exclude: f.exclude.map(|x| match x {
                        bound::FrameExclude::CurrentRow => FrameExclude::CurrentRow,
                        bound::FrameExclude::Group => FrameExclude::Group,
                        bound::FrameExclude::Ties => FrameExclude::Ties,
                    }),
                })
            }
        };
        let col = self.temp_col(self.ty(e), x.nullable, x.span)?;
        self.spans.calls.entry(col).or_insert(x.span);
        let call = WinCall {
            col,
            func: function.name.to_ascii_lowercase(),
            args: a,
            partition,
            order,
            frame,
        };
        *input = self.node(Op::Window { funcs: vec![call] }, vec![*input], x.span)?;
        Ok(col)
    }

    fn join(
        &mut self,
        rel: &bound::Rel,
        kind: BJoin,
        lateral: bool,
    ) -> Result<(NodeId, Vec<ColId>)> {
        use crossdb_ir::op::ApplyKind;
        let span = rel.span;
        let mut left = self.rel(rel.inputs[0])?;
        let mut right = self.rel(rel.inputs[1])?;
        let mut cols = self.cols_of(rel.inputs[0]);
        cols.extend(self.cols_of(rel.inputs[1]));
        // A right side that reads the left side's columns (`JSON_TABLE(t.doc …)`, `UNNEST(t.tags)`) is lateral
        // whether or not `LATERAL` is written.
        let reads_left = !self
            .ir
            .node(right)
            .props
            .outer
            .intersect(&ColSet::from_cols(self.outputs(left)))
            .is_empty();
        // A subquery in `ON` needs each pair of rows, which a `Join` condition can't run: an inner or left join
        // becomes an `Apply` of the right side filtered by `ON`, and a right join the same with the sides swapped.
        let on_subquery = rel.exprs.first().is_some_and(|e| self.has_subquery(*e));
        if on_subquery && kind == BJoin::Right {
            if let Some(on) = rel.exprs.first() {
                self.filter(*on, &mut left)?;
            }
            self.apply(ApplyKind::Left, None, None, left, &mut right, span)?;
            return Ok((right, cols));
        }
        if lateral || reads_left || (on_subquery && kind != BJoin::Full) {
            if let Some(on) = rel.exprs.first() {
                self.filter(*on, &mut right)?;
            }
            let k = match kind {
                BJoin::Left => ApplyKind::Left,
                BJoin::Inner | BJoin::Cross => ApplyKind::Inner,
                _ => return Err(internal(span, "a LATERAL join is inner, cross or left")),
            };
            self.apply(k, None, None, right, &mut left, span)?;
            return Ok((left, cols));
        }
        let k = match kind {
            BJoin::Inner => JoinKind::Inner,
            BJoin::Left => JoinKind::Left,
            BJoin::Right => JoinKind::Right,
            BJoin::Full => JoinKind::Full,
            BJoin::Cross => JoinKind::Cross,
        };
        let on = match rel.exprs.first() {
            Some(e) => Some(self.free_expr(*e)?),
            None => None,
        };
        let k = if on.is_none() { JoinKind::Cross } else { k };
        let n = self.node(Op::Join { kind: k, on }, vec![left, right], span)?;
        Ok((n, cols))
    }

    /// Whether a bound expression holds a subquery.
    fn has_subquery(&self, e: BExpr) -> bool {
        match &self.bexpr(e).kind {
            ExprKind::Subquery { .. } => true,
            ExprKind::Op { args, .. } => args.iter().any(|a| self.has_subquery(*a)),
            ExprKind::Call { args, filter, .. } => {
                args.iter().any(|a| self.has_subquery(*a))
                    || filter.is_some_and(|f| self.has_subquery(f))
            }
            ExprKind::Cast { expr, .. } | ExprKind::Collate(expr) => self.has_subquery(*expr),
            _ => false,
        }
    }

    fn aggregate(
        &mut self,
        rel: &bound::Rel,
        keys: usize,
        sets: &[Vec<usize>],
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let mut input = self.rel(rel.inputs[0])?;
        let mut group = Vec::new();
        for k in &rel.exprs[..keys] {
            group.push(self.as_column(*k, &mut input)?);
        }
        let mut aggs = Vec::new();
        let mut cols = group.clone();
        // `GROUPING(…)` calls: each one's column, bound call and argument key positions (DB 42 decision 14).
        let mut groupings: Vec<(ColId, BExpr, Vec<usize>)> = Vec::new();
        for (i, e) in rel.exprs[keys..].iter().enumerate() {
            let col = self.new_col(&rel.columns[keys + i], span)?;
            if let Some(args) = self.grouping_args(*e, &rel.exprs[..keys]) {
                groupings.push((col, *e, args));
            } else {
                aggs.push(self.agg_call(*e, col, &mut input)?);
            }
            cols.push(col);
        }
        let plain = sets.len() == 1 && sets[0].len() == keys;
        let grouping = if !plain && !groupings.is_empty() {
            Some(self.temp_col(Type::Int64, false, span)?)
        } else {
            None
        };
        let set_lists: Vec<Vec<usize>> = sets.to_vec();
        let sets = (!plain).then(|| {
            sets.iter()
                .map(|s| s.iter().map(|i| group[*i]).collect())
                .collect()
        });
        let agg_cols: Vec<ColId> = aggs.iter().map(|a| a.col).collect();
        let mut n = self.node(
            Op::Aggregate {
                group: group.clone(),
                sets,
                grouping,
                aggs,
            },
            vec![input],
            span,
        )?;
        if !groupings.is_empty() {
            // Each GROUPING value is a constant per grouping set, so a CASE over the grouping column's bitmask
            // (bit `keys - 1 - i` set when the set leaves key `i` out) gives it.
            let mut out: Vec<OutItem> = group
                .iter()
                .chain(&agg_cols)
                .map(|c| OutItem {
                    col: *c,
                    expr: None,
                })
                .collect();
            for (col, at, args) in &groupings {
                let value = |set: &[usize]| -> i32 {
                    let m = args.len();
                    let mut v = 0i32;
                    for (j, k) in args.iter().enumerate() {
                        if !set.contains(k) {
                            v |= 1 << (m - 1 - j);
                        }
                    }
                    v
                };
                let x = match grouping {
                    None => self.lit(Type::Int32, Some(Value::Int32(value(&set_lists[0]))), *at)?,
                    Some(g) => {
                        let gref = self.add(Expr::Col(g), *at)?;
                        let mut cargs = Vec::new();
                        for set in &set_lists {
                            let mut mask = 0i64;
                            for k in 0..keys {
                                if !set.contains(&k) {
                                    mask |= 1i64 << (keys - 1 - k);
                                }
                            }
                            let m = self.lit(Type::Int64, Some(Value::Int64(mask)), *at)?;
                            let c = self.call(
                                Func::Eq,
                                Type::Boolean,
                                vec![Arg::Expr(gref), Arg::Expr(m)],
                                *at,
                            )?;
                            let v = self.lit(Type::Int32, Some(Value::Int32(value(set))), *at)?;
                            cargs.push(Arg::Expr(c));
                            cargs.push(Arg::Expr(v));
                        }
                        self.call(Func::Case, Type::Int32, cargs, *at)?
                    }
                };
                out.push(OutItem {
                    col: *col,
                    expr: Some(x),
                });
            }
            n = self.node(Op::Project { out }, vec![n], span)?;
        }
        Ok((n, cols))
    }

    /// When `e` is a `GROUPING(…)` call, the positions in `keys` of its arguments (the binder replaced each with
    /// the key it names).
    fn grouping_args(&self, e: BExpr, keys: &[BExpr]) -> Option<Vec<usize>> {
        let bound::ExprKind::Call { function, args, .. } = &self.bexpr(e).kind else {
            return None;
        };
        if !std::ptr::eq(*function, &crossdb_bind::functions::GROUPING) {
            return None;
        }
        Some(
            args.iter()
                .map(|a| keys.iter().position(|k| k == a).unwrap_or(0))
                .collect(),
        )
    }

    fn sort(&mut self, rel: &bound::Rel) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let RelOp::Sort(dirs) = &rel.op else {
            unreachable!()
        };
        let mut input = self.rel(rel.inputs[0])?;
        let cols = self.cols_of(rel.inputs[0]);
        let keys: Vec<bound::SortKey> = rel
            .exprs
            .iter()
            .zip(dirs)
            .map(|(e, (asc, nf))| bound::SortKey {
                expr: *e,
                ascending: *asc,
                nulls_first: *nf,
            })
            .collect();
        let refs: Vec<&bound::SortKey> = keys.iter().collect();
        let keys = self.sort_keys(&refs, &mut input)?;
        let mut n = self.node(Op::Sort { keys }, vec![input], span)?;
        if self.outputs(n) != cols {
            let out = cols
                .iter()
                .map(|c| OutItem {
                    col: *c,
                    expr: None,
                })
                .collect();
            n = self.node(Op::Project { out }, vec![n], span)?;
        }
        Ok((n, cols))
    }

    fn setop(
        &mut self,
        rel: &bound::Rel,
        kind: BSet,
        all: bool,
        pairs: &[(Option<usize>, Option<usize>)],
    ) -> Result<(NodeId, Vec<ColId>)> {
        let (inputs, targets, map) = self.aligned(rel, &|side, k| {
            if side == 0 { pairs[k].0 } else { pairs[k].1 }
        })?;
        let kind = match kind {
            BSet::Union => SetKind::Union,
            BSet::Intersect => SetKind::Intersect,
            BSet::Except => SetKind::Except,
        };
        let n = self.node(Op::SetOp { kind, all, map }, inputs, rel.span)?;
        Ok((n, targets))
    }

    /// The pipe's `IF`: a `Choose` over its branches, the last one the `ELSE`.
    fn choose(&mut self, rel: &bound::Rel) -> Result<(NodeId, Vec<ColId>)> {
        let mut when = Vec::new();
        for c in &rel.exprs {
            when.push(self.free_expr(*c)?);
        }
        let (inputs, targets, map) = self.aligned(rel, &|_, k| Some(k))?;
        let n = self.node(Op::Choose { when, map }, inputs, rel.span)?;
        Ok((n, targets))
    }

    /// The inputs of a set operation or `Choose`, each with its columns in output order: `pick(input, k)` is the
    /// position of output column `k` in that input, or none for a null. A column of another type is cast, through a
    /// `Project`. Gives the inputs, the output columns and the map.
    fn aligned(
        &mut self,
        rel: &bound::Rel,
        pick: &dyn Fn(usize, usize) -> Option<usize>,
    ) -> Result<(Vec<NodeId>, Vec<ColId>, Vec<SetMap>)> {
        let span = rel.span;
        let mut targets = Vec::new();
        for c in &rel.columns {
            targets.push(self.new_col(c, span)?);
        }
        let mut inputs = Vec::new();
        let mut sources: Vec<Vec<ColId>> = vec![Vec::new(); targets.len()];
        for (side, r) in rel.inputs.iter().enumerate() {
            let mut n = self.rel(*r)?;
            let cols = self.cols_of(*r);
            let mut out = Vec::new();
            let mut changed = false;
            for (k, target) in rel.columns.iter().enumerate() {
                let item = match pick(side, k) {
                    Some(i) if self.ir.column(cols[i]).ty == target.ty => OutItem {
                        col: cols[i],
                        expr: None,
                    },
                    Some(i) => {
                        changed = true;
                        let a = self.ir_expr(Expr::Col(cols[i]), span)?;
                        let x = self.ir_expr(
                            Expr::Cast {
                                arg: a,
                                ty: target.ty.clone(),
                            },
                            span,
                        )?;
                        OutItem {
                            col: self.new_col(target, span)?,
                            expr: Some(x),
                        }
                    }
                    None => {
                        changed = true;
                        let x = self.ir_expr(
                            Expr::Lit {
                                ty: target.ty.clone(),
                                value: None,
                            },
                            span,
                        )?;
                        OutItem {
                            col: self.new_col(target, span)?,
                            expr: Some(x),
                        }
                    }
                };
                sources[k].push(item.col);
                out.push(item);
            }
            if changed || self.outputs(n) != out.iter().map(|o| o.col).collect::<Vec<_>>() {
                n = self.node(Op::Project { out }, vec![n], span)?;
            }
            inputs.push(n);
        }
        let map = targets
            .iter()
            .zip(sources)
            .map(|(t, s)| SetMap {
                sources: s,
                target: *t,
            })
            .collect();
        Ok((inputs, targets, map))
    }

    /// Adds an IR expression that has no bound expression.
    pub fn ir_expr(&mut self, e: Expr, span: crate::Span) -> Result<ExprId> {
        let id = self.ir.add_expr(e).map_err(|x| self.ir_err(x, span))?;
        self.spans.exprs.entry(id).or_insert(span);
        Ok(id)
    }

    fn unnest(
        &mut self,
        rel: &bound::Rel,
        ordinality: bool,
        outer: bool,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let (mut input, mut cols) = match rel.inputs.first() {
            Some(i) => (self.rel(*i)?, self.cols_of(*i)),
            None => (
                self.node(
                    Op::Values {
                        cols: vec![],
                        rows: vec![vec![]],
                    },
                    vec![],
                    span,
                )?,
                vec![],
            ),
        };
        let base = cols.len();
        let src = self.expr(rel.exprs[0], &mut input)?;
        let elem = self.new_col(&rel.columns[base], span)?;
        cols.push(elem);
        let ord = if ordinality {
            let c = self.new_col(&rel.columns[base + 1], span)?;
            cols.push(c);
            Some(c)
        } else {
            None
        };
        let n = self.node(
            Op::Unnest {
                src,
                elem,
                ordinality: ord,
                outer,
            },
            vec![input],
            span,
        )?;
        Ok((n, cols))
    }
}

/// The bound operator's name, for messages.
fn op_word(op: &RelOp) -> String {
    let d = format!("{op:?}");
    d.split([' ', '{', '(']).next().unwrap_or("").to_string()
}
