//! Where a bound relation's output column comes from: the table column it is read straight from, if any. Used by
//! the `returns` check (decision 18) and by the join rule of restricted declarative CrossQL (decision 9).

use std::sync::Arc;

use crossdb_bind::bound::{ExprKind, RelId, RelOp, Tree};
use crossdb_catalog::Table;

/// The table and column position that output column `col` of `rel` is read straight from: passed through filters,
/// sorts, limits, joins and `EXTEND`, or picked by a projection with a plain column reference. `None` for any
/// computed, renamed-by-expression, aggregated or otherwise derived column.
pub fn origin(tree: &Tree, rel: RelId, col: usize) -> Option<(Arc<Table>, usize)> {
    let r = &tree.rels[rel.0 as usize];
    match &r.op {
        RelOp::Table(t) => (col < t.columns.len()).then(|| (t.clone(), col)),
        RelOp::Filter | RelOp::Sort(_) | RelOp::Limit { .. } => {
            origin(tree, *r.inputs.first()?, col)
        }
        RelOp::Extend => {
            let input = *r.inputs.first()?;
            let n = tree.rels[input.0 as usize].columns.len();
            if col < n {
                origin(tree, input, col)
            } else {
                None
            }
        }
        RelOp::Join { .. } => {
            let left = *r.inputs.first()?;
            let right = *r.inputs.get(1)?;
            let n = tree.rels[left.0 as usize].columns.len();
            if col < n {
                origin(tree, left, col)
            } else {
                origin(tree, right, col - n)
            }
        }
        RelOp::Project { .. } => {
            let e = &tree.exprs[r.exprs.get(col)?.0 as usize];
            match e.kind {
                ExprKind::Column {
                    levels: 0,
                    rel,
                    index,
                } => origin(tree, rel, index),
                _ => None,
            }
        }
        _ => None,
    }
}
