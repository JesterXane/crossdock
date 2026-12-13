//! Pipe steps and table operators with their own IR operator (wiki: CrossDB-IR-Text-Format, "Lowering"): `PIVOT`,
//! `UNPIVOT`, `MATCH_RECOGNIZE`, hierarchies, `TABLESAMPLE`, `ASSERT`, `DESCRIBE` and `JSON_TABLE`.

use crossdb_bind::bound::{
    self, ExprId as BExpr, ExprKind, JsonOn, JsonTableColumn, JsonTableDetail,
    MatchRecognizeDetail, Op as BOp, RowsPerMatch as BRows, UnpivotGroup as BGroup,
};
use crossdb_bind::functions::Kind as FnKind;
use crossdb_ir::op::{
    Behavior, JtCol, OutItem, PatternMode, PivotCell, Quotes, RowsPerMatch, SampleMethod, SortKey,
    TableOnError, UnpivotGroup, Wrapper,
};
use crossdb_ir::{ColId, Expr, ExprId, NodeId, Op};
use crossdb_types::document::Document;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::{Lowerer, Result, internal};

/// A pivot output column: a cell's own column, or the aggregate calls inside an expression and their hidden
/// cells.
type Cell = std::result::Result<ColId, Vec<(BExpr, ColId)>>;

impl Lowerer<'_> {
    /// Whether `e` is an aggregate call.
    fn is_aggregate(&self, e: BExpr) -> bool {
        match &self.bexpr(e).kind {
            ExprKind::Call {
                function,
                over: None,
                ..
            } => function.kind == FnKind::Aggregate,
            ExprKind::Op {
                op: BOp::Json { name, .. },
                ..
            } => matches!(*name, "JSON_OBJECTAGG" | "JSON_ARRAYAGG"),
            _ => false,
        }
    }

    /// The aggregate calls inside `e`, outermost first.
    fn aggregates_in(&self, e: BExpr, out: &mut Vec<BExpr>) {
        if self.is_aggregate(e) {
            out.push(e);
            return;
        }
        match &self.bexpr(e).kind {
            ExprKind::Op { args, .. } | ExprKind::Call { args, .. } => {
                args.iter().for_each(|a| self.aggregates_in(*a, out))
            }
            ExprKind::Cast { expr, .. } | ExprKind::Collate(expr) => self.aggregates_in(*expr, out),
            _ => {}
        }
    }

    /// `PIVOT`: one cell per value and aggregate. An aggregate inside an expression fills its cell in a hidden
    /// column, and a `Project` above computes the expression (decision 43).
    pub(crate) fn pivot(
        &mut self,
        rel: &bound::Rel,
        n_aggs: usize,
        group: &[usize],
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let mut input = self.rel(rel.inputs[0])?;
        let in_cols = self.cols_of(rel.inputs[0]);
        let aggs = &rel.exprs[..n_aggs];
        let values = &rel.exprs[n_aggs + 1..];
        let pivot = self.as_column(rel.exprs[n_aggs], &mut input)?;
        let group: Vec<ColId> = group.iter().map(|i| in_cols[*i]).collect();
        let mut cells = Vec::new();
        // Per output column after the group: the cell column, or the expression over hidden cells.
        let mut outs: Vec<(usize, Cell)> = Vec::new();
        for (k, v) in values.iter().enumerate() {
            let value = self.free_expr(*v)?;
            for (j, a) in aggs.iter().enumerate() {
                let at = group.len() + k * n_aggs + j;
                if self.is_aggregate(*a) {
                    let col = self.new_col(&rel.columns[at], span)?;
                    let agg = self.agg_call(*a, col, &mut input)?;
                    cells.push(PivotCell { value, agg });
                    outs.push((at, Ok(col)));
                } else {
                    let mut inner = Vec::new();
                    self.aggregates_in(*a, &mut inner);
                    let mut hidden = Vec::new();
                    for x in inner {
                        let b = self.bexpr(x).clone();
                        let col = self.temp_col(self.ty(x), true, b.span)?;
                        let agg = self.agg_call(x, col, &mut input)?;
                        cells.push(PivotCell { value, agg });
                        hidden.push((x, col));
                    }
                    outs.push((at, Err(hidden)));
                }
            }
        }
        let mut n = self.node(
            Op::Pivot {
                group: group.clone(),
                pivot,
                cells,
            },
            vec![input],
            span,
        )?;
        let mut cols = group.clone();
        if outs.iter().all(|o| o.1.is_ok()) {
            cols.extend(outs.iter().filter_map(|o| o.1.as_ref().ok().copied()));
            return Ok((n, cols));
        }
        let mut out: Vec<OutItem> = group
            .iter()
            .map(|c| OutItem {
                col: *c,
                expr: None,
            })
            .collect();
        for (at, cell) in outs {
            let item = match cell {
                Ok(col) => OutItem { col, expr: None },
                Err(h) => {
                    self.agg_cols = h;
                    let a = rel.exprs[(at - group.len()) % n_aggs];
                    let x = self.free_expr(a);
                    self.agg_cols.clear();
                    OutItem {
                        col: self.new_col(&rel.columns[at], span)?,
                        expr: Some(x?),
                    }
                }
            };
            cols.push(item.col);
            out.push(item);
        }
        n = self.node(Op::Project { out }, vec![n], span)?;
        Ok((n, cols))
    }

    /// `UNPIVOT`: one `Unpivot` (decision 42). A group column of another type than its value column is cast
    /// by a `Project` below.
    pub(crate) fn unpivot(
        &mut self,
        rel: &bound::Rel,
        include_nulls: bool,
        kept: &[usize],
        groups: &[BGroup],
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let mut input = self.rel(rel.inputs[0])?;
        let in_cols = self.cols_of(rel.inputs[0]);
        let name_col = &rel.columns[kept.len()];
        let value_cols = &rel.columns[kept.len() + 1..];
        let mut out: Vec<OutItem> = kept
            .iter()
            .map(|i| OutItem {
                col: in_cols[*i],
                expr: None,
            })
            .collect();
        let mut cast = false;
        let mut ir_groups = Vec::new();
        for g in groups {
            let mut cols = Vec::new();
            for (k, i) in g.columns.iter().enumerate() {
                let c = in_cols[*i];
                let ty = &value_cols[k].ty;
                let col = if self.ir.column(c).ty == *ty {
                    out.push(OutItem { col: c, expr: None });
                    c
                } else {
                    cast = true;
                    let a = self.ir_expr(Expr::Col(c), span)?;
                    let x = self.ir_expr(
                        Expr::Cast {
                            arg: a,
                            ty: ty.clone(),
                        },
                        span,
                    )?;
                    let t = self.temp_col(ty.clone(), self.ir.column(c).nullable, span)?;
                    out.push(OutItem {
                        col: t,
                        expr: Some(x),
                    });
                    t
                };
                cols.push(col);
            }
            let label = self.label(&name_col.ty, &g.label, span)?;
            ir_groups.push(UnpivotGroup { cols, label });
        }
        if cast {
            input = self.node(Op::Project { out }, vec![input], span)?;
        }
        let name = self.new_col(name_col, span)?;
        let mut values = Vec::new();
        for c in value_cols {
            values.push(self.new_col(c, span)?);
        }
        let n = self.node(
            Op::Unpivot {
                groups: ir_groups,
                values: values.clone(),
                name,
                include_nulls,
            },
            vec![input],
            span,
        )?;
        let mut cols: Vec<ColId> = kept.iter().map(|i| in_cols[*i]).collect();
        cols.push(name);
        cols.extend(values);
        Ok((n, cols))
    }

    /// An `UNPIVOT` label as a literal of the name column's type.
    fn label(&mut self, ty: &Type, text: &str, span: crate::Span) -> Result<ExprId> {
        let value = if *ty == Type::Text {
            Value::Text(text.to_string())
        } else {
            Value::parse(ty, text).map_err(|_| {
                internal(
                    span,
                    format!("the UNPIVOT label {text} isn't a {}", ty.name()),
                )
            })?
        };
        self.ir_expr(
            Expr::Lit {
                ty: ty.clone(),
                value: Some(value),
            },
            span,
        )
    }

    /// `MATCH_RECOGNIZE`: its keys are columns; its measures and conditions are expressions with the row-pattern
    /// functions, and its pattern is structured (DB 41 decision 51).
    pub(crate) fn match_recognize(
        &mut self,
        rel: &bound::Rel,
        d: &MatchRecognizeDetail,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let mut input = self.rel(rel.inputs[0])?;
        let mut partition = Vec::new();
        for p in &rel.exprs[..d.partition] {
            partition.push(self.as_column(*p, &mut input)?);
        }
        let mut order = Vec::new();
        for (k, (asc, nulls_first)) in d.order.iter().enumerate() {
            let col = self.as_column(rel.exprs[d.partition + k], &mut input)?;
            order.push(SortKey {
                col,
                desc: !asc,
                nulls_first: nulls_first.unwrap_or(!asc),
            });
        }
        let rows = match d.rows {
            BRows::One => RowsPerMatch::One,
            BRows::All => RowsPerMatch::All,
            BRows::AllShowEmpty => RowsPerMatch::AllShowEmpty,
            BRows::AllOmitEmpty => RowsPerMatch::AllOmitEmpty,
            BRows::AllWithUnmatched => RowsPerMatch::AllWithUnmatched,
        };
        let mut cols = if rows.all() {
            self.cols_of(rel.inputs[0])
        } else {
            partition.clone()
        };
        let first_measure = cols.len();
        let first_define = d.partition + d.order.len();
        let first_measure_expr = first_define + d.define.len();
        self.in_pattern = true;
        type Lowered = (Vec<(String, ExprId)>, Vec<ExprId>);
        let lowered = (|| -> Result<Lowered> {
            let mut define = Vec::new();
            for (k, (name, _)) in d.define.iter().enumerate() {
                let e = self.expr(rel.exprs[first_define + k], &mut input)?;
                define.push((name.clone(), e));
            }
            let mut ms = Vec::new();
            for k in 0..d.measures.len() {
                ms.push(self.expr(rel.exprs[first_measure_expr + k], &mut input)?);
            }
            Ok((define, ms))
        })();
        self.in_pattern = false;
        let (define, measure_exprs) = lowered?;
        let mut measures = Vec::new();
        for (k, e) in measure_exprs.into_iter().enumerate() {
            let col = self.new_col(&rel.columns[first_measure + k], span)?;
            measures.push((col, e));
            cols.push(col);
        }
        let pattern = crossdb_ir::op::RowPattern::parse(&d.pattern, true)
            .map_err(|m| internal(span, format!("the bound pattern doesn't parse: {m}")))?;
        let n = self.node(
            Op::MatchRecognize {
                partition,
                order,
                measures,
                rows,
                skip: d.skip.clone(),
                mode: d.seek.map(|s| {
                    if s {
                        PatternMode::Seek
                    } else {
                        PatternMode::Initial
                    }
                }),
                pattern,
                subsets: d.subsets.clone(),
                define,
            },
            vec![input],
            span,
        )?;
        Ok((n, cols))
    }

    /// `DESCENDANTS OF` / `ANCESTORS OF`: `TreeDescendants` or `TreeAncestors`.
    pub(crate) fn hierarchy(
        &mut self,
        rel: &bound::Rel,
        ancestors: bool,
        inclusive: bool,
        depth: bool,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let mut input = self.rel(rel.inputs[0])?;
        let mut cols = self.cols_of(rel.inputs[0]);
        let base = cols.len();
        let src = self.as_column(rel.exprs[0], &mut input)?;
        let max = match rel.exprs.get(1) {
            Some(m) => Some(self.free_expr(*m)?),
            None => None,
        };
        let out = self.new_col(&rel.columns[base], span)?;
        cols.push(out);
        let depth = if depth {
            let c = self.new_col(&rel.columns[base + 1], span)?;
            cols.push(c);
            Some(c)
        } else {
            None
        };
        let op = if ancestors {
            Op::TreeAncestors {
                src,
                out,
                depth,
                max,
                inclusive,
            }
        } else {
            Op::TreeDescendants {
                src,
                out,
                depth,
                max,
                inclusive,
            }
        };
        let n = self.node(op, vec![input], span)?;
        Ok((n, cols))
    }

    /// `TABLESAMPLE`.
    pub(crate) fn sample(
        &mut self,
        rel: &bound::Rel,
        method: &str,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let input = self.rel(rel.inputs[0])?;
        let method = SampleMethod::from_word(&method.to_ascii_lowercase())
            .ok_or_else(|| internal(span, format!("{method} is not a sample method")))?;
        let percent = self.free_expr(rel.exprs[0])?;
        let seed = match rel.exprs.get(1) {
            Some(s) => Some(self.free_expr(*s)?),
            None => None,
        };
        let n = self.node(
            Op::Sample {
                method,
                percent,
                seed,
            },
            vec![input],
            span,
        )?;
        Ok((n, self.cols_of(rel.inputs[0])))
    }

    /// `ASSERT`: its condition and its message.
    pub(crate) fn assert(&mut self, rel: &bound::Rel) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let mut input = self.rel(rel.inputs[0])?;
        let cols = self.cols_of(rel.inputs[0]);
        let cond = self.expr(rel.exprs[0], &mut input)?;
        let mut payload = Vec::new();
        for e in &rel.exprs[1..] {
            payload.push(self.expr(*e, &mut input)?);
        }
        let n = self.node(Op::Assert { cond, payload }, vec![input], span)?;
        Ok((n, cols))
    }

    /// `DESCRIBE`: a `Values` row per input column, computed here (decision 29). Its input is not run.
    pub(crate) fn describe(&mut self, rel: &bound::Rel) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let described = self.st.tree.rel(rel.inputs[0]).columns.clone();
        let mut cols = Vec::new();
        for c in &rel.columns {
            cols.push(self.new_col(c, span)?);
        }
        let mut rows = Vec::new();
        for (i, c) in described.iter().enumerate() {
            let position = i32::try_from(i + 1)
                .map_err(|_| internal(span, "more columns than an INT32 counts"))?;
            let name = c.name.as_ref().map(|n| Value::Text(n.text.clone()));
            let model = if c.model.graph.is_none() && c.model.labels.is_empty() {
                None
            } else {
                let doc = Document::parse(&model_json(&c.model))
                    .map_err(|_| internal(span, "a model description that isn't JSON"))?;
                Some(Value::Document(doc))
            };
            let mut row = Vec::new();
            for (ty, v) in [
                (Type::Int32, Some(Value::Int32(position))),
                (Type::Text, name),
                (Type::Text, Some(Value::Text(c.ty.name()))),
                (Type::Document, model),
            ] {
                row.push(self.ir_expr(Expr::Lit { ty, value: v }, span)?);
            }
            rows.push(row);
        }
        let n = self.node(
            Op::Values {
                cols: cols.clone(),
                rows,
            },
            vec![],
            span,
        )?;
        Ok((n, cols))
    }

    /// `JSON_TABLE` (decision 28). A context that reads another source's columns makes it the inner side of the
    /// `Apply` its `LATERAL` join lowers to.
    pub(crate) fn json_table(
        &mut self,
        rel: &bound::Rel,
        d: &JsonTableDetail,
    ) -> Result<(NodeId, Vec<ColId>)> {
        let span = rel.span;
        let ctx = self.free_expr(d.context)?;
        let path = self.free_expr(d.path)?;
        let mut passing = Vec::new();
        for (name, x) in &d.passing {
            passing.push((name.clone(), self.free_expr(*x)?));
        }
        let mut at = 0;
        let jt = self.jt_cols(&d.columns, rel, &mut at)?;
        let on_error = d.error_on_error.map(|e| {
            if e {
                TableOnError::Error
            } else {
                TableOnError::Empty
            }
        });
        let n = self.node(
            Op::JsonTable {
                ctx,
                format_json: d.format_json,
                path,
                passing,
                cols: jt,
                on_error,
            },
            vec![],
            span,
        )?;
        Ok((n, self.outputs(n)))
    }

    fn jt_cols(
        &mut self,
        cs: &[JsonTableColumn],
        rel: &bound::Rel,
        at: &mut usize,
    ) -> Result<Vec<JtCol>> {
        let span = rel.span;
        let mut out = Vec::new();
        for c in cs {
            out.push(match c {
                JsonTableColumn::Ordinality => {
                    let col = self.new_col(&rel.columns[*at], span)?;
                    *at += 1;
                    JtCol::Ordinality(col)
                }
                JsonTableColumn::Regular {
                    path,
                    exists,
                    format_json,
                    wrapper,
                    keep_quotes,
                    on_empty,
                    on_error,
                } => {
                    let col = self.new_col(&rel.columns[*at], span)?;
                    *at += 1;
                    let path = match path {
                        Some(p) => Some(self.free_expr(*p)?),
                        None => None,
                    };
                    let wrapper = match wrapper {
                        Some(w) => Some(
                            Wrapper::from_word(&w.to_ascii_lowercase())
                                .ok_or_else(|| internal(span, format!("{w} is not a wrapper")))?,
                        ),
                        None => None,
                    };
                    JtCol::Regular {
                        col,
                        path,
                        exists: *exists,
                        format_json: *format_json,
                        wrapper,
                        quotes: keep_quotes.map(|k| if k { Quotes::Keep } else { Quotes::Omit }),
                        on_empty: self.behavior(*on_empty)?,
                        on_error: self.behavior(*on_error)?,
                    }
                }
                JsonTableColumn::Nested { path, columns } => JtCol::Nested {
                    path: self.free_expr(*path)?,
                    cols: self.jt_cols(columns, rel, at)?,
                },
            });
        }
        Ok(out)
    }

    fn behavior(&mut self, on: Option<JsonOn>) -> Result<Option<Behavior>> {
        let Some(o) = on else {
            return Ok(None);
        };
        Ok(Some(match o {
            JsonOn::Error => Behavior::Error,
            JsonOn::Null => Behavior::Null,
            JsonOn::Default(e) => Behavior::Default(self.free_expr(e)?),
            JsonOn::EmptyArray => Behavior::EmptyArray,
            JsonOn::EmptyObject => Behavior::EmptyObject,
            JsonOn::True => Behavior::True,
            JsonOn::False => Behavior::False,
            JsonOn::Unknown => Behavior::Unknown,
        }))
    }
}

/// A column's model metadata as `DESCRIBE`'s `model` document: `{"graph": …, "labels": […]}`.
fn model_json(m: &bound::Model) -> String {
    let mut s = String::from("{");
    if let Some(g) = &m.graph {
        s.push_str("\"graph\": ");
        json_string(&mut s, g);
        s.push_str(", ");
    }
    s.push_str("\"labels\": [");
    for (i, l) in m.labels.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        json_string(&mut s, l);
    }
    s.push_str("]}");
    s
}

/// Writes `t` as a JSON string (RFC 8259, section 7).
fn json_string(out: &mut String, t: &str) {
    out.push('"');
    for c in t.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}
