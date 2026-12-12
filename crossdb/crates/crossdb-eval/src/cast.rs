//! `CAST` (wiki CrossDB-CrossQL-Reference, "Types and conversions"): what `crossdb-bind`'s `castable` allows.

use crate::error::{EvalError, Unsupported};
use crate::num::{self, Int};
use crossdb_types::ValueError;
use crossdb_types::num::U256;
use crossdb_types::ty::Type;
use crossdb_types::value::{AnyValue, Value};

pub(crate) fn is_datetime(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Date
            | Type::Time
            | Type::TimeTz
            | Type::Timestamp
            | Type::TimestampTz
            | Type::IntervalYm
            | Type::IntervalDs
    )
}

/// Whether a cast from `from` to `to` is rule 19 code (decision 107): dates and times (their text forms and
/// conversions), and JSON parsing.
pub(crate) fn is_rule19(from: &Type, to: &Type) -> bool {
    let gated = |t: &Type| is_datetime(t) || matches!(t, Type::Json | Type::Document);
    from != to && (gated(from) || gated(to)) || element_rule19(from, to)
}

fn element_rule19(from: &Type, to: &Type) -> bool {
    match (from, to) {
        (Type::Array(a), Type::Array(b)) | (Type::Multiset(a), Type::Multiset(b)) => {
            is_rule19(a, b)
        }
        (Type::Row(a), Type::Row(b)) => a.iter().zip(b).any(|(x, y)| is_rule19(&x.1, &y.1)),
        _ => false,
    }
}

/// `CAST(v AS to)` for a value of type `from`.
pub(crate) fn cast(v: Value, from: &Type, to: &Type) -> Result<Value, EvalError> {
    if from == to {
        return Ok(v);
    }
    if let Value::Any(a) = v {
        let AnyValue { ty, value } = a;
        return cast(*value, &ty, to);
    }
    if *to == Type::Any {
        return AnyValue::new(from.clone(), v)
            .map(Value::Any)
            .map_err(|e| EvalError::from_value(e, to));
    }
    if num::is_numeric(from) && num::is_numeric(to) {
        return num::convert(&v, to);
    }
    match (&v, to) {
        (Value::Boolean(b), t) if num::int_bits(t).is_some() => {
            return num::int_value(Int::new(false, U256::from(u128::from(*b))), t);
        }
        (_, Type::Boolean) if num::int_bits(from).is_some() => {
            let i = num::as_int(&v).ok_or_else(|| EvalError::invalid("not an integer"))?;
            return Ok(Value::Boolean(!i.mag.is_zero()));
        }
        (Value::Text(s), t) => return from_text(s, t),
        (_, Type::Text) => {
            if is_datetime(from) {
                return Err(EvalError::Unsupported {
                    what: format!("CAST from {from} to TEXT"),
                    why: Unsupported::NotBuilt,
                });
            }
            return Ok(Value::Text(v.to_text()));
        }
        (Value::Json(s), Type::Document) => return from_text(s, to),
        (Value::Document(_), Type::Json) => return Ok(Value::Json(v.to_text())),
        _ => {}
    }
    match (v, from, to) {
        (Value::Array(xs), Type::Array(a), Type::Array(b)) => Ok(Value::Array(cast_all(xs, a, b)?)),
        (Value::Multiset(xs), Type::Multiset(a), Type::Multiset(b)) => {
            Ok(Value::Multiset(cast_all(xs, a, b)?))
        }
        (Value::Row(xs), Type::Row(fa), Type::Row(fb))
            if fa.len() == fb.len() && xs.len() == fa.len() =>
        {
            let mut out = Vec::with_capacity(xs.len());
            for ((x, a), b) in xs.into_iter().zip(fa).zip(fb) {
                out.push(x.map(|x| cast(x, &a.1, &b.1)).transpose()?);
            }
            Ok(Value::Row(out))
        }
        (_, from, to) => Err(EvalError::not_built(format!("CAST from {from} to {to}"))),
    }
}

fn cast_all(xs: Vec<Option<Value>>, a: &Type, b: &Type) -> Result<Vec<Option<Value>>, EvalError> {
    xs.into_iter()
        .map(|x| x.map(|x| cast(x, a, b)).transpose())
        .collect()
}

/// Text read as a value of type `to`: the canonical text and the other spellings `Value::parse` reads. Numbers
/// and booleans may have white space around them, as PostgreSQL's input functions allow.
fn from_text(s: &str, to: &Type) -> Result<Value, EvalError> {
    let text = if num::is_numeric(to) || *to == Type::Boolean {
        s.trim_matches(|c: char| c.is_ascii_whitespace())
    } else {
        s
    };
    Value::parse(to, text).map_err(|e| {
        if is_datetime(to) {
            match e {
                ValueError::Parse { reason, .. } => EvalError::InvalidDatetime {
                    ty: to.to_string(),
                    text: s.to_string(),
                    reason: reason.to_string(),
                },
                other => EvalError::DatetimeOverflow {
                    ty: to.to_string(),
                    reason: other.to_string(),
                },
            }
        } else {
            match e {
                ValueError::Parse { reason, .. } => EvalError::InvalidText {
                    ty: to.to_string(),
                    text: s.to_string(),
                    reason: reason.to_string(),
                },
                other => EvalError::from_value(other, to),
            }
        }
    })
}
