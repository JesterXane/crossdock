//! Data change (wiki: CrossDB-IR-Text-Format, "Lowering", "Data change, schema and sessions"): `INSERT`,
//! `UPDATE`, `DELETE`, `MERGE` and `TRUNCATE`. `UPDATE`, `DELETE` and `MERGE` read their target through a `Scan`
//! with its `rowid`.

use std::sync::Arc;

use crossdb_bind::bound::{
    self, ExprKind, MergeAction as BAction, Op as BOp, RelId, RelOp, SetItem,
};
use crossdb_catalog::Table;
use crossdb_ir::expr::Arg;
use crossdb_ir::op::{MergeAction, MergeWhen, OutItem};
use crossdb_ir::{ColId, Expr, ExprId, Func, NodeId, Op};
use crossdb_types::ty::Type;

use crate::{Lowerer, Result, internal, qname};

impl Lowerer<'_> {
    /// `|> INSERT INTO t (...)`. A `Project` gives every column of `t` a column whose `base` is that table column:
    /// the given value for a named column, a typed null for the others. Only the named columns are in `map`, so the
    /// table supplies the others' defaults, identities and generated values, and `returning` reads each row as
    /// written (decision 25s).
    pub(crate) fn insert(
        &mut self,
        rel: &bound::Rel,
        t: &Table,
        columns: &[usize],
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let input = self.rel(rel.inputs[0])?;
        let cols = self.cols_of(rel.inputs[0]);
        let table = qname(&t.name);
        let mut out = Vec::new();
        let mut written = Vec::new();
        let mut map = Vec::new();
        for (k, c) in t.columns.iter().enumerate() {
            let given = columns.iter().position(|x| *x == k);
            let x = match given {
                Some(i) => {
                    let x = self.ir_expr(Expr::Col(cols[i]), span)?;
                    self.cast_to(x, &c.ty, span)?
                }
                None => self.ir_expr(
                    Expr::Lit {
                        ty: c.ty.clone(),
                        value: None,
                    },
                    span,
                )?,
            };
            let col = self.col(
                crossdb_ir::Column {
                    name: c.name.text.clone(),
                    ty: c.ty.clone(),
                    nullable: c.nullable,
                    collation: rel
                        .columns
                        .get(k)
                        .and_then(|b| b.collation.as_ref())
                        .and_then(|x| x.name())
                        .map(str::to_owned),
                    base: Some((table.clone(), c.name.text.clone())),
                },
                span,
            )?;
            out.push(OutItem { col, expr: Some(x) });
            written.push(col);
            if given.is_some() {
                map.push((col, c.name.text.clone()));
            }
        }
        let p = self.node(Op::Project { out }, vec![input], span)?;
        let n = self.node(
            Op::Insert {
                table,
                map,
                returning: pass(&written),
            },
            vec![p],
            span,
        )?;
        Ok((n, written))
    }

    /// `|> UPSERT INTO t [ON KEY (...)]`: a `Merge` of the input into `t` on the key. A matched row takes the
    /// input's other columns; an unmatched one is inserted.
    pub(crate) fn upsert(
        &mut self,
        rel: &bound::Rel,
        t: &Arc<Table>,
        columns: &[usize],
        key: &[usize],
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let source = self.rel(rel.inputs[0])?;
        let src = self.cols_of(rel.inputs[0]);
        let trel = crate::graph::table_rel(t, span);
        let mut rowid = None;
        let (target, tcols) = self.scan(t, &trel, Some(&mut rowid))?;
        let rowid = rowid.ok_or_else(|| internal(span, "a scan without its row id"))?;
        let mut conj = Vec::new();
        for &k in key {
            let i = columns
                .iter()
                .position(|c| *c == k)
                .ok_or_else(|| internal(span, "UPSERT without a key column"))?;
            let a = self.ir_expr(Expr::Col(tcols[k]), span)?;
            let b = self.ir_expr(Expr::Col(src[i]), span)?;
            let b = self.cast_to(b, &t.columns[k].ty, span)?;
            conj.push(self.ir_expr(
                Expr::Call {
                    func: Func::Eq,
                    ty: Type::Boolean,
                    args: vec![Arg::Expr(a), Arg::Expr(b)],
                },
                span,
            )?);
        }
        let on = match conj.len() {
            0 => return Err(internal(span, "UPSERT with no key")),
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
        let mut update = Vec::new();
        let mut insert = Vec::new();
        for (i, k) in columns.iter().enumerate() {
            let name = t.columns[*k].name.text.clone();
            let x = self.ir_expr(Expr::Col(src[i]), span)?;
            let x = self.cast_to(x, &t.columns[*k].ty, span)?;
            if !key.contains(k) {
                update.push((name.clone(), x));
            }
            insert.push((name, x));
        }
        let mut when = Vec::new();
        if !update.is_empty() {
            when.push(MergeWhen {
                matched: true,
                cond: None,
                action: MergeAction::Update(update),
            });
        }
        when.push(MergeWhen {
            matched: false,
            cond: None,
            action: MergeAction::Insert(insert),
        });
        let n = self.node(
            Op::Merge {
                table: qname(&t.name),
                rowid,
                on,
                when,
                returning: pass(&tcols),
            },
            vec![target, source],
            span,
        )?;
        Ok((n, tcols))
    }

    /// The target's `Scan` with its `rowid`, lowered ahead of the relation `r` that reads it. The scan is the
    /// table relation under `r`'s first inputs.
    fn target(&mut self, r: RelId) -> Result<ColId> {
        let mut at = r;
        loop {
            let rel = self.st.tree.rel(at).clone();
            if let RelOp::Table(t) = &rel.op {
                let mut rowid = None;
                let (n, cols) = self.scan(t, &rel, Some(&mut rowid))?;
                self.rowids.extend(rowid);
                self.nodes[at.0 as usize] = Some(n);
                self.cols[at.0 as usize] = Some(cols);
                return rowid.ok_or_else(|| internal(rel.span, "a target scan without a row id"));
            }
            at = *rel
                .inputs
                .first()
                .ok_or_else(|| internal(rel.span, "data change without its target table"))?;
        }
    }

    pub(crate) fn update(
        &mut self,
        rel: &bound::Rel,
        t: &Arc<Table>,
        set: &[SetItem],
    ) -> Result<(NodeId, Vec<ColId>)> {
        let rowid = self.target(rel.inputs[0])?;
        let mut input = self.rel(rel.inputs[0])?;
        let target_cols = self.target_cols(rel.inputs[0]);
        let set = self.set_items(t, set, &target_cols, &mut input, rel.span)?;
        let n = self.node(
            Op::Update {
                table: qname(&t.name),
                rowid,
                set,
                returning: pass(&target_cols),
            },
            vec![input],
            rel.span,
        )?;
        Ok((n, target_cols))
    }

    /// The IR columns of the target table's scan under `r`.
    fn target_cols(&self, r: RelId) -> Vec<ColId> {
        let mut at = r;
        loop {
            let rel = self.st.tree.rel(at);
            if let RelOp::Table(_) = rel.op {
                return self.cols_of(at);
            }
            match rel.inputs.first() {
                Some(i) => at = *i,
                None => return Vec::new(),
            }
        }
    }

    /// `SET` clauses as `column := e` pairs: a path is `doc_set` (decision 52), and a row value is split into its
    /// columns (decision 53).
    fn set_items(
        &mut self,
        t: &Table,
        items: &[SetItem],
        target_cols: &[ColId],
        input: &mut NodeId,
        span: crate::Span,
    ) -> Result<Vec<(String, ExprId)>> {
        let mut out = Vec::new();
        for s in items {
            let name = |k: usize| t.columns[k].name.text.clone();
            if s.columns.len() == 1 && s.path.is_empty() {
                out.push((name(s.columns[0]), self.expr(s.value, input)?));
                continue;
            }
            if s.columns.len() == 1 {
                let k = s.columns[0];
                let ty = t.columns[k].ty.clone();
                let doc = self.ir_expr(Expr::Col(target_cols[k]), span)?;
                let mut args = vec![Arg::Expr(doc)];
                args.extend(s.path.iter().map(|p| Arg::Name(p.clone())));
                args.push(Arg::Expr(self.expr(s.value, input)?));
                let x = self.ir_expr(
                    Expr::Call {
                        func: Func::DocSet,
                        ty,
                        args,
                    },
                    span,
                )?;
                out.push((name(k), x));
                continue;
            }
            let v = self.bexpr(s.value).clone();
            if let ExprKind::Op {
                op: BOp::Row, args, ..
            } = &v.kind
            {
                if args.len() != s.columns.len() {
                    return Err(internal(v.span, "a row of another width than its targets"));
                }
                for (k, a) in s.columns.iter().zip(args) {
                    let x = self.expr(*a, input)?;
                    out.push((name(*k), self.cast_to(x, &t.columns[*k].ty, span)?));
                }
                continue;
            }
            // Another row value, computed once, then read field by field.
            let row = self.as_column(s.value, input)?;
            let Type::Row(fields) = self.ir.column(row).ty.clone() else {
                return Err(internal(v.span, "SET (a, b) = a value that isn't a row"));
            };
            if fields.len() != s.columns.len() {
                return Err(internal(v.span, "a row of another width than its targets"));
            }
            for (k, (f, fty)) in s.columns.iter().zip(fields) {
                let r = self.ir_expr(Expr::Col(row), span)?;
                let x = self.ir_expr(
                    Expr::Call {
                        func: Func::Member,
                        ty: fty,
                        args: vec![Arg::Expr(r), Arg::Name(f)],
                    },
                    span,
                )?;
                out.push((name(*k), self.cast_to(x, &t.columns[*k].ty, span)?));
            }
        }
        Ok(out)
    }

    /// `x`, cast to `ty` when it is of another type: a row's elements are stored in columns of their own types.
    fn cast_to(&mut self, x: ExprId, ty: &Type, span: crate::Span) -> Result<ExprId> {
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

    pub(crate) fn delete(&mut self, rel: &bound::Rel, t: &Table) -> Result<(NodeId, Vec<ColId>)> {
        let rowid = self.target(rel.inputs[0])?;
        let input = self.rel(rel.inputs[0])?;
        let target_cols = self.target_cols(rel.inputs[0]);
        let n = self.node(
            Op::Delete {
                table: qname(&t.name),
                rowid,
                returning: pass(&target_cols),
            },
            vec![input],
            rel.span,
        )?;
        Ok((n, target_cols))
    }

    pub(crate) fn truncate(&mut self, rel: &bound::Rel, t: &Table) -> Result<(NodeId, Vec<ColId>)> {
        let n = self.node(
            Op::Truncate {
                tables: vec![qname(&t.name)],
            },
            vec![],
            rel.span,
        )?;
        Ok((n, vec![]))
    }

    /// `MERGE`: the bound tree's full join of target and source is the `Merge`'s two inputs and its `on`.
    pub(crate) fn merge(
        &mut self,
        rel: &bound::Rel,
        t: &Arc<Table>,
        on: bound::ExprId,
        whens: &[bound::MergeWhen],
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let join = self.st.tree.rel(rel.inputs[0]).clone();
        let rowid = self.target(join.inputs[0])?;
        let target = self.rel(join.inputs[0])?;
        let target_cols = self.cols_of(join.inputs[0]);
        let source = self.rel(join.inputs[1])?;
        let on = self.free_expr(on)?;
        let mut when = Vec::new();
        for w in whens {
            let cond = match w.cond {
                Some(c) => Some(self.free_expr(c)?),
                None => None,
            };
            let action = match &w.action {
                BAction::Delete => MergeAction::Delete,
                BAction::Update(items) => {
                    // A MERGE action has no input of its own to put an Apply under.
                    let mut scratch = source;
                    let set = self.set_items(t, items, &target_cols, &mut scratch, span)?;
                    if scratch != source {
                        return Err(internal(span, "a subquery in a MERGE action"));
                    }
                    MergeAction::Update(set)
                }
                BAction::Insert { columns, values } => {
                    let mut set = Vec::new();
                    for (i, k) in columns.iter().enumerate() {
                        let c = &t.columns[*k];
                        let x = match values {
                            Some(vs) => self.free_expr(vs[i])?,
                            None => self.ir_expr(
                                Expr::Call {
                                    func: Func::Default,
                                    ty: c.ty.clone(),
                                    args: vec![],
                                },
                                span,
                            )?,
                        };
                        set.push((c.name.text.clone(), x));
                    }
                    MergeAction::Insert(set)
                }
            };
            when.push(MergeWhen {
                matched: w.matched,
                cond,
                action,
            });
        }
        let n = self.node(
            Op::Merge {
                table: qname(&t.name),
                rowid,
                on,
                when,
                returning: pass(&target_cols),
            },
            vec![target, source],
            span,
        )?;
        // Decision 25dc: a source row matching a target row twice is about the whole source pipeline.
        let source_span = self.chain_span(join.inputs[1]);
        self.spans.nodes.insert(n, source_span);
        Ok((n, target_cols))
    }
}

impl Lowerer<'_> {
    /// The text a rel and every rel under it cover.
    fn chain_span(&self, r: bound::RelId) -> crate::Span {
        let rel = self.st.tree.rel(r);
        rel.inputs
            .iter()
            .fold(rel.span, |s, i| s.to(self.chain_span(*i)))
    }
}

/// Columns passed through a change's `returning` as they are: a column of the changed table reads the row as
/// written (wiki CrossDB-IR-Text-Format, "Data change").
fn pass(cols: &[ColId]) -> Vec<OutItem> {
    cols.iter()
        .map(|c| OutItem {
            col: *c,
            expr: None,
        })
        .collect()
}
