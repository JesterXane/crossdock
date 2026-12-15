//! The expression compiler (DB 41 decisions 17 and 24): an IR expression becomes a [`Program`] once per query,
//! with its columns resolved to batch positions, its collations resolved and its constant patterns compiled.
//! A program evaluates over a batch's live rows, with typed loops for comparisons and arithmetic on native
//! vectors, and one row at a time through DB 23 values for everything else.

use std::cmp::Ordering;
use std::sync::Arc;

use crossdb_ir::expr::{Arg, PathStep};
use crossdb_ir::{ColId, Expr, ExprId, Func, Ir};
use crossdb_prims::libm;
use crossdb_types::document::Document;
use crossdb_types::key;
use crossdb_types::ty::Type;
use crossdb_types::value::{AnyValue, GraphElement, Value};
use crossdb_unicode::collation::Collation;

use super::cast::{self, CastEnv};
use super::doc;
use super::num::{self, Op, Rounding};
use super::text::{self, LikePattern};
use super::time::{self, TimeZone};
use crate::error::{ExecError, Result};
use crate::jsonpath::eval::{self as jsonpath, Out, PathValue};
use crate::jsonpath::parse::{self as path_parse, Path};
use crate::regex::Regex;
use crate::vector::{Batch, Data, Vector};

/// What the graph store tells the evaluator about graph elements. The storage tickets implement it; tests and
/// the demo use [`NoGraph`] or their own.
pub trait GraphInfo: Send + Sync {
    /// The element's labels.
    fn labels(&self, e: &GraphElement) -> Vec<String>;
    /// A property's value, `None` when the element has no such property.
    fn property(&self, e: &GraphElement, name: &str) -> Option<Value>;
    /// An edge's source and destination nodes.
    fn endpoints(&self, edge: &GraphElement) -> Option<(GraphElement, GraphElement)>;
    /// Whether an edge is directed.
    fn is_directed(&self, edge: &GraphElement) -> bool;
}

/// A graph store with no labels, properties or endpoints.
#[derive(Debug, Default)]
pub struct NoGraph;

impl GraphInfo for NoGraph {
    fn labels(&self, _: &GraphElement) -> Vec<String> {
        Vec::new()
    }
    fn property(&self, _: &GraphElement, _: &str) -> Option<Value> {
        None
    }
    fn endpoints(&self, _: &GraphElement) -> Option<(GraphElement, GraphElement)> {
        None
    }
    fn is_directed(&self, _: &GraphElement) -> bool {
        true
    }
}

/// What a statement's expressions read besides their rows: parameter values, the statement's start time (UTC
/// ticks, so every `CURRENT_*` in a statement agrees), the session time zone and the graph store.
#[derive(Clone)]
pub struct Env {
    pub params: Vec<Option<Value>>,
    pub now: i64,
    pub zone: TimeZone,
    pub graph: Arc<dyn GraphInfo>,
    /// The registered JSON Schemas `JSON_SCHEMA_VALID` resolves a `$id` and `$ref`s against (DB 18 decision 228).
    pub json_schemas: Arc<[Arc<crossdb_catalog::JsonSchema>]>,
}

impl Default for Env {
    fn default() -> Env {
        Env {
            params: Vec::new(),
            now: 0,
            zone: TimeZone::default(),
            graph: Arc::new(NoGraph),
            json_schemas: Arc::from(Vec::new()),
        }
    }
}

impl Env {
    pub(crate) fn cast_env(&self) -> CastEnv {
        CastEnv {
            zone: self.zone,
            now: self.now,
        }
    }
}

/// The values one row gives an expression.
pub trait Row {
    /// The value at a layout position.
    fn value(&self, i: usize) -> Result<Option<Value>>;
}

impl Row for Vec<Option<Value>> {
    fn value(&self, i: usize) -> Result<Option<Value>> {
        self.as_slice()
            .get(i)
            .cloned()
            .ok_or_else(|| ExecError::internal(format!("row position {i} is out of range")))
    }
}

/// One physical row of a batch.
pub struct BatchRow<'a> {
    pub batch: &'a Batch,
    pub row: usize,
}

impl Row for BatchRow<'_> {
    fn value(&self, i: usize) -> Result<Option<Value>> {
        self.batch.value(i, self.row)
    }
}

/// A compiled argument.
#[derive(Clone, Debug)]
enum A {
    E(Node),
    Word(String),
    Name(String),
    Type(Type),
    /// A named group of arguments (`passing`, `wrapper`, `quotes`, `on_empty`, `on_error`).
    Group(String, Vec<A>),
}

/// A compiled path step.
#[derive(Clone, Debug)]
enum Step {
    Member(String),
    AnyMember,
    Elements {
        indexes: Option<Vec<(Node, Option<Node>)>>,
        filter: Option<Box<Node>>,
    },
}

/// Work done once when an argument is a constant.
#[derive(Clone, Debug)]
enum Pre {
    None,
    Like(Arc<LikePattern>),
    /// A `LIKE_REGEX` or `SIMILAR TO` pattern with literal pattern, flags and escape, compiled once.
    Regex(Arc<Regex>),
    Zone(TimeZone),
    /// A SQL/JSON path given as a literal, parsed once.
    Path(Arc<Path>),
}

/// A compiled expression node.
#[derive(Clone, Debug)]
enum Node {
    Col {
        index: usize,
    },
    Param(usize),
    Lit(Option<Value>),
    Call {
        func: Func,
        ty: Type,
        args: Vec<A>,
        /// The static types of the value arguments, in order.
        tys: Vec<Type>,
        coll: Option<Arc<Collation>>,
        pre: Pre,
    },
    Cast {
        arg: Box<Node>,
        from: Type,
        ty: Type,
    },
    Navigate {
        arg: Box<Node>,
        strict: bool,
        path: Vec<Step>,
        ty: Type,
    },
    Has {
        arg: Box<Node>,
        strict: bool,
        path: Vec<Step>,
    },
    Current,
}

/// A compiled expression.
#[derive(Clone, Debug)]
pub struct Program {
    root: Node,
    ty: Type,
}

/// Compiles `e` from `ir`. `layout` gives the batch position of each column the expression reads.
pub fn compile(ir: &Ir, e: ExprId, layout: &dyn Fn(ColId) -> Option<usize>) -> Result<Program> {
    let c = Compiler { ir, layout };
    Ok(Program {
        root: c.node(e)?,
        ty: ir.expr_type(e),
    })
}

/// The collation a comparison of `args` uses (DB 36 decision 9's derivation, as [`compile`] does).
pub fn collation_of(ir: &Ir, args: &[ExprId]) -> Result<Option<Arc<Collation>>> {
    let layout = |_: ColId| None;
    let c = Compiler {
        ir,
        layout: &layout,
    };
    for a in args {
        if let Some(x) = c.collation(*a)? {
            return Ok(Some(x));
        }
    }
    Ok(None)
}

/// A column's collation.
pub fn column_collation(ir: &Ir, c: ColId) -> Result<Option<Arc<Collation>>> {
    ir.column(c).collation.as_deref().map(resolve).transpose()
}

struct Compiler<'a> {
    ir: &'a Ir,
    layout: &'a dyn Fn(ColId) -> Option<usize>,
}

fn resolve(name: &str) -> Result<Arc<Collation>> {
    Collation::resolve(name).map(Arc::new).map_err(|e| {
        ExecError::internal(format!(
            "the collation '{}' doesn't resolve: {}",
            e.name, e.reason
        ))
    })
}

impl Compiler<'_> {
    fn node(&self, e: ExprId) -> Result<Node> {
        Ok(match self.ir.expr(e) {
            Expr::Col(c) => Node::Col {
                index: (self.layout)(*c).ok_or_else(|| {
                    ExecError::internal(format!("column #{} is not in the input", c.index()))
                })?,
            },
            Expr::Param(p) => Node::Param(p.index()),
            Expr::Lit { value, .. } => Node::Lit(value.clone()),
            Expr::Call { func, ty, args } => {
                let cargs = args
                    .iter()
                    .map(|a| self.arg(a))
                    .collect::<Result<Vec<_>>>()?;
                let tys = args
                    .iter()
                    .filter_map(Arg::expr)
                    .map(|x| self.ir.expr_type(x))
                    .collect();
                let coll = self.call_collation(args)?;
                let pre = self.pre(func, &cargs);
                Node::Call {
                    func: func.clone(),
                    ty: ty.clone(),
                    args: cargs,
                    tys,
                    coll,
                    pre,
                }
            }
            Expr::Cast { arg, ty } => Node::Cast {
                arg: Box::new(self.node(*arg)?),
                from: self.ir.expr_type(*arg),
                ty: ty.clone(),
            },
            // The collation matters only to the calls that read it ([`Compiler::collation`]).
            Expr::Collate { arg, .. } => self.node(*arg)?,
            Expr::Navigate {
                arg,
                strict,
                path,
                ty,
            } => Node::Navigate {
                arg: Box::new(self.node(*arg)?),
                strict: *strict,
                path: self.path(path)?,
                ty: ty.clone(),
            },
            Expr::Has { arg, strict, path } => Node::Has {
                arg: Box::new(self.node(*arg)?),
                strict: *strict,
                path: self.path(path)?,
            },
            Expr::Current => Node::Current,
            Expr::Legacy { .. } => {
                return Err(ExecError::not_supported(
                    "MATCH_RECOGNIZE text read from a version 1 IR file (legacy) can't run",
                ));
            }
        })
    }

    fn arg(&self, a: &Arg) -> Result<A> {
        Ok(match a {
            Arg::Expr(e) => A::E(self.node(*e)?),
            Arg::Word(w) => A::Word(w.clone()),
            Arg::Name(n) => A::Name(n.clone()),
            Arg::Type(t) => A::Type(t.clone()),
            Arg::Group(g, xs) => A::Group(
                g.clone(),
                xs.iter().map(|x| self.arg(x)).collect::<Result<_>>()?,
            ),
        })
    }

    fn path(&self, path: &[PathStep]) -> Result<Vec<Step>> {
        path.iter()
            .map(|s| {
                Ok(match s {
                    PathStep::Member(n) => Step::Member(n.clone()),
                    PathStep::AnyMember => Step::AnyMember,
                    PathStep::Elements { indexes, filter } => Step::Elements {
                        indexes: match indexes {
                            None => None,
                            Some(xs) => Some(
                                xs.iter()
                                    .map(|(a, b)| {
                                        Ok((self.node(*a)?, b.map(|b| self.node(b)).transpose()?))
                                    })
                                    .collect::<Result<Vec<_>>>()?,
                            ),
                        },
                        filter: filter.map(|f| self.node(f).map(Box::new)).transpose()?,
                    },
                })
            })
            .collect()
    }

    /// The collation of a text expression: an explicit `COLLATE`, a column's, or what a text function passes on
    /// from its first text argument (DB 36 decision 9's derivation, as far as the IR keeps it).
    fn collation(&self, e: ExprId) -> Result<Option<Arc<Collation>>> {
        match self.ir.expr(e) {
            Expr::Collate { collation, .. } => resolve(collation).map(Some),
            Expr::Col(c) => self
                .ir
                .column(*c)
                .collation
                .as_deref()
                .map(resolve)
                .transpose(),
            Expr::Cast { arg, ty } if *ty == Type::Text => self.collation(*arg),
            Expr::Call {
                ty: Type::Text,
                args,
                ..
            } => self.call_collation(args),
            _ => Ok(None),
        }
    }

    fn call_collation(&self, args: &[Arg]) -> Result<Option<Arc<Collation>>> {
        for a in args.iter().filter_map(Arg::expr) {
            if let Some(c) = self.collation(a)? {
                return Ok(Some(c));
            }
        }
        Ok(None)
    }

    fn pre(&self, func: &Func, args: &[A]) -> Pre {
        let lit = |i: usize| match args
            .iter()
            .filter_map(|a| if let A::E(n) = a { Some(n) } else { None })
            .nth(i)
        {
            Some(Node::Lit(v)) => Some(v.clone()),
            _ => None,
        };
        match func {
            Func::Like => {
                let pat = lit(1);
                let esc = if args.len() > 2 { lit(2) } else { Some(None) };
                if let (Some(Some(Value::Text(p))), Some(e)) = (pat, esc) {
                    let e = e.map(|v| cast::text_of(&v));
                    if let Ok(l) = LikePattern::new(&p, e.as_deref()) {
                        return Pre::Like(Arc::new(l));
                    }
                }
                Pre::None
            }
            Func::Similar | Func::LikeRegex => {
                let pat = lit(1);
                let opt = if args.len() > 2 { lit(2) } else { Some(None) };
                if let (Some(Some(Value::Text(p))), Some(o)) = (pat, opt) {
                    let o = o.map(|v| cast::text_of(&v));
                    let r = if *func == Func::Similar {
                        Regex::similar(&p, o.as_deref())
                    } else {
                        Regex::xquery(&p, o.as_deref().unwrap_or(""))
                    };
                    // A pattern that doesn't compile reports its error when the row is evaluated.
                    if let Ok(r) = r {
                        return Pre::Regex(Arc::new(r));
                    }
                }
                Pre::None
            }
            Func::JsonValue | Func::JsonQuery | Func::JsonExists => match lit(1) {
                // A path that doesn't parse reports its error when the row is evaluated.
                Some(Some(Value::Text(p))) => path_parse::parse(&p)
                    .map(|p| Pre::Path(Arc::new(p)))
                    .unwrap_or(Pre::None),
                _ => Pre::None,
            },
            Func::AtTimeZone => match lit(1) {
                Some(Some(Value::Text(z))) => {
                    TimeZone::parse(&z).map(Pre::Zone).unwrap_or(Pre::None)
                }
                _ => Pre::None,
            },
            _ => Pre::None,
        }
    }
}

/// The order of two values under SQL's rules for their types; `None` when the types can't be ordered against
/// each other (documents, graph values) or a float is NaN against a non-float.
pub fn compare(
    a: &Value,
    b: &Value,
    coll: Option<&Collation>,
    zone: &TimeZone,
) -> Option<Ordering> {
    if num::is_numeric_value(a) && num::is_numeric_value(b) {
        return num::cmp(a, b);
    }
    match (a, b) {
        (Value::Text(x), Value::Text(y)) => Some(match coll {
            Some(c) => c.compare(x, y),
            None => x.cmp(y),
        }),
        (Value::Json(x), Value::Json(y)) => Some(x.cmp(y)),
        (Value::Any(x), Value::Any(y)) if x.ty != y.ty => None,
        (Value::Any(x), Value::Any(y)) => compare(&x.value, &y.value, coll, zone),
        _ if std::mem::discriminant(a) != std::mem::discriminant(b) => time::cmp(a, b, zone),
        _ => key::sql_cmp(a, b),
    }
}

/// SQL equality: `compare` where the values are ordered, structural equality for documents and graph values.
pub fn equal(a: &Value, b: &Value, coll: Option<&Collation>, zone: &TimeZone) -> Option<bool> {
    match (a, b) {
        (Value::Document(x), Value::Document(y)) => Some(x == y),
        (Value::Node(x), Value::Node(y)) | (Value::Edge(x), Value::Edge(y)) => Some(x == y),
        (Value::Path(x), Value::Path(y)) => Some(x == y),
        _ => compare(a, b, coll, zone).map(|o| o == Ordering::Equal),
    }
}

fn bool_of(v: Option<Value>) -> Result<Option<bool>> {
    match v {
        None => Ok(None),
        Some(Value::Boolean(b)) => Ok(Some(b)),
        Some(o) => Err(ExecError::internal(format!(
            "a {} value where a BOOLEAN is needed",
            o.kind()
        ))),
    }
}

fn some_bool(b: Option<bool>) -> Option<Value> {
    b.map(Value::Boolean)
}

fn int_arg(v: &Value) -> Result<i64> {
    num::to_i64(v).ok_or_else(|| ExecError::out_of_range("the integer is out of range"))
}

fn text_arg(v: &Value) -> String {
    cast::text_of(v)
}

fn f64_arg(v: &Value) -> Result<f64> {
    num::to_f64(v).ok_or_else(|| {
        ExecError::internal(format!("a {} value where a number is needed", v.kind()))
    })
}

fn element(v: &Value) -> Result<&GraphElement> {
    match v {
        Value::Node(g) | Value::Edge(g) => Ok(g),
        _ => Err(ExecError::internal(format!(
            "a {} value where a graph element is needed",
            v.kind()
        ))),
    }
}

/// Evaluation state for one row: the row, the statement's environment and `@` inside a path filter.
struct Cx<'a> {
    row: &'a dyn Row,
    env: &'a Env,
    current: Option<&'a Document>,
}

impl Program {
    /// The result type.
    pub fn ty(&self) -> &Type {
        &self.ty
    }

    /// The value for one row.
    pub fn eval(&self, row: &dyn Row, env: &Env) -> Result<Option<Value>> {
        eval(
            &self.root,
            &Cx {
                row,
                env,
                current: None,
            },
        )
    }

    /// A predicate's value for one row: true, false or unknown.
    pub fn test(&self, row: &dyn Row, env: &Env) -> Result<Option<bool>> {
        bool_of(self.eval(row, env)?)
    }

    /// The value for each live row of `batch`, as a vector aligned with the batch's physical rows (rows that
    /// aren't live are NULL), so the batch's selection vector still applies. Graph elements in the results are
    /// interned into `elements`, the output batch's table (a copy of the input's, so the input's indexes stay
    /// valid).
    pub fn eval_batch(
        &self,
        batch: &Batch,
        env: &Env,
        elements: &mut crate::vector::Elements,
    ) -> Result<Vector> {
        if let Some(v) = self.fast(batch)?
            && !matches!(v.data, Data::Elements(_) | Data::Views(_))
        {
            return Ok(v);
        }
        let mut out = Vector::with_capacity(self.ty.clone(), batch.physical_len());
        let live = batch.live();
        let mut next = live.iter().peekable();
        for r in 0..batch.physical_len() {
            if next.peek() == Some(&&r) {
                next.next();
                let v = self.eval(&BatchRow { batch, row: r }, env)?;
                out.push(v.as_ref(), elements)?;
            } else {
                out.push_null();
            }
        }
        Ok(out)
    }

    /// The live rows of `batch` where the predicate is true, as physical row numbers.
    pub fn filter(&self, batch: &Batch, env: &Env) -> Result<Vec<u32>> {
        if let Some(v) = self.fast(batch)?
            && let Data::Bool(bs) = &v.data
        {
            return Ok(batch
                .live()
                .into_iter()
                .filter(|r| v.validity.get(*r) && bs[*r])
                .map(|r| r as u32)
                .collect());
        }
        let mut out = Vec::new();
        for r in batch.live() {
            if self.test(&BatchRow { batch, row: r }, env)? == Some(true) {
                out.push(r as u32);
            }
        }
        Ok(out)
    }

    /// A typed loop when the whole expression is a column, or a comparison or arithmetic of two columns or a
    /// column and a constant, on the same native vector kind.
    fn fast(&self, batch: &Batch) -> Result<Option<Vector>> {
        fast(&self.root, batch)
    }
}

/// A native operand: a batch column, or a constant broadcast.
enum Operand<'a> {
    Col(&'a Vector),
    Lit(Vector),
}

impl Operand<'_> {
    fn vector(&self) -> &Vector {
        match self {
            Operand::Col(v) => v,
            Operand::Lit(v) => v,
        }
    }
    fn is_lit(&self) -> bool {
        matches!(self, Operand::Lit(_))
    }
}

fn operand<'a>(n: &Node, batch: &'a Batch, like: &Type) -> Result<Option<Operand<'a>>> {
    Ok(match n {
        Node::Col { index } => batch.columns.get(*index).map(Operand::Col),
        Node::Lit(Some(v)) if crate::vector::physical(like) == crate::vector::Physical::Native => {
            if v.check(like).is_err() {
                return Ok(None);
            }
            let mut x = Vector::with_capacity(like.clone(), 1);
            x.push(Some(v), &mut crate::vector::Elements::default())?;
            Some(Operand::Lit(x))
        }
        _ => None,
    })
}

fn fast(n: &Node, batch: &Batch) -> Result<Option<Vector>> {
    let Node::Call {
        func,
        ty,
        args,
        tys,
        coll,
        ..
    } = n
    else {
        if let Node::Col { index } = n {
            return Ok(batch.columns.get(*index).cloned());
        }
        return Ok(None);
    };
    let vals: Vec<&Node> = args
        .iter()
        .filter_map(|a| if let A::E(x) = a { Some(x) } else { None })
        .collect();
    if vals.len() != 2 || args.len() != 2 || tys[0] != tys[1] || coll.is_some() {
        return Ok(None);
    }
    let cmp_op = match func {
        Func::Eq => Some(Ordering::is_eq as fn(Ordering) -> bool),
        Func::Ne => Some(Ordering::is_ne as fn(Ordering) -> bool),
        Func::Lt => Some(Ordering::is_lt as fn(Ordering) -> bool),
        Func::Le => Some(Ordering::is_le as fn(Ordering) -> bool),
        Func::Gt => Some(Ordering::is_gt as fn(Ordering) -> bool),
        Func::Ge => Some(Ordering::is_ge as fn(Ordering) -> bool),
        _ => None,
    };
    let arith = match func {
        Func::Add => Some(Op::Add),
        Func::Sub => Some(Op::Sub),
        Func::Mul => Some(Op::Mul),
        _ => None,
    };
    if cmp_op.is_none() && arith.is_none() {
        return Ok(None);
    }
    let (Some(l), Some(r)) = (
        operand(vals[0], batch, &tys[0])?,
        operand(vals[1], batch, &tys[1])?,
    ) else {
        return Ok(None);
    };
    let len = batch.physical_len();
    let (lv, rv) = (l.vector(), r.vector());
    let at = |o: &Operand, i: usize| if o.is_lit() { 0 } else { i };
    let valid = |i: usize| lv.validity.get(at(&l, i)) && rv.validity.get(at(&r, i));
    if let Some(test) = cmp_op {
        // Floats order NaN above everything and equal to itself, as `num::cmp` does.
        fn ord<T: PartialOrd>(x: &T, y: &T) -> Ordering {
            x.partial_cmp(y).unwrap_or_else(|| {
                let (xn, yn) = (x.partial_cmp(x).is_none(), y.partial_cmp(y).is_none());
                xn.cmp(&yn)
            })
        }
        let li = |i| at(&l, i);
        let ri = |i| at(&r, i);
        let mut out = Vec::with_capacity(len);
        let mut validity = crate::vector::Validity::with_capacity(len);
        let ords: Option<Vec<Ordering>> = {
            let pick = |len: usize| -> Option<Vec<Ordering>> {
                macro_rules! go {
                    ($($v:ident),+) => {
                        match (&lv.data, &rv.data) {
                            $( (Data::$v(x), Data::$v(y)) => Some((0..len).map(|i| ord(&x[li(i)], &y[ri(i)])).collect()), )+
                            _ => None,
                        }
                    };
                }
                go!(
                    Bool, I8, I16, I32, I64, U8, U16, U32, U64, F32, F64, Date, Time, Timestamp,
                    IntervalYm, IntervalDs, Uuid
                )
            };
            pick(len)
        };
        let Some(ords) = ords else {
            return Ok(None);
        };
        for (i, o) in ords.into_iter().enumerate() {
            let ok = valid(i);
            validity.push(ok);
            out.push(ok && test(o));
        }
        return Ok(Some(Vector {
            ty: Type::Boolean,
            data: Data::Bool(out),
            validity,
        }));
    }
    let op = arith.expect("an arithmetic operator");
    if tys[0] != *ty {
        return Ok(None);
    }
    fn checked<T: Copy + Default>(
        x: &[T],
        y: &[T],
        f: impl Fn(T, T) -> Option<T>,
        li: impl Fn(usize) -> usize,
        ri: impl Fn(usize) -> usize,
        valid: impl Fn(usize) -> bool,
        len: usize,
    ) -> Option<(Vec<T>, Vec<bool>)> {
        let mut out = Vec::with_capacity(len);
        let mut ok = Vec::with_capacity(len);
        for i in 0..len {
            if valid(i) {
                out.push(f(x[li(i)], y[ri(i)])?);
                ok.push(true);
            } else {
                out.push(T::default());
                ok.push(false);
            }
        }
        Some((out, ok))
    }
    let li = |i| at(&l, i);
    let ri = |i| at(&r, i);
    let res = match (&lv.data, &rv.data) {
        (Data::I32(x), Data::I32(y)) => {
            let f = match op {
                Op::Add => i32::checked_add,
                Op::Sub => i32::checked_sub,
                _ => i32::checked_mul,
            };
            checked(x, y, f, li, ri, valid, len).map(|(d, ok)| (Data::I32(d), ok))
        }
        (Data::I64(x), Data::I64(y)) => {
            let f = match op {
                Op::Add => i64::checked_add,
                Op::Sub => i64::checked_sub,
                _ => i64::checked_mul,
            };
            checked(x, y, f, li, ri, valid, len).map(|(d, ok)| (Data::I64(d), ok))
        }
        (Data::F64(x), Data::F64(y)) => {
            let f = match op {
                Op::Add => |a: f64, b: f64| Some(a + b),
                Op::Sub => |a: f64, b: f64| Some(a - b),
                _ => |a: f64, b: f64| Some(a * b),
            };
            checked(x, y, f, li, ri, valid, len).map(|(d, ok)| (Data::F64(d), ok))
        }
        // Other kinds take the per-row path.
        _ => return Ok(None),
    };
    let Some((data, ok)) = res else {
        return Err(ExecError::out_of_range(format!(
            "the value is out of range for {}",
            ty.name()
        )));
    };
    let mut validity = crate::vector::Validity::with_capacity(len);
    ok.into_iter().for_each(|b| validity.push(b));
    Ok(Some(Vector {
        ty: ty.clone(),
        data,
        validity,
    }))
}

fn eval(n: &Node, cx: &Cx) -> Result<Option<Value>> {
    match n {
        Node::Col { index } => cx.row.value(*index),
        Node::Param(p) => {
            cx.env.params.get(*p).cloned().ok_or_else(|| {
                ExecError::param_missing(format!("parameter {} has no value", p + 1))
            })
        }
        Node::Lit(v) => Ok(v.clone()),
        Node::Cast { arg, from, ty } => match eval(arg, cx)? {
            None => Ok(None),
            // A document item to a scalar type converts as `NAVIGATE … AS type` does (JSON `null` is NULL), so a
            // filter's `cast(@, TEXT)` (DB 37 decision 51) compares a JSON string by its content. An object or an
            // array cast to TEXT is its JSON text.
            Some(Value::Document(d)) if !matches!(ty, Type::Document | Type::Json | Type::Any) => {
                match (&d, ty) {
                    (Document::Object(_) | Document::Array(_), Type::Text) => {
                        Ok(Some(Value::Text(d.to_text())))
                    }
                    _ => doc::from_doc(&d, ty),
                }
            }
            Some(v) => cast::cast(&v, from, ty, &cx.env.cast_env()).map(Some),
        },
        Node::Current => Ok(cx.current.map(|d| Value::Document(d.clone()))),
        Node::Navigate {
            arg,
            strict,
            path,
            ty,
        } => {
            let Some(v) = eval(arg, cx)? else {
                return Ok(None);
            };
            let d = doc::as_doc(&v)?;
            let items = navigate(&d, *strict, path, cx)?;
            match items.len() {
                0 => Ok(None),
                1 => doc::from_doc(&items[0], ty),
                n => Err(ExecError::doc_many(format!(
                    "the path found {n} items where {} needs one",
                    ty.name()
                ))),
            }
        }
        Node::Has { arg, strict, path } => {
            let Some(v) = eval(arg, cx)? else {
                return Ok(None);
            };
            let d = doc::as_doc(&v)?;
            // JSON_EXISTS's meaning: an error in the path (STRICT) is false.
            Ok(Some(Value::Boolean(
                navigate(&d, *strict, path, cx).is_ok_and(|i| !i.is_empty()),
            )))
        }
        Node::Call {
            func,
            ty,
            args,
            tys,
            coll,
            pre,
        } => call(func, ty, args, tys, coll.as_deref(), pre, cx),
    }
}

/// Follows a document path (wiki CrossDB-CrossQL-Reference, `NAVIGATE`): `LAX` unwraps an array under a member
/// step and wraps a non-array under an element step, and skips what is missing; `STRICT` makes a missing member
/// `CQ-DOC-0001` and an index out of range `CQ-DOC-0002`.
fn navigate(d: &Document, strict: bool, path: &[Step], cx: &Cx) -> Result<Vec<Document>> {
    let mut items = vec![d.clone()];
    for step in path {
        let mut next = Vec::new();
        for it in &items {
            match step {
                Step::Member(name) => member_step(it, name, strict, &mut next)?,
                Step::AnyMember => any_member(it, strict, &mut next)?,
                Step::Elements { indexes, filter } => {
                    let elems: Vec<Document> = match it {
                        Document::Array(xs) => xs.clone(),
                        _ if strict => {
                            return Err(ExecError::doc_subscript(
                                "STRICT path: an element step on a non-array",
                            ));
                        }
                        other => vec![other.clone()],
                    };
                    let chosen: Vec<Document> = match indexes {
                        None => elems,
                        Some(list) => {
                            let mut out = Vec::new();
                            for (a, b) in list {
                                let lo = index(eval(a, cx)?)?;
                                let hi = match b {
                                    Some(b) => index(eval(b, cx)?)?,
                                    None => lo,
                                };
                                for i in lo..=hi {
                                    match usize::try_from(i).ok().and_then(|i| elems.get(i)) {
                                        Some(x) => out.push(x.clone()),
                                        None if strict => {
                                            return Err(ExecError::doc_subscript(format!(
                                                "STRICT path: index {i} is out of range"
                                            )));
                                        }
                                        None => {}
                                    }
                                }
                            }
                            out
                        }
                    };
                    for x in chosen {
                        let keep = match filter {
                            None => true,
                            Some(f) => {
                                let inner = Cx {
                                    row: cx.row,
                                    env: cx.env,
                                    current: Some(&x),
                                };
                                // A filter that fails is unknown, as SQL/JSON path filters treat errors.
                                matches!(eval(f, &inner), Ok(Some(Value::Boolean(true))))
                            }
                        };
                        if keep {
                            next.push(x);
                        }
                    }
                }
            }
        }
        items = next;
    }
    Ok(items)
}

fn index(v: Option<Value>) -> Result<i64> {
    match v {
        Some(v) => int_arg(&v),
        None => Err(ExecError::doc_subscript("a NULL subscript")),
    }
}

fn member_step(it: &Document, name: &str, strict: bool, out: &mut Vec<Document>) -> Result<()> {
    match it {
        Document::Object(_) => match doc::member(it, name) {
            Some(m) => out.push(m.clone()),
            None if strict => {
                return Err(ExecError::doc_member(format!(
                    "STRICT path: the member '{name}' doesn't exist"
                )));
            }
            None => {}
        },
        Document::Array(xs) if !strict => {
            for x in xs {
                if let Some(m) = doc::member(x, name) {
                    out.push(m.clone());
                }
            }
        }
        _ if strict => {
            return Err(ExecError::doc_member(format!(
                "STRICT path: no member '{name}' in a non-object"
            )));
        }
        _ => {}
    }
    Ok(())
}

fn any_member(it: &Document, strict: bool, out: &mut Vec<Document>) -> Result<()> {
    match it {
        Document::Object(ms) => out.extend(ms.iter().map(|(_, v)| v.clone())),
        Document::Array(xs) if !strict => {
            for x in xs {
                if let Document::Object(ms) = x {
                    out.extend(ms.iter().map(|(_, v)| v.clone()));
                }
            }
        }
        _ if strict => return Err(ExecError::doc_member("STRICT path: `.*` on a non-object")),
        _ => {}
    }
    Ok(())
}

/// The value arguments of a call, in order.
fn vals(args: &[A]) -> Vec<&Node> {
    args.iter()
        .filter_map(|a| if let A::E(n) = a { Some(n) } else { None })
        .collect()
}

fn word(args: &[A]) -> Option<&str> {
    args.iter().find_map(|a| {
        if let A::Word(w) = a {
            Some(w.as_str())
        } else {
            None
        }
    })
}

fn names(args: &[A]) -> Vec<&str> {
    args.iter()
        .filter_map(|a| {
            if let A::Name(n) = a {
                Some(n.as_str())
            } else {
                None
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn call(
    func: &Func,
    ty: &Type,
    args: &[A],
    tys: &[Type],
    coll: Option<&Collation>,
    pre: &Pre,
    cx: &Cx,
) -> Result<Option<Value>> {
    let vs = vals(args);
    let zone = &cx.env.zone;
    let ev = |i: usize| -> Result<Option<Value>> { eval(vs[i], cx) };
    // The calls whose NULL handling is their own.
    match func {
        Func::And | Func::Or => {
            let and = *func == Func::And;
            let mut unknown = false;
            for i in 0..vs.len() {
                match bool_of(ev(i)?)? {
                    Some(b) if b != and => return Ok(Some(Value::Boolean(b))),
                    Some(_) => {}
                    None => unknown = true,
                }
            }
            return Ok(if unknown {
                None
            } else {
                Some(Value::Boolean(and))
            });
        }
        Func::IsNull | Func::IsNotNull => {
            let null = match ev(0)? {
                None => true,
                // A row value is null when every field is (ISO 9075's rule for row values).
                Some(Value::Row(xs)) => xs.iter().all(Option::is_none),
                Some(_) => false,
            };
            return Ok(Some(Value::Boolean(null == (*func == Func::IsNull))));
        }
        Func::IsTrue | Func::IsFalse | Func::IsUnknown => {
            let b = bool_of(ev(0)?)?;
            return Ok(Some(Value::Boolean(match func {
                Func::IsTrue => b == Some(true),
                Func::IsFalse => b == Some(false),
                _ => b.is_none(),
            })));
        }
        Func::IsDistinct | Func::IsNotDistinct => {
            let same = match (ev(0)?, ev(1)?) {
                (None, None) => true,
                (Some(a), Some(b)) => equal(&a, &b, coll, zone) == Some(true),
                _ => false,
            };
            return Ok(Some(Value::Boolean(same == (*func == Func::IsNotDistinct))));
        }
        Func::Case => {
            let mut i = 0;
            while i + 1 < vs.len() {
                if bool_of(ev(i)?)? == Some(true) {
                    return ev(i + 1);
                }
                i += 2;
            }
            return if i < vs.len() { ev(i) } else { Ok(None) };
        }
        Func::Coalesce => {
            for i in 0..vs.len() {
                if let Some(v) = ev(i)? {
                    return Ok(Some(v));
                }
            }
            return Ok(None);
        }
        Func::NullIf => {
            let Some(a) = ev(0)? else {
                return Ok(None);
            };
            return Ok(match ev(1)? {
                Some(b) if equal(&a, &b, coll, zone) == Some(true) => None,
                _ => Some(a),
            });
        }
        Func::InList => {
            let Some(x) = ev(0)? else {
                return Ok(None);
            };
            let mut unknown = false;
            for i in 1..vs.len() {
                match ev(i)? {
                    Some(y) => match equal(&x, &y, coll, zone) {
                        Some(true) => return Ok(Some(Value::Boolean(true))),
                        Some(false) => {}
                        None => unknown = true,
                    },
                    None => unknown = true,
                }
            }
            return Ok(if unknown {
                None
            } else {
                Some(Value::Boolean(false))
            });
        }
        Func::Between | Func::BetweenSymmetric => {
            let (x, mut lo, mut hi) = (ev(0)?, ev(1)?, ev(2)?);
            if *func == Func::BetweenSymmetric
                && let (Some(a), Some(b)) = (&lo, &hi)
                && compare(a, b, coll, zone) == Some(Ordering::Greater)
            {
                std::mem::swap(&mut lo, &mut hi);
            }
            let ge = match (&x, &lo) {
                (Some(a), Some(b)) => compare(a, b, coll, zone).map(|o| o != Ordering::Less),
                _ => None,
            };
            let le = match (&x, &hi) {
                (Some(a), Some(b)) => compare(a, b, coll, zone).map(|o| o != Ordering::Greater),
                _ => None,
            };
            return Ok(some_bool(match (ge, le) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            }));
        }
        Func::Overlaps => {
            let pair = |v: Option<Value>| match v {
                Some(Value::Row(mut xs)) if xs.len() == 2 => {
                    let b = xs.pop().flatten();
                    (xs.pop().flatten(), b)
                }
                _ => (None, None),
            };
            return time::overlaps(pair(ev(0)?), pair(ev(1)?), zone).map(some_bool);
        }
        Func::Row | Func::Array | Func::List => {
            let items = (0..vs.len()).map(ev).collect::<Result<Vec<_>>>()?;
            return Ok(Some(if *func == Func::Row {
                Value::Row(items)
            } else if let Type::Multiset(_) = ty {
                Value::Multiset(items)
            } else {
                Value::Array(items)
            }));
        }
        Func::Record => {
            let ns = names(args);
            let mut fields = Vec::new();
            for (i, n) in ns.iter().enumerate() {
                // A record has no NULL fields: a NULL value leaves the field out, as GQL records do (not
                // verified against the ISO text).
                if let Some(v) = ev(i)? {
                    let t = if tys[i] == Type::Any {
                        cast::type_of(&v).unwrap_or(Type::Any)
                    } else {
                        tys[i].clone()
                    };
                    let value = match v {
                        Value::Any(a) => a,
                        v => AnyValue::new(t, v)?,
                    };
                    fields.push(((*n).to_owned(), value));
                }
            }
            return Ok(Some(Value::Record(fields)));
        }
        Func::JsonObject | Func::JsonArray => {
            let absent = word(args) == Some("absent_on_null");
            let unique = args
                .iter()
                .any(|a| matches!(a, A::Word(w) if w == "unique"));
            let items = (0..vs.len()).map(ev).collect::<Result<Vec<_>>>()?;
            if *func == Func::JsonArray {
                return doc::json_array(&items, absent, ty).map(Some);
            }
            let pairs: Vec<(Option<Value>, Option<Value>)> = items
                .chunks(2)
                .map(|c| (c[0].clone(), c.get(1).cloned().flatten()))
                .collect();
            return doc::json_object(&pairs, absent, unique, ty).map(Some);
        }
        Func::DocSet => {
            let Some(d) = ev(0)? else {
                return Ok(None);
            };
            let path: Vec<String> = names(args).into_iter().map(str::to_owned).collect();
            let v = doc::to_doc(ev(1)?.as_ref())?;
            return Ok(Some(Value::Document(doc::doc_set(
                &doc::as_doc(&d)?,
                &path,
                v,
            ))));
        }
        Func::CurrentDate
        | Func::CurrentTime
        | Func::CurrentTimestamp
        | Func::LocalTime
        | Func::LocalTimestamp => {
            return time::current(&func.name(), cx.env.now, zone).map(Some);
        }
        Func::Default => {
            return Err(ExecError::internal(
                "DEFAULT outside an INSERT, UPDATE or MERGE",
            ));
        }
        Func::JsonValue | Func::JsonQuery | Func::JsonExists => {
            return json_path_call(func, ty, args, pre, cx);
        }
        Func::Named(name)
            if matches!(
                name.as_str(),
                "concat" | "greatest" | "least" | "coalesce" | "nullif"
            ) =>
        {
            let items = (0..vs.len()).map(ev).collect::<Result<Vec<_>>>()?;
            return named_nullable(name, &items, ty, coll, zone);
        }
        _ => {}
    }
    // Every other call is NULL when any value argument is.
    let mut a = Vec::with_capacity(vs.len());
    for i in 0..vs.len() {
        match ev(i)? {
            Some(v) => a.push(v),
            None => return Ok(None),
        }
    }
    strict_call(func, ty, args, tys, coll, pre, &a, cx)
}

/// The catalogue functions that read NULLs: `CONCAT` skips them, `GREATEST` and `LEAST` ignore them (NULL only
/// when all are), as PostgreSQL's do.
fn named_nullable(
    name: &str,
    items: &[Option<Value>],
    ty: &Type,
    coll: Option<&Collation>,
    zone: &TimeZone,
) -> Result<Option<Value>> {
    match name {
        "concat" => {
            let parts: Vec<String> = items.iter().flatten().map(cast::text_of).collect();
            let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
            Ok(Some(Value::Text(text::concat(&refs)?)))
        }
        "coalesce" => Ok(items.iter().flatten().next().cloned()),
        "nullif" => match (&items[0], &items[1]) {
            (Some(a), Some(b)) if equal(a, b, coll, zone) == Some(true) => Ok(None),
            (a, _) => Ok(a.clone()),
        },
        _ => {
            let want = if name == "greatest" {
                Ordering::Greater
            } else {
                Ordering::Less
            };
            let mut best: Option<&Value> = None;
            for v in items.iter().flatten() {
                if best.is_none_or(|b| compare(v, b, coll, zone) == Some(want)) {
                    best = Some(v);
                }
            }
            best.map(|v| convert_to(v, ty)).transpose()
        }
    }
}

/// A value in the call's result type where the two differ only in numeric width or precision.
fn convert_to(v: &Value, ty: &Type) -> Result<Value> {
    if num::is_numeric(ty) && num::is_numeric_value(v) {
        num::convert(v, ty)
    } else {
        Ok(v.clone())
    }
}

fn cmp_result(func: &Func, o: Option<Ordering>) -> Option<Value> {
    o.map(|o| {
        Value::Boolean(match func {
            Func::Eq => o == Ordering::Equal,
            Func::Ne => o != Ordering::Equal,
            Func::Lt => o == Ordering::Less,
            Func::Le => o != Ordering::Greater,
            Func::Gt => o == Ordering::Greater,
            _ => o != Ordering::Less,
        })
    })
}

#[allow(clippy::too_many_arguments)]
fn strict_call(
    func: &Func,
    ty: &Type,
    args: &[A],
    tys: &[Type],
    coll: Option<&Collation>,
    pre: &Pre,
    a: &[Value],
    cx: &Cx,
) -> Result<Option<Value>> {
    let zone = &cx.env.zone;
    let env = cx.env;
    Ok(Some(match func {
        Func::Not => Value::Boolean(!matches!(a[0], Value::Boolean(true))),
        Func::Xor => {
            let (x, y) = (bool_of(Some(a[0].clone()))?, bool_of(Some(a[1].clone()))?);
            Value::Boolean(x != y)
        }
        Func::Eq | Func::Ne => {
            return Ok(
                equal(&a[0], &a[1], coll, zone).map(|e| Value::Boolean(e == (*func == Func::Eq)))
            );
        }
        Func::Lt | Func::Le | Func::Gt | Func::Ge => {
            return Ok(cmp_result(func, compare(&a[0], &a[1], coll, zone)));
        }
        Func::Like => {
            let s = text_arg(&a[0]);
            let m = match pre {
                Pre::Like(p) => p.matches(&s, coll),
                _ => {
                    let esc = a.get(2).map(text_arg);
                    LikePattern::new(&text_arg(&a[1]), esc.as_deref())?.matches(&s, coll)
                }
            };
            Value::Boolean(m)
        }
        // Matched by code point; the operand's collation is ignored (decision 39).
        Func::Similar | Func::LikeRegex => {
            let s = text_arg(&a[0]);
            let m = match pre {
                Pre::Regex(r) => r.is_match(&s),
                _ => {
                    let opt = a.get(2).map(text_arg);
                    let r = if *func == Func::Similar {
                        Regex::similar(&text_arg(&a[1]), opt.as_deref())?
                    } else {
                        Regex::xquery(&text_arg(&a[1]), opt.as_deref().unwrap_or(""))?
                    };
                    r.is_match(&s)
                }
            };
            Value::Boolean(m)
        }
        Func::IsDescendant | Func::IsAncestor => match (&a[0], &a[1]) {
            (Value::Hierarchy(x), Value::Hierarchy(y)) => {
                Value::Boolean(if *func == Func::IsDescendant {
                    x.is_descendant_of(y)
                } else {
                    y.is_descendant_of(x)
                })
            }
            _ => return Err(ExecError::internal("a hierarchy test on non-hierarchies")),
        },
        Func::Level => match &a[0] {
            Value::Hierarchy(h) => num::convert(&Value::Int64(h.level() as i64), ty)?,
            _ => return Err(ExecError::internal("LEVEL of a non-hierarchy")),
        },
        Func::IsJson => {
            let kind = word(args).unwrap_or("value");
            let unique = args
                .iter()
                .any(|x| matches!(x, A::Word(w) if w == "unique"));
            Value::Boolean(doc::is_json(&a[0], kind, unique))
        }
        Func::IsLabeled => {
            let labels = env.graph.labels(element(&a[0])?);
            let expr = names(args).first().copied().unwrap_or("");
            Value::Boolean(label_match(expr, &labels)?)
        }
        Func::IsDirected => Value::Boolean(env.graph.is_directed(element(&a[0])?)),
        Func::IsTyped => {
            let want = args
                .iter()
                .find_map(|x| if let A::Type(t) = x { Some(t) } else { None });
            let have = match &a[0] {
                Value::Any(x) => x.ty.clone(),
                _ => tys[0].clone(),
            };
            Value::Boolean(want == Some(&have))
        }
        Func::IsSourceOf | Func::IsDestinationOf => {
            let node = element(&a[0])?;
            let ends = env.graph.endpoints(element(&a[1])?);
            Value::Boolean(ends.is_some_and(|(s, d)| {
                if *func == Func::IsSourceOf {
                    s == *node
                } else {
                    d == *node
                }
            }))
        }
        Func::Add | Func::Sub | Func::Mul | Func::Div | Func::Mod => {
            let op = match func {
                Func::Add => Op::Add,
                Func::Sub => Op::Sub,
                Func::Mul => Op::Mul,
                Func::Div => Op::Div,
                _ => Op::Mod,
            };
            if num::is_numeric(ty) {
                num::arith(op, &a[0], &a[1], ty)?
            } else {
                time::arith(op, &a[0], &a[1], ty, zone)?
            }
        }
        Func::Neg => match &a[0] {
            Value::IntervalYm(i) => Value::IntervalYm(crossdb_types::time::IntervalYm(
                i.0.checked_neg()
                    .ok_or_else(|| ExecError::datetime_field("the interval is out of range"))?,
            )),
            Value::IntervalDs(i) => Value::IntervalDs(crossdb_types::time::IntervalDs(
                i.0.checked_neg()
                    .ok_or_else(|| ExecError::datetime_field("the interval is out of range"))?,
            )),
            v => num::neg(v, ty)?,
        },
        Func::Concat => match (&a[0], &a[1]) {
            (Value::Binary(x), Value::Binary(y)) => {
                Value::Binary([x.as_slice(), y.as_slice()].concat())
            }
            (Value::Array(x), Value::Array(y)) => {
                Value::Array([x.as_slice(), y.as_slice()].concat())
            }
            (x, y) => Value::Text(text::concat(&[&text_arg(x), &text_arg(y)])?),
        },
        Func::Member => {
            let name = names(args).first().copied().unwrap_or("");
            return member(&a[0], name, ty, &tys[0], env);
        }
        Func::Subscript => return subscript(&a[0], &a[1]),
        Func::AtTimeZone => {
            let z = match pre {
                Pre::Zone(z) => *z,
                _ => TimeZone::parse(&text_arg(&a[1]))?,
            };
            time::at_zone(&a[0], &z, zone, env.now)?
        }
        Func::AtLocal => time::at_zone(&a[0], zone, zone, env.now)?,
        Func::Extract => time::extract(word(args).unwrap_or(""), &a[0])?,
        Func::Substring => Value::Text(text::substring(
            &text_arg(&a[0]),
            int_arg(&a[1])?,
            a.get(2).map(int_arg).transpose()?,
        )?),
        Func::Trim => Value::Text(text::trim(
            word(args).unwrap_or("both"),
            &text_arg(&a[0]),
            a.get(1).map(text_arg).as_deref(),
        )),
        Func::Overlay => Value::Text(text::overlay(
            &text_arg(&a[0]),
            &text_arg(&a[1]),
            int_arg(&a[2])?,
            a.get(3).map(int_arg).transpose()?,
        )?),
        Func::Path => {
            let mut es = Vec::with_capacity(a.len());
            for v in a {
                es.push(element(v)?.clone());
            }
            Value::Path(es)
        }
        Func::FormatJson => {
            let s = text_arg(&a[0]);
            Document::parse(&s).map_err(|e| ExecError::json_invalid(e.to_string()))?;
            Value::Json(s)
        }
        Func::JsonSerialize => {
            let s = match &a[0] {
                Value::Document(d) => d.to_text(),
                v => text_arg(v),
            };
            doc::json_result(s, ty)?
        }
        Func::JsonScalar => doc::json_scalar(&a[0], ty)?,
        Func::JsonParse => {
            let unique = args
                .iter()
                .any(|x| matches!(x, A::Word(w) if w == "unique"));
            let d = doc::parse(&text_arg(&a[0]), unique)?;
            match ty {
                Type::Json => Value::Json(d.to_text()),
                _ => Value::Document(d),
            }
        }
        Func::Named(name) => return named(name, ty, a, coll, env),
        // The calls with their own NULL handling were evaluated in `call`.
        _ => {
            return Err(ExecError::internal(format!(
                "{} reached the strict path",
                func.name()
            )));
        }
    }))
}

/// `member<T>(v, 'name')`: a document member, a record field, a row field or a graph element's property.
fn member(v: &Value, name: &str, ty: &Type, arg_ty: &Type, env: &Env) -> Result<Option<Value>> {
    match v {
        // TEXT here is a document item cast to TEXT (a filter's `cast(@, TEXT)`): its JSON text.
        Value::Document(_) | Value::Json(_) | Value::Text(_) => {
            let d = match doc::as_doc(v) {
                Ok(d) => d,
                Err(_) if matches!(v, Value::Text(_)) => return Ok(None),
                Err(e) => return Err(e),
            };
            match doc::member(&d, name) {
                Some(m) => doc::from_doc(m, ty),
                None => Ok(None),
            }
        }
        Value::Record(fields) => Ok(fields.iter().find(|(n, _)| n == name).map(|(_, a)| {
            if *ty == Type::Any {
                Value::Any(a.clone())
            } else {
                (*a.value).clone()
            }
        })),
        Value::Row(xs) => {
            let Type::Row(fields) = arg_ty else {
                return Err(ExecError::internal("a row member without the row's type"));
            };
            let i = fields
                .iter()
                .position(|(n, _)| n == name)
                .ok_or_else(|| ExecError::internal(format!("the row has no field '{name}'")))?;
            Ok(xs.get(i).cloned().flatten())
        }
        Value::Node(g) | Value::Edge(g) => match env.graph.property(g, name) {
            Some(p) if *ty == Type::Any => {
                let t = cast::type_of(&p).unwrap_or(Type::Any);
                Ok(Some(match p {
                    Value::Any(_) => p,
                    p => Value::Any(AnyValue::new(t, p)?),
                }))
            }
            Some(Value::Any(a)) => Ok(Some(*a.value)),
            other => Ok(other),
        },
        Value::Any(a) => member(&a.value, name, ty, &a.ty, env),
        _ => Err(ExecError::internal(format!(
            "a member of a {} value",
            v.kind()
        ))),
    }
}

/// `subscript(v, i)`: an array or multiset element, 1-based, NULL out of range (decisions 33 and 34); a document
/// element (0-based) or, for a text subscript, member.
fn subscript(v: &Value, i: &Value) -> Result<Option<Value>> {
    match v {
        Value::Array(xs) | Value::Multiset(xs) => {
            let k = int_arg(i)?;
            Ok(if k >= 1 {
                xs.get((k - 1) as usize).cloned().flatten()
            } else {
                None
            })
        }
        Value::Document(_) | Value::Json(_) => {
            let d = doc::as_doc(v)?;
            let item = match (i, &d) {
                (Value::Text(n), _) => doc::member(&d, n).cloned(),
                (_, Document::Array(xs)) => usize::try_from(int_arg(i)?)
                    .ok()
                    .and_then(|k| xs.get(k))
                    .cloned(),
                _ => None,
            };
            Ok(item.map(Value::Document))
        }
        _ => Err(ExecError::internal(format!(
            "a subscript of a {} value",
            v.kind()
        ))),
    }
}

/// A GQL label expression (`A|B`, `A&B`, `!A`, `%`, parentheses) against an element's labels. Not verified
/// against the ISO text.
pub fn label_match(expr: &str, labels: &[String]) -> Result<bool> {
    struct P<'a> {
        s: &'a [u8],
        at: usize,
        labels: &'a [String],
    }
    impl P<'_> {
        fn ws(&mut self) {
            while self.at < self.s.len() && self.s[self.at] == b' ' {
                self.at += 1;
            }
        }
        fn eat(&mut self, c: u8) -> bool {
            self.ws();
            if self.s.get(self.at) == Some(&c) {
                self.at += 1;
                true
            } else {
                false
            }
        }
        fn or(&mut self) -> Result<bool> {
            let mut v = self.and()?;
            while self.eat(b'|') {
                v |= self.and()?;
            }
            Ok(v)
        }
        fn and(&mut self) -> Result<bool> {
            let mut v = self.not()?;
            while self.eat(b'&') {
                v &= self.not()?;
            }
            Ok(v)
        }
        fn not(&mut self) -> Result<bool> {
            if self.eat(b'!') {
                return Ok(!self.not()?);
            }
            self.atom()
        }
        fn atom(&mut self) -> Result<bool> {
            if self.eat(b'(') {
                let v = self.or()?;
                if !self.eat(b')') {
                    return Err(ExecError::internal("a label expression without its ')'"));
                }
                return Ok(v);
            }
            if self.eat(b'%') {
                return Ok(!self.labels.is_empty());
            }
            self.ws();
            let start = self.at;
            while self.at < self.s.len() && !b"|&!()% ".contains(&self.s[self.at]) {
                self.at += 1;
            }
            let name = std::str::from_utf8(&self.s[start..self.at]).unwrap_or("");
            if name.is_empty() {
                return Err(ExecError::internal("an empty label in a label expression"));
            }
            Ok(self.labels.iter().any(|l| l == name))
        }
    }
    let mut p = P {
        s: expr.as_bytes(),
        at: 0,
        labels,
    };
    let v = p.or()?;
    p.ws();
    if p.at != p.s.len() {
        return Err(ExecError::internal(format!(
            "text left over in the label expression '{expr}'"
        )));
    }
    Ok(v)
}

/// `JSON_SCHEMA_VALID(s, v)` (DB 18 decision 228): whether `v` matches the JSON Schema `s`. `s` is the schema's JSON
/// text when it starts with `{` (after white space), else the `$id` of a registered schema; references resolve
/// against the bundled meta-schemas and the registered schemas. An invalid or unknown schema is `CQ-DDL-0006`.
fn json_schema_valid(s: &Value, v: &Value, env: &Env) -> Result<Option<Value>> {
    use crate::jsonschema::{Schema, registry_of};
    use crossdb_types::document::Document;
    let s = text_arg(s);
    let registry = registry_of(&env.json_schemas)?;
    let schema = if s.trim_start().starts_with('{') {
        Schema::compile(&Document::parse(&s)?, &registry)?
    } else {
        let found = env
            .json_schemas
            .iter()
            .find(|x| x.id == *s)
            .ok_or_else(|| {
                ExecError::invalid_json_schema(format!("no JSON Schema has $id '{s}'"))
            })?;
        Schema::compile(&Document::parse(&found.text)?, &registry)?
    };
    let doc = match v {
        Value::Document(d) => schema.validate(d)?,
        Value::Json(t) => schema.validate(&Document::parse(t)?)?,
        other => {
            return Err(ExecError::internal(format!(
                "JSON_SCHEMA_VALID checks DOCUMENT and JSON values, not {}",
                other.kind()
            )));
        }
    };
    Ok(Some(Value::Boolean(doc.is_none())))
}

/// The scalar functions of `functions-1.txt` (their NULL arguments already gave NULL).
fn named(
    name: &str,
    ty: &Type,
    a: &[Value],
    coll: Option<&Collation>,
    env: &Env,
) -> Result<Option<Value>> {
    let f = |i: usize| f64_arg(&a[i]);
    let float = |x: f64| -> Result<Option<Value>> { Ok(Some(num::f64_value(x, ty))) };
    let domain = |ok: bool, what: &str| -> Result<()> {
        if ok {
            Ok(())
        } else {
            Err(ExecError::invalid_argument(what.to_owned()))
        }
    };
    match name {
        "abs" => Ok(Some(num::abs(&a[0], ty)?)),
        "sign" => Ok(Some(num::sign(&a[0], ty)?)),
        "ceil" | "ceiling" => Ok(Some(num::round(&a[0], 0, Rounding::Ceil, ty)?)),
        "floor" => Ok(Some(num::round(&a[0], 0, Rounding::Floor, ty)?)),
        "round" | "trunc" => {
            let places = a.get(1).map(int_arg).transpose()?.unwrap_or(0);
            let places = i32::try_from(places)
                .map_err(|_| ExecError::out_of_range("the places are out of range"))?;
            let how = if name == "round" {
                Rounding::Round
            } else {
                Rounding::Trunc
            };
            Ok(Some(num::round(&a[0], places, how, ty)?))
        }
        "mod" => Ok(Some(num::arith(Op::Mod, &a[0], &a[1], ty)?)),
        "pi" => float(std::f64::consts::PI),
        "sqrt" => {
            domain(f(0)? >= 0.0 || f(0)?.is_nan(), "SQRT of a negative number")?;
            float(f(0)?.sqrt())
        }
        "exp" => {
            let r = libm::exp(f(0)?);
            if r.is_infinite() && f(0)?.is_finite() {
                return Err(ExecError::out_of_range("EXP overflowed FLOAT64"));
            }
            float(r)
        }
        "ln" | "log10" => {
            let x = f(0)?;
            if x <= 0.0 {
                return Err(ExecError::invalid_log(format!(
                    "{} of a number that is zero or negative",
                    name.to_uppercase()
                )));
            }
            float(if name == "ln" {
                libm::ln(x)
            } else {
                libm::log10(x)
            })
        }
        "log" => {
            let (b, x) = (f(0)?, f(1)?);
            if b <= 0.0 || x <= 0.0 {
                return Err(ExecError::invalid_log(
                    "LOG of a number or base that is zero or negative",
                ));
            }
            if b == 1.0 {
                return Err(ExecError::division_by_zero("LOG with base 1"));
            }
            float(libm::ln(x) / libm::ln(b))
        }
        "power" => {
            let (x, y) = (f(0)?, f(1)?);
            if x == 0.0 && y < 0.0 {
                return Err(ExecError::invalid_power("zero raised to a negative power"));
            }
            if x < 0.0 && y.fract() != 0.0 {
                return Err(ExecError::invalid_power(
                    "a negative number raised to a fractional power",
                ));
            }
            let r = libm::pow(x, y);
            if r.is_infinite() && x.is_finite() && y.is_finite() {
                return Err(ExecError::out_of_range("POWER overflowed FLOAT64"));
            }
            float(r)
        }
        "sin" => float(libm::sin(f(0)?)),
        "cos" => float(libm::cos(f(0)?)),
        "tan" => float(libm::tan(f(0)?)),
        "asin" | "acos" => {
            let x = f(0)?;
            domain(
                (-1.0..=1.0).contains(&x) || x.is_nan(),
                &format!("{} of a number outside -1 to 1", name.to_uppercase()),
            )?;
            float(if name == "asin" {
                libm::asin(x)
            } else {
                libm::acos(x)
            })
        }
        "atan" => float(libm::atan(f(0)?)),
        "atan2" => float(libm::atan2(f(0)?, f(1)?)),
        "json_schema_valid" => json_schema_valid(&a[0], &a[1], env),
        "char_length" | "character_length" => {
            Ok(Some(Value::Int64(text_arg(&a[0]).chars().count() as i64)))
        }
        "octet_length" => Ok(Some(Value::Int64(match &a[0] {
            Value::Binary(b) => b.len(),
            v => text_arg(v).len(),
        } as i64))),
        "lower" | "upper" => Ok(Some(Value::Text(text::change_case(
            &text_arg(&a[0]),
            name == "upper",
            coll,
        )))),
        "ltrim" | "rtrim" => Ok(Some(Value::Text(text::trim(
            if name == "ltrim" {
                "leading"
            } else {
                "trailing"
            },
            &text_arg(&a[0]),
            None,
        )))),
        "lpad" | "rpad" => Ok(Some(Value::Text(text::pad(
            &text_arg(&a[0]),
            int_arg(&a[1])?,
            a.get(2).map(text_arg).as_deref(),
            name == "lpad",
        )?))),
        "position" => Ok(Some(Value::Int64(text::position(
            &text_arg(&a[0]),
            &text_arg(&a[1]),
        )))),
        "replace" => Ok(Some(Value::Text(text::replace(
            &text_arg(&a[0]),
            &text_arg(&a[1]),
            &text_arg(&a[2]),
        )?))),
        "starts_with" => Ok(Some(Value::Boolean(
            text_arg(&a[0]).starts_with(&text_arg(&a[1])),
        ))),
        "element_id" => Ok(Some(Value::Text(a[0].to_text()))),
        "labels" => {
            let ls = env.graph.labels(element(&a[0])?);
            Ok(Some(Value::Array(
                ls.into_iter().map(|l| Some(Value::Text(l))).collect(),
            )))
        }
        "nodes" | "edges" | "path_length" => {
            let Value::Path(es) = &a[0] else {
                return Err(ExecError::internal("a path function on a non-path"));
            };
            Ok(Some(match name {
                "path_length" => Value::Int64((es.len() / 2) as i64),
                "nodes" => Value::Array(
                    es.iter()
                        .step_by(2)
                        .map(|e| Some(Value::Node(e.clone())))
                        .collect(),
                ),
                _ => Value::Array(
                    es.iter()
                        .skip(1)
                        .step_by(2)
                        .map(|e| Some(Value::Edge(e.clone())))
                        .collect(),
                ),
            }))
        }
        _ => Err(ExecError::not_supported(format!(
            "the function {} is not in functions-1.txt",
            name.to_uppercase()
        ))),
    }
}

/// The arguments of the named group, or `None` when the call has no such group.
fn group<'a>(args: &'a [A], name: &str) -> Option<&'a [A]> {
    args.iter().find_map(|a| match a {
        A::Group(g, xs) if g == name => Some(xs.as_slice()),
        _ => None,
    })
}

/// What an `ON EMPTY` or `ON ERROR` clause says to do.
enum On<'a> {
    Error,
    Null,
    EmptyArray,
    EmptyObject,
    True,
    False,
    Default(&'a Node),
}

fn on<'a>(args: &'a [A], name: &str, default: On<'a>) -> On<'a> {
    let Some(xs) = group(args, name) else {
        return default;
    };
    match xs {
        [A::Word(w), A::E(n)] if w == "default" => On::Default(n),
        [A::Word(w), ..] => match w.as_str() {
            "error" => On::Error,
            "empty_array" => On::EmptyArray,
            "empty_object" => On::EmptyObject,
            "true" => On::True,
            "false" => On::False,
            // `NULL` and `UNKNOWN`.
            _ => On::Null,
        },
        _ => default,
    }
}

/// `JSON_VALUE`, `JSON_QUERY` and `JSON_EXISTS` (ISO/IEC 9075-2's SQL/JSON query functions, with PostgreSQL 17's
/// behavior). A NULL context item or path gives NULL. The context item's text and the path's text are parsed
/// first, and their errors are raised whatever `ON ERROR` says, as PostgreSQL raises them; the path's run and the
/// conversion of its result to the `RETURNING` type follow `ON ERROR` (default `NULL`, `FALSE` for `JSON_EXISTS`).
/// An empty result follows `ON EMPTY` (default `NULL`).
fn json_path_call(func: &Func, ty: &Type, args: &[A], pre: &Pre, cx: &Cx) -> Result<Option<Value>> {
    let vs = vals(args);
    let (Some(ctx), Some(path_text)) = (eval(vs[0], cx)?, eval(vs[1], cx)?) else {
        return Ok(None);
    };
    let ctx = match ctx {
        Value::Document(d) => d,
        Value::Any(a) => doc::as_doc(&a.value)?,
        v => doc::parse(&cast::text_of(&v), false)?,
    };
    let parsed;
    let path: &Path = match pre {
        Pre::Path(p) => p,
        _ => {
            parsed = path_parse::parse(&cast::text_of(&path_text))?;
            &parsed
        }
    };
    let mut vars = Vec::new();
    for a in args {
        if let A::Group(g, xs) = a
            && g == "passing"
            && let [A::Name(n), A::E(x)] = xs.as_slice()
        {
            vars.push((n.clone(), PathValue::from_value(eval(x, cx)?.as_ref())?));
        }
    }
    let env = jsonpath::Env {
        zone: &cx.env.zone,
        now: cx.env.now,
    };
    let default_error = if *func == Func::JsonExists {
        On::False
    } else {
        On::Null
    };
    let on_error = on(args, "on_error", default_error);
    let result = jsonpath::query(path, &ctx, &vars, env).and_then(|items| match func {
        Func::JsonExists => Ok(Some(Some(Value::Boolean(!items.is_empty())))),
        Func::JsonValue => json_value_result(items, ty, cx),
        _ => json_query_result(items, ty, args),
    });
    let fallback = match result {
        Ok(Some(v)) => return Ok(v),
        Ok(None) => on(args, "on_empty", On::Null),
        Err(e) => match on_error {
            On::Error => return Err(e),
            other => other,
        },
    };
    Ok(match fallback {
        On::Error => {
            return Err(ExecError::doc_empty(format!(
                "{} found no SQL/JSON item",
                func.name()
            )));
        }
        On::Null => None,
        On::True => Some(Value::Boolean(true)),
        On::False => Some(Value::Boolean(false)),
        On::EmptyArray => Some(doc::json_result("[]".into(), ty)?),
        On::EmptyObject => Some(doc::json_result("{}".into(), ty)?),
        On::Default(n) => eval(n, cx)?,
    })
}

/// A datetime item as JSON: a string in ISO 8601 form, as PostgreSQL's `JsonEncodeDateTime` writes it.
fn out_doc(o: Out) -> Document {
    match o {
        Out::Doc(d) => d,
        Out::Dt(v) => Document::String(jsonpath::encode_datetime(&v)),
    }
}

/// `JSON_VALUE`'s result: `None` when the path found nothing, else the one scalar item as the `RETURNING` type.
fn json_value_result(items: Vec<Out>, ty: &Type, cx: &Cx) -> Result<Option<Option<Value>>> {
    let mut items = items.into_iter();
    let Some(item) = items.next() else {
        return Ok(None);
    };
    if items.next().is_some() {
        return Err(ExecError::doc_many(
            "JSON_VALUE's path found more than one SQL/JSON item",
        ));
    }
    let v = match item {
        Out::Dt(v)
            if matches!(
                ty,
                Type::Date | Type::Time | Type::TimeTz | Type::Timestamp | Type::TimestampTz
            ) =>
        {
            if cast::type_of(&v).as_ref() == Some(ty) {
                return Ok(Some(Some(v)));
            }
            time::convert(&v, ty, &cx.env.zone, cx.env.now)?.ok_or_else(|| {
                ExecError::doc_convert(format!("the item can't be converted to {}", ty.name()))
            })?
        }
        o => {
            let d = out_doc(o);
            if matches!(d, Document::Object(_) | Document::Array(_)) {
                return Err(ExecError::doc_not_scalar(
                    "JSON_VALUE's path found an object or an array, not a scalar",
                ));
            }
            return doc::from_doc(&d, ty).map(Some);
        }
    };
    Ok(Some(Some(v)))
}

/// `JSON_QUERY`'s result: `None` when nothing is left to return, else the items as the `RETURNING` type, wrapped
/// as the wrapper says (decision 47: `CONDITIONAL` wraps two or more items, `UNCONDITIONAL` any non-empty result).
fn json_query_result(items: Vec<Out>, ty: &Type, args: &[A]) -> Result<Option<Option<Value>>> {
    let wrapper = match group(args, "wrapper") {
        Some([A::Word(w)]) => w.as_str(),
        _ => "without",
    };
    let omit = matches!(group(args, "quotes"), Some([A::Word(w)]) if w == "omit");
    let mut docs: Vec<Document> = items.into_iter().map(out_doc).collect();
    let wrap = match wrapper {
        "unconditional" => !docs.is_empty(),
        "conditional" => docs.len() > 1,
        _ => false,
    };
    let d = if wrap {
        Document::Array(docs)
    } else {
        match docs.len() {
            0 => return Ok(None),
            1 => docs.pop().expect("one item"),
            _ => {
                return Err(ExecError::doc_many(
                    "JSON_QUERY's path found more than one SQL/JSON item; use WITH WRAPPER to return them as an array",
                ));
            }
        }
    };
    // OMIT QUOTES returns a string's content: as text, or read as JSON for a JSON or DOCUMENT result.
    let text = match (&d, omit) {
        (Document::String(s), true) => s.clone(),
        _ => {
            if *ty == Type::Document {
                return Ok(Some(Some(Value::Document(d))));
            }
            d.to_text()
        }
    };
    if *ty == Type::Text {
        return Ok(Some(Some(Value::Text(text))));
    }
    let parsed = doc::parse(&text, false)?;
    Ok(Some(Some(match ty {
        Type::Document => Value::Document(parsed),
        _ => Value::Json(parsed.to_text()),
    })))
}
