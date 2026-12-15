//! The SQL/JSON path evaluator (DB 41 decisions 31 and 41–48).
//!
//! It follows PostgreSQL 17's `jsonpath_exec.c` (REL_17_STABLE) and its docs' section 9.16.2:
//! - **lax** mode adapts the data to the path: an accessor or method meeting an array applies to its elements (one
//!   level), a subscript meeting a non-array treats it as a one-element array, and structural errors (a missing
//!   member, a subscript out of bounds, an accessor on the wrong kind of item) give no items;
//! - **strict** mode raises structural errors (`CQ-DOC-0001`, `CQ-DOC-0002`, `CQ-JSON-0004`);
//! - in both modes a type error (arithmetic on a string, `.abs()` of an object) is raised, and inside a filter
//!   every error makes the predicate unknown;
//! - predicates are three-valued; comparisons follow PostgreSQL's `compareItems` (null equals only null, strings
//!   compare by code point, arrays and objects never compare), and datetimes of different kinds convert in the
//!   session time zone (decision 44).

use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::OnceLock;

use crossdb_types::document::Document;
use crossdb_types::time::{TICKS_PER_DAY, Time, TimeTz, Timestamp, TimestampTz};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use super::num::BigDec;
use super::parse::{Arith, Cmp, Expr, Method, Path, Pred};
use super::template::{ISO_FORMATS, Template, round_ticks};
use crate::error::{ExecError, Result};
use crate::eval::time::{self, TimeZone};

/// A path result item: a JSON value or a datetime (`DATE`, `TIME`, `TIMETZ`, `TIMESTAMP`, `TIMESTAMPTZ`).
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Doc(Document),
    Dt(Value),
}

/// A `PASSING` value, converted for the path.
#[derive(Clone, Debug)]
pub enum PathValue {
    Doc(Document),
    Dt(Value),
}

impl PathValue {
    /// A SQL value as a path variable: NULL is JSON `null`, a document is itself, `JSON` text is parsed, text is a
    /// string, a number is an exact number, a boolean is a boolean, and a datetime is a datetime item.
    pub fn from_value(v: Option<&Value>) -> Result<PathValue> {
        let Some(v) = v else {
            return Ok(PathValue::Doc(Document::Null));
        };
        Ok(match v {
            Value::Date(_)
            | Value::Time(_)
            | Value::TimeTz(_)
            | Value::Timestamp(_)
            | Value::TimestampTz(_) => PathValue::Dt(v.clone()),
            Value::Document(d) => PathValue::Doc(d.clone()),
            Value::Json(t) => PathValue::Doc(
                Document::parse(t).map_err(|e| ExecError::json_invalid(e.to_string()))?,
            ),
            Value::Text(s) => PathValue::Doc(Document::String(s.clone())),
            Value::Boolean(b) => PathValue::Doc(Document::Bool(*b)),
            Value::Any(a) => return PathValue::from_value(Some(&a.value)),
            _ if crate::eval::num::is_numeric_value(v) => {
                let t = v.to_text();
                let n = BigDec::parse(&t).ok_or_else(|| {
                    ExecError::json_path_type(format!(
                        "{t} can't be an SQL/JSON path number (NaN and infinities aren't JSON numbers)"
                    ))
                })?;
                PathValue::Doc(Document::Number(n.to_json()))
            }
            _ => PathValue::Doc(crate::eval::doc::to_doc(Some(v))?),
        })
    }
}

/// The session settings a path needs.
#[derive(Clone, Copy)]
pub struct Env<'z> {
    pub zone: &'z TimeZone,
    /// The statement's start, in UTC ticks (a `TIME` gets the zone's offset at this instant).
    pub now: i64,
}

/// Evaluates `path` on the context item `ctx`, with named variables.
pub fn query(
    path: &Path,
    ctx: &Document,
    vars: &[(String, PathValue)],
    env: Env<'_>,
) -> Result<Vec<Out>> {
    let mut ev = Eval {
        strict: path.strict,
        root: Item::doc_ref(ctx, 0),
        vars: vars
            .iter()
            .enumerate()
            .map(|(i, (n, v))| {
                let item = match v {
                    PathValue::Doc(d) => Item::doc_ref(d, i as i64 + 1),
                    PathValue::Dt(v) => Item::Dt(v.clone()),
                };
                (n.as_str(), item)
            })
            .collect(),
        env,
        next_id: vars.len() as i64 + 1,
    };
    let items = ev.eval(&path.expr, &Frame::default())?;
    Ok(items
        .into_iter()
        .map(|i| match i {
            Item::Dt(v) => Out::Dt(v),
            j => Out::Doc(j.node().clone()),
        })
        .collect())
}

/// Where a JSON item's value lives: borrowed from the context item or a variable, or owned (a computed value).
#[derive(Clone, Debug)]
enum Base<'a> {
    Ref(&'a Document),
    Own(Rc<Document>),
}

#[derive(Clone, Debug)]
enum Item<'a> {
    /// The value at `path` (array and member indexes) inside `base`; `id` is the base's keyvalue id (decision 48).
    J {
        base: Base<'a>,
        id: i64,
        path: Vec<u32>,
    },
    Dt(Value),
}

impl<'a> Item<'a> {
    fn doc_ref(d: &'a Document, id: i64) -> Item<'a> {
        Item::J {
            base: Base::Ref(d),
            id,
            path: Vec::new(),
        }
    }

    fn own(d: Document) -> Item<'a> {
        Item::J {
            base: Base::Own(Rc::new(d)),
            id: 0,
            path: Vec::new(),
        }
    }

    fn num(n: &BigDec) -> Item<'a> {
        Item::own(Document::Number(n.to_json()))
    }

    /// The JSON value (`Null` for a datetime, which callers check first).
    fn node(&self) -> &Document {
        static NULL: Document = Document::Null;
        let Item::J { base, path, .. } = self else {
            return &NULL;
        };
        let mut d: &Document = match base {
            Base::Ref(d) => d,
            Base::Own(rc) => rc,
        };
        for &i in path {
            d = match d {
                Document::Array(v) => &v[i as usize],
                Document::Object(m) => &m[i as usize].1,
                _ => &NULL,
            };
        }
        d
    }

    fn json(&self) -> Option<&Document> {
        match self {
            Item::J { .. } => Some(self.node()),
            Item::Dt(_) => None,
        }
    }

    fn child(&self, i: usize) -> Item<'a> {
        match self {
            Item::J { base, id, path } => {
                let mut p = path.clone();
                p.push(i as u32);
                Item::J {
                    base: base.clone(),
                    id: *id,
                    path: p,
                }
            }
            Item::Dt(_) => self.clone(),
        }
    }

    fn is_array(&self) -> bool {
        matches!(self.json(), Some(Document::Array(_)))
    }

    fn number(&self) -> Option<BigDec> {
        match self.json() {
            Some(Document::Number(n)) => Some(BigDec::from_json(n)),
            _ => None,
        }
    }

    /// Decision 48: base × 10^10 + the preorder position of the value in its base.
    fn keyvalue_id(&self) -> i64 {
        let Item::J { base, id, path } = self else {
            return 0;
        };
        let mut d: &Document = match base {
            Base::Ref(d) => d,
            Base::Own(rc) => rc,
        };
        let mut pos: i64 = 0;
        for &i in path {
            let kids: Vec<&Document> = match d {
                Document::Array(v) => v.iter().collect(),
                Document::Object(m) => m.iter().map(|(_, v)| v).collect(),
                _ => Vec::new(),
            };
            pos += 1 + kids[..i as usize].iter().map(|k| size(k)).sum::<i64>();
            d = kids[i as usize];
        }
        id.saturating_mul(10_000_000_000).saturating_add(pos)
    }
}

/// The number of values in a document (itself and everything inside it).
fn size(d: &Document) -> i64 {
    1 + match d {
        Document::Array(v) => v.iter().map(size).sum(),
        Document::Object(m) => m.iter().map(|(_, v)| size(v)).sum(),
        _ => 0,
    }
}

fn type_name(i: &Item<'_>) -> &'static str {
    match i {
        Item::Dt(Value::Date(_)) => "date",
        Item::Dt(Value::Time(_)) => "time without time zone",
        Item::Dt(Value::TimeTz(_)) => "time with time zone",
        Item::Dt(Value::Timestamp(_)) => "timestamp without time zone",
        Item::Dt(_) => "timestamp with time zone",
        j => match j.node() {
            Document::Null => "null",
            Document::Bool(_) => "boolean",
            Document::Number(_) => "number",
            Document::String(_) => "string",
            Document::Array(_) => "array",
            Document::Object(_) => "object",
        },
    }
}

#[derive(Clone, Default)]
struct Frame<'a> {
    /// `@`.
    current: Option<Item<'a>>,
    /// `last`.
    last: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tri {
    T,
    F,
    U,
}

struct Eval<'a, 'v, 'z> {
    strict: bool,
    root: Item<'a>,
    vars: Vec<(&'v str, Item<'a>)>,
    env: Env<'z>,
    /// The next keyvalue id for a generated object.
    next_id: i64,
}

fn structural_member(msg: impl Into<String>) -> ExecError {
    ExecError::doc_member(msg.into())
}

fn structural_array(msg: impl Into<String>) -> ExecError {
    ExecError::doc_subscript(msg.into())
}

fn type_error(msg: impl Into<String>) -> ExecError {
    ExecError::json_path_type(msg.into())
}

impl<'a, 'v, 'z> Eval<'a, 'v, 'z>
where
    'v: 'a,
{
    fn eval(&mut self, e: &Expr, f: &Frame<'a>) -> Result<Vec<Item<'a>>> {
        let mut out = Vec::new();
        match e {
            Expr::Null => out.push(Item::own(Document::Null)),
            Expr::Bool(b) => out.push(Item::own(Document::Bool(*b))),
            Expr::Num(n) => out.push(Item::num(n)),
            Expr::Str(s) => out.push(Item::own(Document::String(s.clone()))),
            Expr::Root => out.push(self.root.clone()),
            Expr::Current => out.extend(f.current.clone()),
            Expr::Var(name) => {
                let item = self
                    .vars
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, i)| i.clone())
                    .ok_or_else(|| {
                        ExecError::json_path_invalid(format!(
                            "could not find SQL/JSON path variable \"{name}\""
                        ))
                    })?;
                out.push(item);
            }
            Expr::Last => {
                let last = f
                    .last
                    .ok_or_else(|| ExecError::internal("LAST outside an array subscript"))?;
                out.push(Item::num(&BigDec::from_i64(last)));
            }
            Expr::Member(b, key) => {
                for item in self.eval(b, f)? {
                    self.member(&item, key, !self.strict, &mut out)?;
                }
            }
            Expr::AnyMember(b) => {
                for item in self.eval(b, f)? {
                    self.any_member(&item, !self.strict, &mut out)?;
                }
            }
            Expr::Index(b, subs) => {
                for item in self.eval(b, f)? {
                    self.index(&item, subs, f, &mut out)?;
                }
            }
            Expr::AnyIndex(b) => {
                for item in self.eval(b, f)? {
                    match item.json() {
                        Some(Document::Array(v)) => {
                            out.extend((0..v.len()).map(|i| item.child(i)));
                        }
                        _ if !self.strict => out.push(item),
                        _ => {
                            return Err(structural_array(
                                "the SQL/JSON path wildcard array accessor can only be applied to an array",
                            ));
                        }
                    }
                }
            }
            Expr::Filter(b, pred) => {
                for item in self.eval(b, f)? {
                    let items = match item.json() {
                        Some(Document::Array(v)) if !self.strict => {
                            (0..v.len()).map(|i| item.child(i)).collect()
                        }
                        _ => vec![item],
                    };
                    for it in items {
                        let g = Frame {
                            current: Some(it.clone()),
                            last: f.last,
                        };
                        if self.pred(pred, &g) == Tri::T {
                            out.push(it);
                        }
                    }
                }
            }
            Expr::Method(b, m) => {
                for item in self.eval(b, f)? {
                    let per_element = !self.strict
                        && !matches!(m, Method::Type | Method::Size)
                        && item.is_array();
                    if per_element {
                        let n = item.json().map_or(0, |d| match d {
                            Document::Array(v) => v.len(),
                            _ => 0,
                        });
                        for i in 0..n {
                            self.method(&item.child(i), m, &mut out)?;
                        }
                    } else {
                        self.method(&item, m, &mut out)?;
                    }
                }
            }
            Expr::Plus(x) | Expr::Minus(x) => {
                let minus = matches!(e, Expr::Minus(_));
                for item in self.eval_unwrapped(x, f)? {
                    let n = item.number().ok_or_else(|| {
                        type_error(format!(
                            "operand of unary SQL/JSON path operator {} is not a numeric value",
                            if minus { "-" } else { "+" }
                        ))
                    })?;
                    out.push(Item::num(&if minus { n.neg() } else { n }));
                }
            }
            Expr::Arith(op, l, r) => {
                let single = |items: Vec<Item<'a>>, side: &str| -> Result<BigDec> {
                    match items.as_slice() {
                        [one] => one.number(),
                        _ => None,
                    }
                    .ok_or_else(|| {
                        type_error(format!(
                            "{side} operand of SQL/JSON path operator {} is not a single numeric value",
                            op.symbol()
                        ))
                    })
                };
                let a = single(self.eval_unwrapped(l, f)?, "left")?;
                let b = single(self.eval_unwrapped(r, f)?, "right")?;
                let v = match op {
                    Arith::Add => a.add(&b)?,
                    Arith::Sub => a.sub(&b)?,
                    Arith::Mul => a.mul(&b)?,
                    Arith::Div => a.div(&b)?,
                    Arith::Mod => a.rem(&b)?,
                };
                out.push(Item::num(&v));
            }
        }
        Ok(out)
    }

    /// The items of `e`, with arrays replaced by their elements in lax mode (PostgreSQL's
    /// `executeItemOptUnwrapResult`).
    fn eval_unwrapped(&mut self, e: &Expr, f: &Frame<'a>) -> Result<Vec<Item<'a>>> {
        let items = self.eval(e, f)?;
        if self.strict {
            return Ok(items);
        }
        let mut out = Vec::with_capacity(items.len());
        for i in items {
            match i.json() {
                Some(Document::Array(v)) => out.extend((0..v.len()).map(|k| i.child(k))),
                _ => out.push(i),
            }
        }
        Ok(out)
    }

    fn member(
        &self,
        item: &Item<'a>,
        key: &str,
        unwrap: bool,
        out: &mut Vec<Item<'a>>,
    ) -> Result<()> {
        match item.json() {
            Some(Document::Object(m)) => match m.binary_search_by(|(k, _)| k.as_str().cmp(key)) {
                Ok(i) => out.push(item.child(i)),
                Err(_) if self.strict => {
                    return Err(structural_member(format!(
                        "JSON object does not contain key \"{key}\""
                    )));
                }
                Err(_) => {}
            },
            Some(Document::Array(v)) if unwrap => {
                for i in 0..v.len() {
                    self.member(&item.child(i), key, false, out)?;
                }
            }
            _ if self.strict => {
                return Err(structural_member(
                    "the SQL/JSON path member accessor can only be applied to an object",
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn any_member(&self, item: &Item<'a>, unwrap: bool, out: &mut Vec<Item<'a>>) -> Result<()> {
        match item.json() {
            Some(Document::Object(m)) => out.extend((0..m.len()).map(|i| item.child(i))),
            Some(Document::Array(v)) if unwrap => {
                for i in 0..v.len() {
                    self.any_member(&item.child(i), false, out)?;
                }
            }
            _ if self.strict => {
                return Err(structural_member(
                    "the SQL/JSON path wildcard member accessor can only be applied to an object",
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn index(
        &mut self,
        item: &Item<'a>,
        subs: &[(Expr, Option<Expr>)],
        f: &Frame<'a>,
        out: &mut Vec<Item<'a>>,
    ) -> Result<()> {
        let len = match item.json() {
            Some(Document::Array(v)) => Some(v.len() as i64),
            _ => None,
        };
        if len.is_none() && self.strict {
            return Err(structural_array(
                "the SQL/JSON path array accessor can only be applied to an array",
            ));
        }
        // Lax mode treats a non-array as a one-element array.
        let size = len.unwrap_or(1);
        let g = Frame {
            current: f.current.clone(),
            last: Some(size - 1),
        };
        for (a, b) in subs {
            let from = self.subscript(a, &g)?;
            let to = match b {
                Some(b) => self.subscript(b, &g)?,
                None => from,
            };
            if self.strict && (from < 0 || from > to || to >= size) {
                return Err(structural_array(
                    "the SQL/JSON path array subscript is out of bounds",
                ));
            }
            let (from, to) = (from.max(0), to.min(size - 1));
            let mut i = from;
            while i <= to {
                out.push(if len.is_some() {
                    item.child(i as usize)
                } else {
                    item.clone()
                });
                i += 1;
            }
        }
        Ok(())
    }

    /// A subscript's value: one number, truncated to an integer.
    fn subscript(&mut self, e: &Expr, f: &Frame<'a>) -> Result<i64> {
        let items = self.eval(e, f)?;
        let n = match items.as_slice() {
            [one] => one.number(),
            _ => None,
        }
        .ok_or_else(|| {
            structural_array("the SQL/JSON path array subscript is not a single numeric value")
        })?;
        n.trunc()
            .to_i64()
            .filter(|v| (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(v))
            .ok_or_else(|| {
                structural_array("the SQL/JSON path array subscript is out of integer range")
            })
    }

    fn pred(&mut self, p: &Pred, f: &Frame<'a>) -> Tri {
        match p {
            Pred::And(a, b) => {
                let x = self.pred(a, f);
                if x == Tri::F {
                    return Tri::F;
                }
                let y = self.pred(b, f);
                if y == Tri::T { x } else { y }
            }
            Pred::Or(a, b) => {
                let x = self.pred(a, f);
                if x == Tri::T {
                    return Tri::T;
                }
                let y = self.pred(b, f);
                if y == Tri::F { x } else { y }
            }
            Pred::Not(a) => match self.pred(a, f) {
                Tri::T => Tri::F,
                Tri::F => Tri::T,
                Tri::U => Tri::U,
            },
            Pred::IsUnknown(a) => {
                if self.pred(a, f) == Tri::U {
                    Tri::T
                } else {
                    Tri::F
                }
            }
            Pred::Exists(e) => match self.eval(e, f) {
                Err(_) => Tri::U,
                Ok(items) if items.is_empty() => Tri::F,
                Ok(_) => Tri::T,
            },
            Pred::Cmp(op, l, r) => {
                let env = self.env;
                let op = *op;
                self.predicate(l, Some((r, true)), f, |a, b| {
                    compare(op, a, b.unwrap_or(a), env)
                })
            }
            Pred::StartsWith(l, r) => self.predicate(l, Some((r, false)), f, |a, b| {
                match (a.json(), b.and_then(Item::json)) {
                    (Some(Document::String(whole)), Some(Document::String(init))) => {
                        if whole.starts_with(init.as_str()) {
                            Tri::T
                        } else {
                            Tri::F
                        }
                    }
                    _ => Tri::U,
                }
            }),
            Pred::LikeRegex(l, re) => {
                // Every path the executor evaluates comes from its own `parse`, which compiles each pattern; an
                // uncompiled one is unknown, as an error inside a predicate is.
                let Some(re) = super::parse::regex(re) else {
                    return Tri::U;
                };
                self.predicate(l, None, f, |a, _| match a.json() {
                    Some(Document::String(s)) => {
                        if re.is_match(s) {
                            Tri::T
                        } else {
                            Tri::F
                        }
                    }
                    _ => Tri::U,
                })
            }
        }
    }

    /// PostgreSQL's `executePredicate`: the operands as sequences (the left one unwrapped in lax mode, the right one
    /// when `unwrap_right`), true when any pair is true (in lax mode at the first one), unknown on an error.
    fn predicate(
        &mut self,
        l: &Expr,
        r: Option<(&Expr, bool)>,
        f: &Frame<'a>,
        test: impl Fn(&Item<'a>, Option<&Item<'a>>) -> Tri,
    ) -> Tri {
        let Ok(ls) = self.eval_unwrapped(l, f) else {
            return Tri::U;
        };
        let rs = match r {
            Some((r, unwrap)) => {
                let rs = if unwrap {
                    self.eval_unwrapped(r, f)
                } else {
                    self.eval(r, f)
                };
                match rs {
                    Ok(rs) => Some(rs),
                    Err(_) => return Tri::U,
                }
            }
            None => None,
        };
        let (mut error, mut found) = (false, false);
        for a in &ls {
            let pairs: Vec<Option<&Item<'a>>> = match &rs {
                Some(rs) => rs.iter().map(Some).collect(),
                None => vec![None],
            };
            for b in pairs {
                match test(a, b) {
                    Tri::U => {
                        if self.strict {
                            return Tri::U;
                        }
                        error = true;
                    }
                    Tri::T => {
                        if !self.strict {
                            return Tri::T;
                        }
                        found = true;
                    }
                    Tri::F => {}
                }
            }
        }
        if found {
            Tri::T
        } else if error {
            Tri::U
        } else {
            Tri::F
        }
    }

    fn method(&mut self, item: &Item<'a>, m: &Method, out: &mut Vec<Item<'a>>) -> Result<()> {
        let name = m.name();
        let only = |what: &str| {
            type_error(format!(
                "SQL/JSON path item method .{name}() can only be applied to {what}"
            ))
        };
        let invalid = |arg: &str, ty: &str| {
            type_error(format!(
                "argument \"{arg}\" of SQL/JSON path item method .{name}() is invalid for type {ty}"
            ))
        };
        match m {
            Method::Type => out.push(Item::own(Document::String(type_name(item).to_owned()))),
            Method::Size => match item.json() {
                Some(Document::Array(v)) => out.push(Item::num(&BigDec::from_i64(v.len() as i64))),
                _ if !self.strict => out.push(Item::num(&BigDec::from_i64(1))),
                _ => {
                    return Err(structural_array(format!(
                        "SQL/JSON path item method .{name}() can only be applied to an array"
                    )));
                }
            },
            Method::Ceiling | Method::Floor | Method::Abs => {
                let n = item.number().ok_or_else(|| only("a numeric value"))?;
                let r = match m {
                    Method::Ceiling => n.ceil()?,
                    Method::Floor => n.floor()?,
                    _ => n.abs(),
                };
                out.push(Item::num(&r));
            }
            Method::Double => {
                let f = match item.json() {
                    Some(Document::Number(n)) => BigDec::from_json(n).to_f64(),
                    Some(Document::String(s)) => {
                        parse_float(s).ok_or_else(|| invalid(s, "double precision"))?
                    }
                    _ => return Err(only("a string or numeric value")),
                };
                if !f.is_finite() {
                    return Err(type_error(format!(
                        "NaN or Infinity is not allowed for SQL/JSON path item method .{name}()"
                    )));
                }
                let n = BigDec::from_f64(f)
                    .ok_or_else(|| invalid(&f.to_string(), "double precision"))?;
                out.push(Item::num(&n));
            }
            Method::Bigint | Method::Integer => {
                let (min, max, ty) = if matches!(m, Method::Bigint) {
                    (i64::MIN, i64::MAX, "bigint")
                } else {
                    (i64::from(i32::MIN), i64::from(i32::MAX), "integer")
                };
                let v = match item.json() {
                    Some(Document::Number(n)) => {
                        let n = BigDec::from_json(n);
                        n.round(0)
                            .ok()
                            .and_then(|r| r.to_i64())
                            .filter(|v| (min..=max).contains(v))
                            .ok_or_else(|| invalid(&n.to_plain(), ty))?
                    }
                    Some(Document::String(s)) => parse_int(s)
                        .filter(|v| (min..=max).contains(v))
                        .ok_or_else(|| invalid(s, ty))?,
                    _ => return Err(only("a string or numeric value")),
                };
                out.push(Item::num(&BigDec::from_i64(v)));
            }
            Method::Boolean => {
                let b = match item.json() {
                    Some(Document::Bool(b)) => *b,
                    Some(Document::Number(n)) => {
                        // PostgreSQL reads the number's text as an integer.
                        let t = BigDec::from_json(n).to_plain();
                        let v = parse_int(&t)
                            .filter(|v| (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(v))
                            .ok_or_else(|| invalid(&t, "boolean"))?;
                        v != 0
                    }
                    Some(Document::String(s)) => {
                        parse_bool(s).ok_or_else(|| invalid(s, "boolean"))?
                    }
                    _ => return Err(only("a boolean, string, or numeric value")),
                };
                out.push(Item::own(Document::Bool(b)));
            }
            Method::Number | Method::Decimal(..) => {
                let n = match item.json() {
                    Some(Document::Number(n)) => BigDec::from_json(n),
                    Some(Document::String(s)) => {
                        parse_numeric(s).ok_or_else(|| invalid(s, "numeric"))?
                    }
                    _ => return Err(only("a string or numeric value")),
                };
                let n = match m {
                    Method::Decimal(Some(p), s) => decimal_typmod(&n, *p, s.unwrap_or(0), name)?,
                    _ => n,
                };
                out.push(Item::num(&n));
            }
            Method::String => {
                let s = match item {
                    Item::Dt(v) => encode_datetime(v),
                    j => match j.node() {
                        Document::String(s) => s.clone(),
                        Document::Number(n) => BigDec::from_json(n).to_plain(),
                        Document::Bool(b) => b.to_string(),
                        _ => return Err(only("a boolean, string, numeric, or datetime value")),
                    },
                };
                out.push(Item::own(Document::String(s)));
            }
            Method::KeyValue => {
                let Some(Document::Object(members)) = item.json() else {
                    return Err(type_error(format!(
                        "SQL/JSON path item method .{name}() can only be applied to an object"
                    )));
                };
                let id = item.keyvalue_id();
                for (k, v) in members {
                    let obj = Document::Object(vec![
                        (
                            "id".to_owned(),
                            Document::Number(BigDec::from_i64(id).to_json()),
                        ),
                        ("key".to_owned(), Document::String(k.clone())),
                        ("value".to_owned(), v.clone()),
                    ]);
                    let gen_id = self.next_id;
                    self.next_id += 1;
                    out.push(Item::J {
                        base: Base::Own(Rc::new(obj)),
                        id: gen_id,
                        path: Vec::new(),
                    });
                }
            }
            Method::Datetime(_)
            | Method::Date
            | Method::Time(_)
            | Method::TimeTz(_)
            | Method::Timestamp(_)
            | Method::TimestampTz(_) => {
                let Some(Document::String(s)) = item.json() else {
                    return Err(only("a string"));
                };
                out.push(Item::Dt(self.datetime(s, m)?));
            }
        }
        Ok(())
    }

    /// The datetime methods (PostgreSQL's `executeDateTimeMethod`).
    fn datetime(&self, s: &str, m: &Method) -> Result<Value> {
        let name = m.name();
        let v = match m {
            Method::Datetime(Some(t)) => t.read(s)?,
            _ => {
                static ISO: OnceLock<Vec<Template>> = OnceLock::new();
                let iso = ISO.get_or_init(|| {
                    ISO_FORMATS
                        .iter()
                        .filter_map(|f| Template::parse(f).ok())
                        .collect()
                });
                iso.iter().find_map(|t| t.read(s).ok()).ok_or_else(|| {
                    ExecError::invalid_datetime(format!("{name} format is not recognized: \"{s}\""))
                })?
            }
        };
        let not_recognized =
            || ExecError::invalid_datetime(format!("{name} format is not recognized: \"{s}\""));
        let (zone, now) = (self.env.zone, self.env.now);
        let conv = |v: &Value, ty: Type| -> Result<Value> {
            time::convert(v, &ty, zone, now)?.ok_or_else(not_recognized)
        };
        let precision = |p: &Option<i64>| -> Result<Option<i64>> {
            match p {
                Some(p) if *p < 0 => Err(type_error(format!(
                    "time precision of SQL/JSON path item method .{name}() is invalid: it must not be negative"
                ))),
                Some(p) => Ok(Some((*p).min(6))),
                None => Ok(None),
            }
        };
        Ok(match m {
            Method::Datetime(_) => v,
            Method::Date => match &v {
                Value::Date(_) => v,
                Value::Timestamp(_) | Value::TimestampTz(_) => conv(&v, Type::Date)?,
                _ => return Err(not_recognized()),
            },
            Method::Time(p) => {
                let t = match &v {
                    Value::Time(_) => v.clone(),
                    Value::TimeTz(_) | Value::Timestamp(_) | Value::TimestampTz(_) => {
                        conv(&v, Type::Time)?
                    }
                    _ => return Err(not_recognized()),
                };
                match (precision(p)?, t) {
                    (Some(p), Value::Time(t)) => Value::Time(
                        Time::new(round_ticks(t.ticks(), p) % TICKS_PER_DAY)
                            .map_err(|e| ExecError::datetime_field(e.to_string()))?,
                    ),
                    (_, t) => t,
                }
            }
            Method::TimeTz(p) => {
                let t = match &v {
                    Value::TimeTz(_) => v.clone(),
                    Value::Time(_) | Value::TimestampTz(_) => conv(&v, Type::TimeTz)?,
                    _ => return Err(not_recognized()),
                };
                match (precision(p)?, t) {
                    (Some(p), Value::TimeTz(t)) => Value::TimeTz(
                        TimeTz::new(round_ticks(t.ticks(), p) % TICKS_PER_DAY, t.offset())
                            .map_err(|e| ExecError::datetime_field(e.to_string()))?,
                    ),
                    (_, t) => t,
                }
            }
            Method::Timestamp(p) => {
                let t = match &v {
                    Value::Timestamp(_) => v.clone(),
                    Value::Date(_) | Value::TimestampTz(_) => conv(&v, Type::Timestamp)?,
                    _ => return Err(not_recognized()),
                };
                match (precision(p)?, t) {
                    (Some(p), Value::Timestamp(t)) => Value::Timestamp(
                        Timestamp::new(round_ticks(t.ticks(), p))
                            .map_err(|e| ExecError::datetime_field(e.to_string()))?,
                    ),
                    (_, t) => t,
                }
            }
            Method::TimestampTz(p) => {
                let t = match &v {
                    Value::TimestampTz(_) => v.clone(),
                    Value::Date(_) | Value::Timestamp(_) => conv(&v, Type::TimestampTz)?,
                    _ => return Err(not_recognized()),
                };
                match (precision(p)?, t) {
                    (Some(p), Value::TimestampTz(t)) => Value::TimestampTz(
                        TimestampTz::new(round_ticks(t.utc(), p), t.offset())
                            .map_err(|e| ExecError::datetime_field(e.to_string()))?,
                    ),
                    (_, t) => t,
                }
            }
            _ => v,
        })
    }
}

/// PostgreSQL's `compareItems`.
fn compare(op: Cmp, a: &Item<'_>, b: &Item<'_>, env: Env<'_>) -> Tri {
    let ord = match (a, b) {
        (Item::Dt(x), Item::Dt(y)) => match datetime_cmp(x, y, env) {
            Some(o) => o,
            None => return Tri::U,
        },
        (Item::Dt(_), j) | (j, Item::Dt(_)) => {
            return if matches!(j.node(), Document::Null) {
                if op == Cmp::Ne { Tri::T } else { Tri::F }
            } else {
                Tri::U
            };
        }
        _ => match (a.node(), b.node()) {
            (Document::Null, Document::Null) => Ordering::Equal,
            (Document::Null, _) | (_, Document::Null) => {
                return if op == Cmp::Ne { Tri::T } else { Tri::F };
            }
            (Document::Bool(x), Document::Bool(y)) => x.cmp(y),
            (Document::Number(x), Document::Number(y)) => {
                BigDec::from_json(x).cmp(&BigDec::from_json(y))
            }
            // UTF-8 byte order is code point order.
            (Document::String(x), Document::String(y)) => x.as_bytes().cmp(y.as_bytes()),
            _ => return Tri::U,
        },
    };
    let r = match op {
        Cmp::Eq => ord == Ordering::Equal,
        Cmp::Ne => ord != Ordering::Equal,
        Cmp::Lt => ord == Ordering::Less,
        Cmp::Le => ord != Ordering::Greater,
        Cmp::Gt => ord == Ordering::Greater,
        Cmp::Ge => ord != Ordering::Less,
    };
    if r { Tri::T } else { Tri::F }
}

/// Datetimes of the same kind compare directly; different kinds convert in the session zone (decision 44): a date
/// to a timestamp, a timestamp to a timestamptz, a time to a timetz. A date never compares with a time.
fn datetime_cmp(a: &Value, b: &Value, env: Env<'_>) -> Option<Ordering> {
    match (a, b) {
        (Value::Date(x), Value::Date(y)) => Some(x.cmp(y)),
        (Value::Time(x), Value::Time(y)) => Some(x.cmp(y)),
        (Value::TimeTz(x), Value::TimeTz(y)) => Some(x.cmp(y)),
        (Value::Timestamp(x), Value::Timestamp(y)) => Some(x.cmp(y)),
        (Value::TimestampTz(x), Value::TimestampTz(y)) => Some(x.cmp(y)),
        (Value::Time(_), Value::TimeTz(_)) => {
            let x = time::convert(a, &Type::TimeTz, env.zone, env.now).ok()??;
            datetime_cmp(&x, b, env)
        }
        (Value::TimeTz(_), Value::Time(_)) => datetime_cmp(b, a, env).map(Ordering::reverse),
        (Value::Time(_) | Value::TimeTz(_), _) | (_, Value::Time(_) | Value::TimeTz(_)) => None,
        _ => time::cmp(a, b, env.zone),
    }
}

/// A datetime as PostgreSQL's `JsonEncodeDateTime` writes it: ISO 8601 with `T` between date and time.
pub fn encode_datetime(v: &Value) -> String {
    match v {
        Value::Timestamp(_) | Value::TimestampTz(_) => v.to_text().replacen(' ', "T", 1),
        _ => v.to_text(),
    }
}

/// C's `isspace` in the C locale.
fn trim(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r'))
}

/// PostgreSQL's `float8in`: a decimal float, `NaN` or `Infinity` (which the caller refuses), with spaces around.
fn parse_float(s: &str) -> Option<f64> {
    let t = trim(s);
    let lower = t.to_ascii_lowercase();
    let body = lower.trim_start_matches(['+', '-']);
    if matches!(body, "nan" | "infinity" | "inf") {
        return Some(f64::NAN);
    }
    if t.is_empty()
        || !t
            .bytes()
            .all(|b| b.is_ascii_digit() || b".eE+-".contains(&b))
    {
        return None;
    }
    t.parse().ok()
}

/// Digits with single underscores between them (PostgreSQL 16's numeric input), as plain digits.
fn digits(s: &str, radix: u32) -> Option<String> {
    let cs: Vec<char> = s.chars().collect();
    if cs.is_empty() || cs[0] == '_' || cs[cs.len() - 1] == '_' {
        return None;
    }
    let mut out = String::new();
    for (i, &c) in cs.iter().enumerate() {
        if c == '_' {
            if cs[i - 1] == '_' {
                return None;
            }
            continue;
        }
        if !c.is_digit(radix) {
            return None;
        }
        out.push(c);
    }
    Some(out)
}

/// PostgreSQL's integer input (`int4in`, `int8in`): spaces, a sign, then decimal digits or `0x`, `0o`, `0b`
/// digits, with single underscores between digits. `None` when it isn't one or overflows i64.
fn parse_int(s: &str) -> Option<i64> {
    let t = trim(s);
    let (neg, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let lower = t.get(..2).map(str::to_ascii_lowercase);
    let (radix, body) = match lower.as_deref() {
        Some("0x") => (16, &t[2..]),
        Some("0o") => (8, &t[2..]),
        Some("0b") => (2, &t[2..]),
        _ => (10, t),
    };
    let ds = digits(body, radix)?;
    let mag = i128::from_str_radix(&ds, radix).ok()?;
    let v = if neg { -mag } else { mag };
    i64::try_from(v).ok()
}

/// PostgreSQL's `numeric_in`: an integer as `parse_int` reads it, or a decimal with an optional exponent;
/// `NaN` and infinities are refused.
fn parse_numeric(s: &str) -> Option<BigDec> {
    if let Some(i) = parse_int(s) {
        return Some(BigDec::from_i64(i));
    }
    let t = trim(s);
    let (sign, body) = match t.as_bytes().first() {
        Some(b'-') => ("-", &t[1..]),
        Some(b'+') => ("", &t[1..]),
        _ => ("", t),
    };
    let lower = body.get(..2).map(str::to_ascii_lowercase);
    if let Some(r) = match lower.as_deref() {
        Some("0x") => Some(16),
        Some("0o") => Some(8),
        Some("0b") => Some(2),
        _ => None,
    } {
        // A non-decimal integer too big for i64.
        let ds = digits(&body[2..], r)?;
        let mut v = BigDec::zero();
        let rr = BigDec::from_i64(i64::from(r));
        for d in ds.chars() {
            v = v
                .mul(&rr)
                .ok()?
                .add(&BigDec::from_i64(i64::from(d.to_digit(r)?)))
                .ok()?;
        }
        return Some(if sign == "-" { v.neg() } else { v });
    }
    let (mant, exp) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let (int, frac) = match mant.find('.') {
        Some(i) => (&mant[..i], Some(&mant[i + 1..])),
        None => (mant, None),
    };
    let int = if int.is_empty() {
        String::new()
    } else {
        digits(int, 10)?
    };
    let frac = match frac {
        Some("") | None => String::new(),
        Some(f) => digits(f, 10)?,
    };
    if int.is_empty() && frac.is_empty() {
        return None;
    }
    let exp = match exp {
        Some(e) => {
            let (es, eb) = match e.as_bytes().first() {
                Some(b'-') => ("-", &e[1..]),
                Some(b'+') => ("", &e[1..]),
                _ => ("", e),
            };
            format!("e{es}{}", digits(eb, 10)?)
        }
        None => String::new(),
    };
    let int = if int.is_empty() { "0".to_owned() } else { int };
    let frac = if frac.is_empty() {
        "0".to_owned()
    } else {
        frac
    };
    BigDec::parse(&format!("{sign}{int}.{frac}{exp}"))
}

/// PostgreSQL's `parse_bool`: `true`/`false`, `yes`/`no` and unique prefixes, `on`/`off`, `1`/`0`, ignoring case
/// and surrounding spaces.
fn parse_bool(s: &str) -> Option<bool> {
    let t = trim(s).to_ascii_lowercase();
    if t.is_empty() {
        return None;
    }
    let prefix = |word: &str, min: usize| t.len() >= min && word.starts_with(t.as_str());
    if prefix("true", 1) || prefix("yes", 1) || t == "on" || t == "1" {
        Some(true)
    } else if prefix("false", 1) || prefix("no", 1) || prefix("off", 2) || t == "0" {
        Some(false)
    } else {
        None
    }
}

/// `.decimal(precision, scale)`: rounded to `scale` digits, and refused when it needs more than `precision −
/// scale` digits before the point (PostgreSQL's `numeric(p, s)` typmod: precision 1 to 1000, scale −1000 to
/// 1000).
fn decimal_typmod(n: &BigDec, p: i64, s: i64, name: &str) -> Result<BigDec> {
    if !(1..=1000).contains(&p) {
        return Err(type_error(format!(
            "precision of SQL/JSON path item method .{name}() must be between 1 and 1000"
        )));
    }
    if !(-1000..=1000).contains(&s) {
        return Err(type_error(format!(
            "scale of SQL/JSON path item method .{name}() must be between -1000 and 1000"
        )));
    }
    let r = n.round(s)?;
    let limit = BigDec::parse(&format!("1e{}", p - s)).unwrap_or_else(BigDec::zero);
    if r.abs() >= limit {
        return Err(type_error(format!(
            "argument \"{}\" of SQL/JSON path item method .{name}() is invalid for type numeric: a field with \
             precision {p}, scale {s} must round to an absolute value less than 10^{}",
            n.to_plain(),
            p - s
        )));
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jsonpath::parse::parse;

    fn zone() -> TimeZone {
        TimeZone::parse("UTC").unwrap()
    }

    fn run_vars(path: &str, doc: &str, vars: &[(&str, &str)]) -> Result<Vec<String>> {
        let z = zone();
        let p = parse(path)?;
        let d = Document::parse(doc).unwrap();
        let vs: Vec<(String, PathValue)> = vars
            .iter()
            .map(|(n, v)| (n.to_string(), PathValue::Doc(Document::parse(v).unwrap())))
            .collect();
        Ok(query(&p, &d, &vs, Env { zone: &z, now: 0 })?
            .into_iter()
            .map(|o| match o {
                Out::Doc(d) => d.to_text(),
                Out::Dt(v) => encode_datetime(&v),
            })
            .collect())
    }

    fn run(path: &str, doc: &str) -> Vec<String> {
        run_vars(path, doc, &[]).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn fails(path: &str, doc: &str) -> &'static str {
        run_vars(path, doc, &[]).expect_err(path).code
    }

    const GPS: &str = r#"{"track": {"segments": [{"location": [47.763, 13.4034], "start time": "2018-10-14 10:05:14", "HR": 73}, {"location": [47.706, 13.2635], "start time": "2018-10-14 10:39:21", "HR": 135}]}}"#;

    #[test]
    fn postgresql_examples() {
        // The examples of PostgreSQL 17's docs, section 9.16.2.
        assert_eq!(
            run("$.track.segments[*].location", GPS),
            ["[47.763,13.4034]", "[47.706,13.2635]"]
        );
        assert_eq!(
            run("$.track.segments[0].location", GPS),
            ["[47.763,13.4034]"]
        );
        assert_eq!(run("$.track.segments.size()", GPS), ["2"]);
        assert_eq!(run("$.track.segments[*].HR ? (@ > 130)", GPS), ["135"]);
        assert_eq!(
            run("$.track.segments[*] ? (@.HR > 130).\"start time\"", GPS),
            ["\"2018-10-14 10:39:21\""]
        );
        assert_eq!(
            run(
                "$.track.segments[*] ? (@.location[1] < 13.4) ? (@.HR > 130).\"start time\"",
                GPS
            ),
            ["\"2018-10-14 10:39:21\""]
        );
        assert_eq!(
            run(
                "$.track ? (exists(@.segments[*] ? (@.HR > 130))).segments.size()",
                GPS
            ),
            ["2"]
        );
        assert_eq!(run("lax $.track.segments.location", GPS).len(), 2);
        assert_eq!(
            fails("strict $.track.segments.location", GPS),
            "CQ-DOC-0001"
        );
        assert_eq!(run("strict $.track.segments[*].location", GPS).len(), 2);
        assert_eq!(
            run("lax $.track.segments[*].location ? (@[*] > 15)", GPS),
            ["47.763", "47.706"]
        );
        assert_eq!(
            run("strict $.track.segments[*].location ? (@[*] > 15)", GPS).len(),
            2
        );
        assert_eq!(run("$[0] + 3", "[2]"), ["5"]);
        assert_eq!(run("+ $.x", r#"{"x": [2,3,4]}"#), ["2", "3", "4"]);
        assert_eq!(run("7 - $[0]", "[2]"), ["5"]);
        assert_eq!(run("- $.x", r#"{"x": [2,3,4]}"#), ["-2", "-3", "-4"]);
        assert_eq!(run("2 * $[0]", "[4]"), ["8"]);
        assert_eq!(run("$[0] / 2", "[8.5]"), ["4.25"]);
        assert_eq!(run("$[0] % 10", "[32]"), ["2"]);
        assert_eq!(
            run("$[*].type()", r#"[1, "2", {}]"#),
            ["\"number\"", "\"string\"", "\"object\""]
        );
        assert_eq!(run("$.m.size()", r#"{"m": [11, 15]}"#), ["2"]);
        assert_eq!(
            run("$[*].boolean()", r#"[1, "yes", false]"#),
            ["true", "true", "false"]
        );
        assert_eq!(
            run("$[*].string()", r#"[1.23, "xyz", false]"#),
            ["\"1.23\"", "\"xyz\"", "\"false\""]
        );
        assert_eq!(
            run("$.timestamp().string()", r#""2023-08-15 12:34:56""#),
            ["\"2023-08-15T12:34:56\""]
        );
        assert_eq!(run("$.len.double() * 2", r#"{"len": "1.9"}"#), ["3.8"]);
        assert_eq!(run("$.h.ceiling()", r#"{"h": 1.3}"#), ["2"]);
        assert_eq!(run("$.h.floor()", r#"{"h": 1.7}"#), ["1"]);
        assert_eq!(run("$.z.abs()", r#"{"z": -0.3}"#), ["0.3"]);
        assert_eq!(
            run("$.len.bigint()", r#"{"len": "9876543219"}"#),
            ["9876543219"]
        );
        assert_eq!(run("$.decimal(6, 2)", "1234.5678"), ["1234.57"]);
        assert_eq!(run("$.len.integer()", r#"{"len": "12345"}"#), ["12345"]);
        assert_eq!(run("$.len.number()", r#"{"len": "123.45"}"#), ["123.45"]);
        assert_eq!(
            run(
                "$[*] ? (@.datetime() < \"2015-08-2\".datetime())",
                r#"["2015-8-1", "2015-08-12"]"#
            ),
            ["\"2015-8-1\""]
        );
        assert_eq!(
            run("$[*].datetime(\"HH24:MI\")", r#"["12:30", "18:40"]"#),
            ["12:30:00", "18:40:00"]
        );
        assert_eq!(run("$.date()", r#""2023-08-15""#), ["2023-08-15"]);
        assert_eq!(run("$.time()", r#""12:34:56""#), ["12:34:56"]);
        assert_eq!(run("$.time(2)", r#""12:34:56.789""#), ["12:34:56.79"]);
        assert_eq!(
            run("$.time_tz()", r#""12:34:56+05:30""#),
            ["12:34:56+05:30"]
        );
        assert_eq!(
            run("$.timestamp_tz()", r#""2023-08-15 12:34:56+05:30""#),
            ["2023-08-15T12:34:56+05:30"]
        );
        assert_eq!(
            run("$.keyvalue()", r#"{"x": "20", "y": 32}"#),
            [
                r#"{"id":0,"key":"x","value":"20"}"#,
                r#"{"id":0,"key":"y","value":32}"#
            ]
        );
        assert_eq!(run("$[*] ? (@ == 1)", r#"[1, "a", 1, 3]"#), ["1", "1"]);
        assert_eq!(
            run("$[*] ? (@ <> \"b\")", r#"["a", "b", "c"]"#),
            ["\"a\"", "\"c\""]
        );
        assert_eq!(
            run(
                "$[*] ? (@.job == null) .name",
                r#"[{"name": "Mary", "job": null}, {"name": "Michael", "job": "driver"}]"#
            ),
            ["\"Mary\""]
        );
        assert_eq!(run("$[*] ? (@ > 1 && @ < 5)", "[1, 3, 7]"), ["3"]);
        assert_eq!(run("$[*] ? (@ < 1 || @ > 5)", "[1, 3, 7]"), ["7"]);
        assert_eq!(run("$[*] ? (!(@ < 5))", "[1, 3, 7]"), ["7"]);
        assert_eq!(
            run("$[*] ? ((@ > 0) is unknown)", r#"[-1, 2, 7, "foo"]"#),
            ["\"foo\""]
        );
        assert_eq!(
            run(
                "$[*] ? (@ like_regex \"^ab.*c\")",
                r#"["abc", "abd", "aBdC", "abdacb", "babc"]"#
            ),
            ["\"abc\"", "\"abdacb\""]
        );
        assert_eq!(
            run(
                "$[*] ? (@ like_regex \"^ab.*c\" flag \"i\")",
                r#"["abc", "abd", "aBdC", "abdacb", "babc"]"#
            ),
            ["\"abc\"", "\"aBdC\"", "\"abdacb\""]
        );
        assert_eq!(
            run(
                "$[*] ? (@ starts with \"John\")",
                r#"["John Smith", "Mary Stone", "Bob Johnson"]"#
            ),
            ["\"John Smith\""]
        );
        assert_eq!(
            run(
                "strict $.* ? (exists (@ ? (@[*] > 2)))",
                r#"{"x": [1, 2], "y": [2, 4]}"#
            ),
            ["[2,4]"]
        );
        assert!(run("strict $ ? (exists (@.name)) .name", r#"{"value": 41}"#).is_empty());
        assert_eq!(
            run_vars(
                "strict $.key1[*] ? (@ > $x)",
                r#"{"key1": [1,2,3]}"#,
                &[("x", "2")]
            )
            .unwrap(),
            ["3"]
        );
        assert!(run("lax $.a[5]", r#"{"a": [1,2,3]}"#).is_empty());
        assert_eq!(fails("strict $.a[5]", r#"{"a": [1,2,3]}"#), "CQ-DOC-0002");
        assert_eq!(
            run_vars("lax $[*][$off]", "[1,[2,3],null]", &[("off", "1")]).unwrap(),
            ["3"]
        );
    }

    #[test]
    fn subscripts_and_modes() {
        assert_eq!(run("$[last]", "[1,2,3]"), ["3"]);
        assert_eq!(run("$[0 to last]", "[1,2,3]"), ["1", "2", "3"]);
        assert_eq!(run("$[1, 0]", "[1,2,3]"), ["2", "1"]);
        assert_eq!(run("$[last - 1]", "[1,2,3]"), ["2"]);
        assert_eq!(run("$[1.9]", "[1,2,3]"), ["2"]);
        assert_eq!(run("lax $[-1 to 10]", "[1,2]"), ["1", "2"]);
        assert_eq!(fails("strict $[2 to 1]", "[1,2,3]"), "CQ-DOC-0002");
        assert_eq!(run("lax $[0]", "5"), ["5"]);
        assert_eq!(fails("strict $[0]", "5"), "CQ-DOC-0002");
        assert_eq!(run("lax $[*]", "5"), ["5"]);
        assert_eq!(fails("strict $.a", "[1]"), "CQ-DOC-0001");
        assert_eq!(fails("strict $.b", r#"{"a": 1}"#), "CQ-DOC-0001");
        assert!(run("lax $.b", r#"{"a": 1}"#).is_empty());
        assert_eq!(run("$.*", r#"{"b": 2, "a": 1}"#), ["1", "2"]);
        assert_eq!(fails("$[\"a\"]", "[1]"), "CQ-DOC-0002");
        assert_eq!(run("$.size()", "5"), ["1"]);
        assert_eq!(fails("strict $.size()", "5"), "CQ-DOC-0002");
    }

    #[test]
    fn arithmetic_and_errors() {
        assert_eq!(run("1 / 3", "null"), ["0.33333333333333333333"]);
        assert_eq!(run("0.1 + 0.2", "null"), ["0.3"]);
        assert_eq!(
            run("(100000000000000000000000000000 * 3).string()", "null"),
            ["\"300000000000000000000000000000\""]
        );
        assert_eq!(fails("$ + 1", "\"a\""), "CQ-JSON-0004");
        assert_eq!(fails("$[*] + 1", "[1, 2]"), "CQ-JSON-0004");
        assert_eq!(fails("1 / 0", "null"), "CQ-RUN-0001");
        assert_eq!(fails("-$", "\"x\""), "CQ-JSON-0004");
        assert_eq!(fails("$.abs()", "\"x\""), "CQ-JSON-0004");
        assert_eq!(fails("$.keyvalue()", "1"), "CQ-JSON-0004");
        assert_eq!(fails("$.integer()", "\"12.5\""), "CQ-JSON-0004");
        assert_eq!(fails("$.integer()", "3000000000"), "CQ-JSON-0004");
        assert_eq!(fails("$.double()", "\"NaN\""), "CQ-JSON-0004");
        assert_eq!(fails("$.decimal(3, 1)", "123.4"), "CQ-JSON-0004");
        assert_eq!(fails("$x", "1"), "CQ-JSON-0003");
        assert_eq!(fails("$.datetime()", "\"nope\""), "CQ-RUN-0004");
        assert_eq!(fails("$.date()", "\"12:00:00\""), "CQ-RUN-0004");
        // An error inside a filter makes the predicate unknown.
        assert_eq!(run("$[*] ? (@ + 1 > 1)", r#"[1, "a"]"#), ["1"]);
        assert_eq!(run("$.integer()", "12.5"), ["13"]);
        assert_eq!(run("$.integer()", "\"0x1F\""), ["31"]);
        assert_eq!(run("$.number()", "\"1_000.5\""), ["1000.5"]);
        assert_eq!(
            run("$[*].number().string()", r#"[" 1e3 ", ".5", "-2."]"#),
            ["\"1000\"", "\"0.5\"", "\"-2\""]
        );
        assert_eq!(fails("$.number()", "\"1e\""), "CQ-JSON-0004");
        assert_eq!(run("$.boolean()", "\" Off \""), ["false"]);
    }

    #[test]
    fn keyvalue_ids_and_datetimes() {
        // Decision 48: base × 10^10 + preorder position; generated objects get ids after the variables.
        assert_eq!(
            run("$.a.keyvalue()", r#"{"a": {"x": 1}, "b": 2}"#),
            [r#"{"id":1,"key":"x","value":1}"#]
        );
        assert_eq!(
            run("$.keyvalue().keyvalue().key", r#"{"x": 1}"#),
            ["\"id\"", "\"key\"", "\"value\""]
        );
        assert_eq!(
            run(
                "$.keyvalue().keyvalue() ? (@.key == \"id\").id",
                r#"{"x": 1}"#
            ),
            ["10000000000"]
        );
        assert_eq!(
            run("$.datetime().type()", r#""2023-08-15 12:34:56+02:00""#),
            ["\"timestamp with time zone\""]
        );
        assert_eq!(
            run(
                "$ ? (@.datetime() == \"2023-08-15\".datetime())",
                r#""2023-08-15 00:00:00""#
            )
            .len(),
            1
        );
        assert!(
            run(
                "$ ? (@.datetime() == \"12:00:00\".datetime())",
                r#""2023-08-15""#
            )
            .is_empty()
        );
        assert_eq!(
            run("$.timestamp_tz()", r#""2023-08-15""#),
            ["2023-08-15T00:00:00+00:00"]
        );
        assert_eq!(run("$.time_tz()", r#""12:34:56""#), ["12:34:56+00:00"]);
    }
}
