//! Values of every type, their type check and their canonical text (CrossDB-Storage-Format, "Values" and
//! "Canonical text").
//!
//! A NULL is `None` wherever a value may be NULL (a column, an array element, a `ROW` field). A [`Value`] is never
//! NULL. Equality in SQL's sense is equality of `row-key/1` bytes ([`crate::key::sql_eq`]); the derived
//! `PartialEq` here is structural, for tests.

use std::fmt::Write as _;

use crate::document::{Document, validate_json};
use crate::error::ValueError;
use crate::hierarchy::Hierarchy;
use crate::num::{Decimal, F16, F128, F256, I256, Ieee, U256};
use crate::time::{Date, IntervalDs, IntervalYm, Time, TimeTz, Timestamp, TimestampTz};
use crate::ty::{MAX_NESTING, Type};
use crate::uuid::Uuid;

/// A value of some [`Type`]. NULL is `None` around it.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Boolean(bool),
    Int8(i8),
    Int16(i16),
    Int32(i32),
    Int64(i64),
    Int128(i128),
    Int256(I256),
    UInt8(u8),
    UInt16(u16),
    UInt32(u32),
    UInt64(u64),
    UInt128(u128),
    UInt256(U256),
    /// Its scale must be the column's.
    Decimal(Decimal),
    Float16(F16),
    Float32(f32),
    Float64(f64),
    Float128(F128),
    Float256(F256),
    Text(String),
    Binary(Vec<u8>),
    Date(Date),
    Time(Time),
    TimeTz(TimeTz),
    Timestamp(Timestamp),
    TimestampTz(TimestampTz),
    IntervalYm(IntervalYm),
    IntervalDs(IntervalDs),
    Uuid(Uuid),
    /// The JSON text as received.
    Json(String),
    Document(Document),
    Hierarchy(Hierarchy),
    Node(GraphElement),
    Edge(GraphElement),
    /// Node, edge, node, …, node: an odd number of elements, at least one.
    Path(Vec<GraphElement>),
    Array(Vec<Option<Value>>),
    /// Encoders store the elements in `row-key/1` order; the order here does not matter.
    Multiset(Vec<Option<Value>>),
    Row(Vec<Option<Value>>),
    /// Fields sorted by name bytes, names unique, no NULL field.
    Record(Vec<(String, AnyValue)>),
    Any(AnyValue),
}

/// A graph element's identity: graph ID, element table ID (the field `label`: the element table's position in the
/// graph, vertex tables first; DB 18 decision 243) and the element's key (`row-key/1` bytes of its key columns).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GraphElement {
    pub graph: u64,
    pub label: u32,
    pub key: Vec<u8>,
}

/// An `ANY` value: a type and a value of that type. The type is never `ANY`.
#[derive(Debug, Clone, PartialEq)]
pub struct AnyValue {
    pub ty: Type,
    pub value: Box<Value>,
}

impl AnyValue {
    /// Checks that `value` has type `ty`.
    pub fn new(ty: Type, value: Value) -> Result<AnyValue, ValueError> {
        let v = AnyValue {
            ty,
            value: Box::new(value),
        };
        v.check()?;
        Ok(v)
    }

    fn check(&self) -> Result<(), ValueError> {
        if self.ty == Type::Any {
            return Err(ValueError::TypeMismatch {
                expected: "a type other than ANY".into(),
                found: "ANY".into(),
            });
        }
        self.value.check(&self.ty)
    }
}

impl Value {
    /// The name of this value's kind, for errors (`DECIMAL`, `ARRAY`, …).
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Boolean(_) => "BOOLEAN",
            Value::Int8(_) => "INT8",
            Value::Int16(_) => "INT16",
            Value::Int32(_) => "INT32",
            Value::Int64(_) => "INT64",
            Value::Int128(_) => "INT128",
            Value::Int256(_) => "INT256",
            Value::UInt8(_) => "UINT8",
            Value::UInt16(_) => "UINT16",
            Value::UInt32(_) => "UINT32",
            Value::UInt64(_) => "UINT64",
            Value::UInt128(_) => "UINT128",
            Value::UInt256(_) => "UINT256",
            Value::Decimal(_) => "DECIMAL",
            Value::Float16(_) => "FLOAT16",
            Value::Float32(_) => "FLOAT32",
            Value::Float64(_) => "FLOAT64",
            Value::Float128(_) => "FLOAT128",
            Value::Float256(_) => "FLOAT256",
            Value::Text(_) => "TEXT",
            Value::Binary(_) => "BINARY",
            Value::Date(_) => "DATE",
            Value::Time(_) => "TIME",
            Value::TimeTz(_) => "TIME WITH TIME ZONE",
            Value::Timestamp(_) => "TIMESTAMP",
            Value::TimestampTz(_) => "TIMESTAMP WITH TIME ZONE",
            Value::IntervalYm(_) => "INTERVAL YEAR TO MONTH",
            Value::IntervalDs(_) => "INTERVAL DAY TO SECOND",
            Value::Uuid(_) => "UUID",
            Value::Json(_) => "JSON",
            Value::Document(_) => "DOCUMENT",
            Value::Hierarchy(_) => "HIERARCHY",
            Value::Node(_) => "NODE",
            Value::Edge(_) => "EDGE",
            Value::Path(_) => "PATH",
            Value::Array(_) => "ARRAY",
            Value::Multiset(_) => "MULTISET",
            Value::Row(_) => "ROW",
            Value::Record(_) => "RECORD",
            Value::Any(_) => "ANY",
        }
    }

    /// Checks that the value has type `ty`: the right kind, a `DECIMAL` at the type's scale and within its
    /// precision, elements and fields of the right types, a `PATH` of odd length, a `RECORD`'s names sorted and
    /// unique, and `JSON` text that is a JSON text.
    pub fn check(&self, ty: &Type) -> Result<(), ValueError> {
        self.check_at(ty, 0)
    }

    fn check_at(&self, ty: &Type, depth: usize) -> Result<(), ValueError> {
        if depth > MAX_NESTING {
            return Err(ValueError::OutOfRange {
                ty: "value",
                reason: "values are nested too deeply",
            });
        }
        let mismatch = || ValueError::TypeMismatch {
            expected: ty.name(),
            found: self.kind().to_owned(),
        };
        let elements = |items: &[Option<Value>], e: &Type| -> Result<(), ValueError> {
            items
                .iter()
                .flatten()
                .try_for_each(|v| v.check_at(e, depth + 1))
        };
        match (self, ty) {
            (Value::Decimal(d), Type::Decimal { precision, scale }) => {
                if d.scale() != *scale {
                    return Err(ValueError::TypeMismatch {
                        expected: ty.name(),
                        found: format!("a DECIMAL with scale {}", d.scale()),
                    });
                }
                if !d.fits_precision(*precision) {
                    return Err(ValueError::OutOfRange {
                        ty: "DECIMAL",
                        reason: "the value has more digits than the precision",
                    });
                }
                Ok(())
            }
            (Value::Json(text), Type::Json) => validate_json(text),
            (Value::Path(elements), Type::Path) => {
                if elements.len() % 2 == 0 {
                    return Err(ValueError::OutOfRange {
                        ty: "PATH",
                        reason: "a path is node, edge, …, node: an odd number of elements",
                    });
                }
                Ok(())
            }
            (Value::Array(items), Type::Array(e)) | (Value::Multiset(items), Type::Multiset(e)) => {
                if items.len() > u32::MAX as usize {
                    return Err(ValueError::OutOfRange {
                        ty: "ARRAY",
                        reason: "more than 2^32 − 1 elements",
                    });
                }
                if matches!(self, Value::Multiset(_)) && !e.is_keyable() {
                    // A multiset is stored in its elements' key order, so they need a key.
                    return Err(mismatch());
                }
                elements(items, e)
            }
            (Value::Row(values), Type::Row(fields)) => {
                if values.len() != fields.len() {
                    return Err(ValueError::TypeMismatch {
                        expected: ty.name(),
                        found: format!("a ROW with {} fields", values.len()),
                    });
                }
                values
                    .iter()
                    .zip(fields)
                    .try_for_each(|(v, (_, t))| match v {
                        Some(v) => v.check_at(t, depth + 1),
                        None => Ok(()),
                    })
            }
            (Value::Record(fields), Type::Record) => {
                for pair in fields.windows(2) {
                    if pair[0].0.as_bytes() >= pair[1].0.as_bytes() {
                        return Err(ValueError::OutOfRange {
                            ty: "RECORD",
                            reason: "field names must be sorted and unique",
                        });
                    }
                }
                if fields.len() > u32::MAX as usize {
                    return Err(ValueError::OutOfRange {
                        ty: "RECORD",
                        reason: "more than 2^32 − 1 fields",
                    });
                }
                fields.iter().try_for_each(|(_, a)| {
                    if a.ty == Type::Any {
                        return Err(mismatch());
                    }
                    a.value.check_at(&a.ty, depth + 1)
                })
            }
            (Value::Any(a), Type::Any) => {
                if a.ty == Type::Any {
                    return Err(mismatch());
                }
                a.value.check_at(&a.ty, depth + 1)
            }
            (v, t) if v.kind_matches(t) => Ok(()),
            _ => Err(mismatch()),
        }
    }

    /// Whether a value of a scalar kind belongs to a type (the composites are checked above).
    fn kind_matches(&self, ty: &Type) -> bool {
        matches!(
            (self, ty),
            (Value::Boolean(_), Type::Boolean)
                | (Value::Int8(_), Type::Int8)
                | (Value::Int16(_), Type::Int16)
                | (Value::Int32(_), Type::Int32)
                | (Value::Int64(_), Type::Int64)
                | (Value::Int128(_), Type::Int128)
                | (Value::Int256(_), Type::Int256)
                | (Value::UInt8(_), Type::UInt8)
                | (Value::UInt16(_), Type::UInt16)
                | (Value::UInt32(_), Type::UInt32)
                | (Value::UInt64(_), Type::UInt64)
                | (Value::UInt128(_), Type::UInt128)
                | (Value::UInt256(_), Type::UInt256)
                | (Value::Float16(_), Type::Float16)
                | (Value::Float32(_), Type::Float32)
                | (Value::Float64(_), Type::Float64)
                | (Value::Float128(_), Type::Float128)
                | (Value::Float256(_), Type::Float256)
                | (Value::Text(_), Type::Text)
                | (Value::Binary(_), Type::Binary)
                | (Value::Date(_), Type::Date)
                | (Value::Time(_), Type::Time)
                | (Value::TimeTz(_), Type::TimeTz)
                | (Value::Timestamp(_), Type::Timestamp)
                | (Value::TimestampTz(_), Type::TimestampTz)
                | (Value::IntervalYm(_), Type::IntervalYm)
                | (Value::IntervalDs(_), Type::IntervalDs)
                | (Value::Uuid(_), Type::Uuid)
                | (Value::Document(_), Type::Document)
                | (Value::Hierarchy(_), Type::Hierarchy)
                | (Value::Node(_), Type::Node)
                | (Value::Edge(_), Type::Edge)
        )
    }

    /// The canonical text. Scalars are written bare (`12.50`, `2026-12-09`, `a b`); composites as
    /// `ARRAY[1, 'a', NULL]`, `ROW(...)`, `RECORD{a: INT32 1}`, `NODE(1, 7, \x01)` and `ANY` as `<type> <value>`.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        if is_quoted_kind(self) {
            out.push_str(&self.scalar_text());
        } else {
            self.write_element(&mut out);
        }
        out
    }

    /// The text of a scalar, bare.
    fn scalar_text(&self) -> String {
        match self {
            Value::Boolean(b) => b.to_string(),
            Value::Int8(v) => v.to_string(),
            Value::Int16(v) => v.to_string(),
            Value::Int32(v) => v.to_string(),
            Value::Int64(v) => v.to_string(),
            Value::Int128(v) => v.to_string(),
            Value::Int256(v) => v.to_string(),
            Value::UInt8(v) => v.to_string(),
            Value::UInt16(v) => v.to_string(),
            Value::UInt32(v) => v.to_string(),
            Value::UInt64(v) => v.to_string(),
            Value::UInt128(v) => v.to_string(),
            Value::UInt256(v) => v.to_string(),
            Value::Decimal(d) => d.to_string(),
            Value::Float16(v) => Ieee::to_text(*v),
            Value::Float32(v) => Ieee::to_text(*v),
            Value::Float64(v) => Ieee::to_text(*v),
            Value::Float128(v) => Ieee::to_text(*v),
            Value::Float256(v) => Ieee::to_text(*v),
            Value::Text(s) | Value::Json(s) => s.clone(),
            Value::Binary(b) => hex_text(b),
            Value::Date(v) => v.to_text(),
            Value::Time(v) => v.to_text(),
            Value::TimeTz(v) => v.to_text(),
            Value::Timestamp(v) => v.to_text(),
            Value::TimestampTz(v) => v.to_text(),
            Value::IntervalYm(v) => v.to_text(),
            Value::IntervalDs(v) => v.to_text(),
            Value::Uuid(v) => v.to_string(),
            Value::Document(d) => d.to_text(),
            Value::Hierarchy(h) => h.to_string(),
            _ => {
                let mut out = String::new();
                self.write_element(&mut out);
                out
            }
        }
    }

    /// Writes the value as an element of a composite: quoted where its kind is quoted, else bare.
    fn write_element(&self, out: &mut String) {
        let list = |out: &mut String, open: &str, items: &[Option<Value>], close: char| {
            out.push_str(open);
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                match item {
                    Some(v) => v.write_element(out),
                    None => out.push_str("NULL"),
                }
            }
            out.push(close);
        };
        match self {
            Value::Node(g) | Value::Edge(g) => {
                let _ = write!(
                    out,
                    "{}({}, {}, {})",
                    self.kind(),
                    g.graph,
                    g.label,
                    hex_text(&g.key)
                );
            }
            Value::Path(elements) => {
                out.push_str("PATH[");
                for (i, g) in elements.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    let v = if i % 2 == 0 {
                        Value::Node(g.clone())
                    } else {
                        Value::Edge(g.clone())
                    };
                    v.write_element(out);
                }
                out.push(']');
            }
            Value::Array(items) => list(out, "ARRAY[", items, ']'),
            Value::Multiset(items) => {
                list(out, "MULTISET[", &crate::key::sorted_multiset(items), ']')
            }
            Value::Row(items) => list(out, "ROW(", items, ')'),
            Value::Record(fields) => {
                out.push_str("RECORD{");
                for (i, (name, a)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_field_name(name, out);
                    out.push_str(": ");
                    write_any(a, out);
                }
                out.push('}');
            }
            Value::Any(a) => write_any(a, out),
            v if is_quoted_kind(v) => write_quoted(&v.scalar_text(), out),
            v => out.push_str(&v.scalar_text()),
        }
    }

    /// Parses `text` as a value of type `ty`: the canonical text, plus the other spellings each scalar's parser
    /// accepts.
    pub fn parse(ty: &Type, text: &str) -> Result<Value, ValueError> {
        if is_quoted_type(ty) {
            return parse_scalar(ty, text);
        }
        let mut c = Cursor { s: text, at: 0 };
        let v = c.value(ty, 0)?;
        c.ws();
        if c.at != text.len() {
            return Err(c.err(ty, "unexpected text after the value"));
        }
        Ok(v)
    }
}

/// The text of a value as an element of a composite: `NULL`, a bare number or boolean, a quoted scalar
/// (`'2026-12-09'`) or a composite. Unlike [`Value::to_text`], it never contains a line break outside quotes and can
/// be read back with [`parse_element`] whatever the type.
pub fn element_text(v: Option<&Value>) -> String {
    let mut out = String::new();
    match v {
        Some(v) => v.write_element(&mut out),
        None => out.push_str("NULL"),
    }
    out
}

/// Parses [`element_text`]: `NULL` or a value of type `ty`.
pub fn parse_element(ty: &Type, text: &str) -> Result<Option<Value>, ValueError> {
    let mut c = Cursor { s: text, at: 0 };
    let v = if c.eat_null() {
        None
    } else {
        Some(c.value(ty, 0)?)
    };
    c.ws();
    if c.at != text.len() {
        return Err(c.err(ty, "unexpected text after the value"));
    }
    Ok(v)
}

/// Kinds whose text is quoted inside a composite (everything but booleans, numbers and composites).
fn is_quoted_kind(v: &Value) -> bool {
    !matches!(
        v,
        Value::Boolean(_)
            | Value::Int8(_)
            | Value::Int16(_)
            | Value::Int32(_)
            | Value::Int64(_)
            | Value::Int128(_)
            | Value::Int256(_)
            | Value::UInt8(_)
            | Value::UInt16(_)
            | Value::UInt32(_)
            | Value::UInt64(_)
            | Value::UInt128(_)
            | Value::UInt256(_)
            | Value::Decimal(_)
            | Value::Float16(_)
            | Value::Float32(_)
            | Value::Float64(_)
            | Value::Float128(_)
            | Value::Float256(_)
            | Value::Node(_)
            | Value::Edge(_)
            | Value::Path(_)
            | Value::Array(_)
            | Value::Multiset(_)
            | Value::Row(_)
            | Value::Record(_)
            | Value::Any(_)
    )
}

fn is_bare_type(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Boolean
            | Type::Int8
            | Type::Int16
            | Type::Int32
            | Type::Int64
            | Type::Int128
            | Type::Int256
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64
            | Type::UInt128
            | Type::UInt256
            | Type::Decimal { .. }
            | Type::Float16
            | Type::Float32
            | Type::Float64
            | Type::Float128
            | Type::Float256
    )
}

fn is_quoted_type(ty: &Type) -> bool {
    !is_bare_type(ty)
        && !matches!(
            ty,
            Type::Node
                | Type::Edge
                | Type::Path
                | Type::Array(_)
                | Type::Multiset(_)
                | Type::Row(_)
                | Type::Record
                | Type::Any
        )
}

fn write_any(a: &AnyValue, out: &mut String) {
    out.push_str(&a.ty.name());
    out.push(' ');
    a.value.write_element(out);
}

/// A SQL string literal: `'` doubled inside.
fn write_quoted(s: &str, out: &mut String) {
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push('\'');
        }
        out.push(c);
    }
    out.push('\'');
}

fn is_simple_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A field name: bare when it is a simple identifier, else in double quotes with `"` doubled.
fn write_field_name(name: &str, out: &mut String) {
    if is_simple_name(name) {
        out.push_str(name);
    } else {
        out.push('"');
        for c in name.chars() {
            if c == '"' {
                out.push('"');
            }
            out.push(c);
        }
        out.push('"');
    }
}

/// `BINARY`'s text: `\x` and lowercase hex (PostgreSQL's `bytea` hex format,
/// <https://www.postgresql.org/docs/current/datatype-binary.html>).
pub fn hex_text(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 + 2 * bytes.len());
    out.push_str("\\x");
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn parse_hex(ty: &'static str, text: &str) -> Result<Vec<u8>, ValueError> {
    let err = |reason| ValueError::Parse {
        ty,
        text: text.to_owned(),
        reason,
    };
    let hex = text
        .strip_prefix("\\x")
        .ok_or_else(|| err("binary text starts with \\x"))?;
    if hex.len() % 2 != 0 {
        return Err(err("binary text has an even number of hex digits"));
    }
    hex.as_bytes()
        .chunks(2)
        .map(|p| {
            let hi = (p[0] as char).to_digit(16);
            let lo = (p[1] as char).to_digit(16);
            match (hi, lo) {
                (Some(h), Some(l)) => Ok((h * 16 + l) as u8),
                _ => Err(err("binary text has hex digits only")),
            }
        })
        .collect()
}

/// A canonical decimal integer: optional `-`, no `+`, no leading zeros, no `-0`.
fn canonical_int(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'))
        && text != "-0"
}

fn parse_int<T: std::str::FromStr>(ty: &'static str, text: &str) -> Result<T, ValueError> {
    if !canonical_int(text) {
        return Err(ValueError::Parse {
            ty,
            text: text.to_owned(),
            reason: "an integer is decimal digits, '-' for negatives, no leading zeros",
        });
    }
    text.parse().map_err(|_| ValueError::Parse {
        ty,
        text: text.to_owned(),
        reason: "out of the type's range",
    })
}

/// Parses a scalar from its bare text.
fn parse_scalar(ty: &Type, text: &str) -> Result<Value, ValueError> {
    Ok(match ty {
        Type::Boolean => match text {
            "true" => Value::Boolean(true),
            "false" => Value::Boolean(false),
            _ => {
                return Err(ValueError::Parse {
                    ty: "BOOLEAN",
                    text: text.to_owned(),
                    reason: "expected true or false",
                });
            }
        },
        Type::Int8 => Value::Int8(parse_int("INT8", text)?),
        Type::Int16 => Value::Int16(parse_int("INT16", text)?),
        Type::Int32 => Value::Int32(parse_int("INT32", text)?),
        Type::Int64 => Value::Int64(parse_int("INT64", text)?),
        Type::Int128 => Value::Int128(parse_int("INT128", text)?),
        Type::Int256 => Value::Int256(I256::parse(text)?),
        Type::UInt8 => Value::UInt8(parse_int("UINT8", text)?),
        Type::UInt16 => Value::UInt16(parse_int("UINT16", text)?),
        Type::UInt32 => Value::UInt32(parse_int("UINT32", text)?),
        Type::UInt64 => Value::UInt64(parse_int("UINT64", text)?),
        Type::UInt128 => Value::UInt128(parse_int("UINT128", text)?),
        Type::UInt256 => Value::UInt256(U256::parse(text)?),
        Type::Decimal { precision, scale } => {
            let d = Decimal::parse(text)?.rescale_exact(*scale)?;
            if !d.fits_precision(*precision) {
                return Err(ValueError::OutOfRange {
                    ty: "DECIMAL",
                    reason: "the value has more digits than the precision",
                });
            }
            Value::Decimal(d)
        }
        Type::Float16 => Value::Float16(F16::parse(text)?),
        Type::Float32 => Value::Float32(<f32 as Ieee>::parse(text)?),
        Type::Float64 => Value::Float64(<f64 as Ieee>::parse(text)?),
        Type::Float128 => Value::Float128(F128::parse(text)?),
        Type::Float256 => Value::Float256(F256::parse(text)?),
        Type::Text => Value::Text(text.to_owned()),
        Type::Binary => Value::Binary(parse_hex("BINARY", text)?),
        Type::Date => Value::Date(Date::parse(text)?),
        Type::Time => Value::Time(Time::parse(text)?),
        Type::TimeTz => Value::TimeTz(TimeTz::parse(text)?),
        Type::Timestamp => Value::Timestamp(Timestamp::parse(text)?),
        Type::TimestampTz => Value::TimestampTz(TimestampTz::parse(text)?),
        Type::IntervalYm => Value::IntervalYm(IntervalYm::parse(text)?),
        Type::IntervalDs => Value::IntervalDs(IntervalDs::parse(text)?),
        Type::Uuid => Value::Uuid(Uuid::parse(text)?),
        Type::Json => {
            validate_json(text)?;
            Value::Json(text.to_owned())
        }
        Type::Document => Value::Document(Document::parse(text)?),
        Type::Hierarchy => Value::Hierarchy(Hierarchy::parse(text)?),
        _ => unreachable!("composites are parsed by the cursor"),
    })
}

struct Cursor<'a> {
    s: &'a str,
    at: usize,
}

impl Cursor<'_> {
    fn err(&self, ty: &Type, reason: &'static str) -> ValueError {
        let _ = ty;
        ValueError::Parse {
            ty: "value",
            text: self.s.to_owned(),
            reason,
        }
    }

    fn rest(&self) -> &str {
        &self.s[self.at..]
    }

    fn ws(&mut self) {
        while self.rest().starts_with([' ', '\t', '\n', '\r']) {
            self.at += 1;
        }
    }

    fn eat(&mut self, token: &str) -> bool {
        self.ws();
        if self.rest().starts_with(token) {
            self.at += token.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, ty: &Type, token: &str, reason: &'static str) -> Result<(), ValueError> {
        if self.eat(token) {
            Ok(())
        } else {
            Err(self.err(ty, reason))
        }
    }

    /// `NULL`, case-insensitive, as a whole word.
    fn eat_null(&mut self) -> bool {
        self.ws();
        let r = self.rest().as_bytes();
        let word = r.len() >= 4 && r[..4].eq_ignore_ascii_case(b"NULL");
        let ends = r
            .get(4)
            .is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'));
        if word && ends {
            self.at += 4;
            true
        } else {
            false
        }
    }

    /// A bare token: up to whitespace or a delimiter.
    fn bare(&mut self) -> &str {
        self.ws();
        let start = self.at;
        while let Some(c) = self.rest().chars().next() {
            if c.is_whitespace() || ",)]}".contains(c) {
                break;
            }
            self.at += c.len_utf8();
        }
        &self.s[start..self.at]
    }

    /// A SQL string literal's contents.
    fn quoted(&mut self, ty: &Type) -> Result<String, ValueError> {
        self.expect(ty, "'", "expected a quoted value")?;
        let mut out = String::new();
        loop {
            let Some(i) = self.rest().find('\'') else {
                return Err(self.err(ty, "a quoted value is not closed"));
            };
            out.push_str(&self.rest()[..i]);
            self.at += i + 1;
            if self.rest().starts_with('\'') {
                out.push('\'');
                self.at += 1;
            } else {
                return Ok(out);
            }
        }
    }

    fn graph_element(&mut self, ty: &Type) -> Result<GraphElement, ValueError> {
        let word = if *ty == Type::Edge { "EDGE(" } else { "NODE(" };
        self.expect(ty, word, "expected NODE( or EDGE(")?;
        self.ws();
        let start = self.at;
        while self
            .rest()
            .starts_with(|c: char| c.is_ascii_digit() || c == '-')
        {
            self.at += 1;
        }
        let graph_text = self.s[start..self.at].to_owned();
        self.expect(ty, ",", "expected ','")?;
        self.ws();
        let start = self.at;
        while self
            .rest()
            .starts_with(|c: char| c.is_ascii_digit() || c == '-')
        {
            self.at += 1;
        }
        let label_text = self.s[start..self.at].to_owned();
        self.expect(ty, ",", "expected ','")?;
        let key_text = self.bare().to_owned();
        self.expect(ty, ")", "expected ')'")?;
        if !canonical_int(&graph_text) || !canonical_int(&label_text) {
            return Err(self.err(ty, "graph and label IDs are decimal numbers"));
        }
        let graph = graph_text
            .parse()
            .map_err(|_| self.err(ty, "the graph ID is out of range"))?;
        let label = label_text
            .parse()
            .map_err(|_| self.err(ty, "the label ID is out of range"))?;
        Ok(GraphElement {
            graph,
            label,
            key: parse_hex(ty_static(ty), &key_text)?,
        })
    }

    fn elements(
        &mut self,
        ty: &Type,
        e: &Type,
        close: &str,
        depth: usize,
    ) -> Result<Vec<Option<Value>>, ValueError> {
        let mut items = Vec::new();
        if self.eat(close) {
            return Ok(items);
        }
        loop {
            items.push(if self.eat_null() {
                None
            } else {
                Some(self.value(e, depth + 1)?)
            });
            if self.eat(close) {
                return Ok(items);
            }
            self.expect(ty, ",", "expected ',' between elements")?;
        }
    }

    fn field_name(&mut self, ty: &Type) -> Result<String, ValueError> {
        self.ws();
        if self.eat("\"") {
            let mut out = String::new();
            loop {
                let Some(i) = self.rest().find('"') else {
                    return Err(self.err(ty, "a quoted name is not closed"));
                };
                out.push_str(&self.rest()[..i]);
                self.at += i + 1;
                if self.rest().starts_with('"') {
                    out.push('"');
                    self.at += 1;
                } else {
                    return Ok(out);
                }
            }
        }
        let start = self.at;
        while self
            .rest()
            .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        {
            self.at += 1;
        }
        let name = &self.s[start..self.at];
        if !is_simple_name(name) {
            return Err(self.err(ty, "expected a field name"));
        }
        Ok(name.to_owned())
    }

    fn any(&mut self, depth: usize) -> Result<AnyValue, ValueError> {
        self.ws();
        let (t, n) = Type::parse_prefix(self.rest())?;
        self.at += n;
        if t == Type::Any {
            return Err(self.err(&t, "an ANY value's type can't be ANY"));
        }
        if self.eat_null() {
            return Err(self.err(&t, "an ANY value is never NULL"));
        }
        let v = self.value(&t, depth + 1)?;
        Ok(AnyValue {
            ty: t,
            value: Box::new(v),
        })
    }

    /// A non-NULL value of type `ty`, in element syntax.
    fn value(&mut self, ty: &Type, depth: usize) -> Result<Value, ValueError> {
        if depth > MAX_NESTING {
            return Err(self.err(ty, "the value is nested too deeply"));
        }
        let v = match ty {
            t if is_bare_type(t) => {
                let token = self.bare().to_owned();
                parse_scalar(t, &token)?
            }
            Type::Node => Value::Node(self.graph_element(ty)?),
            Type::Edge => Value::Edge(self.graph_element(ty)?),
            Type::Path => {
                self.expect(ty, "PATH[", "expected PATH[")?;
                let mut elements = Vec::new();
                if !self.eat("]") {
                    loop {
                        let t = if elements.len() % 2 == 0 {
                            Type::Node
                        } else {
                            Type::Edge
                        };
                        elements.push(self.graph_element(&t)?);
                        if self.eat("]") {
                            break;
                        }
                        self.expect(ty, ",", "expected ','")?;
                    }
                }
                Value::Path(elements)
            }
            Type::Array(e) => {
                self.expect(ty, "ARRAY[", "expected ARRAY[")?;
                Value::Array(self.elements(ty, e, "]", depth)?)
            }
            Type::Multiset(e) => {
                self.expect(ty, "MULTISET[", "expected MULTISET[")?;
                Value::Multiset(self.elements(ty, e, "]", depth)?)
            }
            Type::Row(fields) => {
                self.expect(ty, "ROW(", "expected ROW(")?;
                let mut values = Vec::with_capacity(fields.len());
                for (i, (_, t)) in fields.iter().enumerate() {
                    if i > 0 {
                        self.expect(ty, ",", "expected ',' between fields")?;
                    }
                    values.push(if self.eat_null() {
                        None
                    } else {
                        Some(self.value(t, depth + 1)?)
                    });
                }
                self.expect(ty, ")", "expected ')' after the row's fields")?;
                Value::Row(values)
            }
            Type::Record => {
                self.expect(ty, "RECORD{", "expected RECORD{")?;
                let mut fields: Vec<(String, AnyValue)> = Vec::new();
                if !self.eat("}") {
                    loop {
                        let name = self.field_name(ty)?;
                        self.expect(ty, ":", "expected ':' after a field name")?;
                        let a = self.any(depth)?;
                        fields.push((name, a));
                        if self.eat("}") {
                            break;
                        }
                        self.expect(ty, ",", "expected ',' between fields")?;
                    }
                }
                fields.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
                if fields.windows(2).any(|p| p[0].0 == p[1].0) {
                    return Err(self.err(ty, "a RECORD's field names must be unique"));
                }
                Value::Record(fields)
            }
            Type::Any => Value::Any(self.any(depth)?),
            t => {
                let text = self.quoted(t)?;
                parse_scalar(t, &text)?
            }
        };
        v.check(ty)?;
        Ok(v)
    }
}

fn ty_static(ty: &Type) -> &'static str {
    if *ty == Type::Edge { "EDGE" } else { "NODE" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(ty: &str, text: &str) {
        let t = Type::parse(ty).unwrap();
        let v = Value::parse(&t, text).unwrap_or_else(|e| panic!("{ty} {text}: {e}"));
        v.check(&t).unwrap();
        assert_eq!(v.to_text(), text, "{ty}");
    }

    #[test]
    fn canonical_text_round_trips() {
        round("BOOLEAN", "true");
        round("INT8", "-128");
        round("UINT128", "340282366920938463463374607431768211455");
        round(
            "INT256",
            "-57896044618658097711785492504343953926634992332820282019728792003956564819968",
        );
        round("DECIMAL(10, 2)", "-12.50");
        round("FLOAT64", "0.1");
        round("FLOAT32", "-Infinity");
        round("TEXT", "it's");
        round("BINARY", "\\x00ff10");
        round("DATE", "2026-12-09");
        round("TIMESTAMP WITH TIME ZONE", "2026-12-09 10:00:00+01:00");
        round("INTERVAL DAY TO SECOND", "-3 04:05:06.5");
        round("UUID", "017f22e2-79b0-7cc3-98c4-dc0c0c07398f");
        round("JSON", "{\"b\": 1, \"a\": 2}");
        round("DOCUMENT", "{\"a\":2,\"b\":1}");
        round("HIERARCHY", "/1/4.1/");
        round("NODE", "NODE(1, 7, \\x01800004)");
        round(
            "PATH",
            "PATH[NODE(1, 7, \\x01), EDGE(1, 9, \\x02), NODE(1, 7, \\x03)]",
        );
        round("INT32 ARRAY", "ARRAY[1, NULL, -3]");
        round("TEXT ARRAY", "ARRAY['a', 'it''s', NULL]");
        round("INT32 ARRAY ARRAY", "ARRAY[ARRAY[1], ARRAY[], NULL]");
        round("INT32 MULTISET", "MULTISET[NULL, 1, 2, 2]");
        round("ROW(a INT32, b TEXT, c DATE)", "ROW(1, 'a', '2026-12-09')");
        round(
            "RECORD",
            "RECORD{a: INT32 1, b: TEXT 'x', \"c d\": INT32 ARRAY ARRAY[1]}",
        );
        round("RECORD", "RECORD{}");
        round("ANY", "DECIMAL(5, 1) 1.5");
        round("ANY", "TIME WITH TIME ZONE '10:00:00+01:00'");
    }

    #[test]
    fn parsing_normalizes_order_and_spelling() {
        let t = Type::parse("INT32 MULTISET").unwrap();
        assert_eq!(
            Value::parse(&t, "MULTISET[2, null,1]").unwrap().to_text(),
            "MULTISET[NULL, 1, 2]"
        );
        let t = Type::Record;
        assert_eq!(
            Value::parse(&t, "RECORD{b: INT32 1, a: INT32 2}")
                .unwrap()
                .to_text(),
            "RECORD{a: INT32 2, b: INT32 1}"
        );
        let t = Type::parse("DECIMAL(10, 2)").unwrap();
        assert_eq!(Value::parse(&t, "1.5").unwrap().to_text(), "1.50");
    }

    #[test]
    fn bad_values_are_rejected() {
        let cases = [
            ("INT8", "128"),
            ("INT32", "01"),
            ("INT32", "+1"),
            ("INT32", "-0"),
            ("BOOLEAN", "TRUE"),
            ("DECIMAL(3, 1)", "123.4"),
            ("DECIMAL(10, 1)", "1.25"),
            ("BINARY", "\\x0"),
            ("BINARY", "00"),
            ("JSON", "{"),
            ("INT32 ARRAY", "ARRAY[1,]"),
            ("INT32 ARRAY", "ARRAY[1"),
            ("ROW(a INT32, b INT32)", "ROW(1)"),
            ("RECORD", "RECORD{a: INT32 1, a: INT32 2}"),
            ("RECORD", "RECORD{a: ANY INT32 1}"),
            ("RECORD", "RECORD{a: INT32 NULL}"),
            ("PATH", "PATH[NODE(1, 7, \\x01), EDGE(1, 9, \\x02)]"),
            ("TEXT ARRAY", "ARRAY[a]"),
            ("NODE", "NODE(1, 4294967296, \\x)"),
        ];
        for (ty, text) in cases {
            let t = Type::parse(ty).unwrap();
            assert!(Value::parse(&t, text).is_err(), "{ty} {text}");
        }
    }

    #[test]
    fn check_catches_mismatches() {
        let d = Value::Decimal(Decimal::parse("1.5").unwrap());
        assert!(
            d.check(&Type::Decimal {
                precision: 5,
                scale: 1
            })
            .is_ok()
        );
        assert!(
            d.check(&Type::Decimal {
                precision: 5,
                scale: 2
            })
            .is_err()
        );
        assert!(
            d.check(&Type::Decimal {
                precision: 1,
                scale: 1
            })
            .is_err()
        );
        assert!(Value::Int32(1).check(&Type::Int64).is_err());
        assert!(
            Value::Array(vec![Some(Value::Int64(1))])
                .check(&Type::Array(Box::new(Type::Int32)))
                .is_err()
        );
        assert!(AnyValue::new(Type::Any, Value::Int32(1)).is_err());
    }
}
