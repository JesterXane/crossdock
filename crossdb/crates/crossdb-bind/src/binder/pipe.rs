//! Pipe steps: each step reads only its input's columns (`CQ-PIPE-0002`), terminal steps come last, and change
//! steps stay in the statement's own pipeline, one change per statement (decisions 25s, 25t, 25bg).

use std::collections::BTreeSet;
use std::sync::Arc;

use crossdb_catalog::{Ident, Table};
use crossdb_crossql::ast::{self, PipeStep};
use crossdb_crossql::keywords::Kw;
use crossdb_crossql::literal;
use crossdb_crossql::span::Span;
use crossdb_types::ty::Type;

use super::{Binder, Cte, Cx, Result, Scope, ident, name};
use crate::bound::{
    Action, Column, ExprId, ExprKind, JoinKind, MatchRecognizeDetail, ObjectRef, RelId, RelOp,
    RowsPerMatch, SetKind, UnpivotGroup,
};
use crate::error::Code;
use crate::types::{self, Ty};

impl Binder<'_> {
    /// Applies `steps` to `input`. `top`: the statement's own pipeline, where terminal steps are allowed last and
    /// change steps are allowed. A `|> USE` inside lasts until the pipeline ends.
    pub fn pipes(&mut self, input: RelId, steps: &[ast::Id<PipeStep>], top: bool) -> Result<RelId> {
        let saved_graph = self.use_graph.clone();
        let saved_current = self.current.clone();
        let mut rel = input;
        let mut pushed = 0;
        let mut out = Ok(());
        let main = top && self.depth == 0;
        for (i, s) in steps.iter().enumerate() {
            let last = i + 1 == steps.len();
            let step = &self.ast[*s];
            let terminal = matches!(
                step,
                PipeStep::Fork(_)
                    | PipeStep::Finish
                    | PipeStep::CreateTable(_)
                    | PipeStep::ExportData { .. }
            );
            let graph_write = matches!(step, PipeStep::GraphWrite(_));
            let change = graph_write || matches!(step, PipeStep::Change(_));
            if (terminal && !(last && main)) || (change && !main) {
                let span = self.step_span(*s);
                let word = self.step_word(span);
                let message = if terminal {
                    format!("{word} must be the last step of the statement, outside subqueries")
                } else {
                    format!(
                        "{word} changes rows: it can only be a step of the statement's own pipeline, outside subqueries and subpipelines"
                    )
                };
                out = Err(self.err(Code::Pipe0005, span, message));
                break;
            }
            if change {
                let span = self.step_span(*s);
                match self.change {
                    Some((_, true)) if graph_write => {}
                    Some((first, _)) => {
                        let word = self.step_word(span);
                        let was = self.step_word(first);
                        out = Err(self.err(
                            Code::Dml0009,
                            span,
                            format!("a statement makes one change: {word} follows {was}"),
                        ));
                        break;
                    }
                    None => self.change = Some((span, graph_write)),
                }
            }
            let r = match step {
                PipeStep::Change(ast::ChangeStep::Update(_) | ast::ChangeStep::Delete) => {
                    match self.change_target(&steps[..i], *s) {
                        Ok(t) => self.step(rel, *s, &mut pushed, Some(t)),
                        Err(e) => Err(e),
                    }
                }
                _ => self.step(rel, *s, &mut pushed, None),
            };
            match r {
                Ok(r) => rel = r,
                Err(e) => {
                    out = Err(e);
                    break;
                }
            }
        }
        for _ in 0..pushed {
            self.ctes.pop();
        }
        self.use_graph = saved_graph;
        if !top {
            self.current = saved_current;
        }
        out.map(|()| rel)
    }

    /// A step's first word, upper case.
    fn step_word(&self, span: Span) -> String {
        self.text(span)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_uppercase()
    }

    /// The table an `UPDATE` or `DELETE` step changes: the pipeline's `FROM` table, with only row-keeping steps
    /// before it (decisions 25q, 25bh), else `CQ-DML-0009`.
    fn change_target(
        &self,
        before: &[ast::Id<PipeStep>],
        at: ast::Id<PipeStep>,
    ) -> Result<Arc<Table>> {
        let span = self.step_span(at);
        let word = self.step_word(span);
        let Some(t) = self.source.clone() else {
            return Err(self.err(
                Code::Dml0011,
                span,
                format!(
                    "{word} changes the rows of the pipe's table: start the pipe with FROM a table"
                ),
            ));
        };
        for b in before {
            let keeps = match &self.ast[*b] {
                PipeStep::Where(_)
                | PipeStep::As(_)
                | PipeStep::Extend(_)
                | PipeStep::OrderBy(_)
                | PipeStep::Limit { .. } => true,
                PipeStep::Join { kind, .. } => matches!(
                    kind,
                    ast::JoinKind::Inner | ast::JoinKind::Left | ast::JoinKind::Cross
                ),
                _ => false,
            };
            if !keeps {
                let bs = self.step_span(*b);
                return Err(self.err(
                    Code::Dml0011,
                    bs,
                    format!(
                        "{word} changes the rows of {}, and {} before it doesn't keep them one for one",
                        t.name,
                        self.step_word(bs)
                    ),
                ));
            }
        }
        Ok(t)
    }

    /// The step's span without its leading `|>` and whitespace.
    fn step_span(&self, id: ast::Id<PipeStep>) -> Span {
        let span = self.ast.span(id);
        let text = self.text(span);
        let rest = text.strip_prefix("|>").unwrap_or(text);
        let skip = text.len() - rest.trim_start().len();
        Span {
            start: span.start + skip as u32,
            end: span.end,
        }
    }

    /// Runs `f` in a pipe scope over `rel`'s columns.
    pub fn in_step<T>(&mut self, rel: RelId, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let s = self.pipe_scope(rel);
        self.with_scope(s, f)
    }

    /// The input's column `name`, or `CQ-PIPE-0002`.
    fn input_column(&self, rel: RelId, n: &ast::Ident) -> Result<usize> {
        let i = ident(n);
        let hits: Vec<usize> = self
            .columns(rel)
            .iter()
            .enumerate()
            .filter(|(_, c)| c.name.as_ref().is_some_and(|x| x.matches(&i)))
            .map(|(k, _)| k)
            .collect();
        match hits[..] {
            [k] => Ok(k),
            [] => Err(self.err(
                Code::Pipe0002,
                n.span,
                format!("the step's input has no column {i}"),
            )),
            _ => Err(self.err(
                Code::Name0003,
                n.span,
                format!("{i} matches more than one column: qualify it"),
            )),
        }
    }

    /// `VERSIONS n` (DB 18 decisions 262, 265 to 268): the newest `n` cells of each (row key, qualifier) of a
    /// wide-column table, rewritten as `ROW_NUMBER() OVER (PARTITION BY row key, qualifier ORDER BY version DESC) <= n`
    /// with the helper column dropped. A `LIMIT` that takes `n` only when it is negative raises `CQ-RUN-0016` as
    /// `LIMIT` does; `VERSIONS NULL` keeps every cell. The input must be the table's scan, with only `WHERE` steps
    /// between (`CQ-PIPE-0009`).
    fn versions(&mut self, rel: RelId, n: ast::Id<ast::Expr>, span: Span) -> Result<RelId> {
        let mut at = rel;
        let table = loop {
            let r = self.tree.rel(at);
            match &r.op {
                RelOp::Filter => at = r.inputs[0],
                // A projection that passes every input column through in order, as the pipe's `FROM` makes.
                RelOp::Project { distinct: false }
                    if r.inputs.len() == 1
                        && r.exprs.len() == self.columns(r.inputs[0]).len()
                        && r.exprs.iter().enumerate().all(|(i, e)| {
                            matches!(self.tree.expr(*e).kind,
                                ExprKind::Column { levels: 0, rel, index } if rel == r.inputs[0] && index == i)
                        }) =>
                {
                    at = r.inputs[0]
                }
                RelOp::Table(t) => break Some(t.clone()),
                _ => break None,
            }
        };
        let key = match &table {
            Some(t) if matches!(t.model, crossdb_catalog::TableModel::WideColumn { .. }) => {
                t.primary_key.as_ref().map(|k| k.columns.clone())
            }
            _ => None,
        };
        let Some(key) = key else {
            return Err(self.err(
                Code::Pipe0009,
                span,
                "VERSIONS needs a wide-column table's rows, with only WHERE steps before it",
            ));
        };
        let (version, groups) = key
            .split_last()
            .expect("a wide-column key has at least three columns");
        let partition_by = groups
            .iter()
            .map(|c| self.output_ref(rel, *c, span))
            .collect();
        let order = self.output_ref(rel, *version, span);
        let rn = crate::functions::resolve("row_number", &[], None, false)
            .expect("ROW_NUMBER is built in");
        let rn = self.mk(
            ExprKind::Call {
                function: rn.overload,
                args: Vec::new(),
                distinct: false,
                filter: None,
                order_by: Vec::new(),
                within: None,
                over: Some(crate::bound::Window {
                    partition_by,
                    order_by: vec![crate::bound::SortKey {
                        expr: order,
                        ascending: false,
                        nulls_first: None,
                    }],
                    frame: None,
                }),
            },
            rn.result,
            false,
            span,
        );
        let mut cols = self.columns(rel).to_vec();
        let width = cols.len();
        cols.push(self.column_of(rn, None));
        let numbered = self.rel(RelOp::Extend, vec![rel], vec![rn], cols, span);
        let boolean = Ty::Known(Type::Boolean);
        // Every use of the count is bound afresh (one expression node per use) and made BIGINT, as ROW_NUMBER is.
        let count = |b: &mut Self| -> Result<ExprId> {
            let e = b.integer(n, Cx::plain())?;
            b.coerce(e, &Type::Int64)
        };
        let (n1, n2) = (count(self)?, count(self)?);
        let rn_ref = self.output_ref(numbered, width, span);
        let within = self.op(
            crate::bound::Op::LtEq,
            vec![rn_ref, n1],
            boolean.clone(),
            span,
        );
        let null = self.op(crate::bound::Op::IsNull, vec![n2], boolean.clone(), span);
        let keep = self.op(
            crate::bound::Op::Or,
            vec![within, null],
            boolean.clone(),
            span,
        );
        let kept = self.filter(numbered, keep);
        let items = self
            .passthrough(kept, span)
            .into_iter()
            .take(width)
            .collect();
        let out = self.project(kept, items, false, span);
        // The count's check: `LIMIT CASE WHEN n < 0 THEN n END`, which limits nothing unless it raises.
        let (n3, n4, zero) = (
            count(self)?,
            count(self)?,
            self.mk(
                ExprKind::Literal("0".into()),
                Ty::Known(Type::Int64),
                false,
                span,
            ),
        );
        let negative = self.op(crate::bound::Op::Lt, vec![n3, zero], boolean, span);
        let ty = self.ty(n4).clone();
        let check = self.op(
            crate::bound::Op::Case {
                operand: false,
                else_: false,
            },
            vec![negative, n4],
            ty,
            span,
        );
        let cols = self.columns(out).to_vec();
        Ok(self.rel(
            RelOp::Limit {
                limit: true,
                offset: false,
                with_ties: false,
            },
            vec![out],
            vec![check],
            cols,
            span,
        ))
    }

    /// A projection of `rel` through `items` (expression, column).
    fn project(
        &mut self,
        rel: RelId,
        items: Vec<(ExprId, Column)>,
        distinct: bool,
        span: Span,
    ) -> RelId {
        let (exprs, cols): (Vec<_>, Vec<_>) = items.into_iter().unzip();
        self.rel(RelOp::Project { distinct }, vec![rel], exprs, cols, span)
    }

    /// Every column of `rel` as a projection item.
    fn passthrough(&mut self, rel: RelId, span: Span) -> Vec<(ExprId, Column)> {
        (0..self.columns(rel).len())
            .map(|i| (self.output_ref(rel, i, span), self.columns(rel)[i].clone()))
            .collect()
    }

    fn step(
        &mut self,
        rel: RelId,
        id: ast::Id<PipeStep>,
        pushed: &mut usize,
        target: Option<Arc<Table>>,
    ) -> Result<RelId> {
        let ast = self.ast;
        let span = self.step_span(id);
        let windows = Cx {
            windows: true,
            ..Cx::plain()
        };
        match &ast[id] {
            PipeStep::Select { quantifier, items: list } => self.in_step(rel, |b| {
                // Bound item by item, to keep `q.field`'s range variable `q` on its output column.
                let mut items = Vec::new();
                let mut qualifiers = Vec::new();
                for it in list {
                    let bound = b.select_items(std::slice::from_ref(it), windows)?;
                    let q = match it {
                        ast::SelectItem::Expr { expr, alias: None } => match &b.ast[*expr] {
                            ast::Expr::Member { base, .. } => match &b.ast[*base] {
                                ast::Expr::Name(q) => Some(ident(q)),
                                _ => None,
                            },
                            _ => None,
                        },
                        _ => None,
                    };
                    qualifiers.extend(std::iter::repeat_n(q, bound.len()));
                    items.extend(bound);
                }
                let mut cols = b.item_columns(&items);
                for (c, q) in cols.iter_mut().zip(qualifiers) {
                    if c.qualifier.is_none() {
                        c.qualifier = q;
                    }
                }
                // A plain input column keeps its range variable, so later steps can still write `o.id`.
                for ((e, _), c) in items.iter().zip(cols.iter_mut()) {
                    if let ExprKind::Column { levels: 0, rel: r, index } = b.tree.expr(*e).kind
                        && r == rel
                        && c.name == b.columns(rel)[index].name
                    {
                        c.qualifier = b.columns(rel)[index].qualifier.clone();
                    }
                }
                let distinct = matches!(quantifier, Some(ast::SetQuantifier::Distinct));
                Ok(b.project(rel, items.into_iter().map(|i| i.0).zip(cols).collect(), distinct, span))
            }),
            PipeStep::Extend(items) => self.in_step(rel, |b| {
                let items = b.select_items(items, windows)?;
                let mut cols = b.columns(rel).to_vec();
                cols.extend(b.item_columns(&items));
                Ok(b.rel(RelOp::Extend, vec![rel], items.into_iter().map(|i| i.0).collect(), cols, span))
            }),
            PipeStep::Set(list) => self.in_step(rel, |b| {
                let mut items = b.passthrough(rel, span);
                for (n, e) in list {
                    let k = b.input_column(rel, n)?;
                    let x = b.expr(*e, windows)?;
                    let t = items[k].1.ty.clone();
                    let x = b.coerce(x, &t).unwrap_or(x);
                    let mut col = b.column_of(x, items[k].1.name.clone());
                    col.qualifier = items[k].1.qualifier.clone();
                    items[k] = (x, col);
                }
                Ok(b.project(rel, items, false, span))
            }),
            PipeStep::Drop(names) => {
                let mut gone = BTreeSet::new();
                for n in names {
                    gone.insert(self.input_column(rel, n)?);
                }
                let items = self.passthrough(rel, span).into_iter().enumerate().filter(|(i, _)| !gone.contains(i)).map(|(_, x)| x).collect();
                Ok(self.project(rel, items, false, span))
            }
            PipeStep::Rename(pairs) => {
                let mut items = self.passthrough(rel, span);
                for (from, to) in pairs {
                    let k = self.input_column(rel, from)?;
                    items[k].1.name = Some(ident(to));
                }
                Ok(self.project(rel, items, false, span))
            }
            PipeStep::As(a) => {
                let q = ident(a);
                let mut items = self.passthrough(rel, span);
                for (_, c) in &mut items {
                    c.qualifier = Some(q.clone());
                }
                Ok(self.project(rel, items, false, span))
            }
            PipeStep::Where(e) => {
                let c = self.in_step(rel, |b| b.boolean(*e, windows))?;
                Ok(self.filter(rel, c))
            }
            PipeStep::Aggregate { items, group_by, and_order } => {
                self.in_step(rel, |b| b.pipe_aggregate(rel, items, group_by, *and_order, span))
            }
            PipeStep::Distinct => {
                let items = self.passthrough(rel, span);
                Ok(self.project(rel, items, true, span))
            }
            PipeStep::Join { kind, natural, table, spec, .. } => self.in_step(rel, |b| {
                let mid = b.scope().entries.len();
                let r = b.table_ref(*table)?;
                let kind = match kind {
                    ast::JoinKind::Inner => JoinKind::Inner,
                    ast::JoinKind::Left => JoinKind::Left,
                    ast::JoinKind::Right => JoinKind::Right,
                    ast::JoinKind::Full => JoinKind::Full,
                    ast::JoinKind::Cross => JoinKind::Cross,
                };
                let lateral = matches!(b.ast[*table], ast::TableRef::Derived { lateral: true, .. });
                let j = b.join_tail(rel, r, kind, lateral, *natural, spec.as_ref(), 0, mid, span)?;
                Ok(b.expose(j, span))
            }),
            PipeStep::SetOperation(op) => {
                let kind = match op.op {
                    ast::SetOp::Union => SetKind::Union,
                    ast::SetOp::Except => SetKind::Except,
                    ast::SetOp::Intersect => SetKind::Intersect,
                };
                let all = op.quantifier == Some(ast::SetQuantifier::All);
                let outer = op.outer.map(|k| k.text().to_string());
                let mut l = rel;
                for q in &op.queries {
                    let r = self.subquery(*q)?;
                    l = self.set_operation(kind, all, op.by_name.as_deref(), outer.clone(), l, r, span, span, Code::Pipe0003)?;
                }
                Ok(l)
            }
            PipeStep::OrderBy(specs) => {
                let keys = self.in_step(rel, |b| {
                    let mut keys = Vec::new();
                    for s in specs {
                        // A bare integer is a column position of the step's input (decision 25bu).
                        let e = match b.position(s.expr, rel)? {
                            Some(i) => b.output_ref(rel, i, b.ast.span(s.expr)),
                            None => b.expr(s.expr, windows)?,
                        };
                        b.sortable(e)?;
                        keys.push((e, s.ascending.unwrap_or(true), s.nulls_first));
                    }
                    Ok(keys)
                })?;
                Ok(self.sort(rel, keys))
            }
            PipeStep::Limit { limit, offset } => self.in_step(rel, |b| b.limit(rel, Some(*limit), *offset)),
            PipeStep::Versions(n) => self.in_step(rel, |b| b.versions(rel, *n, span)),
            PipeStep::TableSample(s) => self.in_step(rel, |b| b.sample(rel, s, span)),
            PipeStep::With(tables) => {
                self.with(tables)?;
                *pushed += 1;
                Ok(rel)
            }
            PipeStep::Pivot { aggregates, for_, values, alias } => {
                self.in_step(rel, |b| b.pivot(rel, aggregates, *for_, values, alias.as_ref(), span))
            }
            PipeStep::Unpivot { include_nulls, columns, name: n, sources, alias } => {
                self.unpivot(rel, include_nulls.unwrap_or(false), columns, n, sources, alias.as_ref(), span)
            }
            PipeStep::MatchRecognize { spec, alias } => {
                self.in_step(rel, |b| b.match_recognize(rel, spec, alias.as_ref(), span))
            }
            PipeStep::Match { optional, step } => self.match_step(rel, *optional, step, span),
            PipeStep::Follow { optional, hop } => self.follow_step(rel, *optional, hop, span),
            PipeStep::Reach { optional, step } => self.reach_step(rel, *optional, step, span),
            PipeStep::Use(n) => {
                self.use_graph = Some(self.graph_named(&name(n), n.span)?);
                Ok(rel)
            }
            PipeStep::GraphWrite(w) => self.graph_write(rel, w, span),
            PipeStep::Unnest { outer, expr, alias, ordinality } => self.in_step(rel, |b| {
                let x = b.expr(*expr, Cx::plain())?;
                let elem = match b.ty(x).clone() {
                    Ty::Known(Type::Array(t) | Type::Multiset(t)) => *t,
                    Ty::Known(Type::Document | Type::Json) => Type::Document,
                    t => {
                        return Err(b.err(Code::Type0001, b.span_of(x), format!("UNNEST needs an array or a document, found {}", t.name())));
                    }
                };
                let mut cols = b.columns(rel).to_vec();
                cols.push(Self::column(Some(ident(alias)), elem, true));
                if let Some(o) = ordinality {
                    cols.push(Self::column(Some(ident(o)), Type::Int64, false));
                }
                Ok(b.rel(
                    RelOp::Unnest {
                        ordinality: ordinality.is_some(),
                        outer: *outer,
                    },
                    vec![rel],
                    vec![x],
                    cols,
                    span,
                ))
            }),
            PipeStep::Hierarchy { ancestors, of, inclusive, alias, depth_alias, max_depth } => {
                self.in_step(rel, |b| {
                    let x = b.expr(*of, Cx::plain())?;
                    b.hierarchy_operand(x)?;
                    let mut exprs = vec![x];
                    if let Some(m) = max_depth {
                        exprs.push(b.integer(*m, Cx::plain())?);
                    }
                    let mut cols = b.columns(rel).to_vec();
                    cols.push(Self::column(Some(ident(alias)), Type::Hierarchy, false));
                    if let Some(d) = depth_alias {
                        cols.push(Self::column(Some(ident(d)), Type::Int64, false));
                    }
                    Ok(b.rel(
                        RelOp::Hierarchy {
                            ancestors: *ancestors,
                            inclusive: *inclusive,
                            depth: depth_alias.is_some(),
                        },
                        vec![rel],
                        exprs,
                        cols,
                        span,
                    ))
                })
            }
            PipeStep::RecursiveUnion { quantifier, by_name, body, alias } => {
                self.recursive_union(rel, *quantifier, *by_name, body, alias.as_ref(), span)
            }
            PipeStep::Assert(es) => self.in_step(rel, |b| {
                let mut exprs = vec![b.boolean(es[0], Cx::plain())?];
                for e in &es[1..] {
                    let x = b.expr(*e, Cx::plain())?;
                    if *b.ty(x) == Ty::Unknown {
                        b.set_type(x, &Type::Text);
                    }
                    exprs.push(x);
                }
                let cols = b.columns(rel).to_vec();
                Ok(b.rel(RelOp::Assert, vec![rel], exprs, cols, span))
            }),
            PipeStep::Describe => {
                let cols = vec![
                    Self::column(Some(Ident::new("position")), Type::Int32, false),
                    Self::column(Some(Ident::new("name")), Type::Text, true),
                    Self::column(Some(Ident::new("type")), Type::Text, false),
                    Self::column(Some(Ident::new("model")), Type::Document, true),
                ];
                Ok(self.rel(RelOp::Describe, vec![rel], vec![], cols, span))
            }
            PipeStep::If { branches, else_ } => {
                let mut conds = Vec::new();
                let mut outs = Vec::new();
                for (c, steps) in branches {
                    conds.push(self.constant_condition(*c)?);
                    outs.push(self.pipes(rel, steps, false)?);
                }
                outs.push(match else_ {
                    Some(steps) => self.pipes(rel, steps, false)?,
                    None => rel,
                });
                let cols = self.branch_columns(&outs, span)?;
                Ok(self.rel(RelOp::If, outs, conds, cols, span))
            }
            PipeStep::Tee(branches) => {
                if branches.is_empty() {
                    self.results.push(rel);
                }
                for steps in branches {
                    let r = self.pipes(rel, steps, false)?;
                    self.results.push(r);
                }
                let cols = self.columns(rel).to_vec();
                Ok(self.rel(RelOp::Tee, vec![rel], vec![], cols, span))
            }
            PipeStep::Fork(branches) => {
                let mut outs = Vec::new();
                for steps in branches {
                    outs.push(self.pipes(rel, steps, false)?);
                }
                Ok(self.rel(RelOp::Fork, outs, vec![], vec![], span))
            }
            PipeStep::Finish => Ok(self.rel(RelOp::Finish, vec![rel], vec![], vec![], span)),
            PipeStep::CreateTable(c) => self.pipe_create_table(rel, *c, span),
            PipeStep::Change(c) => match c {
                ast::ChangeStep::Insert { table, columns } => {
                    let arity = match self.values_row {
                        Some((r, row)) if r == rel => row,
                        _ => span,
                    };
                    self.insert_rows(rel, &name(table), table.span, columns, span, arity)
                }
                ast::ChangeStep::Update(set) => {
                    let t = target.expect("pipes() found the target");
                    self.in_step(rel, |b| b.update_step(rel, t, set, span))
                }
                ast::ChangeStep::Delete => {
                    let t = target.expect("pipes() found the target");
                    self.delete_step(rel, t, span)
                }
                ast::ChangeStep::Merge { target: tn, alias, on, whens } => {
                    self.in_step(rel, |b| b.merge_step(rel, tn, alias.as_ref(), *on, whens, span))
                }
                ast::ChangeStep::Upsert { table, key } => self.upsert_step(rel, table, key.as_deref(), span),
            },
            PipeStep::ExportData { .. } => Err(self.err(
                Code::Pipe0007,
                span,
                "EXPORT DATA needs CrossDB FS (DB 127) and the file formats (DB 85), which aren't built yet",
            )),
        }
    }

    /// The output columns of `IF` branches: each must return the same number of columns, of common types.
    fn branch_columns(&self, outs: &[RelId], span: Span) -> Result<Vec<Column>> {
        let mut cols = self.columns(outs[0]).to_vec();
        for o in &outs[1..] {
            let oc = self.columns(*o);
            if oc.len() != cols.len() {
                return Err(self.err(
                    Code::Type0001,
                    span,
                    format!(
                        "the IF branches return {} and {} columns",
                        cols.len(),
                        oc.len()
                    ),
                ));
            }
            for (c, d) in cols.iter_mut().zip(oc) {
                c.ty = types::common(&c.ty, &d.ty).ok_or_else(|| {
                    self.err(
                        Code::Type0001,
                        span,
                        format!("the IF branches return {} and {}", c.ty.name(), d.ty.name()),
                    )
                })?;
                c.nullable |= d.nullable;
            }
        }
        Ok(cols)
    }

    /// An `IF` condition: `TRUE`, `FALSE`, a `BOOLEAN` parameter, or `NOT` of one of those (`CQ-PIPE-0006`).
    fn constant_condition(&mut self, c: ast::Id<ast::Expr>) -> Result<ExprId> {
        fn constant(ast: &ast::Ast, e: ast::Id<ast::Expr>) -> bool {
            match &ast[e] {
                ast::Expr::Literal(l) => {
                    matches!(l.kind, ast::LiteralKind::True | ast::LiteralKind::False)
                }
                ast::Expr::Param(_) => true,
                ast::Expr::Unary {
                    op: ast::UnaryOp::Not,
                    operand,
                } => constant(ast, *operand),
                ast::Expr::Parenthesized(l) if l.len() == 1 => constant(ast, l[0]),
                _ => false,
            }
        }
        let span = self.ast.span(c);
        if !constant(self.ast, c) {
            return Err(self.err(
                Code::Pipe0006,
                span,
                "an IF condition must be TRUE, FALSE, a BOOLEAN parameter, or NOT of one of those",
            ));
        }
        self.with_scope(Scope::default(), |b| b.boolean(c, Cx::plain()))
    }

    fn pipe_aggregate(
        &mut self,
        rel: RelId,
        items: &[ast::AggregateItem],
        group_by: &[ast::GroupingElement],
        and_order: bool,
        span: Span,
    ) -> Result<RelId> {
        let saved = std::mem::take(&mut self.aggregates);
        let mut keys: Vec<ExprId> = Vec::new();
        let mut key_names: Vec<Option<Ident>> = Vec::new();
        let mut sort = Vec::new();
        // The grouping sets: one set of every key, unless ROLLUP, CUBE or GROUPING SETS make more (decision 25o).
        let mut sets: Vec<Vec<usize>> = vec![Vec::new()];
        for el in group_by {
            let el_sets = match el {
                ast::GroupingElement::Item(g) => {
                    let before = keys.len();
                    let k = self.key(g.expr, &mut keys)?;
                    if keys.len() > before {
                        key_names.push(
                            g.alias
                                .as_ref()
                                .map(ident)
                                .or_else(|| self.derived_name(g.expr)),
                        );
                    }
                    if and_order || g.ascending.is_some() || g.nulls_first.is_some() {
                        self.sortable(keys[k])?;
                        sort.push((k, g.ascending.unwrap_or(true), g.nulls_first));
                    }
                    vec![vec![k]]
                }
                _ => {
                    let before = keys.len();
                    let out = self.grouping(el, &mut keys, false)?;
                    for &e in &keys[before..] {
                        key_names.push(self.name_of(e));
                    }
                    out
                }
            };
            let mut next = Vec::new();
            for a in &sets {
                for b in &el_sets {
                    let mut s = a.clone();
                    for k in b {
                        if !s.contains(k) {
                            s.push(*k);
                        }
                    }
                    next.push(s);
                }
            }
            sets = next;
        }
        let mut bound = Vec::new();
        for it in items {
            let x = self.expr(
                it.expr,
                Cx {
                    aggregates: true,
                    ..Cx::plain()
                },
            )?;
            bound.push((
                x,
                it.alias
                    .as_ref()
                    .map(ident)
                    .or_else(|| self.derived_name(it.expr)),
            ));
        }
        let aggs = std::mem::replace(&mut self.aggregates, saved);
        self.check_grouping(&keys, &aggs)?;
        let in_every = |k: usize| sets.iter().all(|s| s.contains(&k));
        let partial: Vec<bool> = (0..keys.len()).map(|k| !in_every(k)).collect();
        let agg = self.aggregate(rel, &keys, &aggs, sets, span);
        let mut out = Vec::new();
        for (i, n) in key_names.into_iter().enumerate() {
            let e = self.output_ref(agg, i, span);
            let mut c = self.column_of(e, n);
            // A key a grouping set leaves out is null in that set's rows.
            c.nullable = self.tree.expr(keys[i]).nullable || partial[i];
            out.push((e, c));
        }
        let mut item_sort = Vec::new();
        for (k, ((x, n), it)) in bound.into_iter().zip(items).enumerate() {
            let e = self.regroup(x, &keys, &aggs, agg, Code::Pipe0001)?;
            if it.ascending.is_some() || it.nulls_first.is_some() {
                self.sortable(e)?;
                item_sort.push((out.len(), it.ascending.unwrap_or(true), it.nulls_first));
            }
            let c = self.column_of(e, n);
            out.push((e, c));
            let _ = k;
        }
        let p = self.project(agg, out, false, span);
        // GoogleSQL orders by the GROUP BY keys first, then by the aggregate items marked ASC or DESC.
        let keys: Vec<_> = sort
            .into_iter()
            .chain(item_sort)
            .map(|(i, asc, nf)| (self.output_ref(p, i, span), asc, nf))
            .collect();
        Ok(if keys.is_empty() {
            p
        } else {
            self.sort(p, keys)
        })
    }

    /// The input columns an expression reads (column references of this level into `rel`).
    fn read_columns(&self, e: ExprId, rel: RelId, out: &mut BTreeSet<usize>) {
        let x = self.tree.expr(e);
        match &x.kind {
            ExprKind::Column {
                levels: 0,
                rel: r,
                index,
            } if *r == rel => {
                out.insert(*index);
            }
            ExprKind::Op { args, .. } => args.iter().for_each(|a| self.read_columns(*a, rel, out)),
            ExprKind::Call { args, filter, .. } => {
                args.iter().for_each(|a| self.read_columns(*a, rel, out));
                if let Some(f) = filter {
                    self.read_columns(*f, rel, out);
                }
            }
            ExprKind::Cast { expr, .. } | ExprKind::Collate(expr) => {
                self.read_columns(*expr, rel, out)
            }
            _ => {}
        }
    }

    fn pivot(
        &mut self,
        rel: RelId,
        aggregates: &[(ast::Id<ast::Expr>, Option<ast::Ident>)],
        for_: ast::Id<ast::Expr>,
        values: &[(ast::Id<ast::Expr>, Option<ast::Ident>)],
        alias: Option<&ast::Alias>,
        span: Span,
    ) -> Result<RelId> {
        let saved = std::mem::take(&mut self.aggregates);
        let mut aggs = Vec::new();
        for (a, n) in aggregates {
            let before = self.aggregates.len();
            let x = self.expr(
                *a,
                Cx {
                    aggregates: true,
                    ..Cx::plain()
                },
            )?;
            if self.aggregates.len() == before {
                return Err(self.err(
                    Code::Qry0001,
                    self.ast.span(*a),
                    "PIVOT needs an aggregate function",
                ));
            }
            aggs.push((x, n.as_ref().map(ident)));
        }
        self.aggregates = saved;
        let f = self.expr(for_, Cx::plain())?;
        let mut vs = vec![f];
        for (v, _) in values {
            vs.push(self.expr(*v, Cx::plain())?);
        }
        let (vs, _) = self.unify(&vs, span, true)?;
        let mut used = BTreeSet::new();
        for (a, _) in &aggs {
            self.read_columns(*a, rel, &mut used);
        }
        self.read_columns(vs[0], rel, &mut used);
        let group: Vec<usize> = (0..self.columns(rel).len())
            .filter(|i| !used.contains(i))
            .collect();
        let mut cols: Vec<Column> = group
            .iter()
            .map(|i| self.columns(rel)[*i].clone())
            .collect();
        for (k, (v, vn)) in values.iter().enumerate() {
            let vname = vn.as_ref().map(ident).unwrap_or_else(|| {
                Ident::new(self.text(self.ast.span(*v)).trim_matches('\'').to_string())
            });
            for (a, an) in &aggs {
                let n = if aggs.len() == 1 {
                    vname.clone()
                } else {
                    let an = an
                        .clone()
                        .unwrap_or_else(|| Ident::new(format!("agg{}", k + 1)));
                    Ident::new(format!("{}_{}", an.text, vname.text))
                };
                let mut c = self.column_of(*a, Some(n));
                c.nullable = true;
                cols.push(c);
            }
        }
        if let Some(a) = alias {
            let q = ident(&a.name);
            for c in &mut cols {
                c.qualifier = Some(q.clone());
            }
        }
        let n = aggs.len();
        let exprs = aggs.iter().map(|a| a.0).chain(vs).collect();
        Ok(self.rel(
            RelOp::Pivot { aggs: n, group },
            vec![rel],
            exprs,
            cols,
            span,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn unpivot(
        &mut self,
        rel: RelId,
        include_nulls: bool,
        columns: &[ast::Ident],
        n: &ast::Ident,
        sources: &[ast::UnpivotSource],
        alias: Option<&ast::Alias>,
        span: Span,
    ) -> Result<RelId> {
        let mut used = BTreeSet::new();
        let mut groups = Vec::new();
        let mut value_types: Vec<Option<Type>> = vec![None; columns.len()];
        let mut label_ty = None;
        for s in sources {
            if s.columns.len() != columns.len() {
                let sp = s.columns[0].span.to(s.columns.last().expect("one").span);
                return Err(self.err(
                    Code::Type0001,
                    sp,
                    format!(
                        "UNPIVOT has {} value columns, and this group has {}",
                        columns.len(),
                        s.columns.len()
                    ),
                ));
            }
            let mut group = Vec::new();
            for (k, c) in s.columns.iter().enumerate() {
                let i = self.input_column(rel, c)?;
                used.insert(i);
                group.push(i);
                let t = self.columns(rel)[i].ty.clone();
                value_types[k] = Some(match value_types[k].take() {
                    None => t,
                    Some(p) => types::common(&p, &t).ok_or_else(|| {
                        self.err(
                            Code::Type0001,
                            c.span,
                            format!("UNPIVOT's columns are {} and {}", p.name(), t.name()),
                        )
                    })?,
                });
            }
            let label = match &s.label {
                // DB 37 decision 44: the columns' names joined by `_`.
                None => s
                    .columns
                    .iter()
                    .map(|c| ident(c).text)
                    .collect::<Vec<_>>()
                    .join("_"),
                Some(l) => match l.kind {
                    ast::LiteralKind::Exact | ast::LiteralKind::Approximate => {
                        self.text(l.span).to_string()
                    }
                    // The binder rules already decoded every string (CQ-SYN-0009).
                    _ => literal::string(self.text(l.span)).unwrap_or_default(),
                },
            };
            groups.push(UnpivotGroup {
                columns: group,
                label,
            });
            let lt = match &s.label {
                None => Type::Text,
                Some(l) => match l.kind {
                    ast::LiteralKind::Exact | ast::LiteralKind::Approximate => {
                        types::literal(self.text(l.span)).unwrap_or(Type::Text)
                    }
                    _ => Type::Text,
                },
            };
            label_ty = Some(match label_ty {
                None => lt,
                Some(p) => types::common(&p, &lt).unwrap_or(Type::Text),
            });
        }
        let kept: Vec<usize> = (0..self.columns(rel).len())
            .filter(|i| !used.contains(i))
            .collect();
        let mut cols: Vec<Column> = kept.iter().map(|i| self.columns(rel)[*i].clone()).collect();
        cols.push(Self::column(
            Some(ident(n)),
            label_ty.unwrap_or(Type::Text),
            false,
        ));
        for (c, t) in columns.iter().zip(value_types) {
            cols.push(Self::column(
                Some(ident(c)),
                t.unwrap_or(Type::Text),
                include_nulls,
            ));
        }
        if let Some(a) = alias {
            let q = ident(&a.name);
            for c in &mut cols {
                c.qualifier = Some(q.clone());
            }
        }
        Ok(self.rel(
            RelOp::Unpivot {
                include_nulls,
                kept,
                groups,
            },
            vec![rel],
            vec![],
            cols,
            span,
        ))
    }

    fn match_recognize(
        &mut self,
        rel: RelId,
        spec: &ast::RowPatternRecognition,
        alias: Option<&ast::Alias>,
        span: Span,
    ) -> Result<RelId> {
        let mut exprs = Vec::new();
        let mut partition = Vec::new();
        for p in &spec.partition_by {
            let x = self.expr(*p, Cx::plain())?;
            partition.push(x);
            exprs.push(x);
        }
        let mut order = Vec::new();
        for s in &spec.order_by {
            let x = self.expr(s.expr, Cx::plain())?;
            self.sortable(x)?;
            exprs.push(x);
            order.push((s.ascending.unwrap_or(true), s.nulls_first));
        }
        // The pattern variables qualify the input's columns in MEASURES and DEFINE.
        let mut vars: Vec<Ident> = Vec::new();
        fn collect(p: &ast::RowPattern, out: &mut Vec<Ident>) {
            for alt in &p.alternatives {
                for it in alt {
                    match it {
                        ast::RowPatternItem::Variable(v) => {
                            let v = ident(v);
                            if !out.iter().any(|x| x.matches(&v)) {
                                out.push(v);
                            }
                        }
                        ast::RowPatternItem::Group(Some(g)) | ast::RowPatternItem::Exclusion(g) => {
                            collect(g, out)
                        }
                        ast::RowPatternItem::Permute(gs) => gs.iter().for_each(|g| collect(g, out)),
                        _ => {}
                    }
                }
            }
        }
        collect(&spec.pattern, &mut vars);
        for (s, _) in &spec.subsets {
            vars.push(ident(s));
        }
        let base = self.entries(rel, None, None);
        for v in &vars {
            let folded = pattern_name(v);
            for e in &base {
                let mut e = e.clone();
                e.qualifier = Some(v.clone());
                e.hidden = true;
                e.pattern_var = Some(folded.clone());
                self.scope_mut().entries.push(e);
            }
        }
        let cx = Cx {
            rowpattern: true,
            aggregates: true,
            ..Cx::plain()
        };
        let saved = std::mem::take(&mut self.aggregates);
        let mut define = Vec::new();
        for (v, e) in &spec.define {
            exprs.push(self.boolean(*e, cx)?);
            define.push((
                pattern_name(&ident(v)),
                self.text(self.ast.span(*e)).to_string(),
            ));
        }
        let mut cols: Vec<Column> = match spec.rows_per_match {
            Some(ast::RowsPerMatch::All(_)) => self.columns(rel).to_vec(),
            _ => partition
                .iter()
                .map(|p| self.column_of(*p, self.name_of(*p)))
                .collect(),
        };
        let mut measures = Vec::new();
        for (m, n) in &spec.measures {
            measures.push(self.text(self.ast.span(*m)).to_string());
            let x = self.expr(*m, cx)?;
            if *self.ty(x) == Ty::Unknown {
                self.set_type(x, &Type::Text);
            }
            exprs.push(x);
            cols.push(self.column_of(x, Some(ident(n))));
        }
        self.aggregates = saved;
        if let Some(a) = alias {
            let q = ident(&a.name);
            for c in &mut cols {
                c.qualifier = Some(q.clone());
            }
        }
        let rows = match spec.rows_per_match {
            None | Some(ast::RowsPerMatch::One) => RowsPerMatch::One,
            Some(ast::RowsPerMatch::All(None)) => RowsPerMatch::All,
            Some(ast::RowsPerMatch::All(Some(Kw::Show))) => RowsPerMatch::AllShowEmpty,
            Some(ast::RowsPerMatch::All(Some(Kw::Omit))) => RowsPerMatch::AllOmitEmpty,
            Some(ast::RowsPerMatch::All(Some(_))) => RowsPerMatch::AllWithUnmatched,
        };
        let skip = match &spec.after_match {
            None | Some(ast::AfterMatchSkip::PastLastRow) => "PAST LAST ROW".to_string(),
            Some(ast::AfterMatchSkip::ToNextRow) => "TO NEXT ROW".to_string(),
            Some(ast::AfterMatchSkip::To { position, variable }) => {
                let v = pattern_name(&ident(variable));
                match position {
                    Some(Kw::First) => format!("TO FIRST {v}"),
                    Some(_) => format!("TO LAST {v}"),
                    None => format!("TO {v}"),
                }
            }
        };
        let detail = MatchRecognizeDetail {
            partition: partition.len(),
            order,
            measures,
            rows,
            skip,
            seek: spec.mode.map(|k| k == Kw::Seek),
            pattern: self.text(spec.pattern.span).to_string(),
            subsets: spec
                .subsets
                .iter()
                .map(|(n, vs)| {
                    (
                        pattern_name(&ident(n)),
                        vs.iter().map(|v| pattern_name(&ident(v))).collect(),
                    )
                })
                .collect(),
            define,
        };
        Ok(self.rel(
            RelOp::MatchRecognize(Box::new(detail)),
            vec![rel],
            exprs,
            cols,
            span,
        ))
    }

    /// A column reference's column name.
    pub fn name_of(&self, e: ExprId) -> Option<Ident> {
        match self.tree.expr(e).kind {
            ExprKind::Column { rel, index, .. } => self.columns(rel)[index].name.clone(),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn recursive_union(
        &mut self,
        rel: RelId,
        quantifier: ast::SetQuantifier,
        by_name: bool,
        body: &ast::RecursiveBody,
        alias: Option<&ast::Ident>,
        span: Span,
    ) -> Result<RelId> {
        let name = alias.map(ident).unwrap_or_else(|| Ident::new(""));
        let mut cols = self.columns(rel).to_vec();
        for c in &mut cols {
            c.qualifier = None;
        }
        let placeholder = self.rel(
            RelOp::Cte {
                name: name.clone(),
                recursive: true,
                search: None,
                cycle: None,
            },
            vec![],
            vec![],
            cols.clone(),
            span,
        );
        self.ctes.push(vec![Cte {
            name: name.clone(),
            rel: placeholder,
        }]);
        let r = match body {
            ast::RecursiveBody::Query(q) => self.subquery(*q),
            ast::RecursiveBody::Steps(steps) => {
                let mut qcols = cols.clone();
                for c in &mut qcols {
                    c.qualifier = alias.map(ident);
                }
                let working = self.rel(RelOp::CteRef, vec![placeholder], vec![], qcols, span);
                self.pipes(working, steps, false)
            }
        };
        self.ctes.pop();
        let r = r?;
        let u = self.set_operation(
            SetKind::Union,
            quantifier == ast::SetQuantifier::All,
            by_name.then_some(&[][..]),
            None,
            rel,
            r,
            span,
            span,
            Code::Pipe0003,
        )?;
        let mut ucols = self.columns(u).to_vec();
        if let Some(a) = alias {
            for c in &mut ucols {
                c.qualifier = Some(ident(a));
            }
        }
        let p = self.tree.rel_mut(placeholder);
        p.inputs = vec![u];
        p.columns = ucols;
        Ok(placeholder)
    }

    /// The `INSERT INTO t (cols)` step: `rows` go into `table` (decision 25p).
    pub fn insert_rows(
        &mut self,
        rows: RelId,
        table: &crossdb_catalog::Name,
        table_span: Span,
        columns: &[ast::Ident],
        span: Span,
        arity_span: Span,
    ) -> Result<RelId> {
        let t = self.catalog.table(table).ok_or_else(|| {
            self.err(
                Code::Name0001,
                table_span,
                format!("no table is named {table}"),
            )
        })?;
        let mut targets = Vec::new();
        if columns.is_empty() {
            targets = (0..t.columns.len()).collect();
        } else {
            for c in columns {
                let i = t.column(&ident(c)).ok_or_else(|| {
                    self.err(
                        Code::Name0002,
                        c.span,
                        format!("{} has no column {}", t.name, ident(c)),
                    )
                })?;
                targets.push(i);
            }
        }
        let n = self.columns(rows).len();
        if n != targets.len() {
            return Err(self.err(
                Code::Dml0001,
                arity_span,
                format!("INSERT has {n} values for {} target columns", targets.len()),
            ));
        }
        for (k, i) in targets.iter().enumerate() {
            let from = self.columns(rows)[k].ty.clone();
            let to = &t.columns[*i].ty;
            if from != *to && !types::assignable(&from, to) {
                return Err(self.err(
                    Code::Type0001,
                    arity_span,
                    format!(
                        "column {} is {}, and the value is {}",
                        t.columns[*i].name,
                        to.name(),
                        from.name()
                    ),
                ));
            }
        }
        self.need(
            ObjectRef::Table(t.name.to_string()),
            Action::Insert,
            targets
                .iter()
                .map(|i| t.columns[*i].name.text.clone())
                .collect(),
            span,
        );
        let out = Self::changed_columns(&t);
        Ok(self.rel(
            RelOp::Insert {
                table: t,
                columns: targets,
            },
            vec![rows],
            vec![],
            out,
            span,
        ))
    }
}

/// A pattern variable's name as the IR prints it: folded to lowercase unless quoted, as CrossQL's names match
/// (DB 41 decision 51).
fn pattern_name(v: &Ident) -> String {
    if v.quoted {
        v.text.clone()
    } else {
        v.text.to_lowercase()
    }
}
