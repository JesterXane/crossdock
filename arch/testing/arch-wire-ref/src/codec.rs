//! The reference codec: cxw and JSON straight from the model (decision 25). It shares only the varint, tag and
//! bounded-reader primitives (`arch_wire::cxw`) and the scalar text forms (`arch_wire::text`) with `arch-wire`; the
//! record, list, map, optional, enum and reply rules are written again here, independently of `arch_wire::codec`.

use arch_idl::{Model, Scalar};
use arch_json::{Number, Value};
use arch_wire::cxw::{MAX_DEPTH, MAX_ITEMS, Reader, WireType, Writer, unzigzag, zigzag};
use arch_wire::text;
use arch_wire::{Code, Error};

use crate::ty::{self, FieldTy, Ty};
use crate::value::{Head, Reply, Top, V};

fn err(code: Code, what: impl Into<String>) -> Error {
    Error::new(code, what)
}

fn wire(t: &Ty) -> WireType {
    match t {
        Ty::Scalar(Scalar::Float32) => WireType::I32,
        Ty::Scalar(Scalar::Float64) => WireType::I64,
        Ty::Scalar(Scalar::Text | Scalar::Binary | Scalar::Uuid) => WireType::Len,
        Ty::Scalar(_) | Ty::Enum(..) => WireType::Varint,
        Ty::Decimal(p, _) if *p > 18 => WireType::Len,
        Ty::Decimal(..) => WireType::Varint,
        Ty::Record(_) | Ty::List(_) | Ty::Map(..) | Ty::Optional(_) => WireType::Len,
    }
}

fn packs(t: &Ty) -> bool {
    wire(t) != WireType::Len
}

/// The writer's key order: numbers by value, false first, text by UTF-8 bytes, uuid by bytes, date by day.
fn key_order(a: &V, b: &V) -> std::cmp::Ordering {
    match (a, b) {
        (V::Int(x), V::Int(y)) => x.cmp(y),
        (V::Bool(x), V::Bool(y)) => x.cmp(y),
        (V::Text(x), V::Text(y)) => x.as_bytes().cmp(y.as_bytes()),
        (V::Uuid(x), V::Uuid(y)) => x.cmp(y),
        (V::Date(x), V::Date(y)) => x.cmp(y),
        _ => panic!("not map keys: {a:?}, {b:?}"),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Writing

/// The cxw message of a top-level value.
pub fn encode(model: &Model, top: &Top) -> Result<Vec<u8>, Error> {
    let mut w = Writer::new();
    match top {
        Top::Record(r, v) => write_fields(model, &mut w, &ty::fields(model, r), v)?,
        Top::Request(m, v) => write_fields(model, &mut w, &m.params, v)?,
        Top::Reply(_, Reply::Stream) => {}
        Top::Reply(m, Reply::Value(v)) => write_field(model, &mut w, 1, &m.result, present(v))?,
        Top::Reply(m, Reply::Error(v)) => write_field(
            model,
            &mut w,
            2,
            m.error.as_ref().expect("an error"),
            Some(v),
        )?,
    }
    Ok(w.into_bytes())
}

fn present(v: &V) -> Option<&V> {
    if *v == V::Absent { None } else { Some(v) }
}

fn write_fields(model: &Model, w: &mut Writer, fields: &[FieldTy], v: &V) -> Result<(), Error> {
    let V::Record(vals) = v else {
        panic!("not a record: {v:?}")
    };
    for f in fields {
        let fv = vals.iter().find(|(n, _)| *n == f.number).map(|(_, v)| v);
        write_field(model, w, f.number, &f.ty, fv)?;
    }
    Ok(())
}

fn nested(w: &mut Writer, f: impl FnOnce(&mut Writer) -> Result<(), Error>) -> Result<(), Error> {
    let mut inner = Writer::new();
    f(&mut inner)?;
    w.bytes(inner.as_bytes());
    Ok(())
}

/// Writes field `n` of type `t`; `v` is `None` for an absent optional field.
fn write_field(model: &Model, w: &mut Writer, n: u32, t: &Ty, v: Option<&V>) -> Result<(), Error> {
    match t {
        Ty::Optional(inner) => match v {
            None | Some(V::Absent) => Ok(()),
            Some(v) if inner.is_collection() => {
                w.tag(n, WireType::Len);
                nested(w, |w| write_field(model, w, 1, inner, Some(v)))
            }
            Some(v) => write_field(model, w, n, inner, Some(v)),
        },
        Ty::List(e) => {
            let Some(V::List(items)) = v else {
                panic!("not a list: {v:?}")
            };
            if items.is_empty() {
                return Ok(());
            }
            if packs(e) {
                w.tag(n, WireType::Len);
                nested(w, |w| {
                    items.iter().try_for_each(|x| write_one(model, w, e, x))
                })
            } else {
                for x in items {
                    w.tag(n, WireType::Len);
                    write_one(model, w, e, x)?;
                }
                Ok(())
            }
        }
        Ty::Map(k, val) => {
            let Some(V::Map(entries)) = v else {
                panic!("not a map: {v:?}")
            };
            let mut sorted: Vec<&(V, V)> = entries.iter().collect();
            sorted.sort_by(|a, b| key_order(&a.0, &b.0));
            for (kv, vv) in sorted {
                w.tag(n, WireType::Len);
                nested(w, |w| {
                    write_field(model, w, 1, k, Some(kv))?;
                    write_field(model, w, 2, val, present(vv))
                })?;
            }
            Ok(())
        }
        t => {
            let v = v.expect("a required field's value");
            w.tag(n, wire(t));
            write_one(model, w, t, v)
        }
    }
}

fn pow10(p: u8) -> i128 {
    10i128.pow(u32::from(p))
}

/// Minimal big-endian two's complement.
fn twos(v: i128) -> Vec<u8> {
    let b = v.to_be_bytes();
    let mut i = 0;
    while i < 15 && ((b[i] == 0 && b[i + 1] & 0x80 == 0) || (b[i] == 0xff && b[i + 1] & 0x80 != 0))
    {
        i += 1;
    }
    b[i..].to_vec()
}

/// Writes one value after its tag.
fn write_one(model: &Model, w: &mut Writer, t: &Ty, v: &V) -> Result<(), Error> {
    match (t, v) {
        (Ty::Scalar(Scalar::Boolean), V::Bool(b)) => w.varint(u64::from(*b)),
        (Ty::Scalar(Scalar::Int8 | Scalar::Int16 | Scalar::Int32 | Scalar::Int64), V::Int(n)) => {
            w.varint(zigzag(*n as i64))
        }
        (Ty::Scalar(_), V::Int(n)) => w.varint(*n as u64),
        (_, V::F32(b)) => w.fixed32(*b),
        (_, V::F64(b)) => w.fixed64(*b),
        (Ty::Decimal(p, _), V::Dec(u)) => {
            if u.unsigned_abs() >= pow10(*p).unsigned_abs() {
                return Err(err(Code::OutOfRange, "a decimal over its precision"));
            }
            if *p > 18 {
                w.bytes(&twos(*u));
            } else {
                w.varint(zigzag(*u as i64));
            }
        }
        (_, V::Text(s)) => w.bytes(s.as_bytes()),
        (_, V::Bin(b)) => w.bytes(b),
        (_, V::Uuid(u)) => w.bytes(u),
        (_, V::Date(d)) => w.varint(*d as u64),
        (_, V::Time(t)) | (_, V::Instant(t)) => w.varint(*t as u64),
        (_, V::Duration(t)) => w.varint(zigzag(*t)),
        (Ty::Enum(..), V::Enum(n)) => w.varint(*n),
        (Ty::Record(r), v) => {
            let fields = ty::fields(model, r);
            nested(w, |w| write_fields(model, w, &fields, v))?;
        }
        // A list item that is a list or map, or an item of list<T?>: an implicit record, field 1.
        (Ty::List(_) | Ty::Map(..) | Ty::Optional(_), v) => {
            nested(w, |w| write_field(model, w, 1, t, present(v)))?
        }
        (t, v) => panic!("value {v:?} does not match type {t:?}"),
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Reading

/// Reads a cxw message as `head`.
pub fn decode(model: &Model, head: &Head, bytes: &[u8]) -> Result<Top, Error> {
    let mut r = Reader::new(bytes);
    Ok(match head {
        Head::Record(rr) => Top::Record(
            rr.clone(),
            read_fields(model, &ty::fields(model, rr), &mut r)?,
        ),
        Head::Request(m) => Top::Request(m.clone(), read_fields(model, &m.params, &mut r)?),
        Head::Reply(m) => Top::Reply(m.clone(), read_reply(model, m, &mut r)?),
    })
}

/// What a field's occurrences have given so far.
#[derive(Debug, Default)]
struct Slot {
    seen: bool,
    one: Option<V>,
    items: Vec<V>,
    entries: Vec<(V, V)>,
}

fn read_fields(model: &Model, fields: &[FieldTy], r: &mut Reader<'_>) -> Result<V, Error> {
    let mut slots: Vec<Slot> = fields.iter().map(|_| Slot::default()).collect();
    while let Some((n, wt)) = r.next_field()? {
        match fields.iter().position(|f| f.number == n) {
            Some(i) => read_field(model, &fields[i].ty, n, wt, &mut slots[i], r)?,
            None => r.skip(wt)?,
        }
    }
    let mut out = Vec::new();
    for (f, s) in fields.iter().zip(slots) {
        if let Some(v) = finish(&f.ty, f.number, s)? {
            out.push((f.number, v));
        }
    }
    Ok(V::Record(out))
}

/// The field's value, `None` for an absent optional field.
fn finish(t: &Ty, n: u32, s: Slot) -> Result<Option<V>, Error> {
    Ok(match t {
        Ty::Optional(_) => s.one,
        Ty::List(_) => Some(V::List(s.items)),
        Ty::Map(..) => Some(V::Map(s.entries)),
        _ => Some(
            s.one
                .ok_or_else(|| err(Code::MissingField, format!("required field {n} is missing")))?,
        ),
    })
}

fn expect(r: &Reader<'_>, n: u32, got: WireType, want: WireType) -> Result<(), Error> {
    if got == want {
        Ok(())
    } else {
        Err(r.error(
            Code::WrongWireType,
            format!("field {n}: {} where {} goes", got.name(), want.name()),
        ))
    }
}

fn read_field(
    model: &Model,
    t: &Ty,
    n: u32,
    wt: WireType,
    s: &mut Slot,
    r: &mut Reader<'_>,
) -> Result<(), Error> {
    match t {
        Ty::Optional(inner) if inner.is_collection() => {
            expect(r, n, wt, WireType::Len)?;
            if s.seen {
                return Err(r.error(Code::RepeatedField, format!("field {n} is repeated")));
            }
            let v = read_wrapped(model, inner, r)?;
            s.seen = true;
            s.one = Some(v);
        }
        Ty::Optional(inner) => {
            expect(r, n, wt, wire(inner))?;
            if s.seen {
                return Err(r.error(Code::RepeatedField, format!("field {n} is repeated")));
            }
            let v = match read_one(model, inner, r) {
                Ok(v) => Some(v),
                Err(e) if e.code == Code::UnknownEnum && matches!(**inner, Ty::Enum(..)) => None,
                Err(e) => return Err(e),
            };
            s.seen = true;
            s.one = v;
        }
        Ty::List(e) => {
            expect(r, n, wt, WireType::Len)?;
            if packs(e) {
                let mut p = r.packed()?;
                while !p.at_end() {
                    if s.items.len() == MAX_ITEMS {
                        return Err(r.error(Code::TooManyItems, "too many items"));
                    }
                    s.items.push(read_one(model, e, &mut p)?);
                }
            } else {
                if s.items.len() == MAX_ITEMS {
                    return Err(r.error(Code::TooManyItems, "too many items"));
                }
                s.items.push(read_one(model, e, r)?);
            }
        }
        Ty::Map(k, val) => {
            expect(r, n, wt, WireType::Len)?;
            if s.entries.len() == MAX_ITEMS {
                return Err(r.error(Code::TooManyItems, "too many entries"));
            }
            let mut e = r.nested()?;
            let (mut ks, mut vs) = (Slot::default(), Slot::default());
            while let Some((en, ewt)) = e.next_field()? {
                match en {
                    1 => read_field(model, k, 1, ewt, &mut ks, &mut e)?,
                    2 => read_field(model, val, 2, ewt, &mut vs, &mut e)?,
                    _ => e.skip(ewt)?,
                }
            }
            let key = finish(k, 1, ks)?.expect("a key is required");
            let value = finish(val, 2, vs)?.unwrap_or(V::Absent);
            if s.entries.iter().any(|(x, _)| *x == key) {
                return Err(r.error(Code::RepeatedKey, format!("field {n} repeats a key")));
            }
            s.entries.push((key, value));
        }
        t => {
            expect(r, n, wt, wire(t))?;
            if s.seen {
                return Err(r.error(Code::RepeatedField, format!("field {n} is repeated")));
            }
            let v = read_one(model, t, r)?;
            s.seen = true;
            s.one = Some(v);
        }
    }
    Ok(())
}

/// An implicit record whose field 1 has type `t`: its value (`V::Absent` for an absent optional).
fn read_wrapped(model: &Model, t: &Ty, r: &mut Reader<'_>) -> Result<V, Error> {
    let mut inner = r.nested()?;
    let mut s = Slot::default();
    while let Some((n, wt)) = inner.next_field()? {
        if n == 1 {
            read_field(model, t, 1, wt, &mut s, &mut inner)?;
        } else {
            inner.skip(wt)?;
        }
    }
    Ok(finish(t, 1, s)?.unwrap_or(V::Absent))
}

fn range(r: &Reader<'_>, ok: bool, what: impl std::fmt::Display) -> Result<(), Error> {
    if ok {
        Ok(())
    } else {
        Err(r.error(Code::OutOfRange, what))
    }
}

fn read_one(model: &Model, t: &Ty, r: &mut Reader<'_>) -> Result<V, Error> {
    Ok(match t {
        Ty::Scalar(s) => {
            match s {
                Scalar::Boolean => {
                    let n = r.varint()?;
                    range(r, n <= 1, format!("{n} is not a boolean"))?;
                    V::Bool(n == 1)
                }
                Scalar::Int8 | Scalar::Int16 | Scalar::Int32 | Scalar::Int64 => {
                    let n = i128::from(unzigzag(r.varint()?));
                    let (lo, hi) = match s {
                        Scalar::Int8 => (i128::from(i8::MIN), i128::from(i8::MAX)),
                        Scalar::Int16 => (i128::from(i16::MIN), i128::from(i16::MAX)),
                        Scalar::Int32 => (i128::from(i32::MIN), i128::from(i32::MAX)),
                        _ => (i128::from(i64::MIN), i128::from(i64::MAX)),
                    };
                    range(r, (lo..=hi).contains(&n), format!("{n} is out of range"))?;
                    V::Int(n)
                }
                Scalar::UInt8 | Scalar::UInt16 | Scalar::UInt32 | Scalar::UInt64 => {
                    let n = i128::from(r.varint()?);
                    let hi = match s {
                        Scalar::UInt8 => i128::from(u8::MAX),
                        Scalar::UInt16 => i128::from(u16::MAX),
                        Scalar::UInt32 => i128::from(u32::MAX),
                        _ => i128::from(u64::MAX),
                    };
                    range(r, n <= hi, format!("{n} is out of range"))?;
                    V::Int(n)
                }
                Scalar::Float32 => V::F32(r.fixed32()?),
                Scalar::Float64 => V::F64(r.fixed64()?),
                Scalar::Text => {
                    let (b, at) = r.len_bytes()?;
                    V::Text(
                        std::str::from_utf8(b)
                            .map_err(|_| err(Code::BadUtf8, format!("not UTF-8 at byte {at}")))?
                            .to_owned(),
                    )
                }
                Scalar::Binary => V::Bin(r.len_bytes()?.0.to_vec()),
                Scalar::Uuid => {
                    let (b, at) = r.len_bytes()?;
                    V::Uuid(b.try_into().map_err(|_| {
                        err(Code::BadUuid, format!("{} bytes at byte {at}", b.len()))
                    })?)
                }
                Scalar::Date => {
                    let n = r.varint()?;
                    range(r, n <= 3_652_058, format!("day {n}"))?;
                    V::Date(n as i32)
                }
                Scalar::Time => {
                    let n = r.varint()?;
                    range(r, n < text::TICKS_PER_DAY as u64, format!("time {n}"))?;
                    V::Time(n as i64)
                }
                Scalar::Instant => {
                    let n = r.varint()?;
                    range(
                        r,
                        n <= text::MAX_INSTANT_TICKS as u64,
                        format!("instant {n}"),
                    )?;
                    V::Instant(n as i64)
                }
                Scalar::Duration => V::Duration(unzigzag(r.varint()?)),
            }
        }
        Ty::Decimal(p, _) => {
            let u = if *p > 18 {
                let (b, at) = r.len_bytes()?;
                let minimal = match b {
                    [] => false,
                    [first, next, ..] => {
                        !((*first == 0 && next & 0x80 == 0) || (*first == 0xff && next & 0x80 != 0))
                    }
                    [_] => true,
                };
                if !minimal {
                    return Err(err(
                        Code::BadDecimal,
                        format!("not minimal two's complement at byte {at}"),
                    ));
                }
                if b.len() > 16 {
                    return Err(err(
                        Code::OutOfRange,
                        format!("a decimal of {} bytes", b.len()),
                    ));
                }
                let fill = if b[0] & 0x80 != 0 { 0xff } else { 0 };
                let mut a = [fill; 16];
                a[16 - b.len()..].copy_from_slice(b);
                i128::from_be_bytes(a)
            } else {
                i128::from(unzigzag(r.varint()?))
            };
            if u.unsigned_abs() >= pow10(*p).unsigned_abs() {
                return Err(err(Code::OutOfRange, "a decimal over its precision"));
            }
            V::Dec(u)
        }
        Ty::Enum(p, name) => {
            let n = r.varint()?;
            range(r, n != 0, "enum value 0")?;
            if !ty::enum_values(model, p, name).iter().any(|(x, _)| *x == n) {
                return Err(r.error(Code::UnknownEnum, format!("{name} has no value {n}")));
            }
            V::Enum(n)
        }
        Ty::Record(rr) => {
            let fields = ty::fields(model, rr);
            let mut inner = r.nested()?;
            read_fields(model, &fields, &mut inner)?
        }
        Ty::List(_) | Ty::Map(..) | Ty::Optional(_) => read_wrapped(model, t, r)?,
    })
}

fn read_reply(model: &Model, m: &ty::MethodTy, r: &mut Reader<'_>) -> Result<Reply, Error> {
    let (mut vs, mut es) = (Slot::default(), Slot::default());
    while let Some((n, wt)) = r.next_field()? {
        match (n, &m.error) {
            (1, _) if !m.server_streams => read_field(model, &m.result, 1, wt, &mut vs, r)?,
            (2, Some(e)) => read_field(model, e, 2, wt, &mut es, r)?,
            _ => r.skip(wt)?,
        }
    }
    if m.server_streams {
        // The head of a `stream T ! E` reply (decision 36): field 2 is the error; no field 2 is the success head.
        return Ok(if es.seen {
            Reply::Error(es.one.expect("a seen error"))
        } else {
            Reply::Stream
        });
    }
    let Some(_) = &m.error else {
        return Ok(Reply::Value(finish(&m.result, 1, vs)?.unwrap_or(V::Absent)));
    };
    let has_value = vs.seen || !vs.items.is_empty() || !vs.entries.is_empty();
    match (has_value, es.seen) {
        (true, true) => Err(r.error(Code::BadReply, "a reply with a value and an error")),
        (false, true) => Ok(Reply::Error(es.one.expect("a seen error"))),
        (true, false) => Ok(Reply::Value(finish(&m.result, 1, vs)?.unwrap_or(V::Absent))),
        (false, false) if m.result.is_collection() => Ok(Reply::Value(
            finish(&m.result, 1, vs)?.expect("a collection"),
        )),
        (false, false) => Err(r.error(Code::BadReply, "a reply with neither a value nor an error")),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// JSON

/// The JSON of a top-level value: a record or request object, or a reply's value (`null` when absent). An error
/// reply has no JSON body: the debug mode answers it with problem details.
pub fn to_json(model: &Model, top: &Top) -> Option<Value> {
    Some(match top {
        Top::Record(r, v) => record_json(model, &ty::fields(model, r), v),
        Top::Request(m, v) => record_json(model, &m.params, v),
        Top::Reply(_, Reply::Value(V::Absent)) => Value::Null,
        Top::Reply(m, Reply::Value(v)) => json(model, &m.result, v),
        Top::Reply(_, Reply::Error(_) | Reply::Stream) => return None,
    })
}

fn record_json(model: &Model, fields: &[FieldTy], v: &V) -> Value {
    let V::Record(vals) = v else {
        panic!("not a record: {v:?}")
    };
    let mut members = Vec::new();
    for f in fields {
        if let Some((_, fv)) = vals.iter().find(|(n, _)| *n == f.number) {
            members.push((f.name.clone(), json(model, &f.ty, fv)));
        }
    }
    Value::Object(members)
}

fn float_json(text: String, nan: bool, inf: Option<bool>) -> Value {
    if nan {
        Value::str("NaN")
    } else if let Some(neg) = inf {
        Value::str(if neg { "-Infinity" } else { "Infinity" })
    } else {
        Value::Number(Number::parse(&text).expect("a float's text is a JSON number"))
    }
}

fn key_text(v: &V) -> String {
    match v {
        V::Int(n) => n.to_string(),
        V::Bool(b) => b.to_string(),
        V::Text(s) => s.clone(),
        V::Uuid(u) => text::uuid_text(u),
        V::Date(d) => text::date_text(*d).expect("a date"),
        _ => panic!("not a key: {v:?}"),
    }
}

fn json(model: &Model, t: &Ty, v: &V) -> Value {
    match (t, v) {
        (Ty::Optional(_), V::Absent) => Value::Null,
        (Ty::Optional(t), v) => json(model, t, v),
        (_, V::Bool(b)) => Value::Bool(*b),
        (Ty::Scalar(Scalar::Int64 | Scalar::UInt64), V::Int(n)) => Value::str(n.to_string()),
        (_, V::Int(n)) => Value::Number(Number::parse(&n.to_string()).expect("an integer")),
        (_, V::F32(b)) => {
            let f = f32::from_bits(*b);
            float_json(
                text::f32_text(f),
                f.is_nan(),
                f.is_infinite().then_some(f < 0.0),
            )
        }
        (_, V::F64(b)) => {
            let f = f64::from_bits(*b);
            float_json(
                text::f64_text(f),
                f.is_nan(),
                f.is_infinite().then_some(f < 0.0),
            )
        }
        (Ty::Decimal(_, s), V::Dec(u)) => Value::str(text::decimal_text(*u, *s)),
        (_, V::Text(s)) => Value::str(s.clone()),
        (_, V::Bin(b)) => Value::str(text::base64(b)),
        (_, V::Uuid(u)) => Value::str(text::uuid_text(u)),
        (_, V::Date(d)) => Value::str(text::date_text(*d).expect("a date")),
        (_, V::Time(x)) => Value::str(text::time_text(*x)),
        (_, V::Instant(x)) => Value::str(text::instant_text(*x).expect("an instant")),
        (_, V::Duration(x)) => Value::str(text::duration_text(*x)),
        (Ty::Enum(p, n), V::Enum(num)) => {
            let name = ty::enum_values(model, p, n)
                .into_iter()
                .find(|(x, _)| x == num)
                .expect("a value")
                .1;
            Value::str(name)
        }
        (Ty::Record(r), v) => record_json(model, &ty::fields(model, r), v),
        (Ty::List(e), V::List(items)) => {
            Value::Array(items.iter().map(|x| json(model, e, x)).collect())
        }
        (Ty::Map(_, val), V::Map(entries)) => {
            let mut sorted: Vec<&(V, V)> = entries.iter().collect();
            sorted.sort_by(|a, b| key_order(&a.0, &b.0));
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(k, x)| (key_text(k), json(model, val, x)))
                    .collect(),
            )
        }
        (t, v) => panic!("value {v:?} does not match type {t:?}"),
    }
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn wrong(want: &str, v: &Value) -> Error {
    err(
        Code::WrongType,
        format!("expected {want}, found {}", kind(v)),
    )
}

/// Reads a JSON text as `head`. A reply reads as a success.
pub fn from_json(model: &Model, head: &Head, text_bytes: &[u8]) -> Result<Top, Error> {
    let v = arch_json::parse(text_bytes, &arch_wire::codec::json_limits())
        .map_err(|e| err(Code::BadJson, e.to_string()))?;
    Ok(match head {
        Head::Record(r) => {
            if v.as_object().is_none() {
                return Err(wrong("an object", &v));
            }
            Top::Record(
                r.clone(),
                read_record_json(model, &ty::fields(model, r), &v, 1)?,
            )
        }
        Head::Request(m) => {
            if v.as_object().is_none() {
                return Err(wrong("an object", &v));
            }
            Top::Request(m.clone(), read_record_json(model, &m.params, &v, 1)?)
        }
        Head::Reply(m) if m.server_streams => {
            return Err(err(
                Code::WrongType,
                "the JSON debug mode has no streaming replies",
            ));
        }
        Head::Reply(m) => {
            let f = read_field_json(model, &m.result, Some(&v), 1)?;
            Top::Reply(m.clone(), Reply::Value(f.unwrap_or(V::Absent)))
        }
    })
}

fn read_record_json(model: &Model, fields: &[FieldTy], v: &Value, depth: u32) -> Result<V, Error> {
    let obj = v.as_object().expect("checked by the caller");
    for (name, _) in obj {
        if !fields.iter().any(|f| &f.name == name) {
            return Err(err(Code::UnknownMember, format!("unknown member `{name}`")));
        }
    }
    let mut out = Vec::new();
    for f in fields {
        let member = obj.iter().find(|(n, _)| *n == f.name).map(|(_, v)| v);
        if let Some(fv) =
            read_field_json(model, &f.ty, member, depth).map_err(|e| e.within(&f.name))?
        {
            out.push((f.number, fv));
        }
    }
    Ok(V::Record(out))
}

/// A member's value under the field rules; `None` for an absent optional.
fn read_field_json(
    model: &Model,
    t: &Ty,
    v: Option<&Value>,
    depth: u32,
) -> Result<Option<V>, Error> {
    match (t, v) {
        (Ty::Optional(_), None | Some(Value::Null)) => Ok(None),
        (Ty::Optional(inner), Some(v)) => read_field_json(model, inner, Some(v), depth),
        (_, None) => Err(err(Code::MissingField, "a required field is missing")),
        (_, Some(v)) => read_json(model, t, v, depth).map(Some),
    }
}

fn json_int(v: &Value, lo: i128, hi: i128) -> Result<i128, Error> {
    let Value::Number(n) = v else {
        return Err(wrong("a number", v));
    };
    int_text(n.as_str(), lo, hi)
}

fn int_text(s: &str, lo: i128, hi: i128) -> Result<i128, Error> {
    let d = s.strip_prefix('-').unwrap_or(s);
    if d.is_empty() || !d.bytes().all(|b| b.is_ascii_digit()) {
        return Err(err(Code::OutOfRange, format!("{s} is not an integer")));
    }
    match s.parse::<i128>() {
        Ok(x) if (lo..=hi).contains(&x) => Ok(x),
        _ => Err(err(Code::OutOfRange, format!("{s} is out of range"))),
    }
}

fn read_json(model: &Model, t: &Ty, v: &Value, depth: u32) -> Result<V, Error> {
    let s = |v: &Value, want: &str| -> Result<String, Error> {
        v.as_str().map(str::to_owned).ok_or_else(|| wrong(want, v))
    };
    let bad = |what: &str| err(Code::BadFormat, what.to_owned());
    Ok(match t {
        Ty::Optional(inner) => match v {
            Value::Null => V::Absent,
            v => read_json(model, inner, v, depth)?,
        },
        Ty::Scalar(sc) => match sc {
            Scalar::Boolean => V::Bool(v.as_bool().ok_or_else(|| wrong("a boolean", v))?),
            Scalar::Int8 => V::Int(json_int(v, i8::MIN.into(), i8::MAX.into())?),
            Scalar::Int16 => V::Int(json_int(v, i16::MIN.into(), i16::MAX.into())?),
            Scalar::Int32 => V::Int(json_int(v, i32::MIN.into(), i32::MAX.into())?),
            Scalar::UInt8 => V::Int(json_int(v, 0, u8::MAX.into())?),
            Scalar::UInt16 => V::Int(json_int(v, 0, u16::MAX.into())?),
            Scalar::UInt32 => V::Int(json_int(v, 0, u32::MAX.into())?),
            Scalar::Int64 | Scalar::UInt64 => {
                let (lo, hi) = if *sc == Scalar::Int64 {
                    (i128::from(i64::MIN), i128::from(i64::MAX))
                } else {
                    (0, i128::from(u64::MAX))
                };
                match v {
                    Value::Number(_) => V::Int(json_int(v, lo, hi)?),
                    Value::String(x) => {
                        let d = x.strip_prefix('-').unwrap_or(x);
                        let plain = !d.is_empty()
                            && d.bytes().all(|b| b.is_ascii_digit())
                            && (d == "0" || !d.starts_with('0'))
                            && x != "-0";
                        if !plain {
                            return Err(bad("not a plain integer"));
                        }
                        V::Int(int_text(x, lo, hi)?)
                    }
                    _ => return Err(wrong("a string of digits", v)),
                }
            }
            Scalar::Float32 => match v {
                Value::Number(n) => {
                    let f: f32 = n
                        .as_str()
                        .parse()
                        .map_err(|_| err(Code::OutOfRange, "a float32"))?;
                    if !f.is_finite() {
                        return Err(err(Code::OutOfRange, "a float32 out of range"));
                    }
                    V::F32(f.to_bits())
                }
                Value::String(x) => V::F32(match x.as_str() {
                    "NaN" => f32::NAN.to_bits(),
                    "Infinity" => f32::INFINITY.to_bits(),
                    "-Infinity" => f32::NEG_INFINITY.to_bits(),
                    _ => return Err(bad("not NaN, Infinity or -Infinity")),
                }),
                _ => return Err(wrong("a number", v)),
            },
            Scalar::Float64 => match v {
                Value::Number(n) => {
                    let f: f64 = n
                        .as_str()
                        .parse()
                        .map_err(|_| err(Code::OutOfRange, "a float64"))?;
                    if !f.is_finite() {
                        return Err(err(Code::OutOfRange, "a float64 out of range"));
                    }
                    V::F64(f.to_bits())
                }
                Value::String(x) => V::F64(match x.as_str() {
                    "NaN" => f64::NAN.to_bits(),
                    "Infinity" => f64::INFINITY.to_bits(),
                    "-Infinity" => f64::NEG_INFINITY.to_bits(),
                    _ => return Err(bad("not NaN, Infinity or -Infinity")),
                }),
                _ => return Err(wrong("a number", v)),
            },
            Scalar::Text => V::Text(s(v, "a string")?),
            Scalar::Binary => V::Bin(
                text::parse_base64(&s(v, "a base64 string")?).ok_or_else(|| bad("not base64"))?,
            ),
            Scalar::Uuid => {
                V::Uuid(text::parse_uuid(&s(v, "a uuid string")?).ok_or_else(|| bad("not a uuid"))?)
            }
            Scalar::Date => {
                V::Date(text::parse_date(&s(v, "a date string")?).ok_or_else(|| bad("not a date"))?)
            }
            Scalar::Time => {
                V::Time(text::parse_time(&s(v, "a time string")?).ok_or_else(|| bad("not a time"))?)
            }
            Scalar::Instant => match text::parse_instant(&s(v, "an RFC 3339 string")?) {
                Ok(t) => V::Instant(t),
                Err(text::InstantTextError::Range) => {
                    return Err(err(Code::OutOfRange, "an instant out of range"));
                }
                Err(text::InstantTextError::Form) => return Err(bad("not RFC 3339")),
            },
            Scalar::Duration => match text::parse_duration(&s(v, "a duration string")?) {
                Ok(t) => V::Duration(t),
                Err(text::DurationTextError::Range) => {
                    return Err(err(Code::OutOfRange, "a duration out of range"));
                }
                Err(text::DurationTextError::Form) => return Err(bad("not a duration")),
            },
        },
        Ty::Decimal(p, sc) => match text::parse_decimal(&s(v, "a decimal string")?, *p, *sc) {
            Ok(u) => V::Dec(u),
            Err(text::DecimalTextError::Range) => {
                return Err(err(Code::OutOfRange, "a decimal out of range"));
            }
            Err(text::DecimalTextError::Form) => return Err(bad("not a decimal")),
        },
        Ty::Enum(p, n) => {
            let name = s(v, "an enum name")?;
            let num = ty::enum_values(model, p, n)
                .into_iter()
                .find(|(_, x)| *x == name)
                .map(|(num, _)| num);
            V::Enum(
                num.ok_or_else(|| {
                    err(Code::UnknownEnum, format!("`{name}` is not a value of {n}"))
                })?,
            )
        }
        Ty::Record(r) => {
            if v.as_object().is_none() {
                return Err(wrong("an object", v));
            }
            let depth = depth + 1;
            if depth > MAX_DEPTH {
                return Err(err(Code::TooDeep, "records nested too deep"));
            }
            read_record_json(model, &ty::fields(model, r), v, depth)?
        }
        Ty::List(e) => {
            let items = v.as_array().ok_or_else(|| wrong("an array", v))?;
            if items.len() > MAX_ITEMS {
                return Err(err(Code::TooManyItems, "too many items"));
            }
            V::List(
                items
                    .iter()
                    .map(|x| read_json(model, e, x, depth))
                    .collect::<Result<_, _>>()?,
            )
        }
        Ty::Map(k, val) => {
            let obj = v.as_object().ok_or_else(|| wrong("an object", v))?;
            if obj.len() > MAX_ITEMS {
                return Err(err(Code::TooManyItems, "too many entries"));
            }
            let mut entries: Vec<(V, V)> = Vec::new();
            for (ks, x) in obj {
                let key = read_key(k, ks)?;
                let value = read_field_json(model, val, Some(x), depth)?.unwrap_or(V::Absent);
                if entries.iter().any(|(e, _)| *e == key) {
                    return Err(bad("a repeated map key"));
                }
                entries.push((key, value));
            }
            entries.sort_by(|a, b| key_order(&a.0, &b.0));
            V::Map(entries)
        }
    })
}

fn read_key(k: &Ty, s: &str) -> Result<V, Error> {
    let bad = || err(Code::BadFormat, format!("`{s}` is not a key"));
    let int = |lo: i128, hi: i128, signed: bool| -> Result<V, Error> {
        let n = if signed {
            text::parse_i64(s).map(i128::from)
        } else {
            text::parse_u64(s).map(i128::from)
        };
        let n = n.ok_or_else(bad)?;
        if (lo..=hi).contains(&n) {
            Ok(V::Int(n))
        } else {
            Err(err(Code::OutOfRange, format!("key {s}")))
        }
    };
    match k {
        Ty::Scalar(Scalar::Boolean) => match s {
            "true" => Ok(V::Bool(true)),
            "false" => Ok(V::Bool(false)),
            _ => Err(bad()),
        },
        Ty::Scalar(Scalar::Int8) => int(i8::MIN.into(), i8::MAX.into(), true),
        Ty::Scalar(Scalar::Int16) => int(i16::MIN.into(), i16::MAX.into(), true),
        Ty::Scalar(Scalar::Int32) => int(i32::MIN.into(), i32::MAX.into(), true),
        Ty::Scalar(Scalar::Int64) => int(i64::MIN.into(), i64::MAX.into(), true),
        Ty::Scalar(Scalar::UInt8) => int(0, u8::MAX.into(), false),
        Ty::Scalar(Scalar::UInt16) => int(0, u16::MAX.into(), false),
        Ty::Scalar(Scalar::UInt32) => int(0, u32::MAX.into(), false),
        Ty::Scalar(Scalar::UInt64) => int(0, u64::MAX.into(), false),
        Ty::Scalar(Scalar::Text) => Ok(V::Text(s.to_owned())),
        Ty::Scalar(Scalar::Uuid) => text::parse_uuid(s).map(V::Uuid).ok_or_else(bad),
        Ty::Scalar(Scalar::Date) => text::parse_date(s).map(V::Date).ok_or_else(bad),
        t => panic!("not a key type: {t:?}"),
    }
}
