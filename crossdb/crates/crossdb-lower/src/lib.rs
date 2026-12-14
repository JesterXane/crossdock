//! Lowers one DB 36 bound statement to one DB 37 IR (wiki: CrossDB-IR-Text-Format, "Lowering").
//!
//! - [`expr`]: expressions, literals and subqueries;
//! - [`rel`]: queries and pipe steps;
//! - [`change`]: data change;
//! - [`graph`]: graph pattern matching and graph data change;
//! - [`schema`]: DDL, transaction and session statements;
//! - [`metrics`]: the lowering metrics (rule 8).
//!
//! Every bound relation lowers once ([`Lowerer::rel`] keeps the node it built), so a `WITH` query is shared by its
//! references (DB 37 decision 4). A bound relation's output columns map to IR columns; a node that passes its
//! input's column on keeps the same IR column.

#![forbid(unsafe_code)]

mod change;
mod expr;
mod graph;
pub mod metrics;
mod rel;
mod schema;
mod steps;

use std::collections::HashMap;
use std::fmt;

use crossdb_bind::bound::{self, Kind, RelId, Statement};
use crossdb_crossql::span::Span;
use crossdb_ir::op::QName;
use crossdb_ir::{ColId, Column, ExprId, Ir, IrError, NodeId, ParamId};
use crossdb_types::ty::Type;

/// Why a statement can't be lowered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LowerError {
    /// `CQ-LOWER-0001`, `CQ-LOWER-0002`, or `XX000` for an internal error.
    pub code: &'static str,
    pub sqlstate: &'static str,
    pub span: Span,
    pub message: String,
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.code, self.sqlstate, self.message)
    }
}

impl std::error::Error for LowerError {}

pub type Result<T> = std::result::Result<T, LowerError>;

/// Where in the statement's text each IR item came from (JAM-1057 decision 25dc). It stays in memory beside the
/// IR and is not part of the IR text format, so an IR read from a file has none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Spans {
    /// Each expression's span; an expression the IR shares between places keeps the first.
    pub exprs: HashMap<ExprId, Span>,
    /// Each node's span: the step or clause it came from.
    pub nodes: HashMap<NodeId, Span>,
    /// Each `Values` row's span, by node and row.
    pub rows: HashMap<(NodeId, usize), Span>,
    /// Each aggregate or window call's span, by the column it defines.
    pub calls: HashMap<ColId, Span>,
}

impl Spans {
    /// The span of a run-time error's IR item, if this map has one. A cell is its expression's span.
    pub fn of(&self, ir: &Ir, at: Item) -> Option<Span> {
        match at {
            Item::Expr(e) => self.exprs.get(&e).copied(),
            Item::Node(n) => self.nodes.get(&n).copied(),
            Item::Row(n, r) => self.rows.get(&(n, r)).copied(),
            Item::Call(c) => self.calls.get(&c).copied(),
            Item::Cell(n, r, c) => match &ir.node(n).op {
                crossdb_ir::Op::Values { rows, .. } => rows
                    .get(r)
                    .and_then(|row| row.get(c))
                    .and_then(|e| self.exprs.get(e).copied()),
                _ => None,
            },
        }
    }
}

/// An IR item a span can be asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Expr(ExprId),
    Node(NodeId),
    /// A `Values` node's row.
    Row(NodeId, usize),
    /// The aggregate or window call that defines a column.
    Call(ColId),
    /// A `Values` node's cell: row, then column.
    Cell(NodeId, usize, usize),
}

/// Lowers `st`.
pub fn lower(st: &Statement) -> Result<Ir> {
    lower_located(st).map(|(ir, _)| ir)
}

/// Lowers `st`, with the span map its run-time errors are located through (decision 25dc).
pub fn lower_located(st: &Statement) -> Result<(Ir, Spans)> {
    let mut l = Lowerer {
        st,
        ir: Ir::new(),
        cols: vec![None; st.tree.rels.len()],
        nodes: vec![None; st.tree.rels.len()],
        referenced: vec![false; st.tree.rels.len()],
        params: Vec::new(),
        agg_cols: Vec::new(),
        in_pattern: false,
        locals: Vec::new(),
        rowids: Vec::new(),
        spans: Spans::default(),
    };
    l.params()?;
    let roots = match &st.kind {
        Kind::Query | Kind::Change => {
            let results: Vec<RelId> = if st.results.is_empty() {
                st.root.into_iter().collect()
            } else {
                st.results.clone()
            };
            let mut roots = Vec::new();
            for r in results {
                roots.push(l.root(r)?);
            }
            roots
        }
        Kind::Ddl(d) => vec![l.ddl(d)?],
        Kind::Transaction(t) => vec![l.transaction(t)?],
        Kind::Session(items) => l.session(items)?,
    };
    l.ir.set_return(roots).map_err(|e| l.ir_err(e, st.span))?;
    Ok((l.ir, l.spans))
}

pub(crate) struct Lowerer<'a> {
    pub st: &'a Statement,
    pub ir: Ir,
    /// Each bound relation's output columns, once lowered.
    pub cols: Vec<Option<Vec<ColId>>>,
    /// Each bound relation's node, once lowered.
    pub nodes: Vec<Option<NodeId>>,
    /// Each `WITH` query already referenced: a later reference renames its columns (DB 37 decision 49).
    pub referenced: Vec<bool>,
    /// The IR parameter of each bound parameter.
    pub params: Vec<ParamId>,
    /// Aggregate calls that a `Pivot` cell already computes, and the column that holds each (decision 43).
    pub agg_cols: Vec<(bound::ExprId, ColId)>,
    /// Lowering a MATCH_RECOGNIZE measure or condition: an aggregate is `pattern_agg` (DB 41 decision 51).
    pub in_pattern: bool,
    /// Each `PathSearch`'s columns local to one repetition (decision 25am), by its bound relation.
    pub locals: Vec<(RelId, Vec<ColId>)>,
    /// The row id columns of change targets' scans: projections over a target pass them through.
    pub rowids: Vec<ColId>,
    /// Where each IR item came from (decision 25dc).
    pub spans: Spans,
}

impl<'a> Lowerer<'a> {
    pub fn ir_err(&self, e: IrError, span: Span) -> LowerError {
        match e {
            IrError::TooLarge(_) => LowerError {
                code: "CQ-LOWER-0001",
                sqlstate: "54001",
                span: self.st.span,
                message: format!("the statement's logical IR would exceed a limit of the IR: {e}"),
            },
            IrError::TooDeep => LowerError {
                code: "CQ-LOWER-0002",
                sqlstate: "54001",
                span: self.st.span,
                message: "the statement's expressions nest more than 256 levels deep".into(),
            },
            IrError::Invalid(m) => internal(span, m),
        }
    }

    /// Adds a node.
    pub fn node(&mut self, op: crossdb_ir::Op, inputs: Vec<NodeId>, span: Span) -> Result<NodeId> {
        let n = self
            .ir
            .add_node(op, inputs)
            .map_err(|e| self.ir_err(e, span))?;
        self.spans.nodes.entry(n).or_insert(span);
        Ok(n)
    }

    /// Adds a column.
    pub fn col(&mut self, c: Column, span: Span) -> Result<ColId> {
        self.ir.add_col(c).map_err(|e| self.ir_err(e, span))
    }

    /// A new IR column for a bound column.
    pub fn new_col(&mut self, c: &bound::Column, span: Span) -> Result<ColId> {
        self.col(
            Column {
                name: c.name.as_ref().map(|n| n.text.clone()).unwrap_or_default(),
                ty: c.ty.clone(),
                nullable: c.nullable,
                collation: c
                    .collation
                    .as_ref()
                    .and_then(|x| x.name())
                    .map(str::to_owned),
                base: None,
            },
            span,
        )
    }

    /// A new unnamed IR column.
    pub fn temp_col(&mut self, ty: Type, nullable: bool, span: Span) -> Result<ColId> {
        self.col(
            Column {
                name: String::new(),
                ty,
                nullable,
                collation: None,
                base: None,
            },
            span,
        )
    }

    /// A node's output columns.
    pub fn outputs(&self, n: NodeId) -> Vec<ColId> {
        self.ir.node(n).props.outputs.clone()
    }

    fn params(&mut self) -> Result<()> {
        let mut positional = 0;
        for p in &self.st.params {
            let marker = match p.name.strip_prefix('$') {
                Some(m) => m.trim_start_matches('$').to_string(),
                None => {
                    positional += 1;
                    positional.to_string()
                }
            };
            let ty =
                p.ty.known()
                    .cloned()
                    .ok_or_else(|| internal(p.span, format!("parameter {} has no type", p.name)))?;
            let id = self
                .ir
                .add_param(crossdb_ir::Param {
                    marker,
                    ty,
                    // DB 37 decision 47: any parameter can be bound to NULL.
                    nullable: true,
                })
                .map_err(|e| self.ir_err(e, p.span))?;
            self.params.push(id);
        }
        Ok(())
    }
}

/// A catalog name as an IR qualified name.
pub(crate) fn qname(n: &crossdb_catalog::Name) -> QName {
    QName(n.parts.iter().map(|p| p.text.clone()).collect())
}

/// An internal error: the binder gave a shape lowering doesn't accept.
pub(crate) fn internal(span: Span, m: impl Into<String>) -> LowerError {
    LowerError {
        code: "XX000",
        sqlstate: "XX000",
        span,
        message: m.into(),
    }
}
