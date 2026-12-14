//! The columns a statement reads, for `SELECT` privileges (JAM-1057 decision 25ca).
//!
//! `FROM t` makes every column of `t` visible, but a statement needs `SELECT` only on the columns it reads. After
//! binding, this pass walks the tree from its results down: a relation's demanded columns demand the input columns
//! and expressions they come from, and every expression a live relation evaluates demands the columns it names. A
//! scanned table then needs `SELECT` on each demanded column, or on the table alone when its rows are observed but
//! no column is read (`FROM t |> AGGREGATE COUNT(*)`). Rows only changed, not read (`FROM t |> DELETE`), need no
//! `SELECT`.

use crate::bound::{Action, ExprId, ExprKind, FrameBound, ObjectRef, RelId, RelOp, Tree};

use super::Binder;

/// What the pass knows about each relation.
struct Demand {
    live: Vec<bool>,
    /// The rows are observed: by a result, a predicate, a subquery or a consumer that reads them.
    rows: Vec<bool>,
    cols: Vec<Vec<bool>>,
    changed: bool,
}

impl Demand {
    fn live(&mut self, r: RelId) {
        let i = r.0 as usize;
        if !self.live[i] {
            self.live[i] = true;
            self.changed = true;
        }
    }

    fn rows(&mut self, r: RelId) {
        self.live(r);
        let i = r.0 as usize;
        if !self.rows[i] {
            self.rows[i] = true;
            self.changed = true;
        }
    }

    fn col(&mut self, r: RelId, index: usize) {
        self.live(r);
        let c = &mut self.cols[r.0 as usize];
        if let Some(d) = c.get_mut(index)
            && !*d
        {
            *d = true;
            self.changed = true;
        }
    }

    /// Every column and the rows of `r`.
    fn all(&mut self, r: RelId) {
        self.rows(r);
        for i in 0..self.cols[r.0 as usize].len() {
            self.col(r, i);
        }
    }
}

/// Demands what expression `e` reads.
fn expr(tree: &Tree, e: ExprId, d: &mut Demand) {
    let x = tree.expr(e);
    match &x.kind {
        ExprKind::Literal(_) | ExprKind::Param(_) | ExprKind::Current | ExprKind::Local { .. } => {}
        ExprKind::Column { rel, index, .. } | ExprKind::PatternColumn { rel, index, .. } => {
            d.col(*rel, *index)
        }
        ExprKind::Op { args, .. } => args.iter().for_each(|a| expr(tree, *a, d)),
        ExprKind::Call {
            args,
            filter,
            order_by,
            within,
            over,
            ..
        } => {
            args.iter().for_each(|a| expr(tree, *a, d));
            filter.iter().for_each(|f| expr(tree, *f, d));
            order_by
                .iter()
                .chain(within)
                .for_each(|k| expr(tree, k.expr, d));
            if let Some(w) = over {
                w.partition_by.iter().for_each(|p| expr(tree, *p, d));
                w.order_by.iter().for_each(|k| expr(tree, k.expr, d));
                if let Some(f) = &w.frame {
                    for b in [&f.start, &f.end] {
                        if let FrameBound::Preceding(v) | FrameBound::Following(v) = b {
                            expr(tree, *v, d);
                        }
                    }
                }
            }
        }
        ExprKind::Cast { expr: inner, .. } | ExprKind::Collate(inner) => expr(tree, *inner, d),
        ExprKind::Subquery { rel, operand, .. } => {
            d.all(*rel);
            operand.iter().for_each(|o| expr(tree, *o, d));
        }
    }
}

/// Propagates `r`'s demand to its inputs and expressions.
fn rel(tree: &Tree, r: RelId, d: &mut Demand) {
    let i = r.0 as usize;
    let node = tree.rel(r);
    let rows = d.rows[i];
    let out = d.cols[i].clone();
    let any_out = out.iter().any(|c| *c);
    let pass = |d: &mut Demand, input: RelId, offset: usize, len: usize| {
        if rows {
            d.rows(input);
        } else {
            d.live(input);
        }
        for (k, _) in out
            .iter()
            .enumerate()
            .skip(offset)
            .take(len)
            .filter(|(_, c)| **c)
        {
            d.col(input, k - offset);
        }
    };
    match &node.op {
        // A leaf: its demand is read by [`Binder::record_reads`].
        RelOp::Table(_) | RelOp::OneRow | RelOp::Values { .. } if node.inputs.is_empty() => {
            node.exprs.iter().for_each(|e| expr(tree, *e, d));
        }
        // Rows pass through unchanged; the expressions are predicates, keys or counts.
        RelOp::Filter | RelOp::Sort(_) | RelOp::Limit { .. } if node.inputs.len() == 1 => {
            let input = node.inputs[0];
            pass(d, input, 0, out.len());
            if matches!(node.op, RelOp::Filter) {
                // A predicate observes the rows it keeps.
                d.rows(input);
            }
            node.exprs.iter().for_each(|e| expr(tree, *e, d));
        }
        RelOp::Project { distinct: false }
            if node.inputs.len() == 1 && node.exprs.len() == out.len() =>
        {
            pass(d, node.inputs[0], 0, 0);
            for (k, e) in node.exprs.iter().enumerate() {
                if out[k] {
                    expr(tree, *e, d);
                }
            }
        }
        // Every output is computed from the expressions, over every input row.
        RelOp::Project { distinct: true } | RelOp::Aggregate { .. } if node.inputs.len() == 1 => {
            d.rows(node.inputs[0]);
            node.exprs.iter().for_each(|e| expr(tree, *e, d));
        }
        RelOp::Extend if node.inputs.len() == 1 => {
            let input = node.inputs[0];
            let n = d.cols[input.0 as usize].len();
            if n + node.exprs.len() == out.len() {
                pass(d, input, 0, n);
                for (k, e) in node.exprs.iter().enumerate() {
                    if out[n + k] {
                        expr(tree, *e, d);
                    }
                }
            } else {
                d.all(input);
                node.exprs.iter().for_each(|e| expr(tree, *e, d));
            }
        }
        RelOp::Join { .. } if node.inputs.len() == 2 => {
            let (l, rt) = (node.inputs[0], node.inputs[1]);
            let n = d.cols[l.0 as usize].len();
            pass(d, l, 0, n);
            pass(d, rt, n, out.len() - n.min(out.len()));
            // The join condition observes both sides' rows.
            d.rows(l);
            d.rows(rt);
            node.exprs.iter().for_each(|e| expr(tree, *e, d));
        }
        // A change reads only what its expressions name, and the changed rows when they are returned.
        RelOp::Delete { .. } | RelOp::Update { .. } if node.inputs.len() == 1 => {
            let input = node.inputs[0];
            if any_out {
                d.all(input);
            } else if rows {
                d.rows(input);
            } else {
                d.live(input);
            }
            node.exprs.iter().for_each(|e| expr(tree, *e, d));
        }
        // Everything else reads every input column.
        _ => {
            node.inputs.iter().for_each(|x| d.all(*x));
            node.exprs.iter().for_each(|e| expr(tree, *e, d));
        }
    }
}

impl Binder<'_> {
    /// Records `SELECT` on what the statement reads, from its root and results (decision 25ca).
    pub(crate) fn record_reads(&mut self, root: Option<RelId>, results: &[RelId]) {
        let tree = &self.tree;
        let n = tree.rels.len();
        let mut d = Demand {
            live: vec![false; n],
            rows: vec![false; n],
            cols: tree
                .rels
                .iter()
                .map(|r| vec![false; r.columns.len()])
                .collect(),
            changed: true,
        };
        if let Some(r) = root {
            d.live(r);
        }
        results.iter().for_each(|r| d.all(*r));
        while d.changed {
            d.changed = false;
            for i in (0..n).rev() {
                if d.live[i] {
                    rel(tree, RelId(i as u32), &mut d);
                }
            }
        }
        let mut needs = Vec::new();
        for (i, r) in tree.rels.iter().enumerate() {
            let RelOp::Table(t) = &r.op else { continue };
            if !d.live[i] {
                continue;
            }
            let read: Vec<String> = r
                .columns
                .iter()
                .zip(&d.cols[i])
                .filter(|(_, c)| **c)
                .filter_map(|(c, _)| c.name.as_ref().map(|n| n.text.clone()))
                .collect();
            let object = ObjectRef::Table(t.name.to_string());
            if read.is_empty() {
                if d.rows[i] {
                    needs.push((object, vec![], r.span));
                }
            } else {
                needs.extend(read.into_iter().map(|c| (object.clone(), vec![c], r.span)));
            }
        }
        for (object, columns, span) in needs {
            self.need(object, Action::Select, columns, span);
        }
    }
}
