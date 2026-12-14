//! Aggregate functions (DB 41 decision 25): every aggregate in `functions-1.txt`, including the ordered-set ones,
//! plus `JSON_OBJECTAGG` and `JSON_ARRAYAGG`, with `DISTINCT`, `FILTER` and `ORDER BY`.
//!
//! Each group keeps one [`State`] per aggregate. A worker updates its own states; [`AggDef::merge`] combines the
//! workers' states of one group (the parallel hash aggregation's merge step), and [`encode_state`] and
//! [`decode_state`] write a state to a spill file and back. Aggregates whose result depends on every input (the
//! ordered-set ones, `ARRAY_AGG`, the string and JSON aggregates) and any aggregate with `DISTINCT` or `ORDER BY`
//! collect their inputs and compute at the end; the others keep a running value.
//!
//! The variance family runs Welford's algorithm in `FLOAT64` (results are `FLOAT64`, as the catalogue says), merging
//! two partial states with Chan, Golub and LeVeque's pairwise formula; PostgreSQL computes them in `numeric`, so
//! the last bits can differ.

use std::cmp::Ordering;
use std::sync::Arc;

use crossdb_ir::ColId;

use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Collation;

use crate::error::{At, ExecError, Result};
use crate::eval::expr::compare;
use crate::eval::num::{self, Op};
use crate::eval::time::TimeZone;
use crate::eval::{cast, doc};
use crate::keys;

/// One aggregate call, as compiled for a group.
#[derive(Clone, Debug)]
pub struct AggDef {
    /// The function's name, lower case.
    pub func: String,
    /// The result type.
    pub ty: Type,
    /// The value arguments' types.
    pub arg_tys: Vec<Type>,
    /// Words the call carries (`null_on_null`, `absent_on_null`, `unique`).
    pub words: Vec<String>,
    pub distinct: bool,
    /// Whether the call orders its inputs (`ORDER BY` or `WITHIN GROUP`).
    pub ordered: bool,
    /// The collation of the first argument (MIN, MAX and DISTINCT on text).
    pub coll: Option<Arc<Collation>>,
    /// The column the call defines, which its run-time errors are about (decision 25dc).
    pub col: Option<ColId>,
}

/// One input row of a collecting state: the value arguments, then the sort key of the call's `ORDER BY`.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub args: Vec<Option<Value>>,
    pub key: Vec<u8>,
}

/// One group's state of one aggregate.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Count(i64),
    /// SUM: the running sum in the result type.
    Sum(Option<Value>),
    /// AVG: the running sum in the sum type, and the count.
    Avg(Option<Value>, i64),
    /// MIN, MAX and ANY_VALUE: the value so far.
    Pick(Option<Value>),
    /// BOOL_AND, EVERY and BOOL_OR.
    Bool(Option<bool>),
    /// The variance family: count, mean and the sum of squared differences (Welford).
    Var(f64, f64, f64),
    /// Every input row.
    Collect(Vec<Item>),
}

fn bad_state() -> ExecError {
    ExecError::internal("an aggregate's state doesn't match the aggregate")
}

impl AggDef {
    fn collects(&self) -> bool {
        self.distinct
            || self.ordered
            || matches!(
                self.func.as_str(),
                "array_agg"
                    | "string_agg"
                    | "listagg"
                    | "mode"
                    | "percentile_cont"
                    | "percentile_disc"
                    | "json_objectagg"
                    | "json_arrayagg"
                    | "object_agg"
            )
    }

    fn word(&self, w: &str) -> bool {
        self.words.iter().any(|x| x == w)
    }

    /// The type a running AVG sums in (user decision 25: DECIMAL(p,s) sums to DECIMAL(38,s), integers exactly,
    /// floats in FLOAT64).
    fn avg_sum_type(&self) -> Type {
        match self.arg_tys.first() {
            Some(Type::Decimal { scale, .. }) => Type::Decimal {
                precision: 38,
                scale: *scale,
            },
            Some(t) if num::integer(t).is_some_and(|(_, bits)| bits > 64) => Type::Int256,
            Some(t) if num::integer(t).is_some() => Type::Int128,
            _ => Type::Float64,
        }
    }

    /// Whether merging states gives exactly the state the rows added one by one give, in any grouping of the rows
    /// (a window frame's segment tree, DB 42 decision 2): `COUNT`, `MIN`, `MAX`, `ANY_VALUE`, the boolean
    /// aggregates, and `SUM` and `AVG` over integers and decimals. Floating-point sums and the variance family
    /// round differently when grouped differently, and collecting aggregates hold every row, so they don't.
    pub fn merges_exactly(&self) -> bool {
        if self.collects() {
            return false;
        }
        match self.func.as_str() {
            "count" | "min" | "max" | "any_value" | "bool_and" | "every" | "bool_or" => true,
            "sum" => num::integer(&self.ty).is_some() || matches!(self.ty, Type::Decimal { .. }),
            "avg" => !matches!(self.avg_sum_type(), Type::Float64),
            _ => false,
        }
    }

    /// A new, empty state.
    pub fn init(&self) -> Result<State> {
        if self.collects() {
            return Ok(State::Collect(Vec::new()));
        }
        Ok(match self.func.as_str() {
            "count" => State::Count(0),
            "sum" => State::Sum(None),
            "avg" => State::Avg(None, 0),
            "min" | "max" | "any_value" => State::Pick(None),
            "bool_and" | "every" | "bool_or" => State::Bool(None),
            "var_pop" | "var_samp" | "stddev_pop" | "stddev_samp" => State::Var(0.0, 0.0, 0.0),
            f => {
                return Err(ExecError::not_supported(format!(
                    "the aggregate function {f} is not supported"
                )));
            }
        })
    }

    /// Adds one input row: the value arguments and, for an ordered call, the sort key.
    pub fn update(&self, st: &mut State, args: Vec<Option<Value>>, key: Vec<u8>) -> Result<()> {
        self.update_state(st, args, key).map_err(|e| self.locate(e))
    }

    /// An error about this call.
    fn locate(&self, e: ExecError) -> ExecError {
        match self.col {
            Some(c) => e.at(At::Agg(c)),
            None => e,
        }
    }

    fn update_state(&self, st: &mut State, args: Vec<Option<Value>>, key: Vec<u8>) -> Result<()> {
        if let State::Collect(items) = st {
            items.push(Item { args, key });
            return Ok(());
        }
        self.fold(st, &args)
    }

    /// A running state's update.
    fn fold(&self, st: &mut State, args: &[Option<Value>]) -> Result<()> {
        let v = args.first().cloned().flatten();
        match st {
            State::Count(n) => {
                if args.is_empty() || v.is_some() {
                    *n += 1;
                }
            }
            State::Sum(acc) => {
                if let Some(v) = v {
                    let v = num::convert(&v, &self.ty)?;
                    *acc = Some(match acc.take() {
                        None => v,
                        Some(a) => num::arith(Op::Add, &a, &v, &self.ty)?,
                    });
                }
            }
            State::Avg(acc, n) => {
                if let Some(v) = v {
                    let t = self.avg_sum_type();
                    let v = num::convert(&v, &t)?;
                    *acc = Some(match acc.take() {
                        None => v,
                        Some(a) => num::arith(Op::Add, &a, &v, &t)?,
                    });
                    *n += 1;
                }
            }
            State::Pick(cur) => {
                if let Some(v) = v {
                    let replace = match (self.func.as_str(), &*cur) {
                        (_, None) => true,
                        ("min", Some(c)) => self.order(&v, c) == Ordering::Less,
                        ("max", Some(c)) => self.order(&v, c) == Ordering::Greater,
                        _ => false,
                    };
                    if replace {
                        *cur = Some(v);
                    }
                }
            }
            State::Bool(b) => {
                if let Some(v) = v {
                    let x = matches!(v, Value::Boolean(true));
                    *b = Some(match (*b, self.func.as_str()) {
                        (None, _) => x,
                        (Some(a), "bool_or") => a || x,
                        (Some(a), _) => a && x,
                    });
                }
            }
            State::Var(n, mean, m2) => {
                if let Some(v) = v {
                    let x = num::to_f64(&v)
                        .ok_or_else(|| ExecError::internal("a variance input isn't a number"))?;
                    *n += 1.0;
                    let d = x - *mean;
                    *mean += d / *n;
                    *m2 += d * (x - *mean);
                }
            }
            State::Collect(_) => unreachable!("collecting states take rows in update"),
        }
        Ok(())
    }

    fn order(&self, a: &Value, b: &Value) -> Ordering {
        compare(a, b, self.coll.as_deref(), &TimeZone::default()).unwrap_or(Ordering::Equal)
    }

    /// Combines another worker's state of the same group into `st`.
    pub fn merge(&self, st: &mut State, other: State) -> Result<()> {
        match (st, other) {
            (State::Collect(a), State::Collect(b)) => a.extend(b),
            (State::Count(a), State::Count(b)) => *a += b,
            (State::Sum(a), State::Sum(b)) => {
                if let Some(b) = b {
                    *a = Some(match a.take() {
                        None => b,
                        Some(x) => num::arith(Op::Add, &x, &b, &self.ty)?,
                    });
                }
            }
            (State::Avg(a, n), State::Avg(b, m)) => {
                if let Some(b) = b {
                    let t = self.avg_sum_type();
                    *a = Some(match a.take() {
                        None => b,
                        Some(x) => num::arith(Op::Add, &x, &b, &t)?,
                    });
                }
                *n += m;
            }
            (st @ State::Pick(_), State::Pick(b)) => self.fold(st, &[b])?,
            (st @ State::Bool(_), State::Bool(b)) => self.fold(st, &[b.map(Value::Boolean)])?,
            (State::Var(n, mean, m2), State::Var(n2, mean2, m22)) => {
                if n2 > 0.0 {
                    let total = *n + n2;
                    let d = mean2 - *mean;
                    *m2 += m22 + d * d * *n * n2 / total;
                    *mean += d * n2 / total;
                    *n = total;
                }
            }
            _ => return Err(bad_state()),
        }
        Ok(())
    }

    /// The bytes a state holds, roughly (memory grants).
    pub fn state_bytes(st: &State) -> usize {
        match st {
            State::Collect(items) => items
                .iter()
                .map(|i| 48 + i.key.len() + i.args.iter().map(value_bytes).sum::<usize>())
                .sum::<usize>(),
            State::Sum(v) | State::Avg(v, _) | State::Pick(v) => {
                32 + v.as_ref().map_or(0, |v| value_bytes(&Some(v.clone())))
            }
            _ => 32,
        }
    }

    /// The aggregate's result for a group.
    pub fn finish(&self, st: State) -> Result<Option<Value>> {
        self.finish_state(st).map_err(|e| self.locate(e))
    }

    fn finish_state(&self, st: State) -> Result<Option<Value>> {
        let items = match st {
            State::Collect(items) => items,
            State::Count(n) => return Ok(Some(Value::Int64(n))),
            State::Sum(v) => return Ok(v),
            State::Avg(None, _) => return Ok(None),
            State::Avg(Some(sum), n) => {
                return Ok(Some(if self.ty == Type::Float64 {
                    let s = num::to_f64(&sum)
                        .ok_or_else(|| ExecError::internal("an AVG sum isn't a number"))?;
                    Value::Float64(s / n as f64)
                } else {
                    let s = num::convert(&sum, &self.ty)?;
                    let d = num::convert(&Value::Int64(n), &self.ty)?;
                    num::arith(Op::Div, &s, &d, &self.ty)?
                }));
            }
            State::Pick(v) => return Ok(v),
            State::Bool(b) => return Ok(b.map(Value::Boolean)),
            State::Var(n, _, m2) => {
                let (samp, sqrt) = match self.func.as_str() {
                    "var_pop" => (false, false),
                    "var_samp" => (true, false),
                    "stddev_pop" => (false, true),
                    _ => (true, true),
                };
                let d = if samp { n - 1.0 } else { n };
                if n == 0.0 || d <= 0.0 {
                    return Ok(None);
                }
                let v = (m2 / d).max(0.0);
                return Ok(Some(Value::Float64(if sqrt { v.sqrt() } else { v })));
            }
        };
        let mut items = items;
        if self.ordered {
            // A stable sort: rows with equal keys keep their arrival order.
            items.sort_by(|a, b| a.key.cmp(&b.key));
        }
        if self.distinct {
            let colls = vec![self.coll.clone()];
            let mut seen = std::collections::HashSet::new();
            let mut kept = Vec::with_capacity(items.len());
            for it in items {
                let k = keys::eq_key(&it.args[..it.args.len().min(1)], &colls, true)?
                    .unwrap_or_default();
                if seen.insert(k) {
                    kept.push(it);
                }
            }
            items = kept;
        }
        let first = |it: &Item| it.args.first().cloned().flatten();
        match self.func.as_str() {
            "array_agg" => {
                if items.is_empty() {
                    return Ok(None);
                }
                Ok(Some(Value::Array(items.iter().map(first).collect())))
            }
            "string_agg" | "listagg" => {
                let mut out: Option<String> = None;
                for it in &items {
                    let Some(v) = first(it) else { continue };
                    let s = cast::text_of(&v);
                    match &mut out {
                        None => out = Some(s),
                        Some(o) => {
                            if let Some(sep) = it.args.get(1).cloned().flatten() {
                                o.push_str(&cast::text_of(&sep));
                            }
                            o.push_str(&s);
                        }
                    }
                }
                Ok(out.map(Value::Text))
            }
            "json_arrayagg" => {
                if items.is_empty() {
                    return Ok(None);
                }
                let vals: Vec<Option<Value>> = items.iter().map(first).collect();
                doc::json_array(&vals, !self.word("null_on_null"), &self.ty).map(Some)
            }
            "json_objectagg" => {
                if items.is_empty() {
                    return Ok(None);
                }
                let pairs: Vec<(Option<Value>, Option<Value>)> = items
                    .iter()
                    .map(|it| (first(it), it.args.get(1).cloned().flatten()))
                    .collect();
                doc::json_object(
                    &pairs,
                    self.word("absent_on_null"),
                    self.word("unique"),
                    &self.ty,
                )
                .map(Some)
            }
            // object_agg(key, value): one DOCUMENT object; a repeated key is CQ-JSON-0001 (decisions 25ar, 25at).
            "object_agg" => {
                if items.is_empty() {
                    return Ok(None);
                }
                let pairs: Vec<(Option<Value>, Option<Value>)> = items
                    .iter()
                    .map(|it| (first(it), it.args.get(1).cloned().flatten()))
                    .collect();
                doc::json_object(&pairs, false, true, &Type::Document).map(Some)
            }
            "mode" | "percentile_cont" | "percentile_disc" => self.ordered_set(&items),
            _ => {
                // A running aggregate with DISTINCT or ORDER BY: fold the rows in order.
                let plain = AggDef {
                    distinct: false,
                    ordered: false,
                    ..self.clone()
                };
                let mut st = plain.init()?;
                for it in &items {
                    plain.fold(&mut st, &it.args)?;
                }
                plain.finish(st)
            }
        }
    }

    /// MODE, PERCENTILE_CONT and PERCENTILE_DISC over rows sorted by their `WITHIN GROUP` value, which is the
    /// item's last argument (PostgreSQL's definitions: NULL values are ignored; the fraction comes from the first
    /// row and must be between 0 and 1).
    fn ordered_set(&self, items: &[Item]) -> Result<Option<Value>> {
        let vals: Vec<Value> = items
            .iter()
            .filter_map(|it| it.args.last().cloned().flatten())
            .collect();
        if vals.is_empty() {
            return Ok(None);
        }
        if self.func == "mode" {
            let mut best: Option<(usize, &Value)> = None;
            let mut i = 0;
            while i < vals.len() {
                let mut j = i + 1;
                while j < vals.len() && self.order(&vals[j], &vals[i]) == Ordering::Equal {
                    j += 1;
                }
                if best.is_none_or(|(n, _)| j - i > n) {
                    best = Some((j - i, &vals[i]));
                }
                i = j;
            }
            return Ok(best.map(|(_, v)| v.clone()));
        }
        let Some(f) = items[0].args.first().cloned().flatten() else {
            return Ok(None);
        };
        let f =
            num::to_f64(&f).ok_or_else(|| ExecError::internal("a percentile isn't a number"))?;
        if !(0.0..=1.0).contains(&f) {
            return Err(ExecError::invalid_argument(format!(
                "percentile value {f} is not between 0 and 1"
            )));
        }
        let n = vals.len();
        if self.func == "percentile_disc" {
            let idx = ((f * n as f64).ceil() as usize).max(1) - 1;
            return Ok(Some(vals[idx.min(n - 1)].clone()));
        }
        let pos = f * (n - 1) as f64;
        let lo = pos.floor() as usize;
        let hi = pos.ceil() as usize;
        let x = |i: usize| {
            num::to_f64(&vals[i])
                .ok_or_else(|| ExecError::internal("a PERCENTILE_CONT value isn't a number"))
        };
        let (a, b) = (x(lo)?, x(hi)?);
        Ok(Some(Value::Float64(a + (b - a) * (pos - lo as f64))))
    }
}

pub(crate) fn value_bytes(v: &Option<Value>) -> usize {
    match v {
        None => 1,
        Some(Value::Text(s)) => 24 + s.len(),
        Some(Value::Binary(b)) => 24 + b.len(),
        Some(Value::Document(d)) => 64 + d.to_text().len(),
        Some(Value::Json(t)) => 24 + t.len(),
        Some(Value::Array(xs)) | Some(Value::Multiset(xs)) | Some(Value::Row(xs)) => {
            24 + xs.iter().map(value_bytes).sum::<usize>()
        }
        Some(_) => 32,
    }
}

/// Appends a value self-describingly: 0 for NULL; 1 and the `row-key/1` bytes of an `ANY` value (its type and its
/// value); 2 and the canonical text of a `DOCUMENT`; 3 and the text of a `JSON` value (the types without
/// `row-key/1` bytes).
fn put_value(v: &Option<Value>, out: &mut Vec<u8>) -> Result<()> {
    let put_bytes = |tag: u8, b: &[u8], out: &mut Vec<u8>| {
        out.push(tag);
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b);
    };
    match v {
        None => out.push(0),
        Some(Value::Document(d)) => put_bytes(2, d.to_text().as_bytes(), out),
        Some(Value::Json(t)) => put_bytes(3, t.as_bytes(), out),
        Some(v) => {
            let any = match v {
                Value::Any(a) => Value::Any(a.clone()),
                _ => {
                    let ty = cast::type_of(v).ok_or_else(|| {
                        ExecError::internal(format!("a {} value has no type to spill", v.kind()))
                    })?;
                    Value::Any(
                        crossdb_types::value::AnyValue::new(ty, v.clone())
                            .map_err(|e| ExecError::internal(e.to_string()))?,
                    )
                }
            };
            let bytes = crate::vector::encode_value(&Type::Any, &any)?;
            put_bytes(1, &bytes, out);
        }
    }
    Ok(())
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let s = self.b.get(self.at..self.at + n).ok_or_else(|| {
            ExecError::spill_io("the spill file is damaged: an aggregate state ends early")
        })?;
        self.at += n;
        Ok(s)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn value(&mut self) -> Result<Option<Value>> {
        let tag = self.take(1)?[0];
        if tag == 0 {
            return Ok(None);
        }
        let n = self.u32()? as usize;
        let b = self.take(n)?;
        let bad = |e: String| ExecError::spill_io(format!("the spill file is damaged: {e}"));
        Ok(Some(match tag {
            1 => match crate::vector::decode_value(&Type::Any, b)? {
                Value::Any(a) => *a.value,
                v => v,
            },
            2 => Value::Document(
                crossdb_types::document::Document::parse(
                    std::str::from_utf8(b).map_err(|e| bad(e.to_string()))?,
                )
                .map_err(|e| bad(e.to_string()))?,
            ),
            3 => Value::Json(String::from_utf8(b.to_vec()).map_err(|e| bad(e.to_string()))?),
            t => return Err(bad(format!("unknown value tag {t}"))),
        }))
    }
}

/// A state as bytes (spilled with its group's key when a hash aggregation's partition spills).
pub fn encode_state(st: &State) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    match st {
        State::Count(n) => {
            out.push(1);
            out.extend_from_slice(&n.to_le_bytes());
        }
        State::Sum(v) => {
            out.push(2);
            put_value(v, &mut out)?;
        }
        State::Avg(v, n) => {
            out.push(3);
            put_value(v, &mut out)?;
            out.extend_from_slice(&n.to_le_bytes());
        }
        State::Pick(v) => {
            out.push(4);
            put_value(v, &mut out)?;
        }
        State::Bool(b) => out.extend_from_slice(&[5, b.map_or(2, u8::from)]),
        State::Var(n, m, s) => {
            out.push(6);
            for x in [n, m, s] {
                out.extend_from_slice(&x.to_bits().to_le_bytes());
            }
        }
        State::Collect(items) => {
            out.push(7);
            out.extend_from_slice(&(items.len() as u32).to_le_bytes());
            for it in items {
                out.extend_from_slice(&(it.args.len() as u32).to_le_bytes());
                for a in &it.args {
                    put_value(a, &mut out)?;
                }
                out.extend_from_slice(&(it.key.len() as u32).to_le_bytes());
                out.extend_from_slice(&it.key);
            }
        }
    }
    Ok(out)
}

/// Reads a state [`encode_state`] wrote.
pub fn decode_state(b: &[u8]) -> Result<State> {
    let mut r = Reader { b, at: 0 };
    let st = match r.take(1)?[0] {
        1 => State::Count(r.u64()? as i64),
        2 => State::Sum(r.value()?),
        3 => {
            let v = r.value()?;
            State::Avg(v, r.u64()? as i64)
        }
        4 => State::Pick(r.value()?),
        5 => State::Bool(match r.take(1)?[0] {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }),
        6 => State::Var(
            f64::from_bits(r.u64()?),
            f64::from_bits(r.u64()?),
            f64::from_bits(r.u64()?),
        ),
        7 => {
            let n = r.u32()? as usize;
            let mut items = Vec::with_capacity(n.min(1 << 16));
            for _ in 0..n {
                let k = r.u32()? as usize;
                let mut args = Vec::with_capacity(k.min(64));
                for _ in 0..k {
                    args.push(r.value()?);
                }
                let kl = r.u32()? as usize;
                let key = r.take(kl)?.to_vec();
                items.push(Item { args, key });
            }
            State::Collect(items)
        }
        t => {
            return Err(ExecError::spill_io(format!(
                "the spill file is damaged: unknown aggregate state tag {t}"
            )));
        }
    };
    if r.at != b.len() {
        return Err(ExecError::spill_io(
            "the spill file is damaged: an aggregate state has bytes past its end",
        ));
    }
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_types::num::Decimal;

    fn def(func: &str, ty: Type, arg: Type) -> AggDef {
        AggDef {
            func: func.into(),
            ty,
            arg_tys: vec![arg],
            words: Vec::new(),
            distinct: false,
            ordered: false,
            coll: None,
            col: None,
        }
    }

    fn run(d: &AggDef, rows: &[Vec<Option<Value>>]) -> Option<Value> {
        // Split across two "workers" and merge, as the parallel aggregation does, with a spill round trip.
        let mut a = d.init().unwrap();
        let mut b = d.init().unwrap();
        for (i, r) in rows.iter().enumerate() {
            let col = keys::SortCol {
                ty: d.arg_tys.last().cloned().unwrap_or(Type::Int64),
                desc: false,
                nulls_first: false,
                coll: None,
            };
            let key = keys::sort_key(&[r.last().cloned().flatten()], &[col]).unwrap();
            let st = if i % 2 == 0 { &mut a } else { &mut b };
            d.update(st, r.clone(), key).unwrap();
        }
        let b = decode_state(&encode_state(&b).unwrap()).unwrap();
        d.merge(&mut a, b).unwrap();
        d.finish(a).unwrap()
    }

    fn ints(xs: &[Option<i32>]) -> Vec<Vec<Option<Value>>> {
        xs.iter().map(|x| vec![x.map(Value::Int32)]).collect()
    }

    #[test]
    fn running_aggregates() {
        let rows = ints(&[Some(1), None, Some(4), Some(2)]);
        assert_eq!(
            run(&def("count", Type::Int64, Type::Int32), &rows),
            Some(Value::Int64(3))
        );
        assert_eq!(
            run(&def("sum", Type::Int128, Type::Int32), &rows),
            Some(Value::Int128(7))
        );
        assert_eq!(
            run(&def("min", Type::Int32, Type::Int32), &rows),
            Some(Value::Int32(1))
        );
        assert_eq!(
            run(&def("max", Type::Int32, Type::Int32), &rows),
            Some(Value::Int32(4))
        );
        let avg = run(&def("avg", Type::Float64, Type::Int32), &rows);
        assert_eq!(avg, Some(Value::Float64(7.0 / 3.0)));
        let var = run(&def("var_samp", Type::Float64, Type::Int32), &rows);
        assert_eq!(var, Some(Value::Float64(7.0 / 3.0)));
        assert_eq!(
            run(&def("sum", Type::Int128, Type::Int32), &ints(&[None])),
            None
        );
        let dec = Type::Decimal {
            precision: 38,
            scale: 6,
        };
        let d = |s: &str| vec![Some(Value::Decimal(Decimal::parse(s).unwrap()))];
        let avg = run(
            &def(
                "avg",
                dec.clone(),
                Type::Decimal {
                    precision: 5,
                    scale: 2,
                },
            ),
            &[d("1.00"), d("2.00"), d("2.00")],
        );
        assert_eq!(avg.map(|v| v.to_text()), Some("1.666667".to_owned()));
    }

    #[test]
    fn collecting_aggregates() {
        let rows = ints(&[Some(3), Some(1), None, Some(3), Some(2)]);
        let mut a = def("array_agg", Type::Array(Box::new(Type::Int32)), Type::Int32);
        a.ordered = true;
        assert_eq!(
            run(&a, &rows),
            Some(Value::Array(vec![
                Some(Value::Int32(1)),
                Some(Value::Int32(2)),
                Some(Value::Int32(3)),
                Some(Value::Int32(3)),
                None
            ]))
        );
        let mut c = def("count", Type::Int64, Type::Int32);
        c.distinct = true;
        assert_eq!(run(&c, &rows), Some(Value::Int64(3)));
        let mut m = def("mode", Type::Int32, Type::Int32);
        m.ordered = true;
        assert_eq!(run(&m, &rows), Some(Value::Int32(3)));
        let pct = |f: &str, func: &str, ty: Type| {
            let mut d = def(func, ty, Type::Int32);
            d.arg_tys = vec![Type::Float64, Type::Int32];
            d.ordered = true;
            let rows: Vec<_> = [10, 20, 30, 40]
                .iter()
                .map(|x| {
                    vec![
                        Some(Value::Float64(f.parse().unwrap())),
                        Some(Value::Int32(*x)),
                    ]
                })
                .collect();
            run(&d, &rows)
        };
        assert_eq!(
            pct("0.5", "percentile_cont", Type::Float64),
            Some(Value::Float64(25.0))
        );
        assert_eq!(
            pct("0.5", "percentile_disc", Type::Int32),
            Some(Value::Int32(20))
        );
        let mut s = def("string_agg", Type::Text, Type::Text);
        s.arg_tys = vec![Type::Text, Type::Text];
        let t = |x: &str| vec![Some(Value::Text(x.into())), Some(Value::Text(", ".into()))];
        let out = run(&s, &[t("a"), t("b"), vec![None, None], t("c")]);
        assert_eq!(out, Some(Value::Text("a, b, c".into())));
    }
}
