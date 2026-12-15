//! `row-record/1` and `row-record/2`: how a row is stored (CrossDB-Storage-Format, "row-record/1" and
//! "row-record/2"). Version 2 (DB 18 decisions 188 and 191) differs only in `DOCUMENT` and `JSON` values, whose
//! bytes start with a form byte: 1 inline (a [`docbin`](crate::docbin) image, or the JSON text), 2 overflow (a
//! pointer to a chain of `DOC` pages, top-level columns only). [`encode`] and [`decode`] keep writing and reading
//! version 1; [`encode_stored`] and [`decode_stored`] write version 2 and read both.
//!
//! A version-1 FixedVar record, after
//! SQL Server's row layout: fixed-width columns at fixed offsets, then an offset array for the variable-width
//! columns ([Pages and extents architecture guide](https://learn.microsoft.com/en-us/sql/relational-databases/pages-and-extents-architecture-guide),
//! "Rows"). Integers are little-endian. The schema gives the column types; the record does not repeat them.

use crossdb_prims::crc32c::crc32c;

use crate::docbin;
use crate::document::{Document, validate_json};
use crate::error::{DecodeError, ValueError};
use crate::hierarchy::Hierarchy;
use crate::num::{Decimal, F16, F128, F256, I256, Ieee, U256};
use crate::time::{Date, IntervalDs, IntervalYm, Time, TimeTz, Timestamp, TimestampTz};
use crate::ty::{MAX_NESTING, Type};
use crate::uuid::Uuid;
use crate::value::{AnyValue, GraphElement, Value};

/// The record version [`encode`] writes.
pub const VERSION: u8 = 1;
/// The record version [`encode_stored`] writes (decision 188).
pub const VERSION_2: u8 = 2;
const HEADER: usize = 8;
/// A version-2 `DOCUMENT` or `JSON` value stored inline.
pub const FORM_INLINE: u8 = 1;
/// A version-2 `DOCUMENT` or `JSON` value stored in a `DOC` page chain.
pub const FORM_OVERFLOW: u8 = 2;
/// An overflow value's bytes after its form byte: first page, length and CRC.
const OVERFLOW_LEN: usize = 20;

/// Where an overflowed value is: the raw ID of its first `DOC` page, its stored bytes' length and their `crc32c/1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Overflowed {
    pub first: u64,
    pub len: u64,
    pub crc: u32,
}

fn is_doc(t: &Type) -> bool {
    matches!(t, Type::Document | Type::Json)
}

/// A version-2 value's form-1 bytes after the form byte: the `doc-binary/1` image or the JSON text.
fn inline_bytes(v: &Value) -> Vec<u8> {
    match v {
        Value::Document(d) => docbin::encode(d),
        Value::Json(t) => t.as_bytes().to_vec(),
        _ => unreachable!("only DOCUMENT and JSON have forms"),
    }
}

/// Encodes a row as a `row-record/2` record (decisions 188 and 194). Every value is inline when the record then takes
/// at most `max_len` bytes. Otherwise top-level `DOCUMENT` and `JSON` values move to overflow one at a time, each time
/// the one with the most form-1 bytes still inline (the first on a tie), until the record fits or no inline value is
/// longer than an overflow body. `store` writes an overflowed value's stored bytes to a `DOC` page chain and returns
/// the first page's raw ID; the record keeps the pointer (form 2). The result may still be longer than `max_len`;
/// the caller refuses it.
pub fn encode_stored(
    types: &[Type],
    values: &[Option<Value>],
    schema_version: u32,
    max_len: usize,
    store: &mut dyn FnMut(&[u8]) -> Result<u64, ValueError>,
) -> Result<Vec<u8>, ValueError> {
    let n = check_row(types, values)?;
    let mut raw: Vec<Option<Vec<u8>>> = vec![None; types.len()];
    // Each top-level DOCUMENT or JSON value's form-1 bytes after the form byte, while it is inline.
    let mut inline: Vec<Option<Vec<u8>>> = types
        .iter()
        .zip(values)
        .map(|(t, v)| v.as_ref().filter(|_| is_doc(t)).map(inline_bytes))
        .collect();
    loop {
        let mut out = Vec::new();
        write_record(
            types,
            values,
            schema_version,
            n,
            VERSION_2,
            Some(&raw),
            &mut out,
        );
        if out.len() <= max_len {
            return Ok(out);
        }
        // The largest inline value that is longer than an overflow body; the first on a tie.
        let mut pick: Option<usize> = None;
        for (i, b) in inline.iter().enumerate() {
            if let Some(b) = b
                && b.len() > OVERFLOW_LEN
                && pick.is_none_or(|p| b.len() > inline[p].as_ref().map_or(0, Vec::len))
            {
                pick = Some(i);
            }
        }
        let Some(i) = pick else {
            return Ok(out);
        };
        let bytes = inline[i].take().expect("picked an inline value");
        let first = store(&bytes)?;
        let mut o = Vec::with_capacity(1 + OVERFLOW_LEN);
        o.push(FORM_OVERFLOW);
        o.extend_from_slice(&first.to_le_bytes());
        o.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        o.extend_from_slice(&crc32c(&bytes).to_le_bytes());
        raw[i] = Some(o);
    }
}

/// Checks a row's values against its types; returns the column count.
fn check_row(types: &[Type], values: &[Option<Value>]) -> Result<u16, ValueError> {
    if types.len() != values.len() {
        return Err(ValueError::TypeMismatch {
            expected: format!("{} columns", types.len()),
            found: format!("{} values", values.len()),
        });
    }
    let n = u16::try_from(types.len()).map_err(|_| ValueError::OutOfRange {
        ty: "row",
        reason: "a row has at most 65,535 columns",
    })?;
    for (t, v) in types.iter().zip(values) {
        if let Some(v) = v {
            v.check(t)?;
        }
    }
    Ok(n)
}

/// Encodes a row. Each value is checked against its column's type.
pub fn encode(
    types: &[Type],
    values: &[Option<Value>],
    schema_version: u32,
) -> Result<Vec<u8>, ValueError> {
    let n = check_row(types, values)?;
    let mut out = Vec::new();
    write_record(types, values, schema_version, n, VERSION, None, &mut out);
    Ok(out)
}

fn write_record(
    types: &[Type],
    values: &[Option<Value>],
    schema_version: u32,
    n: u16,
    version: u8,
    raw: Option<&[Option<Vec<u8>>]>,
    out: &mut Vec<u8>,
) {
    let start = out.len();
    out.push(version);
    out.push(0);
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&schema_version.to_le_bytes());
    let refs: Vec<(&Type, Option<&Value>)> = types
        .iter()
        .zip(values.iter().map(Option::as_ref))
        .collect();
    write_body(&refs, start, version, raw, out);
}

/// Pads `out` with zeros until its length from `start` is a multiple of `align`.
fn pad(out: &mut Vec<u8>, start: usize, align: usize) {
    while !(out.len() - start).is_multiple_of(align) {
        out.push(0);
    }
}

/// The body shared by records and element blocks: null bitmap, fixed part, offset array, variable part, padding.
/// Alignment is counted from `start`, the structure's first byte.
/// `raw`, when given, holds bytes that replace a column's encoding (a version-2 overflow pointer).
fn write_body(
    columns: &[(&Type, Option<&Value>)],
    start: usize,
    version: u8,
    raw: Option<&[Option<Vec<u8>>]>,
    out: &mut Vec<u8>,
) {
    let n = columns.len();
    let bitmap_at = out.len();
    out.resize(bitmap_at + n.div_ceil(8), 0);
    for (i, (_, v)) in columns.iter().enumerate() {
        if v.is_none() {
            out[bitmap_at + i / 8] |= 1 << (i % 8);
        }
    }
    pad(out, start, 8);
    for (t, v) in columns {
        if let Some(w) = t.fixed_width() {
            pad(out, start, w.min(8));
            match v {
                Some(v) => write_fixed(v, out),
                None => out.resize(out.len() + w, 0),
            }
        }
    }
    pad(out, start, 8);
    let var_types: Vec<&Type> = columns
        .iter()
        .filter(|(t, _)| t.fixed_width().is_none())
        .map(|(t, _)| *t)
        .collect();
    let vars: Vec<(usize, Option<&Value>)> = columns
        .iter()
        .enumerate()
        .filter(|(_, (t, _))| t.fixed_width().is_none())
        .map(|(c, (_, v))| (c, *v))
        .collect();
    let offsets_at = out.len();
    out.resize(offsets_at + 8 * vars.len(), 0);
    let data_at = out.len();
    for (i, (c, v)) in vars.iter().enumerate() {
        if let Some(bytes) = raw.and_then(|r| r[*c].as_ref()) {
            out.extend_from_slice(bytes);
        } else if let Some(v) = v {
            write_variable(v, var_types[i], version, out);
        }
        let end = (out.len() - data_at) as u64;
        out[offsets_at + 8 * i..offsets_at + 8 * i + 8].copy_from_slice(&end.to_le_bytes());
    }
    pad(out, start, 8);
}

fn write_fixed(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Boolean(b) => out.push(*b as u8),
        Value::Int8(x) => out.extend_from_slice(&x.to_le_bytes()),
        Value::Int16(x) => out.extend_from_slice(&x.to_le_bytes()),
        Value::Int32(x) => out.extend_from_slice(&x.to_le_bytes()),
        Value::Int64(x) => out.extend_from_slice(&x.to_le_bytes()),
        Value::Int128(x) => out.extend_from_slice(&x.to_le_bytes()),
        Value::Int256(x) => out.extend_from_slice(&x.to_le_bytes()),
        Value::UInt8(x) => out.push(*x),
        Value::UInt16(x) => out.extend_from_slice(&x.to_le_bytes()),
        Value::UInt32(x) => out.extend_from_slice(&x.to_le_bytes()),
        Value::UInt64(x) => out.extend_from_slice(&x.to_le_bytes()),
        Value::UInt128(x) => out.extend_from_slice(&x.to_le_bytes()),
        Value::UInt256(x) => out.extend_from_slice(&x.to_le_bytes()),
        Value::Decimal(d) => out.extend_from_slice(&d.coefficient().to_le_bytes()),
        Value::Float16(x) => out.extend_from_slice(&Ieee::to_le_bytes(*x)),
        Value::Float32(x) => out.extend_from_slice(&Ieee::to_le_bytes(*x)),
        Value::Float64(x) => out.extend_from_slice(&Ieee::to_le_bytes(*x)),
        Value::Float128(x) => out.extend_from_slice(&Ieee::to_le_bytes(*x)),
        Value::Float256(x) => out.extend_from_slice(&Ieee::to_le_bytes(*x)),
        Value::Date(d) => out.extend_from_slice(&d.day().to_le_bytes()),
        Value::Time(t) => out.extend_from_slice(&t.ticks().to_le_bytes()),
        Value::Timestamp(t) => out.extend_from_slice(&t.ticks().to_le_bytes()),
        Value::IntervalDs(i) => out.extend_from_slice(&i.0.to_le_bytes()),
        Value::IntervalYm(i) => out.extend_from_slice(&i.0.to_le_bytes()),
        Value::TimeTz(t) => {
            out.extend_from_slice(&t.ticks().to_le_bytes());
            out.extend_from_slice(&t.offset().to_le_bytes());
            out.extend_from_slice(&[0; 6]);
        }
        Value::TimestampTz(t) => {
            out.extend_from_slice(&t.utc().to_le_bytes());
            out.extend_from_slice(&t.offset().to_le_bytes());
            out.extend_from_slice(&[0; 6]);
        }
        Value::Uuid(u) => out.extend_from_slice(&u.0),
        _ => unreachable!("{} is variable-width", v.kind()),
    }
}

/// An element block: `u32` m, 4 reserved bytes, then a body of m columns of one type.
fn write_block(ty: &Type, items: &[Option<&Value>], version: u8, out: &mut Vec<u8>) {
    let start = out.len();
    out.extend_from_slice(&(items.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    let columns: Vec<(&Type, Option<&Value>)> = items.iter().map(|v| (ty, *v)).collect();
    write_body(&columns, start, version, None, out);
}

fn write_any(a: &AnyValue, version: u8, out: &mut Vec<u8>) {
    let start = out.len();
    let d = a.ty.descriptor();
    out.extend_from_slice(&(d.len() as u32).to_le_bytes());
    out.extend_from_slice(&d);
    pad(out, start, 8);
    if a.ty.fixed_width().is_some() {
        write_fixed(&a.value, out);
    } else {
        write_variable(&a.value, &a.ty, version, out);
    }
}

fn write_graph(g: &GraphElement, out: &mut Vec<u8>) {
    out.extend_from_slice(&g.graph.to_le_bytes());
    out.extend_from_slice(&g.label.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&g.key);
}

/// A variable-width value of type `t` (the type gives a block's element type and a row's field types).
fn write_variable(v: &Value, t: &Type, version: u8, out: &mut Vec<u8>) {
    match (v, t) {
        (Value::Json(_) | Value::Document(_), _) if version == VERSION_2 => {
            out.push(FORM_INLINE);
            out.extend_from_slice(&inline_bytes(v));
        }
        (Value::Text(s) | Value::Json(s), _) => out.extend_from_slice(s.as_bytes()),
        (Value::Binary(b), _) => out.extend_from_slice(b),
        (Value::Document(d), _) => d.encode(out),
        (Value::Hierarchy(h), _) => h.encode(out),
        (Value::Node(g) | Value::Edge(g), _) => write_graph(g, out),
        (Value::Path(elements), _) => {
            let anys: Vec<Value> = elements
                .iter()
                .enumerate()
                .map(|(i, g)| {
                    let (ty, value) = if i % 2 == 0 {
                        (Type::Node, Value::Node(g.clone()))
                    } else {
                        (Type::Edge, Value::Edge(g.clone()))
                    };
                    Value::Any(AnyValue {
                        ty,
                        value: Box::new(value),
                    })
                })
                .collect();
            let items: Vec<Option<&Value>> = anys.iter().map(Some).collect();
            write_block(&Type::Any, &items, version, out);
        }
        (Value::Array(items), Type::Array(e)) => write_block(
            e,
            &items.iter().map(Option::as_ref).collect::<Vec<_>>(),
            version,
            out,
        ),
        (Value::Multiset(items), Type::Multiset(e)) => {
            let sorted = crate::key::sorted_multiset(items);
            write_block(
                e,
                &sorted.iter().map(Option::as_ref).collect::<Vec<_>>(),
                version,
                out,
            );
        }
        (Value::Row(values), Type::Row(fields)) => {
            let types: Vec<Type> = fields.iter().map(|(_, t)| t.clone()).collect();
            write_record(&types, values, 0, fields.len() as u16, version, None, out);
        }
        (Value::Record(fields), _) => {
            out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
            out.extend_from_slice(&[0; 4]);
            let names: Vec<Value> = fields.iter().map(|(n, _)| Value::Text(n.clone())).collect();
            write_block(
                &Type::Text,
                &names.iter().map(Some).collect::<Vec<_>>(),
                version,
                out,
            );
            let anys: Vec<Value> = fields.iter().map(|(_, a)| Value::Any(a.clone())).collect();
            write_block(
                &Type::Any,
                &anys.iter().map(Some).collect::<Vec<_>>(),
                version,
                out,
            );
        }
        (Value::Any(a), _) => write_any(a, version, out),
        _ => unreachable!(
            "{} is not a variable-width value of {t}; values are checked first",
            v.kind()
        ),
    }
}

/// Encodes one value as its `row-record/1` value bytes: the fixed-width bytes of a fixed-width type, or the
/// variable-width bytes of any other type (CrossDB-Storage-Format, "Fixed-width values" and "Variable-width values").
/// These are the bytes the C ABI carries for a parameter or a result value (DB 27, JAM-754). The value is checked
/// against `ty` first.
pub fn encode_value(ty: &Type, value: &Value) -> Result<Vec<u8>, ValueError> {
    value.check(ty)?;
    let mut out = Vec::new();
    if ty.fixed_width().is_some() {
        write_fixed(value, &mut out);
    } else {
        write_variable(value, ty, VERSION, &mut out);
    }
    Ok(out)
}

/// Decodes one value of `ty` from its `row-record/1` value bytes, all of `input`, checking them as a record's
/// decoder does. The inverse of [`encode_value`].
pub fn decode_value(ty: &Type, input: &[u8]) -> Result<Value, DecodeError> {
    let d = Dec {
        s: input,
        base: 0,
        version: VERSION,
        overflow: None,
    };
    match ty.fixed_width() {
        Some(w) if input.len() != w => Err(d.err(
            0,
            "value",
            format!("{ty} takes {w} bytes, but {} were given", input.len()),
        )),
        Some(_) => d.fixed(ty, 0),
        None => d.variable(ty, 0),
    }
}

/// Decodes a record of `types`, version 1 or 2. Returns its schema version and its values. A version-2 overflow
/// value is an error here: reading it needs its `DOC` pages ([`decode_stored`]).
pub fn decode(types: &[Type], input: &[u8]) -> Result<(u32, Vec<Option<Value>>), DecodeError> {
    let mut r = Dec {
        s: input,
        base: 0,
        version: VERSION,
        overflow: None,
    };
    let (version, values) = r.record(types, 0)?;
    Ok((version, values))
}

/// Decodes a record of `types`, version 1 or 2, reading each overflow value through `fetch`, which returns the
/// stored bytes of the chain an [`Overflowed`] names. Rejects an overflow value of at most 20 stored bytes (inline it
/// would take no more than its pointer; decision 194) and a fetched chain whose length or CRC differs.
pub fn decode_stored(
    types: &[Type],
    input: &[u8],
    fetch: &mut dyn FnMut(Overflowed) -> Result<Vec<u8>, DecodeError>,
) -> Result<(u32, Vec<Option<Value>>), DecodeError> {
    let pending = std::cell::RefCell::new(Vec::new());
    let mut r = Dec {
        s: input,
        base: 0,
        version: VERSION,
        overflow: Some(&pending),
    };
    let (schema, mut values) = r.record(types, 0)?;
    for (i, at, o) in pending.into_inner() {
        if o.len <= OVERFLOW_LEN as u64 {
            return Err(DecodeError::new(
                at,
                "overflow",
                "an overflowed value would fit inline",
            ));
        }
        let bytes = fetch(o)?;
        if bytes.len() as u64 != o.len || crc32c(&bytes) != o.crc {
            return Err(DecodeError::new(
                at,
                "overflow",
                "the DOC chain's bytes do not match the pointer's length and CRC",
            ));
        }
        let d = Dec {
            s: &bytes,
            base: 0,
            version: VERSION_2,
            overflow: None,
        };
        values[i] = Some(d.form_inline(&types[i])?);
    }
    Ok((schema, values))
}

/// The overflow values found while decoding: column, offset and pointer.
type Pending = std::cell::RefCell<Vec<(usize, usize, Overflowed)>>;

struct Dec<'a> {
    s: &'a [u8],
    base: usize,
    /// The version of the record being decoded, set by its header.
    version: u8,
    /// Where top-level overflow values go; `None` when they are an error.
    overflow: Option<&'a Pending>,
}

fn le<const N: usize>(b: &[u8], at: usize) -> [u8; N] {
    b[at..at + N].try_into().expect("length checked")
}

impl<'a> Dec<'a> {
    fn err(&self, at: usize, field: &'static str, problem: impl Into<String>) -> DecodeError {
        DecodeError::new(self.base + at, field, problem)
    }

    fn need(&self, at: usize, n: usize, field: &'static str) -> Result<(), DecodeError> {
        if self.s.len() < at || self.s.len() - at < n {
            return Err(self.err(at, field, "the input ends early"));
        }
        Ok(())
    }

    fn zeros(&self, from: usize, to: usize, field: &'static str) -> Result<(), DecodeError> {
        self.need(from, to - from, field)?;
        match self.s[from..to].iter().position(|&b| b != 0) {
            Some(i) => Err(self.err(from + i, field, "a reserved or padding byte is not zero")),
            None => Ok(()),
        }
    }

    fn sub(&self, from: usize, to: usize) -> Dec<'a> {
        Dec {
            s: &self.s[from..to],
            base: self.base + from,
            version: self.version,
            overflow: self.overflow,
        }
    }

    /// A version-2 value's form-1 bytes after the form byte, all of `self.s`.
    fn form_inline(&self, t: &Type) -> Result<Value, DecodeError> {
        match t {
            Type::Document => Ok(Value::Document(docbin::decode(self.s, self.base)?)),
            _ => {
                let text = std::str::from_utf8(self.s)
                    .map_err(|e| self.err(e.valid_up_to(), "JSON", "not valid UTF-8"))?;
                validate_json(text).map_err(|e| self.err(0, "JSON", e.to_string()))?;
                Ok(Value::Json(text.to_owned()))
            }
        }
    }

    /// A whole record (all of the input).
    fn record(
        &mut self,
        types: &[Type],
        depth: usize,
    ) -> Result<(u32, Vec<Option<Value>>), DecodeError> {
        self.need(0, HEADER, "record header")?;
        if self.s[0] != VERSION && self.s[0] != VERSION_2 {
            return Err(self.err(
                0,
                "record version",
                format!("version {} is not 1 or 2", self.s[0]),
            ));
        }
        if depth > 0 && self.s[0] != self.version {
            return Err(self.err(
                0,
                "record version",
                "a nested row's version differs from its record's",
            ));
        }
        self.version = self.s[0];
        self.zeros(1, 2, "record header")?;
        let n = u16::from_le_bytes(le(self.s, 2)) as usize;
        if n != types.len() {
            return Err(self.err(
                2,
                "column count",
                format!("{n} columns, the schema has {}", types.len()),
            ));
        }
        let version = u32::from_le_bytes(le(self.s, 4));
        let refs: Vec<&Type> = types.iter().collect();
        let (values, end) = self.body(&refs, 0, HEADER, depth)?;
        if end != self.s.len() {
            return Err(self.err(end, "record", "bytes left after the record"));
        }
        Ok((version, values))
    }

    /// A body starting at `at`, aligned from `start`. Returns the values and where the body ends.
    fn body(
        &self,
        types: &[&Type],
        start: usize,
        at: usize,
        depth: usize,
    ) -> Result<(Vec<Option<Value>>, usize), DecodeError> {
        if depth > MAX_NESTING {
            return Err(self.err(at, "record", "values are nested too deeply"));
        }
        let n = types.len();
        let align = |pos: usize, a: usize| start + (pos - start).div_ceil(a) * a;
        let bitmap = at;
        let bitmap_len = n.div_ceil(8);
        self.need(bitmap, bitmap_len, "null bitmap")?;
        let is_null = |i: usize| self.s[bitmap + i / 8] & (1 << (i % 8)) != 0;
        if !n.is_multiple_of(8) && self.s[bitmap + bitmap_len - 1] >> (n % 8) != 0 {
            return Err(self.err(
                bitmap + bitmap_len - 1,
                "null bitmap",
                "a bit past the last column is set",
            ));
        }
        let mut pos = align(bitmap + bitmap_len, 8);
        self.zeros(bitmap + bitmap_len, pos, "null bitmap padding")?;
        let mut values: Vec<Option<Value>> = vec![None; n];
        for (i, t) in types.iter().enumerate() {
            let Some(w) = t.fixed_width() else { continue };
            let slot = align(pos, w.min(8));
            self.zeros(pos, slot, "fixed part padding")?;
            self.need(slot, w, "fixed column")?;
            if is_null(i) {
                self.zeros(slot, slot + w, "NULL column slot")?;
            } else {
                values[i] = Some(self.fixed(t, slot)?);
            }
            pos = slot + w;
        }
        let offsets = align(pos, 8);
        self.zeros(pos, offsets, "fixed part padding")?;
        let vars: Vec<usize> = (0..n)
            .filter(|&i| types[i].fixed_width().is_none())
            .collect();
        self.need(offsets, 8 * vars.len(), "offset array")?;
        let data = offsets + 8 * vars.len();
        let mut prev = 0usize;
        for (k, &i) in vars.iter().enumerate() {
            let end = u64::from_le_bytes(le(self.s, offsets + 8 * k));
            let end = usize::try_from(end)
                .ok()
                .filter(|&e| e >= prev && e <= self.s.len() - data)
                .ok_or_else(|| {
                    self.err(
                        offsets + 8 * k,
                        "offset array",
                        "an offset decreases or runs past the input",
                    )
                })?;
            if is_null(i) {
                if end != prev {
                    return Err(self.err(
                        offsets + 8 * k,
                        "offset array",
                        "a NULL column has a length",
                    ));
                }
            } else if self.version == VERSION_2
                && depth == 0
                && start == 0
                && is_doc(types[i])
                && self.s.get(data + prev) == Some(&FORM_OVERFLOW)
            {
                let at = data + prev;
                let Some(pending) = self.overflow else {
                    return Err(self.err(
                        at,
                        "overflow",
                        "an overflowed value needs its DOC pages to be read",
                    ));
                };
                if end - prev != 1 + OVERFLOW_LEN {
                    return Err(self.err(at, "overflow", "an overflow pointer is not 20 bytes"));
                }
                let b = &self.s[at + 1..at + 1 + OVERFLOW_LEN];
                pending.borrow_mut().push((
                    i,
                    self.base + at,
                    Overflowed {
                        first: u64::from_le_bytes(le(b, 0)),
                        len: u64::from_le_bytes(le(b, 8)),
                        crc: u32::from_le_bytes(le(b, 16)),
                    },
                ));
            } else {
                values[i] = Some(
                    self.sub(data + prev, data + end)
                        .variable(types[i], depth)?,
                );
            }
            prev = end;
        }
        let end = align(data + prev, 8);
        self.zeros(data + prev, end, "record padding")?;
        Ok((values, end))
    }

    fn fixed(&self, t: &Type, at: usize) -> Result<Value, DecodeError> {
        let b = &self.s[at..];
        let bad = |e: ValueError| self.err(at, "fixed column", e.to_string());
        Ok(match t {
            Type::Boolean => match b[0] {
                0 => Value::Boolean(false),
                1 => Value::Boolean(true),
                x => return Err(self.err(at, "BOOLEAN", format!("{x:#04x} is not a boolean"))),
            },
            Type::Int8 => Value::Int8(b[0] as i8),
            Type::Int16 => Value::Int16(i16::from_le_bytes(le(b, 0))),
            Type::Int32 => Value::Int32(i32::from_le_bytes(le(b, 0))),
            Type::Int64 => Value::Int64(i64::from_le_bytes(le(b, 0))),
            Type::Int128 => Value::Int128(i128::from_le_bytes(le(b, 0))),
            Type::Int256 => Value::Int256(I256::from_le_bytes(le(b, 0))),
            Type::UInt8 => Value::UInt8(b[0]),
            Type::UInt16 => Value::UInt16(u16::from_le_bytes(le(b, 0))),
            Type::UInt32 => Value::UInt32(u32::from_le_bytes(le(b, 0))),
            Type::UInt64 => Value::UInt64(u64::from_le_bytes(le(b, 0))),
            Type::UInt128 => Value::UInt128(u128::from_le_bytes(le(b, 0))),
            Type::UInt256 => Value::UInt256(U256::from_le_bytes(le(b, 0))),
            Type::Decimal { precision, scale } => {
                let d = Decimal::new(i128::from_le_bytes(le(b, 0)), *scale).map_err(bad)?;
                if !d.fits_precision(*precision) {
                    return Err(self.err(
                        at,
                        "DECIMAL",
                        "the value has more digits than the precision",
                    ));
                }
                Value::Decimal(d)
            }
            Type::Float16 => Value::Float16(F16::from_le_bytes(&b[..2])),
            Type::Float32 => Value::Float32(<f32 as Ieee>::from_le_bytes(&b[..4])),
            Type::Float64 => Value::Float64(<f64 as Ieee>::from_le_bytes(&b[..8])),
            Type::Float128 => Value::Float128(F128::from_le_bytes(&b[..16])),
            Type::Float256 => Value::Float256(F256::from_le_bytes(&b[..32])),
            Type::Date => Value::Date(Date::new(i32::from_le_bytes(le(b, 0))).map_err(bad)?),
            Type::Time => Value::Time(Time::new(i64::from_le_bytes(le(b, 0))).map_err(bad)?),
            Type::Timestamp => {
                Value::Timestamp(Timestamp::new(i64::from_le_bytes(le(b, 0))).map_err(bad)?)
            }
            Type::IntervalDs => Value::IntervalDs(IntervalDs(i64::from_le_bytes(le(b, 0)))),
            Type::IntervalYm => Value::IntervalYm(IntervalYm(i32::from_le_bytes(le(b, 0)))),
            Type::TimeTz | Type::TimestampTz => {
                self.zeros(at + 10, at + 16, "time zone reserved bytes")?;
                let ticks = i64::from_le_bytes(le(b, 0));
                let offset = i16::from_le_bytes(le(b, 8));
                if *t == Type::TimeTz {
                    Value::TimeTz(TimeTz::new(ticks, offset).map_err(bad)?)
                } else {
                    Value::TimestampTz(TimestampTz::new(ticks, offset).map_err(bad)?)
                }
            }
            Type::Uuid => Value::Uuid(Uuid(le(b, 0))),
            _ => unreachable!("{t} is variable-width"),
        })
    }

    /// An element block at `at`: returns its items and where it ends.
    fn block(
        &self,
        ty: &Type,
        at: usize,
        depth: usize,
    ) -> Result<(Vec<Option<Value>>, usize), DecodeError> {
        self.need(at, 8, "element block")?;
        let m = u32::from_le_bytes(le(self.s, at)) as usize;
        self.zeros(at + 4, at + 8, "element block")?;
        // Each element takes at least one bitmap bit, so a count past 8 × the bytes left is malformed.
        if m / 8 > self.s.len() - at {
            return Err(self.err(
                at,
                "element block",
                "the element count is larger than the input",
            ));
        }
        let types = vec![ty; m];
        self.body(&types, at, at + 8, depth + 1)
    }

    fn any(&self, depth: usize) -> Result<AnyValue, DecodeError> {
        self.need(0, 4, "ANY")?;
        let d = u32::from_le_bytes(le(self.s, 0)) as usize;
        self.need(4, d, "ANY descriptor")?;
        let (ty, n) = Type::decode_descriptor(&self.s[4..4 + d], self.base + 4)?;
        if n != d {
            return Err(self.err(
                4 + n,
                "ANY descriptor",
                "bytes left after the type descriptor",
            ));
        }
        if ty == Type::Any {
            return Err(self.err(4, "ANY descriptor", "an ANY value's type can't be ANY"));
        }
        let value_at = (4 + d).div_ceil(8) * 8;
        self.zeros(4 + d, value_at, "ANY padding")?;
        let v = match ty.fixed_width() {
            Some(w) => {
                self.need(value_at, w, "ANY value")?;
                if self.s.len() != value_at + w {
                    return Err(self.err(value_at + w, "ANY value", "bytes left after the value"));
                }
                self.fixed(&ty, value_at)?
            }
            None => self.sub(value_at, self.s.len()).variable(&ty, depth + 1)?,
        };
        Ok(AnyValue {
            ty,
            value: Box::new(v),
        })
    }

    fn graph(&self, field: &'static str) -> Result<GraphElement, DecodeError> {
        self.need(0, 16, field)?;
        self.zeros(12, 16, field)?;
        Ok(GraphElement {
            graph: u64::from_le_bytes(le(self.s, 0)),
            label: u32::from_le_bytes(le(self.s, 8)),
            key: self.s[16..].to_vec(),
        })
    }

    /// A variable-width value: all of `self.s`.
    fn variable(&self, t: &Type, depth: usize) -> Result<Value, DecodeError> {
        let s = self.s;
        let whole_block = |ty: &Type| -> Result<Vec<Option<Value>>, DecodeError> {
            let (items, end) = self.block(ty, 0, depth)?;
            if end != s.len() {
                return Err(self.err(end, "element block", "bytes left after the block"));
            }
            Ok(items)
        };
        if self.version == VERSION_2 && is_doc(t) {
            return match s.first() {
                Some(&FORM_INLINE) => self.sub(1, s.len()).form_inline(t),
                Some(&FORM_OVERFLOW) => {
                    Err(self.err(0, "overflow", "only a top-level column can be overflowed"))
                }
                _ => Err(self.err(0, "form", "the form byte is not 1 or 2")),
            };
        }
        let v = match t {
            Type::Text => {
                Value::Text(String::from_utf8(s.to_vec()).map_err(|e| {
                    self.err(e.utf8_error().valid_up_to(), "TEXT", "not valid UTF-8")
                })?)
            }
            Type::Binary => Value::Binary(s.to_vec()),
            Type::Json => {
                let text = std::str::from_utf8(s)
                    .map_err(|e| self.err(e.valid_up_to(), "JSON", "not valid UTF-8"))?;
                validate_json(text).map_err(|e| self.err(0, "JSON", e.to_string()))?;
                Value::Json(text.to_owned())
            }
            Type::Document => Value::Document(Document::decode(s, self.base)?),
            Type::Hierarchy => Value::Hierarchy(Hierarchy::decode(s, self.base)?),
            Type::Node => Value::Node(self.graph("NODE")?),
            Type::Edge => Value::Edge(self.graph("EDGE")?),
            Type::Path => {
                let items = whole_block(&Type::Any)?;
                let mut elements = Vec::with_capacity(items.len());
                for (i, item) in items.into_iter().enumerate() {
                    let want = if i % 2 == 0 { Type::Node } else { Type::Edge };
                    match item {
                        Some(Value::Any(a)) if a.ty == want => match *a.value {
                            Value::Node(g) | Value::Edge(g) => elements.push(g),
                            _ => unreachable!("an ANY's value has its type"),
                        },
                        _ => {
                            return Err(self.err(
                                0,
                                "PATH",
                                "a path alternates NODE and EDGE, no NULLs",
                            ));
                        }
                    }
                }
                if elements.len() % 2 == 0 {
                    return Err(self.err(0, "PATH", "a path has an odd number of elements"));
                }
                Value::Path(elements)
            }
            Type::Array(e) => Value::Array(whole_block(e)?),
            Type::Multiset(e) => {
                let items = whole_block(e)?;
                if crate::key::sorted_multiset(&items) != items {
                    return Err(self.err(0, "MULTISET", "the elements are not in key order"));
                }
                Value::Multiset(items)
            }
            Type::Row(fields) => {
                let types: Vec<Type> = fields.iter().map(|(_, t)| t.clone()).collect();
                let mut sub = Dec {
                    s,
                    base: self.base,
                    version: self.version,
                    overflow: None,
                };
                let (version, values) = sub.record(&types, depth + 1)?;
                if version != 0 {
                    return Err(self.err(4, "ROW", "a nested row's schema version is 0"));
                }
                Value::Row(values)
            }
            Type::Record => {
                self.need(0, 8, "RECORD")?;
                let m = u32::from_le_bytes(le(s, 0)) as usize;
                self.zeros(4, 8, "RECORD")?;
                let (names, names_end) = self.block(&Type::Text, 8, depth)?;
                let (anys, end) = self.block(&Type::Any, names_end, depth)?;
                if end != s.len() {
                    return Err(self.err(end, "RECORD", "bytes left after the fields"));
                }
                if names.len() != m || anys.len() != m {
                    return Err(self.err(0, "RECORD", "the field count does not match the blocks"));
                }
                let mut fields: Vec<(String, AnyValue)> = Vec::with_capacity(m);
                for (name, a) in names.into_iter().zip(anys) {
                    let (Some(Value::Text(name)), Some(Value::Any(a))) = (name, a) else {
                        return Err(self.err(8, "RECORD", "a RECORD has no NULL names or fields"));
                    };
                    if fields
                        .last()
                        .is_some_and(|(prev, _)| prev.as_bytes() >= name.as_bytes())
                    {
                        return Err(self.err(8, "RECORD", "field names are not sorted and unique"));
                    }
                    fields.push((name, a));
                }
                Value::Record(fields)
            }
            Type::Any => Value::Any(self.any(depth)?),
            _ => unreachable!("{t} is fixed-width"),
        };
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(types: &[&str], texts: &[Option<&str>]) -> (Vec<Type>, Vec<Option<Value>>) {
        let types: Vec<Type> = types.iter().map(|t| Type::parse(t).unwrap()).collect();
        let values = types
            .iter()
            .zip(texts)
            .map(|(t, v)| v.map(|v| Value::parse(t, v).unwrap()))
            .collect();
        (types, values)
    }

    fn doc_row(json: &str) -> (Vec<Type>, Vec<Option<Value>>) {
        let types = vec![Type::Int32, Type::Document, Type::Json, Type::Text];
        let values = vec![
            Some(Value::Int32(7)),
            Some(Value::Document(Document::parse(json).unwrap())),
            Some(Value::Json(json.to_string())),
            None,
        ];
        (types, values)
    }

    /// An in-memory `DOC` chain store for the overflow tests.
    #[derive(Default)]
    struct Chains(std::collections::BTreeMap<u64, Vec<u8>>);

    impl Chains {
        fn store(&mut self, bytes: &[u8]) -> Result<u64, ValueError> {
            let id = 100 + self.0.len() as u64;
            self.0.insert(id, bytes.to_vec());
            Ok(id)
        }
        fn fetch(&self, o: Overflowed) -> Result<Vec<u8>, DecodeError> {
            self.0
                .get(&o.first)
                .cloned()
                .ok_or_else(|| DecodeError::new(0, "overflow", "no such chain"))
        }
    }

    #[test]
    fn version_2_stores_documents_inline_with_a_form_byte() {
        let (types, values) = doc_row("{\"b\": [1, 2], \"a\": \"x\"}");
        let mut never = |_: &[u8]| -> Result<u64, ValueError> { panic!("inline") };
        let bytes = encode_stored(&types, &values, 3, 4096, &mut never).unwrap();
        assert_eq!(bytes[0], VERSION_2);
        assert_eq!(decode(&types, &bytes).unwrap(), (3, values.clone()));
        let mut none = |_: Overflowed| -> Result<Vec<u8>, DecodeError> { panic!("inline") };
        assert_eq!(
            decode_stored(&types, &bytes, &mut none).unwrap(),
            (3, values.clone())
        );
        // The JSON column keeps its text as received.
        let json = "{ \"b\" : [1,2], \"a\":\"x\" }";
        let (_, mut v) = doc_row(json);
        v[2] = Some(Value::Json(json.to_string()));
        let bytes = encode_stored(&types, &v, 3, 4096, &mut never).unwrap();
        assert_eq!(
            decode(&types, &bytes).unwrap().1[2],
            Some(Value::Json(json.into()))
        );
        // Version 1 records are unchanged and still read.
        let v1 = encode(&types, &values, 3).unwrap();
        assert_eq!(v1[0], VERSION);
        assert_eq!(decode(&types, &v1).unwrap(), (3, values));
    }

    #[test]
    fn large_documents_overflow_and_are_read_through_their_chain() {
        let big = format!("[{}]", vec!["\"0123456789\""; 40].join(","));
        let (types, values) = doc_row(&big);
        let mut chains = Chains::default();
        let bytes = encode_stored(&types, &values, 1, 64, &mut |b| chains.store(b)).unwrap();
        assert_eq!(chains.0.len(), 2, "the DOCUMENT and the JSON column");
        assert!(bytes.len() < 128);
        // Without the pages, an overflow value can't be read.
        assert!(decode(&types, &bytes).is_err());
        let got = decode_stored(&types, &bytes, &mut |o| chains.fetch(o)).unwrap();
        assert_eq!(got, (1, values));
        // A pointer to a value of at most 20 stored bytes is rejected (decision 194).
        let mut ptr = vec![FORM_OVERFLOW];
        ptr.extend_from_slice(&100u64.to_le_bytes());
        let at = bytes.windows(9).position(|w| w == ptr).unwrap();
        let mut short = bytes.clone();
        short[at + 9..at + 17].copy_from_slice(&20u64.to_le_bytes());
        assert!(decode_stored(&types, &short, &mut |o| chains.fetch(o)).is_err());
        // A chain whose bytes changed fails the CRC.
        let first = *chains.0.keys().next().unwrap();
        chains.0.get_mut(&first).unwrap()[5] ^= 1;
        assert!(decode_stored(&types, &bytes, &mut |o| chains.fetch(o)).is_err());
    }

    #[test]
    fn the_largest_values_overflow_first_until_the_record_fits() {
        // Two JSON columns of 300 and 200 bytes, and a DOCUMENT of 200: all inline fits 1,024 bytes.
        let types = vec![Type::Json, Type::Document, Type::Json];
        let text = |n: usize| format!("\"{}\"", "x".repeat(n - 2));
        let values = vec![
            Some(Value::Json(text(200))),
            Some(Value::Document(Document::String("d".repeat(194)))),
            Some(Value::Json(text(300))),
        ];
        let mut chains = Chains::default();
        let all = encode_stored(&types, &values, 0, 1024, &mut |b| chains.store(b)).unwrap();
        assert!(chains.0.is_empty());
        // Just under that: only the 300-byte column moves.
        let mut chains = Chains::default();
        let one =
            encode_stored(&types, &values, 0, all.len() - 1, &mut |b| chains.store(b)).unwrap();
        assert_eq!(chains.0.len(), 1);
        assert_eq!(chains.0[&100].len(), 300);
        assert!(one.len() < all.len());
        // Smaller still: the two 200-byte values tie (the document is 200 form-1 bytes too), and the first column
        // moves next.
        let mut chains = Chains::default();
        encode_stored(&types, &values, 0, one.len() - 1, &mut |b| chains.store(b)).unwrap();
        assert_eq!(chains.0.len(), 2);
        assert_eq!(chains.0[&101], text(200).into_bytes());
        // Nothing fits in 10 bytes: every value moves, and the record is returned for the caller to refuse.
        let mut chains = Chains::default();
        let rest = encode_stored(&types, &values, 0, 10, &mut |b| chains.store(b)).unwrap();
        assert_eq!(chains.0.len(), 3);
        assert!(rest.len() > 10);
        let got = decode_stored(&types, &rest, &mut |o| chains.fetch(o)).unwrap();
        assert_eq!(got.1, values);
        // A value of at most 20 bytes never moves.
        let small = vec![Some(Value::Json(text(20))), None, None];
        let mut never = |_: &[u8]| -> Result<u64, ValueError> { panic!("inline") };
        encode_stored(&types, &small, 0, 1, &mut never).unwrap();
    }

    #[test]
    fn version_2_rejects_bad_forms_and_nested_overflow() {
        let (types, values) = doc_row("[1]");
        let mut never = |_: &[u8]| -> Result<u64, ValueError> { panic!("inline") };
        let bytes = encode_stored(&types, &values, 0, 4096, &mut never).unwrap();
        let at = bytes
            .windows(2)
            .position(|w| w == [FORM_INLINE, docbin::VERSION])
            .unwrap();
        let mut bad = bytes.clone();
        bad[at] = 3;
        assert!(decode(&types, &bad).is_err());
        // A DOCUMENT inside an array is a value, never overflowed.
        let arr = vec![Type::Array(Box::new(Type::Document))];
        let mut v = encode_stored(
            &arr,
            &[Some(Value::Array(vec![Some(Value::Document(
                Document::Null,
            ))]))],
            0,
            4096,
            &mut never,
        )
        .unwrap();
        // The element's bytes: form 1, doc-binary version 1, null.
        let p = v
            .windows(3)
            .rposition(|w| w == [FORM_INLINE, docbin::VERSION, 0])
            .unwrap();
        v[p] = FORM_OVERFLOW;
        assert!(decode(&arr, &v).is_err());
    }

    #[test]
    fn single_values_round_trip() {
        for (ty, text) in [
            ("INT32", "-7"),
            ("DECIMAL(10,2)", "12.34"),
            ("TEXT", "héllo"),
            ("TIMESTAMP WITH TIME ZONE", "2026-12-11T10:00:00+02:00"),
            ("INT64 ARRAY", "ARRAY[1, NULL, 3]"),
        ] {
            let ty = Type::parse(ty).expect("type");
            let v = Value::parse(&ty, text).expect("value");
            let bytes = encode_value(&ty, &v).expect("encodes");
            assert_eq!(decode_value(&ty, &bytes).expect("decodes"), v, "{ty}");
        }
        let int = Type::Int32;
        assert_eq!(
            encode_value(&int, &Value::Int32(5)).expect("encodes"),
            5i32.to_le_bytes()
        );
        assert!(decode_value(&int, &[1, 2, 3]).is_err());
        assert!(encode_value(&int, &Value::Int64(5)).is_err());
    }

    #[test]
    fn rows_round_trip() {
        let (types, values) = row(
            &[
                "BOOLEAN",
                "INT16",
                "TEXT",
                "DECIMAL(10, 2)",
                "UUID",
                "INT32 ARRAY",
                "ROW(a INT8, b TEXT)",
                "RECORD",
                "ANY",
                "FLOAT16",
                "TIMESTAMP WITH TIME ZONE",
                "PATH",
                "HIERARCHY",
                "DOCUMENT",
                "JSON",
                "INT32 MULTISET",
                "INT256",
                "TEXT ARRAY",
                "DATE",
            ],
            &[
                Some("true"),
                Some("-2"),
                Some("héllo"),
                Some("-12.50"),
                None,
                Some("ARRAY[1, NULL, 3]"),
                Some("ROW(NULL, 'x')"),
                Some("RECORD{a: INT32 1, b: TEXT 'x'}"),
                Some("DECIMAL(5, 1) 1.5"),
                Some("0.5"),
                Some("2026-12-09 10:00:00+01:00"),
                Some("PATH[NODE(1, 7, \\x01), EDGE(1, 9, \\x), NODE(1, 7, \\x02)]"),
                Some("/1/4.1/"),
                Some("{\"a\":[1,2]}"),
                Some("{\"b\": 1}"),
                Some("MULTISET[3, NULL, 1]"),
                Some("-1"),
                Some("ARRAY[NULL, NULL]"),
                None,
            ],
        );
        let bytes = encode(&types, &values, 7).unwrap();
        assert_eq!(bytes.len() % 8, 0);
        let (version, back) = decode(&types, &bytes).unwrap();
        assert_eq!(version, 7);
        for ((t, a), b) in types.iter().zip(&values).zip(&back) {
            let a = a.as_ref().map(Value::to_text);
            let b = b.as_ref().map(Value::to_text);
            assert_eq!(a, b, "{t}");
        }
        // Encoding the decoded row gives the same bytes: the format is canonical.
        assert_eq!(encode(&types, &back, 7).unwrap(), bytes);
    }

    #[test]
    fn the_layout_matches_the_spec() {
        let (types, values) = row(&["INT8", "TEXT", "INT64"], &[Some("1"), Some("ab"), None]);
        let bytes = encode(&types, &values, 3).unwrap();
        #[rustfmt::skip]
        let expected = [
            1, 0, 3, 0, 3, 0, 0, 0,            // version, reserved, 3 columns, schema version 3
            0b100, 0, 0, 0, 0, 0, 0, 0,        // column 2 is NULL
            1, 0, 0, 0, 0, 0, 0, 0,            // INT8 1, padding to the INT64's 8-byte alignment
            0, 0, 0, 0, 0, 0, 0, 0,            // INT64 NULL: zeros
            2, 0, 0, 0, 0, 0, 0, 0,            // TEXT ends at 2
            b'a', b'b', 0, 0, 0, 0, 0, 0,      // the text, padding
        ];
        assert_eq!(bytes, expected);
    }

    #[test]
    fn malformed_records_are_rejected() {
        let (types, values) = row(&["INT8", "TEXT", "INT64"], &[Some("1"), Some("ab"), None]);
        let good = encode(&types, &values, 3).unwrap();
        let flip = |i: usize, b: u8| {
            let mut x = good.clone();
            x[i] = b;
            x
        };
        let cases = [
            flip(0, 3),           // version
            flip(1, 1),           // reserved
            flip(2, 4),           // column count
            flip(8, 0b1100), // bit past n... column 3 is the INT64, so 0b1100 marks TEXT NULL with a length
            flip(8, 0b1000_0100), // bit past n
            flip(9, 1),      // bitmap padding
            flip(17, 1),     // fixed padding
            flip(24, 1),     // NULL slot
            flip(32, 9),     // offset past the input
            flip(42, 1),     // trailing padding
            good[..40].to_vec(), // short
        ];
        for (i, c) in cases.iter().enumerate() {
            assert!(decode(&types, c).is_err(), "case {i}");
        }
        let mut long = good.clone();
        long.extend_from_slice(&[0; 8]);
        assert!(decode(&types, &long).is_err());
        // Invalid values.
        let (t, v) = row(&["BOOLEAN", "TEXT"], &[Some("true"), Some("a")]);
        let mut b = encode(&t, &v, 0).unwrap();
        b[16] = 2;
        assert!(decode(&t, &b).is_err());
        let mut b = encode(&t, &v, 0).unwrap();
        b[32] = 0xFF;
        assert!(decode(&t, &b).is_err());
    }

    #[test]
    fn values_are_checked_before_encoding() {
        let t = [Type::Decimal {
            precision: 3,
            scale: 1,
        }];
        assert!(
            encode(
                &t,
                &[Some(Value::Decimal(Decimal::parse("1.50").unwrap()))],
                0
            )
            .is_err()
        );
        assert!(encode(&t, &[Some(Value::Int32(1))], 0).is_err());
        assert!(encode(&t, &[], 0).is_err());
    }
}
