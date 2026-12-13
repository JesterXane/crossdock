//! `row-key/2`: index keys whose bytes compare in the values' order (CrossDB-Storage-Format, "row-key/1" and
//! "row-key/2"; version 2 writes an `ANY` value of type `DECIMAL` without its precision and scale, so every
//! `DECIMAL` in an `ANY` column sorts by value; the decoder reads both versions). The
//! approach is CockroachDB's order-preserving key encoding
//! ([`encoding.go`](https://github.com/cockroachdb/cockroach/blob/master/pkg/util/encoding/encoding.go)): each
//! column is self-delimiting and prefix-free, and a key is the columns back to back. Integers are big-endian here.

use std::cmp::Ordering;

use crossdb_unicode::collation::{Base, Collation};

use crate::error::{DecodeError, ValueError};
use crate::hierarchy::Hierarchy;
use crate::num::{Decimal, F16, F128, F256, I256, Ieee, U256};
use crate::ordint;
use crate::time::{Date, IntervalDs, IntervalYm, Time, TimeTz, Timestamp, TimestampTz};
use crate::ty::{MAX_NESTING, Type};
use crate::uuid::Uuid;
use crate::value::{AnyValue, GraphElement, Value};

const NULL_FIRST: u8 = 0x00;
const VALUE: u8 = 0x01;
const NULL_LAST: u8 = 0x02;
const ELEMENT_NULL: u8 = 0x01;
const ELEMENT_VALUE: u8 = 0x02;
const DECIMAL_NEGATIVE: u8 = 0x14;
const DECIMAL_ZERO: u8 = 0x15;
const DECIMAL_POSITIVE: u8 = 0x16;

/// One key column: its type, direction, where its NULLs sort and, for `TEXT`, its collation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyColumn {
    pub ty: Type,
    pub descending: bool,
    pub nulls_last: bool,
    /// The collation of a `TEXT` column (DB 24): its key holds the collation's `uca-sortkey/1` sort key, escaped
    /// as `TEXT` is (CrossDB-Storage-Format, "row-key/1"). `None`, or a code point collation, is the binary
    /// order: the UTF-8 bytes. Only `TEXT` columns take a collation.
    pub collation: Option<Collation>,
}

impl KeyColumn {
    /// Ascending, NULLs first: the default.
    pub fn asc(ty: Type) -> KeyColumn {
        KeyColumn {
            ty,
            descending: false,
            nulls_last: false,
            collation: None,
        }
    }

    /// The column's collation if it orders by sort key, not by UTF-8 bytes.
    fn sort_collation(&self) -> Option<&Collation> {
        self.collation
            .as_ref()
            .filter(|c| c.base != Base::CodePoint)
    }
}

/// Encodes a key. Each value is checked against its column's type; `JSON` and `DOCUMENT` have no key.
pub fn encode(columns: &[KeyColumn], values: &[Option<Value>]) -> Result<Vec<u8>, ValueError> {
    if columns.len() != values.len() {
        return Err(ValueError::TypeMismatch {
            expected: format!("{} key values", columns.len()),
            found: format!("{} values", values.len()),
        });
    }
    let mut out = Vec::new();
    for (c, v) in columns.iter().zip(values) {
        let start = out.len();
        match v {
            None => out.push(if c.nulls_last { NULL_LAST } else { NULL_FIRST }),
            Some(v) => {
                v.check(&c.ty)?;
                out.push(VALUE);
                match (c.sort_collation(), v) {
                    (Some(coll), Value::Text(s)) => {
                        let key = coll.sort_key(s).expect("a sort collation has sort keys");
                        escape(&key, &mut out);
                    }
                    (Some(_), _) => {
                        return Err(ValueError::TypeMismatch {
                            expected: "TEXT, the only type with a collation".into(),
                            found: v.kind().into(),
                        });
                    }
                    (None, _) => value_key(v, &mut out)?,
                }
            }
        }
        if c.descending {
            out[start..].iter_mut().for_each(|b| *b = !*b);
        }
    }
    Ok(out)
}

/// SQL equality: whether two values' key bytes are equal. `None` when either has no key (`JSON`, `DOCUMENT`).
pub fn sql_eq(a: &Value, b: &Value) -> Option<bool> {
    Some(key_of(a)? == key_of(b)?)
}

/// The order of two values of one type, by their key bytes. `None` when either has no key.
pub fn sql_cmp(a: &Value, b: &Value) -> Option<Ordering> {
    Some(key_of(a)?.cmp(&key_of(b)?))
}

/// SQL equality of two `TEXT` values under a collation: their sort keys are equal. Other values compare as in
/// [`sql_eq`].
pub fn sql_eq_collated(a: &Value, b: &Value, collation: &Collation) -> Option<bool> {
    Some(sql_cmp_collated(a, b, collation)? == Ordering::Equal)
}

/// The order of two `TEXT` values under a collation, by their sort keys. Other values compare as in [`sql_cmp`].
pub fn sql_cmp_collated(a: &Value, b: &Value, collation: &Collation) -> Option<Ordering> {
    match (a, b) {
        (Value::Text(x), Value::Text(y)) => Some(collation.compare(x, y)),
        _ => sql_cmp(a, b),
    }
}

fn key_of(v: &Value) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    value_key(v, &mut out).ok()?;
    Some(out)
}

/// A multiset's elements in `row-key/1` order (NULLs first). Elements without a key keep their order.
pub(crate) fn sorted_multiset(items: &[Option<Value>]) -> Vec<Option<Value>> {
    let mut keyed: Vec<(Vec<u8>, &Option<Value>)> = Vec::with_capacity(items.len());
    for item in items {
        let mut k = Vec::new();
        if let Some(v) = item {
            k.push(ELEMENT_VALUE);
            if value_key(v, &mut k).is_err() {
                return items.to_vec();
            }
        }
        keyed.push((k, item));
    }
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    keyed.into_iter().map(|(_, v)| v.clone()).collect()
}

/// Appends `bytes` escaped: each `00` as `00 FF`, then the terminator `00 01`.
fn escape(bytes: &[u8], out: &mut Vec<u8>) {
    for &b in bytes {
        out.push(b);
        if b == 0 {
            out.push(0xFF);
        }
    }
    out.extend_from_slice(&[0x00, 0x01]);
}

fn not_keyable(v: &Value) -> ValueError {
    ValueError::TypeMismatch {
        expected: "a type with a key encoding".into(),
        found: v.kind().into(),
    }
}

fn float_key<T: Ieee>(v: T, out: &mut Vec<u8>) {
    let mut b = v.canonical().to_le_bytes();
    b.reverse();
    if b[0] & 0x80 != 0 {
        b.iter_mut().for_each(|x| *x = !*x);
    } else {
        b[0] ^= 0x80;
    }
    out.extend_from_slice(&b);
}

fn decimal_key(d: Decimal, out: &mut Vec<u8>) {
    let Some((negative, exponent, digits)) = d.normalized() else {
        out.push(DECIMAL_ZERO);
        return;
    };
    out.push(if negative {
        DECIMAL_NEGATIVE
    } else {
        DECIMAL_POSITIVE
    });
    let start = out.len();
    ordint::encode(i64::from(exponent), out);
    for pair in digits.chunks(2) {
        out.push(0x01 + 10 * pair[0] + pair.get(1).copied().unwrap_or(0));
    }
    out.push(0x00);
    if negative {
        out[start..].iter_mut().for_each(|b| *b = !*b);
    }
}

fn any_key(a: &AnyValue, out: &mut Vec<u8>) -> Result<(), ValueError> {
    // row-key/2: a DECIMAL's descriptor is its type code alone, so DECIMALs of every precision and scale share one
    // group and sort by value (DB 18 decision 209).
    if let (Type::Decimal { .. }, Value::Decimal(d)) = (&a.ty, a.value.as_ref()) {
        escape(&[a.ty.code()], out);
        decimal_key(*d, out);
        return Ok(());
    }
    escape(&a.ty.descriptor(), out);
    value_key(&a.value, out)
}

fn elements_key<'a>(
    items: impl Iterator<Item = Option<&'a Value>>,
    out: &mut Vec<u8>,
) -> Result<(), ValueError> {
    let mut inner = Vec::new();
    for item in items {
        match item {
            None => inner.push(ELEMENT_NULL),
            Some(v) => {
                inner.push(ELEMENT_VALUE);
                value_key(v, &mut inner)?;
            }
        }
    }
    escape(&inner, out);
    Ok(())
}

/// Appends a value's key bytes (without the marker).
pub fn value_key(v: &Value, out: &mut Vec<u8>) -> Result<(), ValueError> {
    match v {
        Value::Boolean(b) => out.push(*b as u8),
        Value::Int8(x) => out.push((*x as u8) ^ 0x80),
        Value::Int16(x) => out.extend_from_slice(&((*x as u16) ^ 0x8000).to_be_bytes()),
        Value::Int32(x) => out.extend_from_slice(&((*x as u32) ^ (1 << 31)).to_be_bytes()),
        Value::Int64(x) => out.extend_from_slice(&((*x as u64) ^ (1 << 63)).to_be_bytes()),
        Value::Int128(x) => out.extend_from_slice(&((*x as u128) ^ (1 << 127)).to_be_bytes()),
        Value::Int256(x) => {
            let mut b = x.to_be_bytes();
            b[0] ^= 0x80;
            out.extend_from_slice(&b);
        }
        Value::UInt8(x) => out.push(*x),
        Value::UInt16(x) => out.extend_from_slice(&x.to_be_bytes()),
        Value::UInt32(x) => out.extend_from_slice(&x.to_be_bytes()),
        Value::UInt64(x) => out.extend_from_slice(&x.to_be_bytes()),
        Value::UInt128(x) => out.extend_from_slice(&x.to_be_bytes()),
        Value::UInt256(x) => out.extend_from_slice(&x.to_be_bytes()),
        Value::Decimal(d) => decimal_key(*d, out),
        Value::Float16(x) => float_key(*x, out),
        Value::Float32(x) => float_key(*x, out),
        Value::Float64(x) => float_key(*x, out),
        Value::Float128(x) => float_key(*x, out),
        Value::Float256(x) => float_key(*x, out),
        Value::Text(s) => escape(s.as_bytes(), out),
        Value::Binary(b) => escape(b, out),
        Value::Date(d) => out.extend_from_slice(&((d.day() as u32) ^ (1 << 31)).to_be_bytes()),
        Value::Time(t) => out.extend_from_slice(&ticks_key(t.ticks())),
        Value::TimeTz(t) => out.extend_from_slice(&ticks_key(t.utc_ticks())),
        Value::Timestamp(t) => out.extend_from_slice(&ticks_key(t.ticks())),
        Value::TimestampTz(t) => out.extend_from_slice(&ticks_key(t.utc())),
        Value::IntervalYm(i) => out.extend_from_slice(&((i.0 as u32) ^ (1 << 31)).to_be_bytes()),
        Value::IntervalDs(i) => out.extend_from_slice(&ticks_key(i.0)),
        Value::Uuid(u) => out.extend_from_slice(&u.0),
        Value::Json(_) | Value::Document(_) => return Err(not_keyable(v)),
        Value::Hierarchy(h) => {
            h.encode(out);
            out.push(0x00);
        }
        Value::Node(g) | Value::Edge(g) => graph_key(g, out),
        Value::Path(elements) => {
            let mut inner = Vec::new();
            for (i, g) in elements.iter().enumerate() {
                inner.push(ELEMENT_VALUE);
                let ty = if i % 2 == 0 { Type::Node } else { Type::Edge };
                escape(&ty.descriptor(), &mut inner);
                graph_key(g, &mut inner);
            }
            escape(&inner, out);
        }
        Value::Array(items) => elements_key(items.iter().map(Option::as_ref), out)?,
        Value::Multiset(items) => {
            let sorted = sorted_multiset(items);
            elements_key(sorted.iter().map(Option::as_ref), out)?;
        }
        Value::Row(fields) => {
            for f in fields {
                match f {
                    None => out.push(NULL_FIRST),
                    Some(v) => {
                        out.push(VALUE);
                        value_key(v, out)?;
                    }
                }
            }
        }
        Value::Record(fields) => {
            let mut inner = Vec::new();
            for (name, a) in fields {
                escape(name.as_bytes(), &mut inner);
                any_key(a, &mut inner)?;
            }
            escape(&inner, out);
        }
        Value::Any(a) => any_key(a, out)?,
    }
    Ok(())
}

fn ticks_key(t: i64) -> [u8; 8] {
    ((t as u64) ^ (1 << 63)).to_be_bytes()
}

fn graph_key(g: &GraphElement, out: &mut Vec<u8>) {
    out.extend_from_slice(&g.graph.to_be_bytes());
    out.extend_from_slice(&g.label.to_be_bytes());
    escape(&g.key, out);
}

/// Decodes a key. A `DECIMAL` gets its column's scale; floats come back canonical (+0, the canonical NaN); values
/// with a time zone come back at offset +00:00.
pub fn decode(columns: &[KeyColumn], key: &[u8]) -> Result<Vec<Option<Value>>, DecodeError> {
    let mut out = Vec::with_capacity(columns.len());
    let mut at = 0;
    for c in columns {
        let mask = if c.descending { 0xFF } else { 0x00 };
        let Some(&raw) = key.get(at) else {
            return Err(DecodeError::new(
                at,
                "key marker",
                "the key ends before this column",
            ));
        };
        let marker = raw ^ mask;
        let null = if c.nulls_last { NULL_LAST } else { NULL_FIRST };
        if marker == null {
            out.push(None);
            at += 1;
            continue;
        }
        if marker != VALUE {
            return Err(DecodeError::new(
                at,
                "key marker",
                format!("marker {marker:#04x} is not valid for this column"),
            ));
        }
        at += 1;
        let plain: Vec<u8>;
        let rest = if c.descending {
            plain = key[at..].iter().map(|b| !b).collect();
            &plain[..]
        } else {
            &key[at..]
        };
        let mut r = Reader {
            s: rest,
            at: 0,
            base: at,
        };
        // A collated TEXT key holds the sort key, not the text: it decodes to the sort key's bytes.
        let v = if c.sort_collation().is_some() && c.ty == Type::Text {
            Value::Binary(r.unescape("TEXT sort key")?)
        } else {
            r.value(&c.ty, 0)?
        };
        out.push(Some(v));
        at += r.at;
    }
    if at != key.len() {
        return Err(DecodeError::new(
            at,
            "key",
            "bytes left after the last column",
        ));
    }
    Ok(out)
}

struct Reader<'a> {
    s: &'a [u8],
    at: usize,
    base: usize,
}

impl<'a> Reader<'a> {
    fn err(&self, field: &'static str, problem: impl Into<String>) -> DecodeError {
        DecodeError::new(self.base + self.at, field, problem)
    }

    fn take(&mut self, n: usize, field: &'static str) -> Result<&'a [u8], DecodeError> {
        if self.s.len() - self.at < n {
            return Err(self.err(field, "the key ends inside a value"));
        }
        let b = &self.s[self.at..self.at + n];
        self.at += n;
        Ok(b)
    }

    fn array<const N: usize>(&mut self, field: &'static str) -> Result<[u8; N], DecodeError> {
        Ok(self.take(N, field)?.try_into().expect("length checked"))
    }

    fn byte(&mut self, field: &'static str) -> Result<u8, DecodeError> {
        Ok(self.take(1, field)?[0])
    }

    /// Reads escaped bytes up to and including the `00 01` terminator.
    fn unescape(&mut self, field: &'static str) -> Result<Vec<u8>, DecodeError> {
        let mut out = Vec::new();
        loop {
            let b = self.byte(field)?;
            if b != 0 {
                out.push(b);
                continue;
            }
            match self.byte(field)? {
                0xFF => out.push(0),
                0x01 => return Ok(out),
                e => {
                    return Err(DecodeError::new(
                        self.base + self.at - 1,
                        field,
                        format!("escape 00 {e:02x} is not valid"),
                    ));
                }
            }
        }
    }

    fn i64_ticks(&mut self, field: &'static str) -> Result<i64, DecodeError> {
        Ok((u64::from_be_bytes(self.array(field)?) ^ (1 << 63)) as i64)
    }

    fn i32_flipped(&mut self, field: &'static str) -> Result<i32, DecodeError> {
        Ok((u32::from_be_bytes(self.array(field)?) ^ (1 << 31)) as i32)
    }

    fn float<T: Ieee + PartialEq>(&mut self, field: &'static str) -> Result<T, DecodeError> {
        let start = self.at;
        let mut b = self.take(T::BYTES, field)?.to_vec();
        if b[0] & 0x80 != 0 {
            b[0] ^= 0x80;
        } else {
            b.iter_mut().for_each(|x| *x = !*x);
        }
        b.reverse();
        let v = T::from_le_bytes(&b);
        if v.to_le_bytes() != v.canonical().to_le_bytes() {
            return Err(DecodeError::new(
                self.base + start,
                field,
                "a float key is not canonical (−0 or a non-canonical NaN)",
            ));
        }
        Ok(v)
    }

    /// A `DECIMAL`'s key bytes, at `scale`, or at the fewest decimal places that hold it when `scale` is `None` (an
    /// `ANY` value in `row-key/2`).
    fn decimal(&mut self, scale: Option<u8>) -> Result<Decimal, DecodeError> {
        const FIELD: &str = "DECIMAL key";
        let start = self.at;
        let negative = match self.byte(FIELD)? {
            DECIMAL_ZERO => return Ok(Decimal::new(0, scale.unwrap_or(0)).expect("zero fits")),
            DECIMAL_POSITIVE => false,
            DECIMAL_NEGATIVE => true,
            t => {
                return Err(DecodeError::new(
                    self.base + start,
                    FIELD,
                    format!("decimal tag {t:#04x} is not valid"),
                ));
            }
        };
        let plain: Vec<u8>;
        let body = if negative {
            plain = self.s[self.at..].iter().map(|b| !b).collect();
            &plain[..]
        } else {
            &self.s[self.at..]
        };
        let (exponent, n) = ordint::decode(body, self.base + self.at, FIELD)?;
        let mut at = n;
        let mut digits = Vec::new();
        loop {
            let Some(&p) = body.get(at) else {
                return Err(DecodeError::new(
                    self.base + self.at + at,
                    FIELD,
                    "the key ends inside a decimal",
                ));
            };
            at += 1;
            match p {
                0x00 => break,
                0x01..=0x64 => {
                    digits.push((p - 1) / 10);
                    digits.push((p - 1) % 10);
                }
                _ => {
                    return Err(DecodeError::new(
                        self.base + self.at + at - 1,
                        FIELD,
                        format!("digit pair {p:#04x} is not valid"),
                    ));
                }
            }
        }
        // An odd digit count ends with a pair whose second digit is the padding 0.
        if digits.last() == Some(&0) {
            digits.pop();
        }
        let exponent = i32::try_from(exponent).map_err(|_| {
            DecodeError::new(
                self.base + start,
                FIELD,
                "the decimal exponent is out of range",
            )
        })?;
        let scale = match scale {
            Some(s) => s,
            None => {
                let places = (digits.len() as i64 - i64::from(exponent)).max(0);
                u8::try_from(places)
                    .ok()
                    .filter(|&p| p <= crate::num::decimal::MAX_PRECISION)
                    .ok_or_else(|| {
                        DecodeError::new(
                            self.base + start,
                            FIELD,
                            "the decimal has too many decimal places",
                        )
                    })?
            }
        };
        let d = Decimal::from_normalized(negative, exponent, &digits, scale)
            .map_err(|e| DecodeError::new(self.base + start, FIELD, e.to_string()))?;
        self.at += at;
        Ok(d)
    }

    fn graph_element(&mut self) -> Result<GraphElement, DecodeError> {
        let graph = u64::from_be_bytes(self.array("graph ID")?);
        let label = u32::from_be_bytes(self.array("label ID")?);
        let key = self.unescape("graph element key")?;
        Ok(GraphElement { graph, label, key })
    }

    fn any(&mut self, depth: usize) -> Result<AnyValue, DecodeError> {
        let at = self.base + self.at;
        let d = self.unescape("ANY descriptor")?;
        if d == [Type::Decimal {
            precision: 0,
            scale: 0,
        }
        .code()]
        {
            // row-key/2's DECIMAL group: the value at its fewest decimal places, as DECIMAL(38, places).
            let start = self.base + self.at;
            let v = self.decimal(None)?;
            if !v.fits_precision(crate::num::decimal::MAX_PRECISION) {
                return Err(DecodeError::new(
                    start,
                    "DECIMAL key",
                    "the value has more digits than the precision",
                ));
            }
            return Ok(AnyValue {
                ty: Type::Decimal {
                    precision: crate::num::decimal::MAX_PRECISION,
                    scale: v.scale(),
                },
                value: Box::new(Value::Decimal(v)),
            });
        }
        let (ty, n) = Type::decode_descriptor(&d, at)?;
        if n != d.len() {
            return Err(DecodeError::new(
                at,
                "ANY descriptor",
                "bytes left after the type descriptor",
            ));
        }
        if ty == Type::Any {
            return Err(DecodeError::new(
                at,
                "ANY descriptor",
                "an ANY value's type can't be ANY",
            ));
        }
        let v = self.value(&ty, depth + 1)?;
        Ok(AnyValue {
            ty,
            value: Box::new(v),
        })
    }

    /// Element entries (`01` NULL or `02` + key bytes) inside an escaped block.
    fn elements(
        &mut self,
        e: &Type,
        depth: usize,
        field: &'static str,
    ) -> Result<Vec<Option<Value>>, DecodeError> {
        let base = self.base + self.at;
        let inner = self.unescape(field)?;
        let mut r = Reader {
            s: &inner,
            at: 0,
            base,
        };
        let mut items = Vec::new();
        while r.at < inner.len() {
            match r.byte(field)? {
                ELEMENT_NULL => items.push(None),
                ELEMENT_VALUE => items.push(Some(r.value(e, depth + 1)?)),
                m => return Err(r.err(field, format!("element marker {m:#04x} is not valid"))),
            }
        }
        Ok(items)
    }

    fn value(&mut self, ty: &Type, depth: usize) -> Result<Value, DecodeError> {
        if depth > MAX_NESTING {
            return Err(self.err("key", "values are nested too deeply"));
        }
        let start = self.base + self.at;
        let range = |e: crate::ValueError| DecodeError::new(start, "key value", e.to_string());
        Ok(match ty {
            Type::Boolean => match self.byte("BOOLEAN")? {
                0 => Value::Boolean(false),
                1 => Value::Boolean(true),
                b => {
                    return Err(DecodeError::new(
                        start,
                        "BOOLEAN",
                        format!("{b:#04x} is not a boolean"),
                    ));
                }
            },
            Type::Int8 => Value::Int8((self.byte("INT8")? ^ 0x80) as i8),
            Type::Int16 => Value::Int16((u16::from_be_bytes(self.array("INT16")?) ^ 0x8000) as i16),
            Type::Int32 => Value::Int32(self.i32_flipped("INT32")?),
            Type::Int64 => Value::Int64(self.i64_ticks("INT64")?),
            Type::Int128 => {
                Value::Int128((u128::from_be_bytes(self.array("INT128")?) ^ (1 << 127)) as i128)
            }
            Type::Int256 => {
                let mut b: [u8; 32] = self.array("INT256")?;
                b[0] ^= 0x80;
                Value::Int256(I256::from_be_bytes(b))
            }
            Type::UInt8 => Value::UInt8(self.byte("UINT8")?),
            Type::UInt16 => Value::UInt16(u16::from_be_bytes(self.array("UINT16")?)),
            Type::UInt32 => Value::UInt32(u32::from_be_bytes(self.array("UINT32")?)),
            Type::UInt64 => Value::UInt64(u64::from_be_bytes(self.array("UINT64")?)),
            Type::UInt128 => Value::UInt128(u128::from_be_bytes(self.array("UINT128")?)),
            Type::UInt256 => Value::UInt256(U256::from_be_bytes(self.array("UINT256")?)),
            Type::Decimal { precision, scale } => {
                let d = self.decimal(Some(*scale))?;
                if !d.fits_precision(*precision) {
                    return Err(DecodeError::new(
                        start,
                        "DECIMAL key",
                        "the value has more digits than the precision",
                    ));
                }
                Value::Decimal(d)
            }
            Type::Float16 => Value::Float16(self.float::<F16>("FLOAT16")?),
            Type::Float32 => Value::Float32(self.float::<f32>("FLOAT32")?),
            Type::Float64 => Value::Float64(self.float::<f64>("FLOAT64")?),
            Type::Float128 => Value::Float128(self.float::<F128>("FLOAT128")?),
            Type::Float256 => Value::Float256(self.float::<F256>("FLOAT256")?),
            Type::Text => {
                let b = self.unescape("TEXT")?;
                Value::Text(
                    String::from_utf8(b)
                        .map_err(|_| DecodeError::new(start, "TEXT", "not valid UTF-8"))?,
                )
            }
            Type::Binary => Value::Binary(self.unescape("BINARY")?),
            Type::Date => Value::Date(Date::new(self.i32_flipped("DATE")?).map_err(range)?),
            Type::Time => Value::Time(Time::new(self.i64_ticks("TIME")?).map_err(range)?),
            Type::TimeTz => Value::TimeTz(
                TimeTz::new(self.i64_ticks("TIME WITH TIME ZONE")?, 0).map_err(range)?,
            ),
            Type::Timestamp => {
                Value::Timestamp(Timestamp::new(self.i64_ticks("TIMESTAMP")?).map_err(range)?)
            }
            Type::TimestampTz => Value::TimestampTz(
                TimestampTz::new(self.i64_ticks("TIMESTAMP WITH TIME ZONE")?, 0).map_err(range)?,
            ),
            Type::IntervalYm => {
                Value::IntervalYm(IntervalYm(self.i32_flipped("INTERVAL YEAR TO MONTH")?))
            }
            Type::IntervalDs => {
                Value::IntervalDs(IntervalDs(self.i64_ticks("INTERVAL DAY TO SECOND")?))
            }
            Type::Uuid => Value::Uuid(Uuid(self.array("UUID")?)),
            Type::Json | Type::Document => {
                return Err(DecodeError::new(
                    start,
                    "key",
                    format!("{ty} has no key encoding"),
                ));
            }
            Type::Hierarchy => {
                let mut components = Vec::new();
                loop {
                    if self.s.get(self.at) == Some(&0x00) {
                        self.at += 1;
                        break;
                    }
                    let (c, n) =
                        ordint::decode(&self.s[self.at..], self.base + self.at, "HIERARCHY key")?;
                    components.push(c);
                    self.at += n;
                }
                Value::Hierarchy(Hierarchy::new(components).map_err(range)?)
            }
            Type::Node => Value::Node(self.graph_element()?),
            Type::Edge => Value::Edge(self.graph_element()?),
            Type::Path => {
                let items = self.elements(&Type::Any, depth, "PATH key")?;
                let mut elements = Vec::with_capacity(items.len());
                for (i, item) in items.into_iter().enumerate() {
                    let want = if i % 2 == 0 { Type::Node } else { Type::Edge };
                    match item {
                        Some(Value::Any(a)) if a.ty == want => match *a.value {
                            Value::Node(g) | Value::Edge(g) => elements.push(g),
                            _ => unreachable!("an ANY's value has its type"),
                        },
                        _ => {
                            return Err(DecodeError::new(
                                start,
                                "PATH key",
                                "a path alternates NODE and EDGE, no NULLs",
                            ));
                        }
                    }
                }
                let v = Value::Path(elements);
                v.check(ty).map_err(range)?;
                v
            }
            Type::Array(e) => Value::Array(self.elements(e, depth, "ARRAY key")?),
            Type::Multiset(e) => {
                let items = self.elements(e, depth, "MULTISET key")?;
                if sorted_multiset(&items) != items {
                    return Err(DecodeError::new(
                        start,
                        "MULTISET key",
                        "the elements are not in key order",
                    ));
                }
                Value::Multiset(items)
            }
            Type::Row(fields) => {
                let mut values = Vec::with_capacity(fields.len());
                for (_, t) in fields {
                    match self.byte("ROW key")? {
                        NULL_FIRST => values.push(None),
                        VALUE => values.push(Some(self.value(t, depth + 1)?)),
                        m => {
                            return Err(
                                self.err("ROW key", format!("field marker {m:#04x} is not valid"))
                            );
                        }
                    }
                }
                Value::Row(values)
            }
            Type::Record => {
                let base = self.base + self.at;
                let inner = self.unescape("RECORD key")?;
                let mut r = Reader {
                    s: &inner,
                    at: 0,
                    base,
                };
                let mut fields: Vec<(String, AnyValue)> = Vec::new();
                while r.at < inner.len() {
                    let name = String::from_utf8(r.unescape("RECORD field name")?)
                        .map_err(|_| r.err("RECORD field name", "not valid UTF-8"))?;
                    if fields
                        .last()
                        .is_some_and(|(prev, _)| prev.as_bytes() >= name.as_bytes())
                    {
                        return Err(
                            r.err("RECORD field name", "field names are not sorted and unique")
                        );
                    }
                    let a = r.any(depth)?;
                    fields.push((name, a));
                }
                Value::Record(fields)
            }
            Type::Any => Value::Any(self.any(depth)?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(ty: &str, text: &str) -> Vec<u8> {
        let t = Type::parse(ty).unwrap();
        let v = Value::parse(&t, text).unwrap();
        encode(&[KeyColumn::asc(t)], &[Some(v)]).unwrap()
    }

    /// Every list is in ascending order; each key must decode back to a value with the same key.
    #[test]
    fn keys_sort_in_value_order() {
        let cases: &[(&str, &[&str])] = &[
            ("BOOLEAN", &["false", "true"]),
            ("INT8", &["-128", "-1", "0", "1", "127"]),
            (
                "INT64",
                &["-9223372036854775808", "-1", "0", "9223372036854775807"],
            ),
            (
                "INT256",
                &[
                    "-57896044618658097711785492504343953926634992332820282019728792003956564819968",
                    "-1",
                    "0",
                    "1",
                ],
            ),
            ("UINT32", &["0", "1", "4294967295"]),
            (
                "DECIMAL(38, 4)",
                &[
                    "-1000", "-10", "-1.5", "-1.05", "-1", "-0.0001", "0", "0.0001", "0.1",
                    "0.101", "0.11", "1", "1.05", "1.5", "10", "1000",
                ],
            ),
            (
                "FLOAT64",
                &[
                    "-Infinity",
                    "-1e+300",
                    "-1",
                    "-5e-324",
                    "0",
                    "5e-324",
                    "1",
                    "1e+300",
                    "Infinity",
                    "NaN",
                ],
            ),
            (
                "FLOAT16",
                &["-Infinity", "-1", "0", "0.5", "65504", "Infinity", "NaN"],
            ),
            ("INT16", &["-32768", "-1", "0", "1", "32767"]),
            (
                "INT32",
                &["-2147483648", "-256", "-1", "0", "255", "2147483647"],
            ),
            (
                "INT128",
                &[
                    "-170141183460469231731687303715884105728",
                    "-1",
                    "0",
                    "170141183460469231731687303715884105727",
                ],
            ),
            ("UINT8", &["0", "1", "128", "255"]),
            ("UINT16", &["0", "255", "256", "65535"]),
            (
                "UINT64",
                &["0", "1", "9223372036854775808", "18446744073709551615"],
            ),
            (
                "UINT128",
                &["0", "1", "340282366920938463463374607431768211455"],
            ),
            (
                "UINT256",
                &[
                    "0",
                    "1",
                    "115792089237316195423570985008687907853269984665640564039457584007913129639935",
                ],
            ),
            (
                "FLOAT32",
                &[
                    "-Infinity",
                    "-1",
                    "-1e-45",
                    "0",
                    "1e-45",
                    "1",
                    "3e+38",
                    "Infinity",
                    "NaN",
                ],
            ),
            (
                "FLOAT128",
                &[
                    "-Infinity",
                    "-1e+4000",
                    "-1",
                    "0",
                    "1e-4000",
                    "0.5",
                    "1",
                    "Infinity",
                    "NaN",
                ],
            ),
            (
                "FLOAT256",
                &[
                    "-Infinity",
                    "-1e+78000",
                    "-1",
                    "0",
                    "1e-78000",
                    "1",
                    "Infinity",
                    "NaN",
                ],
            ),
            (
                "TIME",
                &[
                    "00:00:00",
                    "00:00:00.0000001",
                    "12:00:00",
                    "23:59:59.9999999",
                ],
            ),
            (
                "TIMESTAMP",
                &[
                    "0001-01-01 00:00:00",
                    "1969-12-31 23:59:59.9999999",
                    "1970-01-01 00:00:00",
                    "9999-12-31 23:59:59.9999999",
                ],
            ),
            (
                "INTERVAL DAY TO SECOND",
                &[
                    "-1 00:00:00",
                    "0 00:00:00",
                    "0 00:00:00.0000001",
                    "1 02:03:04",
                ],
            ),
            (
                "EDGE",
                &[
                    "EDGE(1, 1, \\x)",
                    "EDGE(1, 1, \\x00)",
                    "EDGE(1, 2, \\x)",
                    "EDGE(2, 0, \\x)",
                ],
            ),
            (
                "TEXT",
                &["", "\u{0}", "\u{0}\u{0}", "a", "a\u{0}", "ab", "b", "é"],
            ),
            ("BINARY", &["\\x", "\\x00", "\\x0000", "\\x01", "\\xff"]),
            (
                "DATE",
                &["0001-01-01", "1969-12-31", "2026-12-09", "9999-12-31"],
            ),
            (
                "TIMESTAMP WITH TIME ZONE",
                &[
                    "2026-12-09 10:00:00+05:00",
                    "2026-12-09 06:00:00+00:00",
                    "2026-12-09 02:00:00-05:00",
                ],
            ),
            (
                "TIME WITH TIME ZONE",
                &[
                    "00:00:00+00:00",
                    "01:00:00+00:30",
                    "01:00:00+02:00",
                    "23:30:00+00:00",
                ],
            ),
            ("INTERVAL YEAR TO MONTH", &["-1-0", "-0-1", "0-0", "1-2"]),
            (
                "UUID",
                &[
                    "00000000-0000-0000-0000-000000000000",
                    "017f22e2-79b0-7cc3-98c4-dc0c0c07398f",
                    "ffffffff-ffff-ffff-ffff-ffffffffffff",
                ],
            ),
            (
                "HIERARCHY",
                &["/", "/-1/", "/1/", "/1/1/", "/1/4.1/", "/1/5/", "/3/"],
            ),
            (
                "NODE",
                &[
                    "NODE(1, 1, \\x)",
                    "NODE(1, 1, \\x00)",
                    "NODE(1, 2, \\x)",
                    "NODE(2, 0, \\x)",
                ],
            ),
            (
                "INT32 ARRAY",
                &[
                    "ARRAY[]",
                    "ARRAY[NULL]",
                    "ARRAY[-1]",
                    "ARRAY[0]",
                    "ARRAY[0, NULL]",
                    "ARRAY[0, 1]",
                    "ARRAY[1]",
                ],
            ),
            (
                "TEXT ARRAY",
                &[
                    "ARRAY[]",
                    "ARRAY['']",
                    "ARRAY['', '']",
                    "ARRAY['a']",
                    "ARRAY['a', 'b']",
                    "ARRAY['ab']",
                ],
            ),
            (
                "INT32 MULTISET",
                &[
                    "MULTISET[]",
                    "MULTISET[NULL]",
                    "MULTISET[1, 1]",
                    "MULTISET[1, 2]",
                    "MULTISET[2]",
                ],
            ),
            (
                "ROW(a INT32, b TEXT)",
                &[
                    "ROW(NULL, NULL)",
                    "ROW(NULL, 'a')",
                    "ROW(1, NULL)",
                    "ROW(1, 'a')",
                    "ROW(2, '')",
                ],
            ),
            (
                "RECORD",
                &[
                    "RECORD{}",
                    "RECORD{a: INT32 1}",
                    "RECORD{a: INT32 2}",
                    "RECORD{a: TEXT 'x'}",
                    "RECORD{b: INT32 0}",
                ],
            ),
            ("ANY", &["INT32 -1", "INT32 5", "INT64 0", "TEXT ''"]),
            (
                "PATH",
                &[
                    "PATH[NODE(1, 1, \\x01)]",
                    "PATH[NODE(1, 1, \\x01), EDGE(1, 2, \\x), NODE(1, 1, \\x02)]",
                    "PATH[NODE(1, 1, \\x02)]",
                ],
            ),
        ];
        for (ty, values) in cases {
            let t = Type::parse(ty).unwrap();
            let keys: Vec<Vec<u8>> = values.iter().map(|v| key(ty, v)).collect();
            for (i, w) in keys.windows(2).enumerate() {
                assert!(w[0] < w[1], "{ty}: {} < {}", values[i], values[i + 1]);
            }
            for (k, text) in keys.iter().zip(*values) {
                let back = decode(&[KeyColumn::asc(t.clone())], k)
                    .unwrap_or_else(|e| panic!("{ty} {text}: {e}"));
                assert_eq!(
                    &encode(&[KeyColumn::asc(t.clone())], &back).unwrap(),
                    k,
                    "{ty} {text}"
                );
            }
        }
    }

    #[test]
    fn equal_values_have_one_key() {
        assert_eq!(key("DECIMAL(10, 1)", "1.0"), key("DECIMAL(10, 1)", "1.0"));
        let one_1 = Value::Decimal(Decimal::parse("1.0").unwrap());
        let one_2 = Value::Decimal(Decimal::parse("1.00").unwrap());
        assert_eq!(sql_eq(&one_1, &one_2), Some(true));
        assert_eq!(
            sql_eq(&Value::Float64(-0.0), &Value::Float64(0.0)),
            Some(true)
        );
        assert_eq!(
            sql_eq(&Value::Float64(f64::NAN), &Value::Float64(-f64::NAN)),
            Some(true)
        );
        let a = Value::parse(&Type::TimestampTz, "2026-12-09 10:00:00+01:00").unwrap();
        let b = Value::parse(&Type::TimestampTz, "2026-12-09 09:00:00+00:00").unwrap();
        assert_eq!(sql_eq(&a, &b), Some(true));
        assert_eq!(
            sql_eq(&Value::Json("1".into()), &Value::Json("1".into())),
            None
        );
        let m1 = Value::parse(&Type::parse("INT32 MULTISET").unwrap(), "MULTISET[2, 1]").unwrap();
        let m2 = Value::parse(&Type::parse("INT32 MULTISET").unwrap(), "MULTISET[1, 2]").unwrap();
        assert_eq!(sql_eq(&m1, &m2), Some(true));
    }

    #[test]
    fn collated_text_keys() {
        let sv = Collation::resolve("sv").unwrap();
        let col = |desc: bool| KeyColumn {
            ty: Type::Text,
            descending: desc,
            nulls_last: false,
            collation: Some(sv.clone()),
        };
        let k = |c: &KeyColumn, s: &str| {
            encode(std::slice::from_ref(c), &[Some(Value::Text(s.into()))]).unwrap()
        };
        // Swedish: z < å < ä < ö, the reverse of UTF-8 byte order for z and å.
        let words = ["zebra", "\u{E5}l", "\u{E4}ng", "\u{F6}ra"];
        for w in words.windows(2) {
            assert!(k(&col(false), w[0]) < k(&col(false), w[1]), "{w:?}");
            assert!(k(&col(true), w[0]) > k(&col(true), w[1]), "{w:?}");
        }
        // The key is VALUE, the escaped sort key, then 00 01; it decodes to the sort key's bytes.
        let key = k(&col(false), "\u{E5}l");
        let sort = sv.sort_key("\u{E5}l").unwrap();
        assert_eq!(key[0], VALUE);
        assert_eq!(&key[1..key.len() - 2], &sort[..]);
        assert_eq!(&key[key.len() - 2..], &[0, 1]);
        assert_eq!(
            decode(&[col(false)], &key).unwrap(),
            vec![Some(Value::Binary(sort))]
        );
        assert_eq!(decode(&[col(true)], &k(&col(true), "x")).unwrap().len(), 1);
        // Equal under the collation, different bytes.
        let ci = Collation::resolve("Latin1_General_CI_AI").unwrap();
        let (a, b) = (
            Value::Text("R\u{E9}sum\u{E9}".into()),
            Value::Text("resume".into()),
        );
        assert_eq!(sql_eq_collated(&a, &b, &ci), Some(true));
        assert_eq!(sql_eq(&a, &b), Some(false));
        assert_eq!(
            sql_cmp_collated(&Value::Text("z".into()), &Value::Text("\u{E5}".into()), &sv),
            Some(Ordering::Less)
        );
        // A binary collation keeps the UTF-8 bytes; a collation on another type is an error.
        let bin = KeyColumn {
            collation: Some(Collation::resolve("Latin1_General_BIN2").unwrap()),
            ..col(false)
        };
        assert_eq!(
            k(&bin, "ab"),
            encode(
                &[KeyColumn::asc(Type::Text)],
                &[Some(Value::Text("ab".into()))]
            )
            .unwrap()
        );
        let int = KeyColumn {
            ty: Type::Int32,
            ..col(false)
        };
        assert!(encode(&[int], &[Some(Value::Int32(1))]).is_err());
    }

    #[test]
    fn directions_and_null_placement() {
        let cols = [
            KeyColumn {
                ty: Type::Int32,
                descending: true,
                nulls_last: false,
                collation: None,
            },
            KeyColumn {
                ty: Type::Text,
                descending: false,
                nulls_last: true,
                collation: None,
            },
        ];
        let k = |a: Option<i32>, b: Option<&str>| {
            encode(
                &cols,
                &[a.map(Value::Int32), b.map(|s| Value::Text(s.into()))],
            )
            .unwrap()
        };
        // DESC: larger first; the inverted NULL-first marker 0xFF sorts after every value.
        assert!(k(Some(5), None) < k(Some(1), None));
        assert!(k(Some(1), None) < k(None, None));
        // NULLs last on the second column.
        assert!(k(Some(1), Some("z")) < k(Some(1), None));
        for key in [k(Some(5), Some("a\u{0}")), k(None, None), k(Some(-1), None)] {
            let back = decode(&cols, &key).unwrap();
            assert_eq!(encode(&cols, &back).unwrap(), key);
        }
    }

    #[test]
    fn decoded_values_follow_the_spec() {
        let t = Type::Decimal {
            precision: 10,
            scale: 2,
        };
        let k = key("DECIMAL(10, 2)", "1.50");
        assert_eq!(
            decode(&[KeyColumn::asc(t)], &k).unwrap()[0],
            Some(Value::Decimal(Decimal::parse("1.50").unwrap()))
        );
        let k = key("TIMESTAMP WITH TIME ZONE", "2026-12-09 10:00:00+01:00");
        let back = decode(&[KeyColumn::asc(Type::TimestampTz)], &k).unwrap();
        assert_eq!(
            back[0].as_ref().unwrap().to_text(),
            "2026-12-09 09:00:00+00:00"
        );
    }

    #[test]
    fn bad_keys_are_rejected() {
        let int = [KeyColumn::asc(Type::Int32)];
        assert!(decode(&int, &[0x01, 0x80, 0x00]).is_err()); // short
        assert!(decode(&int, &[0x03]).is_err()); // marker
        assert!(decode(&int, &[0x02]).is_err()); // NULL-last marker on a NULL-first column
        assert!(decode(&int, &[0x01, 0x80, 0, 0, 0, 0]).is_err()); // left over
        let text = [KeyColumn::asc(Type::Text)];
        assert!(decode(&text, &[0x01, b'a', 0x00, 0x02]).is_err()); // bad escape
        assert!(decode(&text, &[0x01, 0xFF, 0x00, 0x01]).is_err()); // not UTF-8
        let f = [KeyColumn::asc(Type::Float64)];
        let mut neg_zero = vec![0x01];
        neg_zero.extend_from_slice(&[0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]); // −0, inverted
        assert!(decode(&f, &neg_zero).is_err());
        let d = [KeyColumn::asc(Type::Decimal {
            precision: 38,
            scale: 0,
        })];
        assert!(decode(&d, &[0x01, 0x16, 0x81, 0x01, 0x0B, 0x00]).is_ok()); // 0.1 × 10^1 = 1
        assert!(decode(&d, &[0x01, 0x16, 0x81, 0x01, 0x01, 0x00]).is_err()); // digits 0,0: trailing zero
        assert!(decode(&d, &[0x01, 0x17]).is_err());
        assert!(decode(&[KeyColumn::asc(Type::Json)], &[0x01]).is_err());
    }
}
