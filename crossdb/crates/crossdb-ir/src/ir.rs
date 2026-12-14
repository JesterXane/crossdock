//! The arena (DB 37 decision 4): one per statement. Nodes, expressions, columns and parameters live in vectors
//! and refer to each other by 32-bit ids. Nodes are immutable once added; their properties are derived when they
//! are added (decision 7).

use crate::expr::{Expr, Func, PathStep, values};
use crate::graph::GraphAction;
use crate::id::{ColId, ColSet, ExprId, NodeId, ParamId};
use crate::op::{
    ApplyKind, Behavior, HopCount, JoinKind, JtCol, Op, QName, RepeatUnit, RowsPerMatch, SetMap,
};
use crate::props::{Card, Fd, Props, closure, normalize};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use std::collections::BTreeSet;
use std::fmt;

/// The deepest expression nesting the IR accepts (wiki CrossDB-IR-Text-Format, "Expressions").
pub const MAX_EXPR_DEPTH: usize = 256;

/// A column's description (decision 14).
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    /// The display name. May be empty.
    pub name: String,
    pub ty: Type,
    pub nullable: bool,
    /// The collation of a text column (DB 36 decision 9).
    pub collation: Option<String>,
    /// The base table and its column, for a stored column; the column is `rowid` for a row id.
    pub base: Option<(QName, String)>,
}

/// A statement parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    /// The marker without `$`: `1`, `customer`.
    pub marker: String,
    pub ty: Type,
    pub nullable: bool,
}

/// A node: its operator, its inputs and its derived properties.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub op: Op,
    pub inputs: Vec<NodeId>,
    pub props: Props,
}

/// Why the arena refused something. The text reader turns it into a located read error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IrError {
    /// More than 2^32 - 1 nodes, expressions, columns or parameters (`CQ-LOWER-0001` when lowering).
    TooLarge(&'static str),
    /// An expression nested deeper than [`MAX_EXPR_DEPTH`] (`CQ-LOWER-0002` when lowering).
    TooDeep,
    /// Anything else that makes the IR invalid.
    Invalid(String),
}

impl fmt::Display for IrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IrError::TooLarge(what) => write!(f, "too many {what} for one statement"),
            IrError::TooDeep => write!(f, "expressions nest deeper than {MAX_EXPR_DEPTH}"),
            IrError::Invalid(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for IrError {}

fn invalid<T>(m: impl Into<String>) -> Result<T, IrError> {
    Err(IrError::Invalid(m.into()))
}

/// The IR of one statement.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ir {
    nodes: Vec<Node>,
    exprs: Vec<Expr>,
    expr_depth: Vec<u16>,
    cols: Vec<Column>,
    /// The node that defines each column, once one has.
    defined_by: Vec<Option<NodeId>>,
    params: Vec<Param>,
    /// `None` until set; `Some(vec![])` is `return none`.
    returns: Option<Vec<NodeId>>,
}

fn next_id(len: usize, what: &'static str) -> Result<u32, IrError> {
    u32::try_from(len)
        .ok()
        .filter(|n| *n < u32::MAX)
        .ok_or(IrError::TooLarge(what))
}

impl Ir {
    /// An empty arena.
    pub fn new() -> Ir {
        Ir::default()
    }

    /// Adds a parameter. Markers are unique.
    pub fn add_param(&mut self, p: Param) -> Result<ParamId, IrError> {
        if self.params.iter().any(|q| q.marker == p.marker) {
            return invalid(format!("parameter ${} is declared twice", p.marker));
        }
        let id = next_id(self.params.len(), "parameters")?;
        self.params.push(p);
        Ok(ParamId(id))
    }

    /// Adds a column. A node must then define it.
    pub fn add_col(&mut self, c: Column) -> Result<ColId, IrError> {
        let id = next_id(self.cols.len(), "columns")?;
        self.cols.push(c);
        self.defined_by.push(None);
        Ok(ColId(id))
    }

    /// Adds an expression, checking its children exist, its depth, and its argument types.
    pub fn add_expr(&mut self, e: Expr) -> Result<ExprId, IrError> {
        let id = next_id(self.exprs.len(), "expressions")?;
        let mut depth = 0u16;
        for c in expr_children(&e) {
            let d = *self
                .expr_depth
                .get(c.index())
                .ok_or_else(|| IrError::Invalid("unknown expression".into()))?;
            depth = depth.max(d);
        }
        if usize::from(depth) + 1 > MAX_EXPR_DEPTH {
            return Err(IrError::TooDeep);
        }
        match &e {
            Expr::Col(c) => {
                self.col(*c)?;
            }
            Expr::Param(p) => {
                if p.index() >= self.params.len() {
                    return invalid("unknown parameter");
                }
            }
            Expr::Lit { ty, value: Some(v) } => {
                v.check(ty)
                    .map_err(|err| IrError::Invalid(format!("literal is not a {ty}: {err}")))?;
            }
            _ => {}
        }
        self.check_types(&e)?;
        self.exprs.push(e);
        self.expr_depth.push(depth + 1);
        Ok(ExprId(id))
    }

    fn check_types(&self, e: &Expr) -> Result<(), IrError> {
        let (func, ty, args) = match e {
            Expr::Call { func, ty, args } => (func, ty, args),
            Expr::Navigate { arg, path, .. } | Expr::Has { arg, path, .. } => {
                let t = self.expr_type(*arg);
                if !matches!(t, Type::Document | Type::Json) {
                    return invalid(format!("a path needs a DOCUMENT or JSON value, not {t}"));
                }
                return self.check_path(path);
            }
            _ => return Ok(()),
        };
        func.check_args(args).map_err(IrError::Invalid)?;
        if func.is_predicate() && *ty != Type::Boolean {
            return invalid(format!("{} returns BOOLEAN", func.name()));
        }
        let vals = values(args);
        let types: Vec<Type> = vals.iter().map(|a| self.expr_type(*a)).collect();
        let all_same = |ts: &[Type]| ts.windows(2).all(|w| w[0] == w[1]);
        match func {
            Func::And
            | Func::Or
            | Func::Xor
            | Func::Not
            | Func::IsTrue
            | Func::IsFalse
            | Func::IsUnknown => {
                if let Some(t) = types.iter().find(|t| **t != Type::Boolean) {
                    return invalid(format!("{} needs BOOLEAN arguments, not {t}", func.name()));
                }
            }
            Func::Eq
            | Func::Ne
            | Func::Lt
            | Func::Le
            | Func::Gt
            | Func::Ge
            | Func::IsDistinct
            | Func::IsNotDistinct
            | Func::InList
            | Func::Between
            | Func::BetweenSymmetric => {
                if !all_same(&types) {
                    return invalid(format!(
                        "{} compares values of one type: {}",
                        func.name(),
                        type_list(&types)
                    ));
                }
            }
            Func::Coalesce | Func::NullIf => {
                if !all_same(&types) || types[0] != *ty {
                    return invalid(format!(
                        "{} needs arguments of its type {ty}: {}",
                        func.name(),
                        type_list(&types)
                    ));
                }
            }
            Func::Case => {
                let n = vals.len();
                for (i, t) in types.iter().enumerate() {
                    let is_cond = i % 2 == 0 && i + 1 < n;
                    let want = if is_cond { &Type::Boolean } else { ty };
                    if t != want {
                        return invalid(format!("case argument {} is {t}, not {want}", i + 1));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// A document path's indexes are `INT64` and its filters `BOOLEAN`.
    fn check_path(&self, path: &[PathStep]) -> Result<(), IrError> {
        if path.is_empty() {
            return invalid("a path has at least one step");
        }
        for step in path {
            if let PathStep::Elements { indexes, filter } = step {
                for (a, b) in indexes.iter().flatten() {
                    for e in std::iter::once(a).chain(b) {
                        let t = self.expr_type(*e);
                        if t != Type::Int64 {
                            return invalid(format!("a path index is INT64, not {t}"));
                        }
                    }
                }
                if let Some(f) = filter {
                    let t = self.expr_type(*f);
                    if t != Type::Boolean {
                        return invalid(format!("a path filter is BOOLEAN, not {t}"));
                    }
                }
            }
        }
        Ok(())
    }

    /// The columns a node defines: its operator's, less those a `Match` pattern, a graph insert or an
    /// `Expand` to a bound node takes from the input.
    fn defined_for(&self, op: &Op, inputs: &[NodeId]) -> Vec<ColId> {
        let mut v = op.defined_cols();
        if let Some(i) = inputs.first() {
            let visible = self.nodes[i.index()].props.output_set();
            match op {
                Op::Match { .. } | Op::GraphChange { .. } => v.retain(|c| !visible.contains(*c)),
                // A hop to a node the input already has closes a cycle: it defines no column (decision 25az).
                Op::Expand { to, .. } if visible.contains(*to) => v.retain(|c| c != to),
                _ => {}
            }
        }
        v
    }

    /// The columns a node defines, in printed order.
    pub fn defined_cols(&self, n: NodeId) -> Vec<ColId> {
        let node = &self.nodes[n.index()];
        self.defined_for(&node.op, &node.inputs)
    }

    /// Adds a node: checks its inputs, fields and column scopes, then derives its properties.
    pub fn add_node(&mut self, op: Op, inputs: Vec<NodeId>) -> Result<NodeId, IrError> {
        let id = next_id(self.nodes.len(), "nodes")?;
        let (min, max) = op.arity();
        if inputs.len() < min || max.is_some_and(|m| inputs.len() > m) {
            return invalid(format!(
                "{} takes {min}{} inputs, not {}",
                op.name(),
                arity_tail(max),
                inputs.len()
            ));
        }
        for i in &inputs {
            if i.index() >= self.nodes.len() {
                return invalid(format!("unknown input {i}"));
            }
        }
        // A node that sees its inputs' columns together never has two inputs that output the same column (DB 37
        // decision 49). A set operation's map names its sources per input, so its inputs may share one.
        let per_input = matches!(
            op,
            Op::SetOp { .. } | Op::RecursiveUnion { .. } | Op::Choose { .. }
        );
        let mut from_inputs = ColSet::new();
        for i in inputs.iter().filter(|_| !per_input) {
            let out = self.nodes[i.index()].props.output_set();
            if let Some(c) = out.intersect(&from_inputs).iter().next() {
                return invalid(format!("two inputs output column {c}"));
            }
            from_inputs = from_inputs.union(&out);
        }
        let defined = self.defined_for(&op, &inputs);
        let mut seen = ColSet::new();
        for c in &defined {
            self.col(*c)?;
            if self.defined_by[c.index()].is_some() || seen.contains(*c) {
                return invalid(format!("column {c} is defined twice"));
            }
            seen.insert(*c);
        }
        self.check_fields(&op, &inputs)?;
        // An optional graph step pads an input row that finds nothing with nulls (decision 25az).
        let optional = matches!(
            op,
            Op::NodeScan { optional: true, .. }
                | Op::Expand { optional: true, .. }
                | Op::PathSearch { optional: true, .. }
        );
        if optional && !inputs.is_empty() {
            let local = op.local_cols();
            if let Some(c) = defined
                .iter()
                .find(|c| !local.contains(c) && !self.cols[c.index()].nullable)
            {
                return invalid(format!(
                    "an optional {} defines {c} not-null, but pads it with null",
                    op.name()
                ));
            }
        }
        let props = self.derive(&op, &inputs, &defined)?;
        for c in &defined {
            self.defined_by[c.index()] = Some(NodeId(id));
        }
        self.nodes.push(Node { op, inputs, props });
        Ok(NodeId(id))
    }

    /// Sets what the statement returns: nodes, or none.
    pub fn set_return(&mut self, nodes: Vec<NodeId>) -> Result<(), IrError> {
        for n in &nodes {
            let node = self
                .nodes
                .get(n.index())
                .ok_or_else(|| IrError::Invalid(format!("unknown node {n}")))?;
            if !node.props.outer.is_empty() {
                return invalid(format!("{n} uses columns no node provides"));
            }
        }
        self.returns = Some(nodes);
        Ok(())
    }

    /// The returned nodes; `None` before [`Ir::set_return`].
    pub fn returns(&self) -> Option<&[NodeId]> {
        self.returns.as_deref()
    }

    /// A node.
    pub fn node(&self, n: NodeId) -> &Node {
        &self.nodes[n.index()]
    }

    /// Every node, in the order added.
    pub fn nodes(&self) -> impl Iterator<Item = (NodeId, &Node)> {
        self.nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (NodeId(i as u32), n))
    }

    /// An expression.
    pub fn expr(&self, e: ExprId) -> &Expr {
        &self.exprs[e.index()]
    }

    /// Every expression, in the order added.
    pub fn exprs(&self) -> impl Iterator<Item = &Expr> {
        self.exprs.iter()
    }

    /// A column's description.
    pub fn column(&self, c: ColId) -> &Column {
        &self.cols[c.index()]
    }

    /// The number of columns.
    pub fn col_count(&self) -> usize {
        self.cols.len()
    }

    /// The number of nodes.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// A parameter.
    pub fn param(&self, p: ParamId) -> &Param {
        &self.params[p.index()]
    }

    /// Every parameter, in the order added.
    pub fn params(&self) -> impl Iterator<Item = (ParamId, &Param)> {
        self.params
            .iter()
            .enumerate()
            .map(|(i, p)| (ParamId(i as u32), p))
    }

    fn col(&self, c: ColId) -> Result<&Column, IrError> {
        self.cols
            .get(c.index())
            .ok_or_else(|| IrError::Invalid(format!("unknown column {c}")))
    }

    /// An expression's result type.
    pub fn expr_type(&self, e: ExprId) -> Type {
        match &self.exprs[e.index()] {
            Expr::Col(c) => self.cols[c.index()].ty.clone(),
            Expr::Param(p) => self.params[p.index()].ty.clone(),
            Expr::Lit { ty, .. } | Expr::Call { ty, .. } | Expr::Cast { ty, .. } => ty.clone(),
            Expr::Collate { arg, .. } => self.expr_type(*arg),
            Expr::Navigate { ty, .. } => ty.clone(),
            Expr::Has { .. } => Type::Boolean,
            Expr::Current => Type::Document,
            Expr::Legacy { ty, .. } => ty.clone(),
        }
    }

    /// The columns an expression refers to.
    pub fn expr_cols(&self, e: ExprId) -> ColSet {
        let mut out = ColSet::new();
        let mut stack = vec![e];
        while let Some(e) = stack.pop() {
            let x = &self.exprs[e.index()];
            if let Expr::Col(c) = x {
                out.insert(*c);
            }
            stack.extend(expr_children(x));
        }
        out
    }

    /// The literal `u64` value of an expression, when it is a non-negative integer literal.
    fn literal_count(&self, e: ExprId) -> Option<u64> {
        match &self.exprs[e.index()] {
            Expr::Lit { value: Some(v), .. } => match v {
                Value::Int8(x) => u64::try_from(*x).ok(),
                Value::Int16(x) => u64::try_from(*x).ok(),
                Value::Int32(x) => u64::try_from(*x).ok(),
                Value::Int64(x) => u64::try_from(*x).ok(),
                Value::UInt8(x) => Some(u64::from(*x)),
                Value::UInt16(x) => Some(u64::from(*x)),
                Value::UInt32(x) => Some(u64::from(*x)),
                Value::UInt64(x) => Some(*x),
                _ => None,
            },
            _ => None,
        }
    }

    /// A path count: an `INT64` literal at least 0, or an `INT64` parameter (DB 37 decision 35).
    fn check_count(&self, e: ExprId) -> Result<(), IrError> {
        match &self.exprs[e.index()] {
            Expr::Lit {
                ty: Type::Int64,
                value: Some(Value::Int64(k)),
            } if *k >= 0 => Ok(()),
            Expr::Param(p) if self.params[p.index()].ty == Type::Int64 => Ok(()),
            _ => invalid("a path count is an INT64 literal at least 0 or an INT64 parameter"),
        }
    }

    fn check_fields(&self, op: &Op, inputs: &[NodeId]) -> Result<(), IrError> {
        let want_bool = |e: ExprId, what: &str| -> Result<(), IrError> {
            let t = self.expr_type(e);
            if t != Type::Boolean {
                return invalid(format!("{} {what} is {t}, not BOOLEAN", op.name()));
            }
            Ok(())
        };
        match op {
            Op::Filter { pred } => want_bool(*pred, "pred")?,
            Op::Join { kind, on } => match (kind, on) {
                (JoinKind::Cross, Some(_)) => return invalid("a cross Join has no on"),
                (JoinKind::Cross, None) => {}
                (_, None) => return invalid(format!("a {} Join needs on", kind.word())),
                (_, Some(e)) => want_bool(*e, "on")?,
            },
            Op::Assert { cond, .. } => want_bool(*cond, "cond")?,
            Op::MatchRecognize {
                measures,
                pattern,
                define,
                ..
            } => {
                for (c, e) in measures {
                    self.want_col_type(*c, *e)?;
                }
                let vars = pattern.vars();
                for (v, e) in define {
                    if !vars.contains(v) {
                        return invalid(format!("define names {v}, which the pattern doesn't"));
                    }
                    want_bool(*e, "define")?;
                }
            }
            Op::Unpivot {
                groups,
                values,
                name,
                ..
            } => {
                if groups.is_empty() || values.is_empty() {
                    return invalid("an Unpivot needs a group and a value column");
                }
                let name_ty = &self.col(*name)?.ty;
                for g in groups {
                    if g.cols.len() != values.len() {
                        return invalid(format!(
                            "an Unpivot group has {} columns, and values has {}",
                            g.cols.len(),
                            values.len()
                        ));
                    }
                    let t = self.expr_type(g.label);
                    if &t != name_ty {
                        return invalid(format!(
                            "an Unpivot label is {t}, and its name column is {name_ty}"
                        ));
                    }
                }
            }
            Op::Match {
                pattern,
                keep,
                filter,
                ..
            } => {
                if pattern.is_empty() {
                    return invalid("Match needs a pattern");
                }
                for p in pattern {
                    p.term.check().map_err(IrError::Invalid)?;
                    if p.prefix
                        .is_some_and(|x| x.search.is_none() && x.mode.is_none())
                    {
                        return invalid("a path prefix has a search or a mode");
                    }
                    if let Some(k) = p.prefix.and_then(|x| x.count()) {
                        self.check_count(k)?;
                    }
                    let mut es = Vec::new();
                    p.term.exprs(&mut es);
                    for e in es {
                        want_bool(e, "where")?;
                    }
                }
                if keep.is_some_and(|x| x.search.is_none() && x.mode.is_none()) {
                    return invalid("a path prefix has a search or a mode");
                }
                if let Some(k) = keep.and_then(|x| x.count()) {
                    self.check_count(k)?;
                }
                if let Some(f) = filter {
                    want_bool(*f, "where")?;
                }
            }
            Op::NodeScan {
                filter: Some(f), ..
            } => want_bool(*f, "where")?,
            Op::Expand {
                edge_where,
                to_where,
                ..
            } => {
                for e in edge_where.iter().chain(to_where) {
                    want_bool(*e, "where")?;
                }
            }
            Op::PathSearch {
                unit,
                min_hops,
                max_hops,
                select,
                filter,
                each_edge,
                each_node,
                ..
            } => {
                if let RepeatUnit::Steps(hops) = unit {
                    if hops.is_empty() {
                        return invalid("steps needs a hop");
                    }
                    for h in hops {
                        for e in h.edge_where.iter().chain(&h.to_where) {
                            want_bool(*e, "where")?;
                        }
                    }
                }
                for c in std::iter::once(min_hops).chain(max_hops.iter()) {
                    if let HopCount::Expr(e) = c {
                        self.check_count(*e)?;
                    }
                }
                if let (HopCount::Lit(lo), Some(HopCount::Lit(hi))) = (min_hops, max_hops)
                    && lo > hi
                {
                    return invalid(format!("hops {lo}..{hi}: the minimum is above the maximum"));
                }
                if let Some(k) = select.count() {
                    self.check_count(k)?;
                }
                for e in filter
                    .iter()
                    .chain(each_edge.iter().map(|x| &x.1))
                    .chain(each_node.iter().map(|x| &x.1))
                {
                    want_bool(*e, "where")?;
                }
            }
            Op::DocNavigate { src, path, .. } => {
                let t = &self.cols[src.index()].ty;
                if !matches!(t, Type::Document | Type::Json) {
                    return invalid(format!("a path needs a DOCUMENT or JSON value, not {t}"));
                }
                self.check_path(path)?;
            }
            Op::JsonTable { cols, .. } => self.check_jt_cols(cols)?,
            Op::GraphChange {
                action,
                items,
                detach,
                ..
            } => {
                if *detach && *action != GraphAction::Delete {
                    return invalid("detach goes only with delete");
                }
                for i in items {
                    if i.action() != *action {
                        return invalid(format!(
                            "a {} GraphChange holds only {} items",
                            action.word(),
                            action.word()
                        ));
                    }
                    i.check().map_err(IrError::Invalid)?;
                }
            }
            Op::Merge { on, returning, .. } => {
                want_bool(*on, "on")?;
                for o in returning {
                    if let Some(e) = o.expr {
                        self.want_col_type(o.col, e)?;
                    }
                }
            }
            Op::Choose { when, .. } => {
                if when.len() != inputs.len() && when.len() + 1 != inputs.len() {
                    return invalid(
                        "Choose needs one condition per input, or one fewer for an else",
                    );
                }
                for w in when {
                    want_bool(*w, "when")?;
                }
            }
            Op::Apply { kind, on, out, .. } => {
                if matches!(kind, ApplyKind::Scalar | ApplyKind::Mark) != out.is_some() {
                    return invalid("Apply has out exactly when its kind is scalar or mark");
                }
                if (*kind == ApplyKind::Mark) != on.is_some() {
                    return invalid("Apply has on exactly when its kind is mark");
                }
                if let Some(e) = on {
                    want_bool(*e, "on")?;
                }
                if let (ApplyKind::Mark, Some(o)) = (kind, out)
                    && self.cols[o.index()].ty != Type::Boolean
                {
                    return invalid("a mark Apply's out is BOOLEAN");
                }
            }
            Op::Values { cols, rows } => {
                for r in rows {
                    if r.len() != cols.len() {
                        return invalid("a Values row has one value per column");
                    }
                    for (c, e) in cols.iter().zip(r) {
                        self.want_col_type(*c, *e)?;
                    }
                }
            }
            Op::Project { out }
            | Op::Insert { returning: out, .. }
            | Op::Update { returning: out, .. } => {
                for o in out {
                    if let Some(e) = o.expr {
                        self.want_col_type(o.col, e)?;
                    }
                }
            }
            Op::Delete { returning, .. } => {
                for o in returning {
                    if let Some(e) = o.expr {
                        self.want_col_type(o.col, e)?;
                    }
                }
            }
            _ => {}
        }
        if let Op::SetOp { map, .. } | Op::Choose { map, .. } = op {
            self.check_map(map, inputs.len())?;
        }
        if let Op::RecursiveUnion {
            map, search, cycle, ..
        } = op
        {
            self.check_map(map, 2)?;
            let targets = ColSet::from_cols(map.iter().map(|m| m.target));
            let by_targets = |by: &[ColId]| {
                if by.is_empty() || !by.iter().all(|c| targets.contains(*c)) {
                    return invalid("search and cycle are by the RecursiveUnion's map targets");
                }
                Ok(())
            };
            if let Some(s) = search {
                by_targets(&s.by)?;
                if self.cols[s.set.index()].ty != Type::Int64 {
                    return invalid("a search column is INT64");
                }
            }
            if let Some(c) = cycle {
                by_targets(&c.by)?;
                match c.mark {
                    Some((v, d)) => {
                        self.want_col_type(c.set, v)?;
                        self.want_col_type(c.set, d)?;
                    }
                    None if self.cols[c.set.index()].ty != Type::Boolean => {
                        return invalid("a cycle column without mark(…) is BOOLEAN");
                    }
                    None => {}
                }
                if !matches!(self.cols[c.using.index()].ty, Type::Array(_)) {
                    return invalid("a cycle path column is an ARRAY");
                }
            }
        }
        Ok(())
    }

    fn check_jt_cols(&self, cols: &[JtCol]) -> Result<(), IrError> {
        for c in cols {
            match c {
                JtCol::Ordinality(_) => {}
                JtCol::Nested { cols, .. } => self.check_jt_cols(cols)?,
                JtCol::Regular {
                    col,
                    exists,
                    on_empty,
                    on_error,
                    wrapper,
                    quotes,
                    format_json,
                    ..
                } => {
                    if *exists
                        && (on_empty.is_some()
                            || wrapper.is_some()
                            || quotes.is_some()
                            || *format_json)
                    {
                        return invalid("an exists column takes only on-error");
                    }
                    for b in [on_empty, on_error].into_iter().flatten() {
                        let ok = match b {
                            Behavior::True | Behavior::False | Behavior::Unknown => *exists,
                            Behavior::Error => true,
                            Behavior::Null | Behavior::Default(_) => !*exists,
                            Behavior::EmptyArray | Behavior::EmptyObject => *format_json,
                        };
                        if !ok {
                            return invalid(format!("a JsonTable column can't take {}", b.word()));
                        }
                        if let Behavior::Default(e) = b {
                            self.want_col_type(*col, *e)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn check_map(&self, map: &[SetMap], n: usize) -> Result<(), IrError> {
        for m in map {
            if m.sources.len() != n {
                return invalid("a column map names one source column per input");
            }
        }
        Ok(())
    }

    fn want_col_type(&self, c: ColId, e: ExprId) -> Result<(), IrError> {
        let (ct, et) = (&self.cols[c.index()].ty, self.expr_type(e));
        if *ct != et {
            return invalid(format!("column {c} is {ct}, but its expression is {et}"));
        }
        Ok(())
    }

    /// Derives a new node's properties, and checks that every column it uses is in scope.
    fn derive(&self, op: &Op, inputs: &[NodeId], defined_list: &[ColId]) -> Result<Props, IrError> {
        let ins: Vec<&Props> = inputs
            .iter()
            .map(|i| &self.nodes[i.index()].props)
            .collect();
        let visible: ColSet = ins
            .iter()
            .fold(ColSet::new(), |acc, p| acc.union(&p.output_set()));

        // Columns the node uses: from its fields and its expressions. Those its inputs don't output are outer
        // references, unless the node defines them.
        let defined = ColSet::from_cols(defined_list.iter().copied());
        let mut used = ColSet::from_cols(op.used_cols());
        for e in op.exprs() {
            used = used.union(&self.expr_cols(e));
        }
        used = used.minus(&defined);
        // A RecursiveUnion's `work` columns are the WorkTable's, inside its second input.
        if let Op::RecursiveUnion { work, .. } = op {
            used = used.minus(&ColSet::from_cols(work.iter().copied()));
        }
        let mut outer = used.minus(&visible);
        match op {
            Op::Apply { params, .. } => {
                let outer_out = ins[0].output_set();
                let params = ColSet::from_cols(params.iter().copied());
                let inner_free = ins[1].outer.clone();
                if inner_free.intersect(&outer_out) != params {
                    return invalid(format!(
                        "Apply params must be the inner side's references to the outer side: {}",
                        cols_text(&inner_free.intersect(&outer_out))
                    ));
                }
                outer = outer
                    .minus(&params)
                    .union(&ins[0].outer)
                    .union(&inner_free.minus(&outer_out));
            }
            _ => {
                for p in &ins {
                    outer = outer.union(&p.outer);
                }
            }
        }
        if let Op::RecursiveUnion { work, .. } = op {
            outer = outer.minus(&ColSet::from_cols(work.iter().copied()));
        }

        let outputs = self.outputs(op, &ins, defined_list);
        let pass = |i: usize| ins[i].clone();
        let mut p = match op {
            Op::Scan {
                table,
                cols,
                rowid,
                keys,
                fds,
            } => {
                let mut keys = keys.clone();
                if let Some(r) = rowid {
                    keys.push(ColSet::from_cols([*r]));
                }
                let fds: Vec<Fd> = fds
                    .iter()
                    .map(|(l, r)| Fd {
                        lhs: l.clone(),
                        rhs: r.clone(),
                    })
                    .collect();
                let tables = BTreeSet::from([table.clone()]);
                let prov = cols
                    .iter()
                    .chain(rowid.iter())
                    .map(|c| (*c, tables.clone()))
                    .collect();
                Props {
                    outputs: outputs.clone(),
                    keys,
                    fds,
                    order: Vec::new(),
                    card: Card::ANY,
                    prov,
                    rowids: if rowid.is_some() {
                        tables
                    } else {
                        BTreeSet::new()
                    },
                    outer: ColSet::new(),
                    nonnull: ColSet::new(),
                }
            }
            Op::Values { rows, .. } => {
                let n = rows.len() as u64;
                Props {
                    outputs: outputs.clone(),
                    keys: if n <= 1 {
                        vec![ColSet::new()]
                    } else {
                        Vec::new()
                    },
                    fds: Vec::new(),
                    order: Vec::new(),
                    card: Card::exactly(n),
                    prov: Vec::new(),
                    rowids: BTreeSet::new(),
                    outer: ColSet::new(),
                    nonnull: ColSet::new(),
                }
            }
            Op::WorkTable { .. } => blank(&outputs, Card::ANY),
            Op::Filter { pred } => {
                let mut p = pass(0);
                p.fds.extend(self.pred_fds(*pred));
                p.card = p.card.at_most();
                p
            }
            Op::Project { out } => {
                let mut p = pass(0);
                p.order = prefix_within(&p.order, &ColSet::from_cols(outputs.iter().copied()));
                // A computed column is determined by the columns its expression reads.
                for o in out {
                    if let Some(e) = o.expr {
                        p.fds.push(Fd {
                            lhs: self.expr_cols(e),
                            rhs: ColSet::from_cols([o.col]),
                        });
                    }
                }
                p
            }
            Op::Join { kind, on } => self.join_props(*kind, on.as_ref().copied(), ins[0], ins[1]),
            Op::Apply { kind, .. } => {
                let jk = match kind {
                    ApplyKind::Inner => JoinKind::Inner,
                    ApplyKind::Left | ApplyKind::Scalar | ApplyKind::Mark => JoinKind::Left,
                    ApplyKind::Semi => JoinKind::Semi,
                    ApplyKind::Anti => JoinKind::Anti,
                };
                let mut p = self.join_props(jk, None, ins[0], ins[1]);
                if matches!(kind, ApplyKind::Scalar | ApplyKind::Mark) {
                    // One value per outer row: the outer side's keys and bounds stand.
                    p.keys = ins[0].keys.clone();
                    p.card = ins[0].card;
                }
                p
            }
            Op::Aggregate {
                group,
                sets,
                grouping,
                aggs,
            } => {
                let g = ColSet::from_cols(group.iter().copied());
                let rhs = ColSet::from_cols(aggs.iter().map(|a| a.col));
                let mut p = blank(&outputs, Card::ANY);
                p.prov = ins[0]
                    .prov
                    .iter()
                    .filter(|x| g.contains(x.0))
                    .cloned()
                    .collect();
                p.fds = ins[0].fds.clone();
                match sets {
                    None => {
                        p.keys = vec![g.clone()];
                        p.fds.push(Fd {
                            lhs: g.clone(),
                            rhs,
                        });
                        p.card = if group.is_empty() {
                            Card::exactly(1)
                        } else {
                            ins[0].card.at_most()
                        };
                        if !group.is_empty() && ins[0].card.min > 0 {
                            p.card.min = 1;
                        }
                    }
                    Some(sets) => {
                        let key = match grouping {
                            Some(gc) => g.union(&ColSet::from_cols([*gc])),
                            None => g.clone(),
                        };
                        p.keys = vec![key.clone()];
                        p.fds.push(Fd { lhs: key, rhs });
                        let empty_sets = sets.iter().filter(|s| s.is_empty()).count() as u64;
                        p.card = Card {
                            min: empty_sets,
                            max: mul_opt(ins[0].card.max, sets.len() as u64, empty_sets),
                        };
                    }
                }
                p
            }
            Op::Window { .. } => {
                let mut p = pass(0);
                p.order = Vec::new();
                p
            }
            Op::Sort { keys } => {
                let mut p = pass(0);
                p.order = keys.clone();
                p
            }
            Op::Limit { count, offset, .. } => {
                let mut p = pass(0);
                if offset.is_some() {
                    p.card = p.card.at_most();
                }
                if let Some(n) = count.and_then(|c| self.literal_count(c)) {
                    if matches!(op, Op::Limit { ties: true, .. }) {
                        // Ties can add rows past the count, so only the minimum drops.
                        p.card.min = p.card.min.min(n);
                    } else {
                        p.card = p.card.cap(n);
                        if n <= 1 {
                            p.keys.push(ColSet::new());
                        }
                    }
                }
                p
            }
            Op::Distinct { on } => {
                let mut p = pass(0);
                let key = match on {
                    Some(on) => ColSet::from_cols(on.iter().copied()),
                    None => ColSet::from_cols(outputs.iter().copied()),
                };
                p.keys.push(key);
                p.card = Card {
                    min: p.card.min.min(1),
                    max: p.card.max,
                };
                p.order = Vec::new();
                p
            }
            Op::SetOp { kind, all, map } => {
                let mut p = blank(&outputs, Card::ANY);
                p.prov = map_prov(map, &ins);
                p.card = match kind {
                    crate::op::SetKind::Union => {
                        let c = ins
                            .iter()
                            .skip(1)
                            .fold(ins[0].card, |acc, x| acc.plus(x.card));
                        if *all {
                            c
                        } else {
                            Card {
                                min: c.min.min(1),
                                max: c.max,
                            }
                        }
                    }
                    _ => ins[0].card.at_most(),
                };
                if !*all {
                    p.keys.push(ColSet::from_cols(outputs.iter().copied()));
                }
                p
            }
            Op::RecursiveUnion { all, map, .. } => {
                let mut p = blank(
                    &outputs,
                    Card {
                        min: ins[0].card.min,
                        max: None,
                    },
                );
                p.prov = map_prov(map, &ins);
                if !*all {
                    p.keys.push(ColSet::from_cols(outputs.iter().copied()));
                }
                p
            }
            Op::Choose { map, .. } => {
                let mut p = blank(&outputs, Card::ANY);
                p.prov = map_prov(map, &ins);
                let min = ins.iter().map(|x| x.card.min).min().unwrap_or(0);
                let max = ins
                    .iter()
                    .try_fold(0u64, |acc, x| x.card.max.map(|m| acc.max(m)));
                p.card = Card { min, max };
                p
            }
            Op::Sample { .. } | Op::Assert { .. } | Op::AsOf { .. } => {
                let mut p = pass(0);
                if matches!(op, Op::Sample { .. }) {
                    p.card = p.card.at_most();
                }
                p
            }
            Op::Pivot { group, .. } => {
                let g = ColSet::from_cols(group.iter().copied());
                let mut p = blank(&outputs, ins[0].card.at_most());
                p.keys = vec![g.clone()];
                p.prov = ins[0]
                    .prov
                    .iter()
                    .filter(|x| g.contains(x.0))
                    .cloned()
                    .collect();
                p
            }
            Op::Unpivot {
                groups,
                include_nulls,
                ..
            } => {
                let mut p = pass(0);
                let removed = ColSet::from_cols(groups.iter().flat_map(|g| g.cols.iter().copied()));
                p.prov.retain(|x| !removed.contains(x.0));
                p.keys = Vec::new();
                p.order = Vec::new();
                p.card = Card {
                    min: if *include_nulls {
                        p.card.min.saturating_mul(groups.len() as u64)
                    } else {
                        0
                    },
                    max: mul_max_n(p.card.max, groups.len() as u64),
                };
                p
            }
            Op::MatchRecognize {
                partition,
                rows,
                skip,
                ..
            } => {
                let all_rows = rows.all();
                // Past the last row, no input row is in two matches; any other skip can repeat rows.
                let disjoint = skip.eq_ignore_ascii_case("PAST LAST ROW");
                let mut p = if all_rows {
                    pass(0)
                } else {
                    blank(&outputs, Card::ANY)
                };
                if !all_rows {
                    let part = ColSet::from_cols(partition.iter().copied());
                    p.prov = ins[0]
                        .prov
                        .iter()
                        .filter(|x| part.contains(x.0))
                        .cloned()
                        .collect();
                }
                p.card = match (rows, disjoint) {
                    (RowsPerMatch::AllWithUnmatched, true) => ins[0].card,
                    (RowsPerMatch::One, _) | (_, true) => ins[0].card.at_most(),
                    _ => Card::ANY,
                };
                p.keys = if all_rows && disjoint {
                    ins[0].keys.clone()
                } else {
                    Vec::new()
                };
                p.order = Vec::new();
                p
            }
            Op::Match { optional, .. } | Op::NodeScan { optional, .. } => {
                let mut p = if inputs.is_empty() {
                    blank(&outputs, Card::ANY)
                } else {
                    pass(0)
                };
                p.keys = Vec::new();
                p.order = Vec::new();
                p.card = if *optional && !inputs.is_empty() {
                    Card {
                        min: ins[0].card.min,
                        max: None,
                    }
                } else {
                    Card::ANY
                };
                p
            }
            Op::JsonTable { .. } => blank(&outputs, Card::ANY),
            Op::GraphChange { .. } => pass(0),
            Op::Expand { .. } | Op::PathSearch { .. } => {
                let mut p = pass(0);
                p.keys = Vec::new();
                p.order = Vec::new();
                p.card = Card::ANY;
                p
            }
            Op::TreeDescendants {
                src,
                out,
                depth,
                inclusive,
                ..
            }
            | Op::TreeAncestors {
                src,
                out,
                depth,
                inclusive,
                ..
            } => {
                // Each input row meets each of its descendants (or ancestors) once, so an input key plus
                // the output position is a key, and the two positions decide the depth between them.
                let mut p = pass(0);
                p.keys = p
                    .keys
                    .iter()
                    .map(|k| k.union(&ColSet::from_cols([*out])))
                    .collect();
                if let Some(d) = depth {
                    p.fds.push(Fd {
                        lhs: ColSet::from_cols([*src, *out]),
                        rhs: ColSet::from_cols([*d]),
                    });
                }
                p.order = Vec::new();
                p.card = Card {
                    min: if *inclusive { p.card.min } else { 0 },
                    max: None,
                };
                p
            }
            Op::WcojJoin { .. } => {
                let mut p = blank(&outputs, Card::ANY);
                for x in &ins {
                    p.prov.extend(x.prov.iter().cloned());
                    p.rowids.extend(x.rowids.iter().cloned());
                    p.fds.extend(x.fds.iter().cloned());
                }
                p.prov.sort_by_key(|x| x.0);
                p.prov.dedup_by_key(|x| x.0);
                p.card = ins
                    .iter()
                    .skip(1)
                    .fold(ins[0].card, |acc, x| acc.times(x.card))
                    .at_most();
                p
            }
            Op::DocNavigate { src, out, .. } => {
                let mut p = pass(0);
                p.fds.push(Fd {
                    lhs: ColSet::from_cols([*src]),
                    rhs: ColSet::from_cols([*out]),
                });
                p
            }
            Op::TimeBucket { src, out, .. } => {
                let mut p = pass(0);
                p.fds.push(Fd {
                    lhs: ColSet::from_cols([*src]),
                    rhs: ColSet::from_cols([*out]),
                });
                p
            }
            Op::Unnest {
                outer: is_outer,
                ordinality,
                ..
            } => {
                let mut p = pass(0);
                p.keys = match ordinality {
                    Some(o) => p
                        .keys
                        .iter()
                        .map(|k| k.union(&ColSet::from_cols([*o])))
                        .collect(),
                    None => Vec::new(),
                };
                p.order = Vec::new();
                p.card = Card {
                    min: if *is_outer { p.card.min } else { 0 },
                    max: None,
                };
                p
            }
            Op::TopKByScore { k, .. } => {
                let mut p = pass(0);
                p.order = Vec::new();
                if let Some(n) = self.literal_count(*k) {
                    p.card = p.card.cap(n);
                } else {
                    p.card = p.card.at_most();
                }
                p
            }
            Op::GapFill { .. } => {
                // Filled rows hold nulls or carried values, so no key or dependency of the input survives.
                let mut p = pass(0);
                p.keys = Vec::new();
                p.fds = Vec::new();
                p.card = Card {
                    min: p.card.min,
                    max: None,
                };
                p.rowids = BTreeSet::new();
                p.prov = Vec::new();
                p
            }
            Op::Insert { .. } | Op::Update { .. } | Op::Delete { .. } | Op::Merge { .. } => {
                // An insert writes every input row or fails; an update or delete may meet one row twice
                // through a join, and a merge may skip source rows.
                let card = match op {
                    Op::Insert { .. } => ins[0].card,
                    Op::Merge { .. } => ins[1].card.at_most(),
                    _ => ins[0].card.at_most(),
                };
                let mut p = blank(&outputs, card);
                if outputs.is_empty() {
                    p.card = Card::NONE;
                }
                p
            }
            _ => blank(&outputs, Card::NONE),
        };

        // Provenance and row ids: kept for passed columns, cleared for computed ones.
        let out_set = ColSet::from_cols(outputs.iter().copied());
        let mut prov: Vec<(ColId, BTreeSet<QName>)> = Vec::new();
        for c in &outputs {
            if let Some(src) = p.prov.iter().find(|x| x.0 == *c) {
                prov.push(src.clone());
            } else if !defined.contains(*c)
                && let Some(src) = ins.iter().find_map(|x| x.prov_of(*c))
            {
                prov.push((*c, src.clone()));
            }
        }
        p.prov = prov;
        if !matches!(op, Op::Scan { .. }) {
            // Row ids are carried only while some row-id column is still an output.
            let carried: BTreeSet<QName> =
                ins.iter().flat_map(|x| x.rowids.iter().cloned()).collect();
            p.rowids = carried
                .into_iter()
                .filter(|t| {
                    outputs.iter().any(|c| {
                        self.cols[c.index()]
                            .base
                            .as_ref()
                            .is_some_and(|(bt, bc)| bt == t && bc == "rowid")
                    })
                })
                .collect();
        }
        let all_fds = p.fds.clone();
        let (keys, fds) = normalize(&out_set, std::mem::take(&mut p.keys), &all_fds);
        p.keys = keys;
        p.fds = fds;
        if p.keys.iter().any(|k| k.is_empty()) {
            p.card = p.card.cap(1);
        }
        p.order = prefix_within(&p.order, &out_set);
        p.nonnull = self.nonnull(op, &ins, &outputs, &defined);
        p.outputs = outputs;
        p.outer = outer;
        Ok(p)
    }

    /// The output columns proven never null (decision 25). A column the node defines has its declared
    /// nullability. A passed column keeps its input's fact unless the node can pad it with nulls; a filter or an
    /// inner join adds the columns its predicate rejects nulls of.
    fn nonnull(&self, op: &Op, ins: &[&Props], outputs: &[ColId], defined: &ColSet) -> ColSet {
        // Which inputs' facts survive: an outer join or a left `Apply` pads the null-supplying side.
        let keep = |i: usize| match op {
            Op::Join { kind, .. } => match kind {
                JoinKind::Left => i == 0,
                JoinKind::Right => i == 1,
                JoinKind::Full => false,
                _ => true,
            },
            Op::Apply {
                kind: ApplyKind::Left,
                ..
            } => i == 0,
            _ => true,
        };
        let mut from_inputs = ColSet::new();
        for (i, x) in ins.iter().enumerate() {
            if keep(i) {
                from_inputs = from_inputs.union(&x.nonnull);
            }
        }
        match op {
            // A grouping set that leaves a group column out outputs null for it.
            Op::Aggregate {
                sets: Some(sets), ..
            } => {
                for c in from_inputs.clone().iter() {
                    if !sets.iter().all(|s| s.contains(&c)) {
                        from_inputs = from_inputs.minus(&ColSet::from_cols([c]));
                    }
                }
            }
            // Filled rows carry only the bucket and the partition columns.
            Op::GapFill {
                bucket, partition, ..
            } => {
                from_inputs = from_inputs.intersect(&ColSet::from_cols(
                    std::iter::once(*bucket).chain(partition.iter().copied()),
                ));
            }
            Op::Filter { pred } => from_inputs = from_inputs.union(&self.null_rejected(*pred)),
            Op::Join {
                kind: JoinKind::Inner | JoinKind::Semi,
                on: Some(on),
            } => from_inputs = from_inputs.union(&self.null_rejected(*on)),
            _ => {}
        }
        let mut out = ColSet::new();
        for c in outputs {
            let proven = if defined.contains(*c) {
                !self.cols[c.index()].nullable
            } else {
                from_inputs.contains(*c)
            };
            if proven {
                out.insert(*c);
            }
        }
        out
    }

    /// The columns a predicate is true only when they are not null: direct column arguments of the strict
    /// comparisons and `is_not_null` in its top-level conjuncts.
    fn null_rejected(&self, pred: ExprId) -> ColSet {
        let mut out = ColSet::new();
        let mut stack = vec![pred];
        while let Some(e) = stack.pop() {
            let Expr::Call { func, args, .. } = &self.exprs[e.index()] else {
                continue;
            };
            let args = values(args);
            let strict: &[ExprId] = match func {
                Func::And => {
                    stack.extend(args.iter().copied());
                    &[]
                }
                Func::Eq
                | Func::Ne
                | Func::Lt
                | Func::Le
                | Func::Gt
                | Func::Ge
                | Func::Like
                | Func::Similar
                | Func::Between
                | Func::IsDescendant
                | Func::IsAncestor
                | Func::IsNotNull => &args,
                // `x IN (1, NULL)` is true for x = 1: only the tested value must be non-null.
                Func::InList => &args[..1],
                _ => &[],
            };
            for a in strict {
                if let Expr::Col(c) = &self.exprs[a.index()] {
                    out.insert(*c);
                }
            }
        }
        out
    }

    fn join_props(&self, kind: JoinKind, on: Option<ExprId>, l: &Props, r: &Props) -> Props {
        let semi = matches!(kind, JoinKind::Semi | JoinKind::Anti);
        let mut outputs = l.outputs.clone();
        if !semi {
            outputs.extend(r.outputs.iter().copied());
        }
        let mut p = blank(&outputs, Card::ANY);
        p.prov = l.prov.clone();
        if !semi {
            p.prov.extend(r.prov.iter().cloned());
        }
        let on_fds = on.map(|e| self.pred_fds(e)).unwrap_or_default();
        if semi {
            p.keys = l.keys.clone();
            p.fds = l.fds.clone();
            if kind == JoinKind::Semi {
                p.fds.extend(
                    on_fds
                        .into_iter()
                        .filter(|f| f.lhs.is_subset(&l.output_set())),
                );
            }
            p.card = l.card.at_most();
            p.order = l.order.clone();
            return p;
        }
        // Keys of a join: each pair of keys; and one side's keys alone when the other side is joined on one of
        // its keys (each row matches at most one row there).
        let all: Vec<Fd> = l
            .fds
            .iter()
            .chain(r.fds.iter())
            .cloned()
            .chain(on_fds.iter().cloned())
            .collect();
        let mut keys = Vec::new();
        for kl in &l.keys {
            for kr in &r.keys {
                keys.push(kl.union(kr));
            }
        }
        let inner_like = matches!(kind, JoinKind::Inner | JoinKind::Cross);
        let right_unique = r
            .keys
            .iter()
            .any(|k| k.is_subset(&closure(&l.output_set(), &on_fds)));
        let left_unique = l
            .keys
            .iter()
            .any(|k| k.is_subset(&closure(&r.output_set(), &on_fds)));
        if right_unique && matches!(kind, JoinKind::Inner | JoinKind::Left) {
            keys.extend(l.keys.iter().cloned());
        }
        if left_unique && matches!(kind, JoinKind::Inner | JoinKind::Right) {
            keys.extend(r.keys.iter().cloned());
        }
        p.keys = keys;
        // Dependencies from the null-supplying side hold only where they don't come from the join predicate.
        p.fds = match kind {
            JoinKind::Inner | JoinKind::Cross => all,
            JoinKind::Left => l.fds.iter().chain(r.fds.iter()).cloned().collect(),
            JoinKind::Right => l.fds.iter().chain(r.fds.iter()).cloned().collect(),
            _ => Vec::new(),
        };
        let product = l.card.times(r.card);
        p.card = match kind {
            JoinKind::Cross => product,
            JoinKind::Inner => {
                let mut c = product.at_most();
                if right_unique {
                    c.max = min_opt(c.max, l.card.max);
                }
                if left_unique {
                    c.max = min_opt(c.max, r.card.max);
                }
                c
            }
            // Every preserved row appears at least once, and at most once per matching row (or once alone).
            JoinKind::Left => Card {
                min: l.card.min,
                max: if right_unique {
                    l.card.max
                } else {
                    times_at_least_one(l.card.max, r.card.max)
                },
            },
            JoinKind::Right => Card {
                min: r.card.min,
                max: if left_unique {
                    r.card.max
                } else {
                    times_at_least_one(r.card.max, l.card.max)
                },
            },
            _ => Card {
                min: l.card.min.max(r.card.min),
                max: product
                    .max
                    .and_then(|m| m.checked_add(l.card.max?)?.checked_add(r.card.max?)),
            },
        };
        if inner_like {
            p.order = l.order.clone();
        }
        p
    }

    /// Dependencies a predicate guarantees where it is true: `eq(#a, const)` makes `#a` constant; `eq(#a, #b)`
    /// makes each determine the other. Only conjuncts count.
    fn pred_fds(&self, pred: ExprId) -> Vec<Fd> {
        let mut out = Vec::new();
        let mut stack = vec![pred];
        while let Some(e) = stack.pop() {
            if let Expr::Call { func, args, .. } = &self.exprs[e.index()] {
                let args = values(args);
                match func {
                    Func::And => stack.extend(args.iter().copied()),
                    Func::Eq | Func::IsNotDistinct => {
                        let (a, b) = (args[0], args[1]);
                        match (&self.exprs[a.index()], &self.exprs[b.index()]) {
                            (Expr::Col(x), Expr::Col(y)) => {
                                out.push(Fd {
                                    lhs: ColSet::from_cols([*x]),
                                    rhs: ColSet::from_cols([*y]),
                                });
                                out.push(Fd {
                                    lhs: ColSet::from_cols([*y]),
                                    rhs: ColSet::from_cols([*x]),
                                });
                            }
                            (Expr::Col(x), _) if self.expr_cols(b).is_empty() => out.push(Fd {
                                lhs: ColSet::new(),
                                rhs: ColSet::from_cols([*x]),
                            }),
                            (_, Expr::Col(y)) if self.expr_cols(a).is_empty() => out.push(Fd {
                                lhs: ColSet::new(),
                                rhs: ColSet::from_cols([*y]),
                            }),
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// The columns a node outputs, in order.
    fn outputs(&self, op: &Op, ins: &[&Props], defined: &[ColId]) -> Vec<ColId> {
        let input = |i: usize| ins[i].outputs.clone();
        let with = |mut v: Vec<ColId>, extra: Vec<ColId>| {
            v.extend(extra);
            v
        };
        match op {
            Op::Scan { cols, rowid, .. } => with(cols.clone(), rowid.iter().copied().collect()),
            Op::Values { cols, .. } | Op::WorkTable { cols } => cols.clone(),
            Op::Project { out } => out.iter().map(|o| o.col).collect(),
            Op::Join { kind, .. } => match kind {
                JoinKind::Semi | JoinKind::Anti => input(0),
                _ => with(input(0), input(1)),
            },
            Op::Apply { kind, out, .. } => match kind {
                ApplyKind::Inner | ApplyKind::Left => with(input(0), input(1)),
                ApplyKind::Semi | ApplyKind::Anti => input(0),
                ApplyKind::Scalar | ApplyKind::Mark => {
                    with(input(0), out.iter().copied().collect())
                }
            },
            Op::Aggregate {
                group,
                grouping,
                aggs,
                ..
            } => {
                let mut v = group.clone();
                v.extend(grouping.iter().copied());
                v.extend(aggs.iter().map(|a| a.col));
                v
            }
            Op::SetOp { map, .. } | Op::Choose { map, .. } => {
                map.iter().map(|m| m.target).collect()
            }
            Op::RecursiveUnion { .. } => defined.to_vec(),
            Op::Pivot { group, cells, .. } => {
                with(group.clone(), cells.iter().map(|c| c.agg.col).collect())
            }
            Op::Unpivot {
                groups,
                values,
                name,
                ..
            } => {
                let removed = ColSet::from_cols(groups.iter().flat_map(|g| g.cols.iter().copied()));
                let mut v: Vec<ColId> = input(0)
                    .into_iter()
                    .filter(|c| !removed.contains(*c))
                    .collect();
                v.push(*name);
                v.extend(values.iter().copied());
                v
            }
            Op::MatchRecognize {
                partition,
                measures,
                rows,
                ..
            } => {
                let base = if rows.all() {
                    input(0)
                } else {
                    partition.clone()
                };
                with(base, measures.iter().map(|m| m.0).collect())
            }
            Op::Match { .. } | Op::NodeScan { .. } => {
                let base = if ins.is_empty() { Vec::new() } else { input(0) };
                with(base, defined.to_vec())
            }
            // The columns local to one repetition are not outputs (decision 25am).
            Op::PathSearch { .. } => {
                let local = ColSet::from_cols(op.local_cols());
                with(
                    input(0),
                    defined
                        .iter()
                        .copied()
                        .filter(|c| !local.contains(*c))
                        .collect(),
                )
            }
            Op::JsonTable { .. } => defined.to_vec(),
            Op::GraphChange { .. } => with(input(0), defined.to_vec()),
            Op::WcojJoin { .. } => {
                let mut v = Vec::new();
                for x in ins {
                    for c in &x.outputs {
                        if !v.contains(c) {
                            v.push(*c);
                        }
                    }
                }
                v
            }
            Op::Window { .. }
            | Op::Expand { .. }
            | Op::DocNavigate { .. }
            | Op::Unnest { .. }
            | Op::TreeDescendants { .. }
            | Op::TreeAncestors { .. }
            | Op::TopKByScore { .. }
            | Op::TimeBucket { .. } => with(input(0), defined.to_vec()),
            Op::Filter { .. }
            | Op::Sort { .. }
            | Op::Limit { .. }
            | Op::Distinct { .. }
            | Op::Sample { .. }
            | Op::Assert { .. }
            | Op::AsOf { .. }
            | Op::GapFill { .. } => input(0),
            Op::Insert { returning, .. }
            | Op::Update { returning, .. }
            | Op::Delete { returning, .. }
            | Op::Merge { returning, .. } => returning.iter().map(|o| o.col).collect(),
            _ => Vec::new(),
        }
    }
}

fn blank(outputs: &[ColId], card: Card) -> Props {
    Props {
        outputs: outputs.to_vec(),
        keys: Vec::new(),
        fds: Vec::new(),
        order: Vec::new(),
        card,
        prov: Vec::new(),
        rowids: BTreeSet::new(),
        outer: ColSet::new(),
        nonnull: ColSet::new(),
    }
}

fn map_prov(map: &[SetMap], ins: &[&Props]) -> Vec<(ColId, BTreeSet<QName>)> {
    let mut out = Vec::new();
    for m in map {
        let mut tables = BTreeSet::new();
        let mut all = true;
        for (i, s) in m.sources.iter().enumerate() {
            match ins.get(i).and_then(|x| x.prov_of(*s)) {
                Some(t) => tables.extend(t.iter().cloned()),
                None => all = false,
            }
        }
        if all && !tables.is_empty() {
            out.push((m.target, tables));
        }
    }
    out
}

fn prefix_within(order: &[crate::op::SortKey], cols: &ColSet) -> Vec<crate::op::SortKey> {
    order
        .iter()
        .take_while(|k| cols.contains(k.col))
        .copied()
        .collect()
}

fn mul_opt(max: Option<u64>, sets: u64, empty_sets: u64) -> Option<u64> {
    max.and_then(|m| m.checked_mul(sets))
        .map(|m| m.max(empty_sets))
}

fn mul_max_n(max: Option<u64>, n: u64) -> Option<u64> {
    max.and_then(|m| m.checked_mul(n))
}

fn times_at_least_one(preserved: Option<u64>, other: Option<u64>) -> Option<u64> {
    match (preserved, other) {
        (Some(0), _) => Some(0),
        (Some(p), Some(o)) => p.checked_mul(o.max(1)),
        _ => None,
    }
}

fn min_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (x, None) | (None, x) => x,
    }
}

fn arity_tail(max: Option<usize>) -> String {
    match max {
        None => " or more".to_owned(),
        Some(m) => format!(" to {m}"),
    }
}

fn type_list(ts: &[Type]) -> String {
    ts.iter()
        .map(|t| t.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn cols_text(s: &ColSet) -> String {
    s.iter()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The child expressions of an expression.
pub fn expr_children(e: &Expr) -> Vec<ExprId> {
    match e {
        Expr::Call { args, .. } => {
            let mut v = Vec::new();
            args.iter().for_each(|a| a.exprs(&mut v));
            v
        }
        Expr::Cast { arg, .. } | Expr::Collate { arg, .. } => vec![*arg],
        Expr::Navigate { arg, path, .. } | Expr::Has { arg, path, .. } => {
            let mut v = vec![*arg];
            path.iter().for_each(|s| s.exprs(&mut v));
            v
        }
        _ => Vec::new(),
    }
}
