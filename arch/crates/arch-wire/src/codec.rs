//! Codec values (decision 28): each knows the cxw and JSON rules for one IDL type, so generated code only lists a
//! record's fields and the codec of each (wiki ARCH-RPC-Format, "The cxw encoding" and "JSON mapping").
//!
//! - A [`Codec`] encodes one value of a type: a scalar, an enum ([`Enum`]), a record ([`Rec`]), or a `LEN` wrapper
//!   ([`Wrap`] for a list item that is a list or map, [`OptItem`] for an item of `list<T?>`).
//! - A [`Field`] encodes a record field of a type, with the field rules: [`Req`] for a required field, [`Opt`] for
//!   `T?`, [`List`], [`Map`] and [`OptColl`] for an optional list or map.
//! - A [`RecordCodec`] encodes a record's fields; generated code implements it for each record (taking its type
//!   arguments' codecs for a generic one), and [`Rec`] makes it a [`Codec`].

use std::collections::HashMap;
use std::hash::Hash;
use std::marker::PhantomData;

use arch_json::{Number, Value};
use crossdb_types::num::Decimal as DecimalValue;
use crossdb_types::time::{Date as DateValue, IntervalDs, Time as TimeValue, TimestampTz};
use crossdb_types::uuid::Uuid as UuidValue;

use crate::cxw::{MAX_DEPTH, MAX_ITEMS, Reader, WireType, Writer, unzigzag, zigzag};
use crate::error::{Code, Error};
use crate::text;

/// Encodes one value of a type.
pub trait Codec<T> {
    /// The wire type of one value.
    fn wire(&self) -> WireType;
    /// Writes one value, after its tag: a varint, fixed bytes, or a `LEN` value with its length.
    fn write(&self, w: &mut Writer, v: &T) -> Result<(), Error>;
    /// Reads one value of [`Codec::wire`], whose tag the caller has read and checked.
    fn read(&self, r: &mut Reader<'_>) -> Result<T, Error>;
    fn to_json(&self, v: &T) -> Result<Value, Error>;
    /// Reads a JSON value inside a record at depth `depth` (decision 29).
    fn read_json(&self, v: &Value, depth: u32) -> Result<T, Error>;
    /// Whether this is an enum, whose unknown numbers read as absent in an optional position.
    fn is_enum(&self) -> bool {
        false
    }
}

/// Encodes a record field of a type, with the field rules. A read collects every occurrence of the field in a slot,
/// then [`Field::finish`] gives the value.
pub trait Field<T> {
    fn write_field(&self, w: &mut Writer, field: u32, v: &T) -> Result<(), Error>;
    fn read_field(
        &self,
        r: &mut Reader<'_>,
        field: u32,
        wire: WireType,
        slot: &mut Option<T>,
    ) -> Result<(), Error>;
    /// The value from the slot; `missing-field` for a required field never seen.
    fn finish(&self, slot: Option<T>, field: u32) -> Result<T, Error>;
    /// The JSON member's value, or `None` to leave the member out.
    fn to_json(&self, v: &T) -> Result<Option<Value>, Error>;
    /// Reads the member, `None` when it is absent.
    fn read_json(&self, v: Option<&Value>, depth: u32) -> Result<T, Error>;
}

/// Encodes a record's fields. Generated code implements it for each record and each implicit record.
pub trait RecordCodec<T> {
    fn write_body(&self, w: &mut Writer, v: &T) -> Result<(), Error>;
    /// Reads the fields to the end of `r`.
    fn read_body(&self, r: &mut Reader<'_>) -> Result<T, Error>;
    fn to_json(&self, v: &T) -> Result<Value, Error>;
    /// Reads a JSON object as the record, at depth `depth`, which the caller has checked.
    fn read_json(&self, v: &Value, depth: u32) -> Result<T, Error>;
}

fn json_error(code: Code, what: impl Into<String>) -> Error {
    Error::new(code, what)
}

fn wrong_type(want: &str, got: &Value) -> Error {
    let kind = match got {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    };
    json_error(Code::WrongType, format!("expected {want}, found {kind}"))
}

fn json_str<'v>(v: &'v Value, want: &str) -> Result<&'v str, Error> {
    v.as_str().ok_or_else(|| wrong_type(want, v))
}

// ---------------------------------------------------------------------------------------------------------------
// Messages

/// The cxw message of a record.
pub fn encode<T, R: RecordCodec<T> + ?Sized>(codec: &R, v: &T) -> Result<Vec<u8>, Error> {
    let mut w = Writer::new();
    codec.write_body(&mut w, v)?;
    Ok(w.into_bytes())
}

/// Reads a cxw message as a record.
pub fn decode<T, R: RecordCodec<T> + ?Sized>(codec: &R, bytes: &[u8]) -> Result<T, Error> {
    codec.read_body(&mut Reader::new(bytes))
}

/// The JSON text of a record, in `arch-json`'s canonical form.
pub fn encode_json<T, R: RecordCodec<T> + ?Sized>(codec: &R, v: &T) -> Result<String, Error> {
    Ok(codec.to_json(v)?.to_text())
}

/// The deepest nesting of JSON arrays and objects the JSON debug mode parses (wiki ARCH-RPC-Format, "Reader errors";
/// decision 31). A record contains itself only inside a list or a map, so each record level is at least two levels of
/// JSON. 1024 lets the 64-record depth limit ([`crate::cxw::MAX_DEPTH`]) decide, as it does in cxw.
pub const JSON_MAX_NESTING: usize = 1024;

/// The `arch-json` limits of the JSON debug mode: [`JSON_MAX_NESTING`] and the 4 MiB message limit.
pub fn json_limits() -> arch_json::Limits {
    arch_json::Limits {
        max_depth: JSON_MAX_NESTING,
        max_bytes: crate::frame::DEFAULT_MAX_MESSAGE_BYTES,
    }
}

/// Reads a JSON text as a record (at depth 1).
pub fn decode_json<T, R: RecordCodec<T> + ?Sized>(
    codec: &R,
    text: &[u8],
    limits: &arch_json::Limits,
) -> Result<T, Error> {
    let v = arch_json::parse(text, limits).map_err(|e| json_error(Code::BadJson, e.to_string()))?;
    if v.as_object().is_none() {
        return Err(wrong_type("an object", &v));
    }
    codec.read_json(&v, 1)
}

/// The members of a record object, by name, in `names` order; `unknown-member` for any other member.
pub fn members<'v>(v: &'v Value, names: &[&str]) -> Result<Vec<Option<&'v Value>>, Error> {
    let obj = v.as_object().ok_or_else(|| wrong_type("an object", v))?;
    let mut out = vec![None; names.len()];
    for (name, value) in obj {
        match names.iter().position(|n| n == name) {
            Some(i) => out[i] = Some(value),
            None => {
                return Err(json_error(
                    Code::UnknownMember,
                    format!("unknown member `{name}`"),
                ));
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------------------------
// Fields

/// A required field (not a list or map): always written, read exactly once.
#[derive(Debug, Clone, Copy)]
pub struct Req<C>(pub C);

/// Puts one occurrence into a slot that must still be empty.
fn once<T>(r: &Reader<'_>, field: u32, slot: &mut Option<T>, v: T) -> Result<(), Error> {
    if slot.is_some() {
        return Err(r.error(Code::RepeatedField, format!("field {field} is repeated")));
    }
    *slot = Some(v);
    Ok(())
}

impl<T, C: Codec<T>> Field<T> for Req<C> {
    fn write_field(&self, w: &mut Writer, field: u32, v: &T) -> Result<(), Error> {
        w.tag(field, self.0.wire());
        self.0.write(w, v)
    }

    fn read_field(
        &self,
        r: &mut Reader<'_>,
        field: u32,
        wire: WireType,
        slot: &mut Option<T>,
    ) -> Result<(), Error> {
        r.expect(field, wire, self.0.wire())?;
        if slot.is_some() {
            return Err(r.error(Code::RepeatedField, format!("field {field} is repeated")));
        }
        let v = self.0.read(r)?;
        once(r, field, slot, v)
    }

    fn finish(&self, slot: Option<T>, field: u32) -> Result<T, Error> {
        slot.ok_or_else(|| {
            Error::new(
                Code::MissingField,
                format!("required field {field} is missing"),
            )
        })
    }

    fn to_json(&self, v: &T) -> Result<Option<Value>, Error> {
        self.0.to_json(v).map(Some)
    }

    fn read_json(&self, v: Option<&Value>, depth: u32) -> Result<T, Error> {
        match v {
            None => Err(json_error(
                Code::MissingField,
                "a required field is missing",
            )),
            Some(Value::Null) => Err(json_error(Code::WrongType, "null for a required field")),
            Some(v) => self.0.read_json(v, depth),
        }
    }
}

/// An optional field `T?` (not a list or map): written only when present.
#[derive(Debug, Clone, Copy)]
pub struct Opt<C>(pub C);

impl<T, C: Codec<T>> Field<Option<T>> for Opt<C> {
    fn write_field(&self, w: &mut Writer, field: u32, v: &Option<T>) -> Result<(), Error> {
        match v {
            Some(v) => Req(&self.0).write_field(w, field, v),
            None => Ok(()),
        }
    }

    fn read_field(
        &self,
        r: &mut Reader<'_>,
        field: u32,
        wire: WireType,
        slot: &mut Option<Option<T>>,
    ) -> Result<(), Error> {
        r.expect(field, wire, self.0.wire())?;
        if slot.is_some() {
            return Err(r.error(Code::RepeatedField, format!("field {field} is repeated")));
        }
        let v = match self.0.read(r) {
            Ok(v) => Some(v),
            // An enum number this reader doesn't know reads as absent here (wiki "Enums").
            Err(e) if e.code == Code::UnknownEnum && self.0.is_enum() => None,
            Err(e) => return Err(e),
        };
        once(r, field, slot, v)
    }

    fn finish(&self, slot: Option<Option<T>>, _field: u32) -> Result<Option<T>, Error> {
        Ok(slot.flatten())
    }

    fn to_json(&self, v: &Option<T>) -> Result<Option<Value>, Error> {
        v.as_ref().map(|v| self.0.to_json(v)).transpose()
    }

    fn read_json(&self, v: Option<&Value>, depth: u32) -> Result<Option<T>, Error> {
        match v {
            None | Some(Value::Null) => Ok(None),
            Some(v) => self.0.read_json(v, depth).map(Some),
        }
    }
}

impl<T, C: Codec<T>> Codec<T> for &C {
    fn wire(&self) -> WireType {
        (*self).wire()
    }
    fn write(&self, w: &mut Writer, v: &T) -> Result<(), Error> {
        (*self).write(w, v)
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<T, Error> {
        (*self).read(r)
    }
    fn to_json(&self, v: &T) -> Result<Value, Error> {
        (*self).to_json(v)
    }
    fn read_json(&self, v: &Value, depth: u32) -> Result<T, Error> {
        (*self).read_json(v, depth)
    }
    fn is_enum(&self) -> bool {
        (*self).is_enum()
    }
}

fn too_many(r: &Reader<'_>, field: u32) -> Error {
    r.error(
        Code::TooManyItems,
        format!("field {field} has more than {MAX_ITEMS} items"),
    )
}

/// `list<T>`: packed when T is a `VARINT`, `I32` or `I64` type, else one field per item. Empty is no field.
#[derive(Debug, Clone, Copy)]
pub struct List<C>(pub C);

impl<T, C: Codec<T>> Field<Vec<T>> for List<C> {
    fn write_field(&self, w: &mut Writer, field: u32, v: &Vec<T>) -> Result<(), Error> {
        if v.is_empty() {
            return Ok(());
        }
        if self.0.wire().packs() {
            w.tag(field, WireType::Len);
            w.nested(|w| v.iter().try_for_each(|x| self.0.write(w, x)))
        } else {
            v.iter().try_for_each(|x| {
                w.tag(field, WireType::Len);
                self.0.write(w, x)
            })
        }
    }

    fn read_field(
        &self,
        r: &mut Reader<'_>,
        field: u32,
        wire: WireType,
        slot: &mut Option<Vec<T>>,
    ) -> Result<(), Error> {
        r.expect(field, wire, WireType::Len)?;
        let items = slot.get_or_insert_with(Vec::new);
        if self.0.wire().packs() {
            let mut p = r.packed()?;
            while !p.at_end() {
                if items.len() == MAX_ITEMS {
                    return Err(too_many(r, field));
                }
                items.push(self.0.read(&mut p)?);
            }
        } else {
            if items.len() == MAX_ITEMS {
                return Err(too_many(r, field));
            }
            items.push(self.0.read(r)?);
        }
        Ok(())
    }

    fn finish(&self, slot: Option<Vec<T>>, _field: u32) -> Result<Vec<T>, Error> {
        Ok(slot.unwrap_or_default())
    }

    fn to_json(&self, v: &Vec<T>) -> Result<Option<Value>, Error> {
        v.iter()
            .map(|x| self.0.to_json(x))
            .collect::<Result<Vec<_>, _>>()
            .map(|a| Some(Value::Array(a)))
    }

    fn read_json(&self, v: Option<&Value>, depth: u32) -> Result<Vec<T>, Error> {
        let v = v.ok_or_else(|| json_error(Code::MissingField, "a required list is missing"))?;
        let items = v.as_array().ok_or_else(|| wrong_type("an array", v))?;
        if items.len() > MAX_ITEMS {
            return Err(json_error(
                Code::TooManyItems,
                format!("more than {MAX_ITEMS} items"),
            ));
        }
        items
            .iter()
            .enumerate()
            .map(|(i, x)| {
                self.0
                    .read_json(x, depth)
                    .map_err(|e| e.within(&format!("item {i}")))
            })
            .collect()
    }
}

/// A map key's JSON text: a key is `boolean`, an integer type, `text`, `uuid` or `date`.
pub trait KeyCodec<K>: Codec<K> {
    fn key_text(&self, k: &K) -> String;
    fn parse_key(&self, s: &str) -> Result<K, Error>;
}

/// `map<K, V>`: one `LEN` entry per key, an implicit record of the key (field 1) and the value (field 2, under the
/// record field rules), sorted by key. Empty is no field.
#[derive(Debug, Clone, Copy)]
pub struct Map<K, F>(pub K, pub F);

impl<KT, V, K, F> Field<HashMap<KT, V>> for Map<K, F>
where
    KT: Eq + Hash + Ord,
    K: KeyCodec<KT>,
    F: Field<V>,
{
    fn write_field(&self, w: &mut Writer, field: u32, v: &HashMap<KT, V>) -> Result<(), Error> {
        let mut entries: Vec<(&KT, &V)> = v.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        for (k, val) in entries {
            w.tag(field, WireType::Len);
            w.nested(|w| {
                Req(&self.0).write_field(w, 1, k)?;
                self.1.write_field(w, 2, val)
            })?;
        }
        Ok(())
    }

    fn read_field(
        &self,
        r: &mut Reader<'_>,
        field: u32,
        wire: WireType,
        slot: &mut Option<HashMap<KT, V>>,
    ) -> Result<(), Error> {
        r.expect(field, wire, WireType::Len)?;
        let map = slot.get_or_insert_with(HashMap::new);
        if map.len() == MAX_ITEMS {
            return Err(too_many(r, field));
        }
        let mut e = r.nested()?;
        let (mut key, mut val) = (None, None);
        while let Some((n, wt)) = e.next_field()? {
            match n {
                1 => Req(&self.0).read_field(&mut e, 1, wt, &mut key)?,
                2 => self.1.read_field(&mut e, 2, wt, &mut val)?,
                _ => e.skip(wt)?,
            }
        }
        let key = Req(&self.0)
            .finish(key, 1)
            .map_err(|e| e.within("map key"))?;
        let val = self.1.finish(val, 2).map_err(|e| e.within("map value"))?;
        if map.insert(key, val).is_some() {
            return Err(r.error(Code::RepeatedKey, format!("field {field} repeats a key")));
        }
        Ok(())
    }

    fn finish(&self, slot: Option<HashMap<KT, V>>, _field: u32) -> Result<HashMap<KT, V>, Error> {
        Ok(slot.unwrap_or_default())
    }

    fn to_json(&self, v: &HashMap<KT, V>) -> Result<Option<Value>, Error> {
        let mut entries: Vec<(&KT, &V)> = v.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        let mut members = Vec::with_capacity(entries.len());
        for (k, val) in entries {
            members.push((
                self.0.key_text(k),
                self.1.to_json(val)?.unwrap_or(Value::Null),
            ));
        }
        Ok(Some(Value::Object(members)))
    }

    fn read_json(&self, v: Option<&Value>, depth: u32) -> Result<HashMap<KT, V>, Error> {
        let v = v.ok_or_else(|| json_error(Code::MissingField, "a required map is missing"))?;
        let obj = v.as_object().ok_or_else(|| wrong_type("an object", v))?;
        if obj.len() > MAX_ITEMS {
            return Err(json_error(
                Code::TooManyItems,
                format!("more than {MAX_ITEMS} items"),
            ));
        }
        let mut map = HashMap::with_capacity(obj.len());
        for (k, val) in obj {
            let key = self.0.parse_key(k).map_err(|e| e.within("map key"))?;
            let val = self
                .1
                .read_json(Some(val), depth)
                .map_err(|e| e.within(&format!("map value `{k}`")))?;
            // arch-json refuses repeated member names, but two texts can name one key (`"1"` and `"01"` can't, as
            // keys are read strictly; uuids in two cases can).
            if map.insert(key, val).is_some() {
                return Err(json_error(
                    Code::BadFormat,
                    format!("map key `{k}` repeats another key"),
                ));
            }
        }
        Ok(map)
    }
}

/// An optional list or map, `list<T>?` or `map<K, V>?`: one `LEN` field holding an implicit record whose field 1
/// is the list or map, so absent and empty differ.
#[derive(Debug, Clone, Copy)]
pub struct OptColl<F>(pub F);

fn read_wrapped<T, F: Field<T>>(f: &F, r: &mut Reader<'_>) -> Result<T, Error> {
    let mut inner = r.nested()?;
    let mut slot = None;
    while let Some((n, wt)) = inner.next_field()? {
        if n == 1 {
            f.read_field(&mut inner, 1, wt, &mut slot)?;
        } else {
            inner.skip(wt)?;
        }
    }
    f.finish(slot, 1)
}

impl<T, F: Field<T>> Field<Option<T>> for OptColl<F> {
    fn write_field(&self, w: &mut Writer, field: u32, v: &Option<T>) -> Result<(), Error> {
        match v {
            Some(v) => {
                w.tag(field, WireType::Len);
                w.nested(|w| self.0.write_field(w, 1, v))
            }
            None => Ok(()),
        }
    }

    fn read_field(
        &self,
        r: &mut Reader<'_>,
        field: u32,
        wire: WireType,
        slot: &mut Option<Option<T>>,
    ) -> Result<(), Error> {
        r.expect(field, wire, WireType::Len)?;
        if slot.is_some() {
            return Err(r.error(Code::RepeatedField, format!("field {field} is repeated")));
        }
        let v = read_wrapped(&self.0, r)?;
        once(r, field, slot, Some(v))
    }

    fn finish(&self, slot: Option<Option<T>>, _field: u32) -> Result<Option<T>, Error> {
        Ok(slot.flatten())
    }

    fn to_json(&self, v: &Option<T>) -> Result<Option<Value>, Error> {
        match v {
            Some(v) => self.0.to_json(v),
            None => Ok(None),
        }
    }

    fn read_json(&self, v: Option<&Value>, depth: u32) -> Result<Option<T>, Error> {
        match v {
            None | Some(Value::Null) => Ok(None),
            Some(v) => self.0.read_json(Some(v), depth).map(Some),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// LEN wrappers and records

/// A list item that is a list or map (decision 27): an implicit record whose field 1 is it.
#[derive(Debug, Clone, Copy)]
pub struct Wrap<F>(pub F);

impl<T, F: Field<T>> Codec<T> for Wrap<F> {
    fn wire(&self) -> WireType {
        WireType::Len
    }

    fn write(&self, w: &mut Writer, v: &T) -> Result<(), Error> {
        w.nested(|w| self.0.write_field(w, 1, v))
    }

    fn read(&self, r: &mut Reader<'_>) -> Result<T, Error> {
        read_wrapped(&self.0, r)
    }

    fn to_json(&self, v: &T) -> Result<Value, Error> {
        Ok(self.0.to_json(v)?.unwrap_or(Value::Null))
    }

    fn read_json(&self, v: &Value, depth: u32) -> Result<T, Error> {
        self.0.read_json(Some(v), depth)
    }
}

/// An item of `list<T?>`: an implicit record whose field 1 is the item, absent when the item is absent.
#[derive(Debug, Clone, Copy)]
pub struct OptItem<C>(pub C);

impl<T, C: Codec<T>> Codec<Option<T>> for OptItem<C> {
    fn wire(&self) -> WireType {
        WireType::Len
    }

    fn write(&self, w: &mut Writer, v: &Option<T>) -> Result<(), Error> {
        w.nested(|w| Opt(&self.0).write_field(w, 1, v))
    }

    fn read(&self, r: &mut Reader<'_>) -> Result<Option<T>, Error> {
        read_wrapped(&Opt(&self.0), r)
    }

    fn to_json(&self, v: &Option<T>) -> Result<Value, Error> {
        Ok(Opt(&self.0).to_json(v)?.unwrap_or(Value::Null))
    }

    fn read_json(&self, v: &Value, depth: u32) -> Result<Option<T>, Error> {
        Opt(&self.0).read_json(Some(v), depth)
    }
}

/// A record as a value: a `LEN` holding its fields, one level deeper.
#[derive(Debug, Clone, Copy)]
pub struct Rec<R>(pub R);

impl<T, R: RecordCodec<T>> Codec<T> for Rec<R> {
    fn wire(&self) -> WireType {
        WireType::Len
    }

    fn write(&self, w: &mut Writer, v: &T) -> Result<(), Error> {
        w.nested(|w| self.0.write_body(w, v))
    }

    fn read(&self, r: &mut Reader<'_>) -> Result<T, Error> {
        self.0.read_body(&mut r.nested()?)
    }

    fn to_json(&self, v: &T) -> Result<Value, Error> {
        self.0.to_json(v)
    }

    fn read_json(&self, v: &Value, depth: u32) -> Result<T, Error> {
        if v.as_object().is_none() {
            return Err(wrong_type("an object", v));
        }
        let depth = depth + 1;
        if depth > MAX_DEPTH {
            return Err(json_error(
                Code::TooDeep,
                format!("records are nested more than {MAX_DEPTH} deep"),
            ));
        }
        self.0.read_json(v, depth)
    }
}

impl<T, R: RecordCodec<T>> RecordCodec<T> for &R {
    fn write_body(&self, w: &mut Writer, v: &T) -> Result<(), Error> {
        (*self).write_body(w, v)
    }
    fn read_body(&self, r: &mut Reader<'_>) -> Result<T, Error> {
        (*self).read_body(r)
    }
    fn to_json(&self, v: &T) -> Result<Value, Error> {
        (*self).to_json(v)
    }
    fn read_json(&self, v: &Value, depth: u32) -> Result<T, Error> {
        (*self).read_json(v, depth)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Enums

/// A generated enum's numbers and lower snake case names. The wire package implements it on a type of its own
/// (`KindCodec` for the contract's `Kind`), since it owns neither this trait nor the contract's enum.
pub trait WireEnum {
    /// The contract's enum.
    type Value: Copy;
    fn number(v: Self::Value) -> u64;
    fn from_number(n: u64) -> Option<Self::Value>;
    fn name(v: Self::Value) -> &'static str;
    fn from_name(s: &str) -> Option<Self::Value>;
}

/// An enum as a value: its number, as a `VARINT`; its name in JSON. `E` is the [`WireEnum`] of the enum.
pub struct Enum<E>(PhantomData<fn() -> E>);

impl<E> Enum<E> {
    pub const fn new() -> Enum<E> {
        Enum(PhantomData)
    }
}

impl<E> Default for Enum<E> {
    fn default() -> Enum<E> {
        Enum::new()
    }
}

impl<E> Clone for Enum<E> {
    fn clone(&self) -> Enum<E> {
        *self
    }
}

impl<E> Copy for Enum<E> {}

impl<E> std::fmt::Debug for Enum<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Enum")
    }
}

impl<E: WireEnum> Codec<E::Value> for Enum<E> {
    fn wire(&self) -> WireType {
        WireType::Varint
    }

    fn write(&self, w: &mut Writer, v: &E::Value) -> Result<(), Error> {
        w.varint(E::number(*v));
        Ok(())
    }

    fn read(&self, r: &mut Reader<'_>) -> Result<E::Value, Error> {
        let n = r.varint()?;
        if n == 0 {
            return Err(r.error(Code::OutOfRange, "0 is not an enum value"));
        }
        E::from_number(n)
            .ok_or_else(|| r.error(Code::UnknownEnum, format!("enum value {n} is unknown")))
    }

    fn to_json(&self, v: &E::Value) -> Result<Value, Error> {
        Ok(Value::str(E::name(*v)))
    }

    fn read_json(&self, v: &Value, _depth: u32) -> Result<E::Value, Error> {
        let s = json_str(v, "an enum name")?;
        E::from_name(s)
            .ok_or_else(|| json_error(Code::UnknownEnum, format!("enum name `{s}` is unknown")))
    }

    fn is_enum(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Type arguments

/// A type argument of a generic record, which its fields use both as an item ([`Codec`]: `list<T>`) and as a field
/// ([`Field`]: `first: T`). Generated code passes one per type parameter: [`Plain`], [`OptArg`], [`CollArg`] or
/// [`OptCollArg`], by the form of the argument.
pub trait Arg<T>: Codec<T> + Field<T> {}

impl<T, A: Codec<T> + Field<T>> Arg<T> for A {}

/// A type argument that is a plain type: `Page<Money>`.
#[derive(Debug, Clone, Copy)]
pub struct Plain<C>(pub C);

/// A type argument that is optional: `Page<int32?>`.
#[derive(Debug, Clone, Copy)]
pub struct OptArg<C>(pub C);

/// A type argument that is a list or a map: `Pair<int32, list<text>>`. `F` is its field codec ([`List`] or [`Map`]).
#[derive(Debug, Clone, Copy)]
pub struct CollArg<F>(pub F);

/// A type argument that is an optional list or map: `Page<list<text>?>`.
#[derive(Debug, Clone, Copy)]
pub struct OptCollArg<F>(pub F);

macro_rules! arg_impls {
    ($name:ident, $t:ty, [$($g:tt)*], $codec:expr, $field:expr) => {
        impl<$($g)*> Codec<$t> for $name<A> {
            fn wire(&self) -> WireType {
                let c = $codec(&self.0);
                c.wire()
            }
            fn write(&self, w: &mut Writer, v: &$t) -> Result<(), Error> {
                $codec(&self.0).write(w, v)
            }
            fn read(&self, r: &mut Reader<'_>) -> Result<$t, Error> {
                $codec(&self.0).read(r)
            }
            fn to_json(&self, v: &$t) -> Result<Value, Error> {
                Codec::to_json(&$codec(&self.0), v)
            }
            fn read_json(&self, v: &Value, depth: u32) -> Result<$t, Error> {
                Codec::read_json(&$codec(&self.0), v, depth)
            }
            fn is_enum(&self) -> bool {
                $codec(&self.0).is_enum()
            }
        }

        impl<$($g)*> Field<$t> for $name<A> {
            fn write_field(&self, w: &mut Writer, field: u32, v: &$t) -> Result<(), Error> {
                $field(&self.0).write_field(w, field, v)
            }
            fn read_field(
                &self,
                r: &mut Reader<'_>,
                field: u32,
                wire: WireType,
                slot: &mut Option<$t>,
            ) -> Result<(), Error> {
                $field(&self.0).read_field(r, field, wire, slot)
            }
            fn finish(&self, slot: Option<$t>, field: u32) -> Result<$t, Error> {
                $field(&self.0).finish(slot, field)
            }
            fn to_json(&self, v: &$t) -> Result<Option<Value>, Error> {
                Field::to_json(&$field(&self.0), v)
            }
            fn read_json(&self, v: Option<&Value>, depth: u32) -> Result<$t, Error> {
                Field::read_json(&$field(&self.0), v, depth)
            }
        }
    };
}

arg_impls!(Plain, T, [T, A: Codec<T>], |c| c, Req);
arg_impls!(OptArg, Option<T>, [T, A: Codec<T>], OptItem, Opt);
arg_impls!(CollArg, T, [T, A: Field<T>], Wrap, |f| f);
arg_impls!(OptCollArg, Option<T>, [T, A: Field<T>], |f| OptItem(Wrap(f)), OptColl);

impl<T, F: Field<T>> Field<T> for &F {
    fn write_field(&self, w: &mut Writer, field: u32, v: &T) -> Result<(), Error> {
        (**self).write_field(w, field, v)
    }

    fn read_field(
        &self,
        r: &mut Reader<'_>,
        field: u32,
        wire: WireType,
        slot: &mut Option<T>,
    ) -> Result<(), Error> {
        (**self).read_field(r, field, wire, slot)
    }

    fn finish(&self, slot: Option<T>, field: u32) -> Result<T, Error> {
        (**self).finish(slot, field)
    }

    fn to_json(&self, v: &T) -> Result<Option<Value>, Error> {
        (**self).to_json(v)
    }

    fn read_json(&self, v: Option<&Value>, depth: u32) -> Result<T, Error> {
        (**self).read_json(v, depth)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Scalars

/// `boolean`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Boolean;

impl Codec<bool> for Boolean {
    fn wire(&self) -> WireType {
        WireType::Varint
    }
    fn write(&self, w: &mut Writer, v: &bool) -> Result<(), Error> {
        w.varint(u64::from(*v));
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<bool, Error> {
        match r.varint()? {
            0 => Ok(false),
            1 => Ok(true),
            n => Err(r.error(Code::OutOfRange, format!("{n} is not a boolean"))),
        }
    }
    fn to_json(&self, v: &bool) -> Result<Value, Error> {
        Ok(Value::Bool(*v))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<bool, Error> {
        v.as_bool().ok_or_else(|| wrong_type("a boolean", v))
    }
}

impl KeyCodec<bool> for Boolean {
    fn key_text(&self, k: &bool) -> String {
        k.to_string()
    }
    fn parse_key(&self, s: &str) -> Result<bool, Error> {
        match s {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(json_error(
                Code::BadFormat,
                format!("`{s}` is not a boolean key"),
            )),
        }
    }
}

/// A JSON number that must be an integer: `out-of-range` with a fraction or exponent, or outside `[min, max]`.
fn json_int(v: &Value, min: i128, max: i128) -> Result<i128, Error> {
    let Value::Number(n) = v else {
        return Err(wrong_type("a number", v));
    };
    int_text(n.as_str(), min, max).map_err(|e| e.0)
}

struct IntTextError(Error);

fn int_text(s: &str, min: i128, max: i128) -> Result<i128, IntTextError> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(IntTextError(json_error(
            Code::OutOfRange,
            format!("{s} is not an integer"),
        )));
    }
    match s.parse::<i128>() {
        Ok(v) if (min..=max).contains(&v) => Ok(v),
        _ => Err(IntTextError(json_error(
            Code::OutOfRange,
            format!("{s} is out of range"),
        ))),
    }
}

macro_rules! int_codec {
    ($(#[$doc:meta])* $name:ident, $t:ty, signed) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, Default)]
        pub struct $name;

        impl Codec<$t> for $name {
            fn wire(&self) -> WireType {
                WireType::Varint
            }
            fn write(&self, w: &mut Writer, v: &$t) -> Result<(), Error> {
                w.varint(zigzag(i64::from(*v)));
                Ok(())
            }
            fn read(&self, r: &mut Reader<'_>) -> Result<$t, Error> {
                let n = unzigzag(r.varint()?);
                <$t>::try_from(n).map_err(|_| r.error(Code::OutOfRange, format!("{n} is out of range")))
            }
            fn to_json(&self, v: &$t) -> Result<Value, Error> {
                Ok(Value::Number(Number::from(i64::from(*v))))
            }
            fn read_json(&self, v: &Value, _depth: u32) -> Result<$t, Error> {
                json_int(v, i128::from(<$t>::MIN), i128::from(<$t>::MAX)).map(|n| n as $t)
            }
        }

        impl KeyCodec<$t> for $name {
            fn key_text(&self, k: &$t) -> String {
                k.to_string()
            }
            fn parse_key(&self, s: &str) -> Result<$t, Error> {
                let n = text::parse_i64(s)
                    .ok_or_else(|| json_error(Code::BadFormat, format!("`{s}` is not an integer key")))?;
                <$t>::try_from(n).map_err(|_| json_error(Code::OutOfRange, format!("key {s} is out of range")))
            }
        }
    };
    ($(#[$doc:meta])* $name:ident, $t:ty, unsigned) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, Default)]
        pub struct $name;

        impl Codec<$t> for $name {
            fn wire(&self) -> WireType {
                WireType::Varint
            }
            fn write(&self, w: &mut Writer, v: &$t) -> Result<(), Error> {
                w.varint(u64::from(*v));
                Ok(())
            }
            fn read(&self, r: &mut Reader<'_>) -> Result<$t, Error> {
                let n = r.varint()?;
                <$t>::try_from(n).map_err(|_| r.error(Code::OutOfRange, format!("{n} is out of range")))
            }
            fn to_json(&self, v: &$t) -> Result<Value, Error> {
                Ok(Value::uint(u64::from(*v)))
            }
            fn read_json(&self, v: &Value, _depth: u32) -> Result<$t, Error> {
                json_int(v, 0, i128::from(<$t>::MAX)).map(|n| n as $t)
            }
        }

        impl KeyCodec<$t> for $name {
            fn key_text(&self, k: &$t) -> String {
                k.to_string()
            }
            fn parse_key(&self, s: &str) -> Result<$t, Error> {
                let n = text::parse_u64(s)
                    .ok_or_else(|| json_error(Code::BadFormat, format!("`{s}` is not an integer key")))?;
                <$t>::try_from(n).map_err(|_| json_error(Code::OutOfRange, format!("key {s} is out of range")))
            }
        }
    };
}

int_codec!(
    /// `int8`.
    Int8,
    i8,
    signed
);
int_codec!(
    /// `int16`.
    Int16,
    i16,
    signed
);
int_codec!(
    /// `int32`.
    Int32,
    i32,
    signed
);
int_codec!(
    /// `uint8`.
    UInt8,
    u8,
    unsigned
);
int_codec!(
    /// `uint16`.
    UInt16,
    u16,
    unsigned
);
int_codec!(
    /// `uint32`.
    UInt32,
    u32,
    unsigned
);

/// A 64-bit integer's JSON: a string of digits (`bad-format` if not plain), or a number.
fn json_int64(v: &Value, min: i128, max: i128) -> Result<i128, Error> {
    match v {
        Value::Number(_) => json_int(v, min, max),
        Value::String(s) => {
            let digits = s.strip_prefix('-').unwrap_or(s);
            let plain = !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && (digits == "0" || !digits.starts_with('0'))
                && s != "-0";
            if !plain {
                return Err(json_error(
                    Code::BadFormat,
                    format!("`{s}` is not a plain integer"),
                ));
            }
            int_text(s, min, max).map_err(|e| e.0)
        }
        _ => Err(wrong_type("a string of digits", v)),
    }
}

/// `int64`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Int64;

impl Codec<i64> for Int64 {
    fn wire(&self) -> WireType {
        WireType::Varint
    }
    fn write(&self, w: &mut Writer, v: &i64) -> Result<(), Error> {
        w.varint(zigzag(*v));
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<i64, Error> {
        Ok(unzigzag(r.varint()?))
    }
    fn to_json(&self, v: &i64) -> Result<Value, Error> {
        Ok(Value::str(v.to_string()))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<i64, Error> {
        json_int64(v, i128::from(i64::MIN), i128::from(i64::MAX)).map(|n| n as i64)
    }
}

impl KeyCodec<i64> for Int64 {
    fn key_text(&self, k: &i64) -> String {
        k.to_string()
    }
    fn parse_key(&self, s: &str) -> Result<i64, Error> {
        text::parse_i64(s)
            .ok_or_else(|| json_error(Code::BadFormat, format!("`{s}` is not an int64 key")))
    }
}

/// `uint64`.
#[derive(Debug, Clone, Copy, Default)]
pub struct UInt64;

impl Codec<u64> for UInt64 {
    fn wire(&self) -> WireType {
        WireType::Varint
    }
    fn write(&self, w: &mut Writer, v: &u64) -> Result<(), Error> {
        w.varint(*v);
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<u64, Error> {
        r.varint()
    }
    fn to_json(&self, v: &u64) -> Result<Value, Error> {
        Ok(Value::str(v.to_string()))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<u64, Error> {
        json_int64(v, 0, i128::from(u64::MAX)).map(|n| n as u64)
    }
}

impl KeyCodec<u64> for UInt64 {
    fn key_text(&self, k: &u64) -> String {
        k.to_string()
    }
    fn parse_key(&self, s: &str) -> Result<u64, Error> {
        text::parse_u64(s)
            .ok_or_else(|| json_error(Code::BadFormat, format!("`{s}` is not a uint64 key")))
    }
}

/// A float's JSON: a number, or `"NaN"`, `"Infinity"`, `"-Infinity"`.
fn float_json(text: String, nan: bool, inf: Option<bool>) -> Value {
    if nan {
        Value::str("NaN")
    } else if let Some(neg) = inf {
        Value::str(if neg { "-Infinity" } else { "Infinity" })
    } else {
        // The text is a valid JSON number: digits, `-`, and `.`, never an exponent (text::f64_text).
        Value::Number(Number::parse(&text).unwrap_or_else(|| Number::from(0u64)))
    }
}

/// Reads a float's JSON with `parse`, which gives `None` when a finite number reads as infinite.
fn float_from_json<F>(
    v: &Value,
    parse: impl Fn(&str) -> Option<F>,
    nan: F,
    inf: F,
    neg_inf: F,
) -> Result<F, Error> {
    match v {
        Value::Number(n) => parse(n.as_str())
            .ok_or_else(|| json_error(Code::OutOfRange, format!("{} is out of range", n.as_str()))),
        Value::String(s) => match s.as_str() {
            "NaN" => Ok(nan),
            "Infinity" => Ok(inf),
            "-Infinity" => Ok(neg_inf),
            _ => Err(json_error(
                Code::BadFormat,
                format!("`{s}` is not NaN, Infinity or -Infinity"),
            )),
        },
        _ => Err(wrong_type("a number", v)),
    }
}

/// `float32`: IEEE 754 binary32, every bit pattern kept.
#[derive(Debug, Clone, Copy, Default)]
pub struct Float32;

impl Codec<f32> for Float32 {
    fn wire(&self) -> WireType {
        WireType::I32
    }
    fn write(&self, w: &mut Writer, v: &f32) -> Result<(), Error> {
        w.fixed32(v.to_bits());
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<f32, Error> {
        Ok(f32::from_bits(r.fixed32()?))
    }
    fn to_json(&self, v: &f32) -> Result<Value, Error> {
        let inf = v.is_infinite().then_some(v.is_sign_negative());
        Ok(float_json(text::f32_text(*v), v.is_nan(), inf))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<f32, Error> {
        let parse = |s: &str| s.parse::<f32>().ok().filter(|x| x.is_finite());
        float_from_json(v, parse, f32::NAN, f32::INFINITY, f32::NEG_INFINITY)
    }
}

/// `float64`: IEEE 754 binary64, every bit pattern kept.
#[derive(Debug, Clone, Copy, Default)]
pub struct Float64;

impl Codec<f64> for Float64 {
    fn wire(&self) -> WireType {
        WireType::I64
    }
    fn write(&self, w: &mut Writer, v: &f64) -> Result<(), Error> {
        w.fixed64(v.to_bits());
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<f64, Error> {
        Ok(f64::from_bits(r.fixed64()?))
    }
    fn to_json(&self, v: &f64) -> Result<Value, Error> {
        let inf = v.is_infinite().then_some(v.is_sign_negative());
        Ok(float_json(text::f64_text(*v), v.is_nan(), inf))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<f64, Error> {
        let parse = |s: &str| s.parse::<f64>().ok().filter(|x| x.is_finite());
        float_from_json(v, parse, f64::NAN, f64::INFINITY, f64::NEG_INFINITY)
    }
}

/// `text`: UTF-8.
#[derive(Debug, Clone, Copy, Default)]
pub struct Text;

impl Codec<String> for Text {
    fn wire(&self) -> WireType {
        WireType::Len
    }
    fn write(&self, w: &mut Writer, v: &String) -> Result<(), Error> {
        w.bytes(v.as_bytes());
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<String, Error> {
        let (b, at) = r.len_bytes()?;
        String::from_utf8(b.to_vec())
            .map_err(|_| Error::new(Code::BadUtf8, format!("text is not UTF-8 (at byte {at})")))
    }
    fn to_json(&self, v: &String) -> Result<Value, Error> {
        Ok(Value::str(v.clone()))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<String, Error> {
        json_str(v, "a string").map(str::to_owned)
    }
}

impl KeyCodec<String> for Text {
    fn key_text(&self, k: &String) -> String {
        k.clone()
    }
    fn parse_key(&self, s: &str) -> Result<String, Error> {
        Ok(s.to_owned())
    }
}

/// `binary`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Binary;

impl Codec<Vec<u8>> for Binary {
    fn wire(&self) -> WireType {
        WireType::Len
    }
    fn write(&self, w: &mut Writer, v: &Vec<u8>) -> Result<(), Error> {
        w.bytes(v);
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<Vec<u8>, Error> {
        Ok(r.len_bytes()?.0.to_vec())
    }
    fn to_json(&self, v: &Vec<u8>) -> Result<Value, Error> {
        Ok(Value::str(text::base64(v)))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<Vec<u8>, Error> {
        let s = json_str(v, "a base64 string")?;
        text::parse_base64(s)
            .ok_or_else(|| json_error(Code::BadFormat, "not standard base64 with padding"))
    }
}

/// `uuid`: 16 bytes in RFC 9562 order.
#[derive(Debug, Clone, Copy, Default)]
pub struct Uuid;

impl Codec<UuidValue> for Uuid {
    fn wire(&self) -> WireType {
        WireType::Len
    }
    fn write(&self, w: &mut Writer, v: &UuidValue) -> Result<(), Error> {
        w.bytes(&v.0);
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<UuidValue, Error> {
        let (b, at) = r.len_bytes()?;
        let a: [u8; 16] = b.try_into().map_err(|_| {
            Error::new(
                Code::BadUuid,
                format!("a uuid of {} bytes (at byte {at})", b.len()),
            )
        })?;
        Ok(UuidValue(a))
    }
    fn to_json(&self, v: &UuidValue) -> Result<Value, Error> {
        Ok(Value::str(text::uuid_text(&v.0)))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<UuidValue, Error> {
        self.parse_key(json_str(v, "a uuid string")?)
    }
}

impl KeyCodec<UuidValue> for Uuid {
    fn key_text(&self, k: &UuidValue) -> String {
        text::uuid_text(&k.0)
    }
    fn parse_key(&self, s: &str) -> Result<UuidValue, Error> {
        text::parse_uuid(s)
            .map(UuidValue)
            .ok_or_else(|| json_error(Code::BadFormat, format!("`{s}` is not a hyphenated uuid")))
    }
}

/// `date`: days since 0001-01-01.
#[derive(Debug, Clone, Copy, Default)]
pub struct Date;

impl Codec<DateValue> for Date {
    fn wire(&self) -> WireType {
        WireType::Varint
    }
    fn write(&self, w: &mut Writer, v: &DateValue) -> Result<(), Error> {
        w.varint(v.day() as u64);
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<DateValue, Error> {
        let n = r.varint()?;
        i32::try_from(n)
            .ok()
            .and_then(|d| DateValue::new(d).ok())
            .ok_or_else(|| r.error(Code::OutOfRange, format!("day {n} is after 9999-12-31")))
    }
    fn to_json(&self, v: &DateValue) -> Result<Value, Error> {
        Ok(Value::str(self.key_text(v)))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<DateValue, Error> {
        self.parse_key(json_str(v, "a date string")?)
    }
}

impl KeyCodec<DateValue> for Date {
    fn key_text(&self, k: &DateValue) -> String {
        // Every Date is in range, so it has a text.
        text::date_text(k.day()).unwrap_or_default()
    }
    fn parse_key(&self, s: &str) -> Result<DateValue, Error> {
        text::parse_date(s)
            .and_then(|d| DateValue::new(d).ok())
            .ok_or_else(|| json_error(Code::BadFormat, format!("`{s}` is not a date YYYY-MM-DD")))
    }
}

/// `time`: ticks since midnight.
#[derive(Debug, Clone, Copy, Default)]
pub struct Time;

impl Codec<TimeValue> for Time {
    fn wire(&self) -> WireType {
        WireType::Varint
    }
    fn write(&self, w: &mut Writer, v: &TimeValue) -> Result<(), Error> {
        w.varint(v.ticks() as u64);
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<TimeValue, Error> {
        let n = r.varint()?;
        i64::try_from(n)
            .ok()
            .and_then(|t| TimeValue::new(t).ok())
            .ok_or_else(|| r.error(Code::OutOfRange, format!("{n} ticks is not a time of day")))
    }
    fn to_json(&self, v: &TimeValue) -> Result<Value, Error> {
        Ok(Value::str(text::time_text(v.ticks())))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<TimeValue, Error> {
        let s = json_str(v, "a time string")?;
        text::parse_time(s)
            .and_then(|t| TimeValue::new(t).ok())
            .ok_or_else(|| json_error(Code::BadFormat, format!("`{s}` is not a time hh:mm:ss")))
    }
}

/// `instant`: UTC ticks since 0001-01-01T00:00:00Z. A decoded instant has offset 0.
#[derive(Debug, Clone, Copy, Default)]
pub struct Instant;

impl Codec<TimestampTz> for Instant {
    fn wire(&self) -> WireType {
        WireType::Varint
    }
    fn write(&self, w: &mut Writer, v: &TimestampTz) -> Result<(), Error> {
        w.varint(v.utc() as u64);
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<TimestampTz, Error> {
        let n = r.varint()?;
        i64::try_from(n)
            .ok()
            .and_then(|t| TimestampTz::new(t, 0).ok())
            .ok_or_else(|| {
                r.error(
                    Code::OutOfRange,
                    format!("{n} ticks is after 9999-12-31T23:59:59.9999999Z"),
                )
            })
    }
    fn to_json(&self, v: &TimestampTz) -> Result<Value, Error> {
        Ok(Value::str(text::instant_text(v.utc()).unwrap_or_default()))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<TimestampTz, Error> {
        let s = json_str(v, "an RFC 3339 string")?;
        match text::parse_instant(s) {
            Ok(t) => TimestampTz::new(t, 0)
                .map_err(|_| json_error(Code::OutOfRange, format!("`{s}` is out of range"))),
            Err(text::InstantTextError::Range) => Err(json_error(
                Code::OutOfRange,
                format!("`{s}` is out of range"),
            )),
            Err(text::InstantTextError::Form) => Err(json_error(
                Code::BadFormat,
                format!("`{s}` is not RFC 3339"),
            )),
        }
    }
}

/// `duration`: ticks, ZigZag.
#[derive(Debug, Clone, Copy, Default)]
pub struct Duration;

impl Codec<IntervalDs> for Duration {
    fn wire(&self) -> WireType {
        WireType::Varint
    }
    fn write(&self, w: &mut Writer, v: &IntervalDs) -> Result<(), Error> {
        w.varint(zigzag(v.0));
        Ok(())
    }
    fn read(&self, r: &mut Reader<'_>) -> Result<IntervalDs, Error> {
        Ok(IntervalDs(unzigzag(r.varint()?)))
    }
    fn to_json(&self, v: &IntervalDs) -> Result<Value, Error> {
        Ok(Value::str(text::duration_text(v.0)))
    }
    fn read_json(&self, v: &Value, _depth: u32) -> Result<IntervalDs, Error> {
        let s = json_str(v, "a duration string")?;
        match text::parse_duration(s) {
            Ok(t) => Ok(IntervalDs(t)),
            Err(text::DurationTextError::Range) => Err(json_error(
                Code::OutOfRange,
                format!("`{s}` is out of range"),
            )),
            Err(text::DurationTextError::Form) => Err(json_error(
                Code::BadFormat,
                format!("`{s}` is not seconds `1.5s`"),
            )),
        }
    }
}

/// `decimal(p, s)`: the unscaled value at scale s, ZigZag `VARINT` for p ≤ 18, else minimal big-endian two's
/// complement in a `LEN`.
#[derive(Debug, Clone, Copy)]
pub struct Decimal {
    pub precision: u8,
    pub scale: u8,
}

impl Decimal {
    pub const fn new(precision: u8, scale: u8) -> Decimal {
        Decimal { precision, scale }
    }

    fn wide(&self) -> bool {
        self.precision > 18
    }

    /// The unscaled value at this scale; `out-of-range` if it has more fraction digits or 10^p or more.
    pub fn unscaled(&self, v: &DecimalValue) -> Result<i128, Error> {
        let at = v.rescale_exact(self.scale).map_err(|_| {
            Error::new(
                Code::OutOfRange,
                format!(
                    "a decimal with more fraction digits than scale {}",
                    self.scale
                ),
            )
        })?;
        if at.coefficient().unsigned_abs() >= text::pow10(self.precision).unsigned_abs() {
            return Err(Error::new(
                Code::OutOfRange,
                format!("a decimal with more than {} digits", self.precision),
            ));
        }
        Ok(at.coefficient())
    }

    fn value(&self, unscaled: i128) -> Result<DecimalValue, Error> {
        if unscaled.unsigned_abs() >= text::pow10(self.precision).unsigned_abs() {
            return Err(Error::new(
                Code::OutOfRange,
                format!("a decimal with more than {} digits", self.precision),
            ));
        }
        DecimalValue::new(unscaled, self.scale)
            .map_err(|e| Error::new(Code::OutOfRange, e.to_string()))
    }
}

/// The minimal big-endian two's complement bytes of `v`: no leading `00` before a byte below `80`, no leading
/// `FF` before one of `80` or above.
pub fn twos_complement(v: i128) -> Vec<u8> {
    let b = v.to_be_bytes();
    let mut start = 0;
    while start < 15 {
        let (x, next) = (b[start], b[start + 1]);
        if (x == 0x00 && next < 0x80) || (x == 0xff && next >= 0x80) {
            start += 1;
        } else {
            break;
        }
    }
    b[start..].to_vec()
}

/// Reads minimal two's complement; `None` when empty or not minimal, `Some(Err(()))` when it needs more than 128
/// bits.
pub fn parse_twos_complement(b: &[u8]) -> Option<Result<i128, ()>> {
    let (&first, rest) = b.split_first()?;
    if let Some(&next) = rest.first()
        && ((first == 0x00 && next < 0x80) || (first == 0xff && next >= 0x80))
    {
        return None;
    }
    if b.len() > 16 {
        return Some(Err(()));
    }
    let fill = if first >= 0x80 { 0xff } else { 0x00 };
    let mut a = [fill; 16];
    a[16 - b.len()..].copy_from_slice(b);
    Some(Ok(i128::from_be_bytes(a)))
}

impl Codec<DecimalValue> for Decimal {
    fn wire(&self) -> WireType {
        if self.wide() {
            WireType::Len
        } else {
            WireType::Varint
        }
    }

    fn write(&self, w: &mut Writer, v: &DecimalValue) -> Result<(), Error> {
        let u = self.unscaled(v)?;
        if self.wide() {
            w.bytes(&twos_complement(u));
        } else {
            // p ≤ 18, so |u| < 10^18 fits an i64.
            w.varint(zigzag(u as i64));
        }
        Ok(())
    }

    fn read(&self, r: &mut Reader<'_>) -> Result<DecimalValue, Error> {
        let at = r.offset();
        let u = if self.wide() {
            let (b, at) = r.len_bytes()?;
            match parse_twos_complement(b) {
                None => {
                    return Err(Error::new(
                        Code::BadDecimal,
                        format!(
                            "a decimal is empty or not minimal two's complement (at byte {at})"
                        ),
                    ));
                }
                Some(Err(())) => {
                    return Err(Error::new(
                        Code::OutOfRange,
                        format!("a decimal of {} bytes (at byte {at})", b.len()),
                    ));
                }
                Some(Ok(u)) => u,
            }
        } else {
            i128::from(unzigzag(r.varint()?))
        };
        self.value(u)
            .map_err(|e| Error::new(e.code, format!("{} (at byte {at})", e.detail)))
    }

    fn to_json(&self, v: &DecimalValue) -> Result<Value, Error> {
        Ok(Value::str(text::decimal_text(
            self.unscaled(v)?,
            self.scale,
        )))
    }

    fn read_json(&self, v: &Value, _depth: u32) -> Result<DecimalValue, Error> {
        let s = json_str(v, "a decimal string")?;
        match text::parse_decimal(s, self.precision, self.scale) {
            Ok(u) => self.value(u),
            Err(text::DecimalTextError::Range) => Err(json_error(
                Code::OutOfRange,
                format!("`{s}` is out of range"),
            )),
            Err(text::DecimalTextError::Form) => Err(json_error(
                Code::BadFormat,
                format!("`{s}` is not a decimal"),
            )),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Replies (wiki ARCH-RPC-Format, "Replies")

/// The reply of `-> T` or `-> T?`: an implicit record whose field 1 is the value, with the field rules of `F`
/// ([`Req`], [`Opt`], [`List`], ...). In JSON it is the value itself, or `null` for an absent optional result.
#[derive(Debug, Clone, Copy)]
pub struct ValueReply<F>(pub F);

impl<T, F: Field<T>> RecordCodec<T> for ValueReply<F> {
    fn write_body(&self, w: &mut Writer, v: &T) -> Result<(), Error> {
        self.0.write_field(w, 1, v)
    }

    fn read_body(&self, r: &mut Reader<'_>) -> Result<T, Error> {
        let mut slot = None;
        while let Some((n, wt)) = r.next_field()? {
            if n == 1 {
                self.0.read_field(r, 1, wt, &mut slot)?;
            } else {
                r.skip(wt)?;
            }
        }
        self.0.finish(slot, 1).map_err(|e| e.within("reply"))
    }

    fn to_json(&self, v: &T) -> Result<Value, Error> {
        Ok(self.0.to_json(v)?.unwrap_or(Value::Null))
    }

    fn read_json(&self, v: &Value, depth: u32) -> Result<T, Error> {
        self.0.read_json(Some(v), depth)
    }
}

/// The reply of `-> T ! E`: exactly one of field 1 (the value, with the field rules of `FV`) and field 2 (the
/// error, a record or enum). With neither, a list or map result is the empty one (decision 30) and anything else
/// is `bad-reply`.
#[derive(Debug, Clone, Copy)]
pub struct ResultReply<FV, CE>(pub FV, pub CE);

impl<FV, CE> ResultReply<FV, CE> {
    /// The JSON of the error, for the debug mode's problem details `error` member.
    pub fn error_json<E>(&self, e: &E) -> Result<Value, Error>
    where
        CE: Codec<E>,
    {
        self.1.to_json(e)
    }
}

impl<T, E, FV: Field<T>, CE: Codec<E>> RecordCodec<Result<T, E>> for ResultReply<FV, CE> {
    fn write_body(&self, w: &mut Writer, v: &Result<T, E>) -> Result<(), Error> {
        match v {
            Ok(v) => self.0.write_field(w, 1, v),
            Err(e) => Req(&self.1).write_field(w, 2, e),
        }
    }

    fn read_body(&self, r: &mut Reader<'_>) -> Result<Result<T, E>, Error> {
        let (mut value, mut error) = (None, None);
        while let Some((n, wt)) = r.next_field()? {
            match n {
                1 => self.0.read_field(r, 1, wt, &mut value)?,
                2 => Req(&self.1).read_field(r, 2, wt, &mut error)?,
                _ => r.skip(wt)?,
            }
        }
        match (value, error) {
            (Some(_), Some(_)) => {
                Err(r.error(Code::BadReply, "a reply has both a value and an error"))
            }
            (None, Some(e)) => Ok(Err(e)),
            (value, None) => {
                self.0.finish(value, 1).map(Ok).map_err(|_| {
                    r.error(Code::BadReply, "a reply has neither a value nor an error")
                })
            }
        }
    }

    /// The value's JSON for a success, or `{"error": ...}` for an error (the debug mode puts the error in problem
    /// details instead; see [`ResultReply::error_json`]).
    fn to_json(&self, v: &Result<T, E>) -> Result<Value, Error> {
        match v {
            Ok(v) => Ok(self.0.to_json(v)?.unwrap_or(Value::Null)),
            Err(e) => Ok(Value::Object(vec![(
                "error".to_owned(),
                self.1.to_json(e)?,
            )])),
        }
    }

    /// Reads a success's JSON.
    fn read_json(&self, v: &Value, depth: u32) -> Result<Result<T, E>, Error> {
        self.0.read_json(Some(v), depth).map(Ok)
    }
}

/// The head message of a server-streaming method with `! E` (wiki ARCH-RPC-Format, "Replies"; decision 36):
/// `Ok(())`, the empty record, when the call succeeded and its items follow, or `Err(e)`, field 2, as the call's only
/// message. Any other field is skipped, as for unknown fields. The JSON debug mode has no streaming calls, so the head
/// has no JSON.
#[derive(Debug, Clone, Copy)]
pub struct StreamHead<CE>(pub CE);

impl<E, CE: Codec<E>> RecordCodec<Result<(), E>> for StreamHead<CE> {
    fn write_body(&self, w: &mut Writer, v: &Result<(), E>) -> Result<(), Error> {
        match v {
            Ok(()) => Ok(()),
            Err(e) => Req(&self.0).write_field(w, 2, e),
        }
    }

    fn read_body(&self, r: &mut Reader<'_>) -> Result<Result<(), E>, Error> {
        let mut error = None;
        while let Some((n, wt)) = r.next_field()? {
            match n {
                2 => Req(&self.0).read_field(r, 2, wt, &mut error)?,
                _ => r.skip(wt)?,
            }
        }
        Ok(match error {
            Some(e) => Err(e),
            None => Ok(()),
        })
    }

    fn to_json(&self, _: &Result<(), E>) -> Result<Value, Error> {
        Err(Error::new(
            Code::WrongType,
            "a stream head has no JSON: the JSON debug mode is unary only",
        ))
    }

    fn read_json(&self, _: &Value, _: u32) -> Result<Result<(), E>, Error> {
        Err(Error::new(
            Code::WrongType,
            "a stream head has no JSON: the JSON debug mode is unary only",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_head_is_empty_or_the_error() {
        let head = StreamHead(Text);
        assert_eq!(
            encode(&head, &Ok::<(), String>(())).unwrap(),
            Vec::<u8>::new()
        );
        let e = encode(&head, &Err::<(), String>("x".to_owned())).unwrap();
        assert_eq!(e, [0x12, 0x01, b'x']);
        assert_eq!(decode(&head, &e).unwrap(), Err("x".to_owned()));
        assert_eq!(decode(&head, &[]).unwrap(), Ok(()));
        // A field 1 is skipped, as an unknown field is.
        assert_eq!(decode(&head, &[0x08, 0x01]).unwrap(), Ok(()));
    }

    #[test]
    fn twos_complement_is_minimal() {
        for (v, b) in [
            (0i128, &[0x00][..]),
            (1, &[0x01]),
            (127, &[0x7f]),
            (128, &[0x00, 0x80]),
            (-1, &[0xff]),
            (-128, &[0x80]),
            (-129, &[0xff, 0x7f]),
            (255, &[0x00, 0xff]),
        ] {
            assert_eq!(twos_complement(v), b, "{v}");
            assert_eq!(parse_twos_complement(b), Some(Ok(v)));
        }
        assert_eq!(twos_complement(i128::MIN).len(), 16);
        assert_eq!(parse_twos_complement(&[]), None);
        assert_eq!(parse_twos_complement(&[0x00, 0x7f]), None);
        assert_eq!(parse_twos_complement(&[0xff, 0x80]), None);
        assert_eq!(parse_twos_complement(&[0x01; 17]), Some(Err(())));
    }

    #[test]
    fn decimals_are_written_at_their_scale() {
        let d = Decimal::new(9, 2);
        let mut w = Writer::new();
        d.write(&mut w, &DecimalValue::parse("1.5").unwrap())
            .unwrap();
        assert_eq!(w.as_bytes(), &[0xac, 0x02]); // ZigZag(150) = 300
        let back = d.read(&mut Reader::new(w.as_bytes())).unwrap();
        assert_eq!((back.coefficient(), back.scale()), (150, 2));
        let too_fine = d.write(&mut Writer::new(), &DecimalValue::parse("1.555").unwrap());
        assert_eq!(too_fine.unwrap_err().code, Code::OutOfRange);
        let too_big = d.write(
            &mut Writer::new(),
            &DecimalValue::parse("10000000").unwrap(),
        );
        assert_eq!(too_big.unwrap_err().code, Code::OutOfRange);
    }

    #[test]
    fn a_result_reply_has_exactly_one_field_or_an_empty_collection() {
        let list = ResultReply(List(Int32), Enum::<FakeCodec>::new());
        let scalar = ResultReply(Req(Int32), Enum::<FakeCodec>::new());
        // Neither field: an empty list for a list result, bad-reply otherwise (decision 30).
        assert_eq!(decode(&list, &[]), Ok(Ok(vec![])));
        assert_eq!(decode(&scalar, &[]).unwrap_err().code, Code::BadReply);
        // Both fields.
        assert_eq!(
            decode(&scalar, &[0x08, 0x02, 0x10, 0x01]).unwrap_err().code,
            Code::BadReply
        );
        assert_eq!(decode(&scalar, &[0x10, 0x01]), Ok(Err(Fake::One)));
        assert_eq!(encode(&scalar, &Ok(1)).unwrap(), [0x08, 0x02]);
        assert_eq!(encode(&list, &Ok(vec![])).unwrap(), Vec::<u8>::new());
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Fake {
        One,
    }

    struct FakeCodec;

    impl WireEnum for FakeCodec {
        type Value = Fake;
        fn number(_: Fake) -> u64 {
            1
        }
        fn from_number(n: u64) -> Option<Fake> {
            (n == 1).then_some(Fake::One)
        }
        fn name(_: Fake) -> &'static str {
            "one"
        }
        fn from_name(s: &str) -> Option<Fake> {
            (s == "one").then_some(Fake::One)
        }
    }

    #[test]
    fn an_enum_is_its_number_and_its_name() {
        let c = Enum::<FakeCodec>::new();
        let mut w = Writer::new();
        c.write(&mut w, &Fake::One).unwrap();
        assert_eq!(w.into_bytes(), [1]);
        assert_eq!(Codec::to_json(&c, &Fake::One).unwrap(), Value::str("one"));
        assert!(c.is_enum());
    }

    #[test]
    fn a_type_argument_is_both_an_item_and_a_field() {
        // `Pair<int32?, list<text>>`: field 1 is `A`, an optional; an item of `list<B>` wraps B's list.
        let a = OptArg(Int32);
        let mut w = Writer::new();
        a.write_field(&mut w, 1, &Some(5)).unwrap();
        a.write_field(&mut w, 2, &None).unwrap();
        assert_eq!(w.into_bytes(), [0x08, 0x0a]);
        let b = CollArg(List(Text));
        let mut w = Writer::new();
        List(&b)
            .write_field(&mut w, 1, &vec![vec!["x".to_owned()]])
            .unwrap();
        assert_eq!(w.into_bytes(), [0x0a, 0x03, 0x0a, 0x01, b'x']);
    }
}
