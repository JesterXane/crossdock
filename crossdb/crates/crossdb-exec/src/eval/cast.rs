//! `CAST`: the conversions the binder allows (`crossdb-bind/src/types.rs`, `castable`), at run time.

use crossdb_types::document::Document;
use crossdb_types::ty::Type;
use crossdb_types::value::{AnyValue, Value};

use super::num;
use super::time::{self, TimeZone};
use crate::error::{ExecError, Result};

/// What a cast needs from the statement: the session time zone and the statement's start (UTC ticks).
#[derive(Clone, Copy, Debug, Default)]
pub struct CastEnv {
    pub zone: TimeZone,
    pub now: i64,
}

fn is_datetime(t: &Type) -> bool {
    matches!(
        t,
        Type::Date | Type::Time | Type::TimeTz | Type::Timestamp | Type::TimestampTz
    )
}

/// The value's own type where the value alone says it; `None` for composites whose element types it can't show.
pub fn type_of(v: &Value) -> Option<Type> {
    Some(match v {
        Value::Boolean(_) => Type::Boolean,
        Value::Int8(_) => Type::Int8,
        Value::Int16(_) => Type::Int16,
        Value::Int32(_) => Type::Int32,
        Value::Int64(_) => Type::Int64,
        Value::Int128(_) => Type::Int128,
        Value::Int256(_) => Type::Int256,
        Value::UInt8(_) => Type::UInt8,
        Value::UInt16(_) => Type::UInt16,
        Value::UInt32(_) => Type::UInt32,
        Value::UInt64(_) => Type::UInt64,
        Value::UInt128(_) => Type::UInt128,
        Value::UInt256(_) => Type::UInt256,
        Value::Decimal(d) => Type::Decimal {
            precision: 38,
            scale: d.scale(),
        },
        Value::Float16(_) => Type::Float16,
        Value::Float32(_) => Type::Float32,
        Value::Float64(_) => Type::Float64,
        Value::Float128(_) => Type::Float128,
        Value::Float256(_) => Type::Float256,
        Value::Text(_) => Type::Text,
        Value::Binary(_) => Type::Binary,
        Value::Date(_) => Type::Date,
        Value::Time(_) => Type::Time,
        Value::TimeTz(_) => Type::TimeTz,
        Value::Timestamp(_) => Type::Timestamp,
        Value::TimestampTz(_) => Type::TimestampTz,
        Value::IntervalYm(_) => Type::IntervalYm,
        Value::IntervalDs(_) => Type::IntervalDs,
        Value::Uuid(_) => Type::Uuid,
        Value::Json(_) => Type::Json,
        Value::Document(_) => Type::Document,
        Value::Hierarchy(_) => Type::Hierarchy,
        Value::Node(_) => Type::Node,
        Value::Edge(_) => Type::Edge,
        Value::Path(_) => Type::Path,
        Value::Record(_) => Type::Record,
        Value::Any(_) => Type::Any,
        Value::Array(_) | Value::Multiset(_) | Value::Row(_) => return None,
    })
}

/// `CAST(v AS to)`. `from` is the value's static type (needed for `ANY`, whose values carry their type).
pub fn cast(v: &Value, from: &Type, to: &Type, env: &CastEnv) -> Result<Value> {
    if let Value::Any(a) = v {
        if *to == Type::Any {
            return Ok(v.clone());
        }
        return cast(&a.value, &a.ty, to, env);
    }
    match to {
        Type::Any => {
            let ty = if *from == Type::Any {
                type_of(v)
                    .ok_or_else(|| ExecError::internal("ANY of a composite without its type"))?
            } else {
                from.clone()
            };
            return Ok(Value::Any(AnyValue::new(ty, v.clone())?));
        }
        Type::Text => return Ok(Value::Text(text_of(v))),
        _ => {}
    }
    if num::is_numeric(to) {
        if let Value::Text(s) = v {
            return parse(to, s);
        }
        return num::convert(v, to);
    }
    if *to == Type::Boolean {
        return match v {
            Value::Boolean(_) => Ok(v.clone()),
            Value::Text(s) => parse(to, s),
            _ if num::is_numeric_value(v) => Ok(Value::Boolean(
                num::cmp(v, &Value::Int32(0)) != Some(std::cmp::Ordering::Equal),
            )),
            _ => Err(mismatch(v, to)),
        };
    }
    if is_datetime(to) {
        if let Value::Text(s) = v {
            return parse(to, s);
        }
        if v.check(to).is_ok() {
            return Ok(v.clone());
        }
        return time::convert(v, to, &env.zone, env.now)?.ok_or_else(|| mismatch(v, to));
    }
    Ok(match (v, to) {
        (Value::Text(s), Type::Json) => {
            Document::parse(s).map_err(|e| ExecError::json_invalid(e.to_string()))?;
            Value::Json(s.clone())
        }
        (Value::Text(s), Type::Document) | (Value::Json(s), Type::Document) => {
            Value::Document(document(s)?)
        }
        // A record or array becomes a document (decision 25ar); a repeated key fails (decision 25at).
        (Value::Record(_) | Value::Array(_) | Value::Multiset(_), Type::Document) => {
            let mut s = String::new();
            super::doc::write_value(Some(v), &mut s);
            Value::Document(document(&s)?)
        }
        (Value::Document(d), Type::Json) => Value::Json(d.to_text()),
        (Value::Text(s), _) if !matches!(to, Type::Array(_) | Type::Multiset(_) | Type::Row(_)) => {
            parse(to, s)?
        }
        (Value::Text(s), _) => {
            Value::parse(to, s).map_err(|e| ExecError::invalid_text(e.to_string()))?
        }
        (Value::Array(xs), Type::Array(t)) | (Value::Multiset(xs), Type::Multiset(t)) => {
            let ef = match from {
                Type::Array(f) | Type::Multiset(f) => (**f).clone(),
                _ => Type::Any,
            };
            let items = xs
                .iter()
                .map(|x| x.as_ref().map(|x| cast(x, &ef, t, env)).transpose())
                .collect::<Result<Vec<_>>>()?;
            if matches!(to, Type::Array(_)) {
                Value::Array(items)
            } else {
                Value::Multiset(items)
            }
        }
        (Value::Row(xs), Type::Row(fields)) if xs.len() == fields.len() => {
            let froms: Vec<Type> = match from {
                Type::Row(f) => f.iter().map(|(_, t)| t.clone()).collect(),
                _ => vec![Type::Any; xs.len()],
            };
            Value::Row(
                xs.iter()
                    .zip(fields)
                    .zip(froms)
                    .map(|((x, (_, t)), f)| x.as_ref().map(|x| cast(x, &f, t, env)).transpose())
                    .collect::<Result<Vec<_>>>()?,
            )
        }
        _ if v.check(to).is_ok() => v.clone(),
        _ => return Err(mismatch(v, to)),
    })
}

/// JSON text as a DOCUMENT: invalid JSON is `CQ-JSON-0002`, and a member name repeated in one object is
/// `CQ-JSON-0001` (decision 25at), where no member is silently dropped.
fn document(s: &str) -> Result<Document> {
    match Document::parse_unique(s) {
        Ok((d, None)) => Ok(d),
        Ok((_, Some(name))) => Err(ExecError::json_duplicate_key(format!(
            "the key '{name}' is repeated"
        ))),
        Err(e) => Err(ExecError::json_invalid(e.to_string())),
    }
}

fn mismatch(v: &Value, to: &Type) -> ExecError {
    ExecError::internal(format!("can't cast a {} value to {}", v.kind(), to.name()))
}

/// A value's text: scalars bare, `JSON` and `DOCUMENT` as their JSON text, composites in CrossQL's form.
pub fn text_of(v: &Value) -> String {
    match v {
        Value::Text(s) | Value::Json(s) => s.clone(),
        _ => v.to_text(),
    }
}

/// Text read as a value of `ty`. Leading and trailing white space is ignored, as PostgreSQL's input functions
/// ignore it. A datetime that doesn't parse is `CQ-RUN-0004`; anything else `CQ-RUN-0003`.
pub fn parse(ty: &Type, s: &str) -> Result<Value> {
    let t = if matches!(ty, Type::Binary) {
        s
    } else {
        s.trim()
    };
    if *ty == Type::Boolean {
        // PostgreSQL's boolean input: true/false, yes/no, on/off, 1/0 and unique prefixes of the words
        // ([Boolean Type](https://www.postgresql.org/docs/current/datatype-boolean.html)).
        let l = t.to_ascii_lowercase();
        let is = |w: &str, min: usize| l.len() >= min && w.starts_with(&l);
        if is("true", 1) || is("yes", 1) || l == "on" || l == "1" {
            return Ok(Value::Boolean(true));
        }
        if is("false", 1) || is("no", 1) || is("off", 2) || l == "0" {
            return Ok(Value::Boolean(false));
        }
        return Err(ExecError::invalid_text(format!(
            "invalid input for BOOLEAN: '{s}'"
        )));
    }
    if let Type::Decimal { precision, scale } = ty {
        // A cast rounds to the scale (half away from zero), as PostgreSQL's numeric input does; DB 23's literal
        // parser accepts only exact values.
        if let Ok(d) = crossdb_types::num::Decimal::parse(t) {
            return num::decimal_value(d, *precision, *scale);
        }
    }
    Value::parse(ty, t).map_err(|e| {
        let field = matches!(&e, crossdb_types::error::ValueError::Parse { reason, .. }
            if crossdb_types::time::FIELD_OUT_OF_RANGE.contains(reason));
        if field && (is_datetime(ty) || matches!(ty, Type::IntervalDs | Type::IntervalYm)) {
            ExecError::datetime_field(e.to_string())
        } else if is_datetime(ty) || matches!(ty, Type::IntervalDs | Type::IntervalYm) {
            ExecError::invalid_datetime(e.to_string())
        } else {
            ExecError::invalid_text(e.to_string())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_types::num::Decimal;

    #[test]
    fn casts_between_families() {
        let env = CastEnv::default();
        let dec = Type::Decimal {
            precision: 5,
            scale: 2,
        };
        assert_eq!(
            cast(&Value::Text(" 12.345 ".into()), &Type::Text, &dec, &env).unwrap(),
            Value::Decimal(Decimal::parse("12.35").unwrap())
        );
        assert_eq!(
            cast(&Value::Int32(7), &Type::Int32, &Type::Text, &env).unwrap(),
            Value::Text("7".into())
        );
        assert_eq!(
            cast(
                &Value::Text("yes".into()),
                &Type::Text,
                &Type::Boolean,
                &env
            )
            .unwrap(),
            Value::Boolean(true)
        );
        assert_eq!(
            cast(&Value::Int32(0), &Type::Int32, &Type::Boolean, &env).unwrap(),
            Value::Boolean(false)
        );
        let e = cast(&Value::Text("x".into()), &Type::Text, &Type::Int32, &env).unwrap_err();
        assert_eq!(e.code, "CQ-RUN-0003");
        let e = cast(
            &Value::Text("2024-13-01".into()),
            &Type::Text,
            &Type::Date,
            &env,
        )
        .unwrap_err();
        // Month 13 is a field out of range: datetime field overflow (22008).
        assert_eq!(e.code, "CQ-RUN-0005");
        let d = cast(
            &Value::Text("{\"b\":1,\"a\":2}".into()),
            &Type::Text,
            &Type::Document,
            &env,
        )
        .unwrap();
        assert_eq!(
            cast(&d, &Type::Document, &Type::Text, &env).unwrap(),
            Value::Text("{\"a\":2,\"b\":1}".into())
        );
        let a = cast(&Value::Int32(3), &Type::Int32, &Type::Any, &env).unwrap();
        assert_eq!(
            cast(&a, &Type::Any, &Type::Int64, &env).unwrap(),
            Value::Int64(3)
        );
        let arr = Value::Array(vec![Some(Value::Int32(1)), None]);
        assert_eq!(
            cast(
                &arr,
                &Type::Array(Box::new(Type::Int32)),
                &Type::Array(Box::new(Type::Text)),
                &env
            )
            .unwrap(),
            Value::Array(vec![Some(Value::Text("1".into())), None])
        );
    }
}
