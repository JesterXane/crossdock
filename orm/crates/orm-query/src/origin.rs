//! Where a bound relation's output column comes from: the table column it is read straight from, if any. Used by
//! the `returns` check (decision 18) and by the join rule of restricted declarative CrossQL (decision 9).

use std::sync::Arc;

use crossdb_bind::bound::{ExprKind, RelId, RelOp, Tree};
use crossdb_catalog::Table;

/// The table and column position that output column `col` of `rel` is read straight from: passed through filters,
/// sorts, limits, joins and `EXTEND`, or picked by a projection with a plain column reference. `None` for any
/// computed, renamed-by-expression, aggregated or otherwise derived column.
pub fn origin(tree: &Tree, rel: RelId, col: usize) -> Option<(Arc<Table>, usize)> {
    let (r, c) = source(tree, rel, col)?;
    match &tree.rels[r.0 as usize].op {
        RelOp::Table(t) => Some((t.clone(), c)),
        _ => None,
    }
}

/// Like [`origin`], but the table scan itself: the `RelOp::Table` relation the column is read from, and its position.
pub fn source(tree: &Tree, rel: RelId, col: usize) -> Option<(RelId, usize)> {
    let r = &tree.rels[rel.0 as usize];
    match &r.op {
        RelOp::Table(t) => (col < t.columns.len()).then_some((rel, col)),
        RelOp::Filter | RelOp::Sort(_) | RelOp::Limit { .. } => {
            source(tree, *r.inputs.first()?, col)
        }
        RelOp::Extend => {
            let input = *r.inputs.first()?;
            let n = tree.rels[input.0 as usize].columns.len();
            if col < n {
                source(tree, input, col)
            } else {
                None
            }
        }
        RelOp::Join { .. } => {
            let left = *r.inputs.first()?;
            let right = *r.inputs.get(1)?;
            let n = tree.rels[left.0 as usize].columns.len();
            if col < n {
                source(tree, left, col)
            } else {
                source(tree, right, col - n)
            }
        }
        RelOp::Project { .. } => {
            let e = &tree.exprs[r.exprs.get(col)?.0 as usize];
            match e.kind {
                ExprKind::Column {
                    levels: 0,
                    rel,
                    index,
                } => source(tree, rel, index),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether `target` is `rel` or one of its inputs, at any depth.
pub fn contains(tree: &Tree, rel: RelId, target: RelId) -> bool {
    rel == target
        || tree.rels[rel.0 as usize]
            .inputs
            .iter()
            .any(|&i| contains(tree, i, target))
}

/// The one table a relation reads, through filters, sorts, limits, `EXTEND` and projections of plain column
/// references; `None` for anything else.
pub fn single_table(tree: &Tree, rel: RelId) -> Option<RelId> {
    let r = &tree.rels[rel.0 as usize];
    match &r.op {
        RelOp::Table(_) => Some(rel),
        RelOp::Filter | RelOp::Sort(_) | RelOp::Limit { .. } | RelOp::Extend => {
            single_table(tree, *r.inputs.first()?)
        }
        RelOp::Project { .. }
            if r.exprs.iter().all(|&e| {
                matches!(
                    tree.exprs[e.0 as usize].kind,
                    ExprKind::Column { levels: 0, .. }
                )
            }) =>
        {
            single_table(tree, *r.inputs.first()?)
        }
        _ => None,
    }
}
