//! Vectors and batches (DB 41 decisions 2, 3, 4, 15 and 26; wiki CrossDB-Architecture, "Execution").
//!
//! A [`Batch`] holds up to [`VECTOR_SIZE`] rows as one [`Vector`] per column, a per-batch table of graph elements,
//! and an optional selection vector of the rows still live. Each vector is one buffer of values in the type's native
//! form plus a validity bitmask in DB 4's word layout (bit `i` of word `i / 64` set when row `i` is not NULL), the
//! layout DB 27's C ABI hands to .NET without a transform:
//!
//! - fixed-width types (`BOOLEAN` as one byte, the integers up to 64 bits, `FLOAT16/32/64`, the date, time and
//!   interval types, `UUID`) are a plain array of their native values;
//! - `TEXT` and `BINARY` are 16-byte [`View`]s: length, a 4-byte prefix, then either the rest inline (up to 12 bytes)
//!   or a buffer index and an offset into the vector's data buffers (Umbra's string layout, as Arrow's `StringView`);
//! - every type with no fixed native form (`DECIMAL`, the 128- and 256-bit numbers, `ARRAY`, `MULTISET`, `ROW`,
//!   `RECORD`, `ANY`, `JSON`, `DOCUMENT`, `HIERARCHY`) is held as its DB 23 `row-key/1` value bytes behind a view;
//! - `NODE` and `EDGE` are `u32` indexes into the batch's [`Elements`] table; a `PATH` is a view whose bytes are the
//!   little-endian `u32` indexes of its elements.

use std::collections::HashMap;
use std::sync::Arc;

use crossdb_types::key::{self, KeyColumn};
use crossdb_types::num::F16;
use crossdb_types::record;
use crossdb_types::time::{Date, IntervalDs, IntervalYm, Time, TimeTz, Timestamp, TimestampTz};
use crossdb_types::ty::Type;
use crossdb_types::uuid::Uuid;
use crossdb_types::value::{GraphElement, Value};

use crate::error::ExecError;

/// The rows a vector holds at most (decision 3, DuckDB's `STANDARD_VECTOR_SIZE`).
pub const VECTOR_SIZE: usize = 2048;

/// The longest value a view keeps inline.
pub const INLINE_LEN: usize = 12;

/// What a column holds in CrossQL's result model (DB 167; decision 15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Relational,
    Document,
    Node,
    Edge,
    Path,
    Hierarchy,
}

impl Model {
    /// The model of a column of type `ty`.
    pub fn of(ty: &Type) -> Model {
        match ty {
            Type::Document | Type::Json => Model::Document,
            Type::Node => Model::Node,
            Type::Edge => Model::Edge,
            Type::Path => Model::Path,
            Type::Hierarchy => Model::Hierarchy,
            _ => Model::Relational,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Model::Relational => "relational",
            Model::Document => "document",
            Model::Node => "node",
            Model::Edge => "edge",
            Model::Path => "path",
            Model::Hierarchy => "hierarchy",
        }
    }
}

/// A result column's metadata (decision 15).
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnMeta {
    pub name: String,
    pub ty: Type,
    pub nullable: bool,
    pub model: Model,
}

impl ColumnMeta {
    pub fn new(name: impl Into<String>, ty: Type, nullable: bool) -> ColumnMeta {
        let model = Model::of(&ty);
        ColumnMeta {
            name: name.into(),
            ty,
            nullable,
            model,
        }
    }
}

/// A 16-byte view of a variable-length value: `len` (u32 LE), then 12 inline bytes when `len <= 12`, else a 4-byte
/// prefix, the buffer index (u32 LE) and the offset (u32 LE).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(C)]
pub struct View(pub [u8; 16]);

impl View {
    pub fn len(&self) -> usize {
        u32::from_le_bytes(self.0[0..4].try_into().unwrap()) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn prefix(&self) -> [u8; 4] {
        self.0[4..8].try_into().unwrap()
    }

    fn buffer(&self) -> usize {
        u32::from_le_bytes(self.0[8..12].try_into().unwrap()) as usize
    }

    fn offset(&self) -> usize {
        u32::from_le_bytes(self.0[12..16].try_into().unwrap()) as usize
    }

    fn inline(bytes: &[u8]) -> View {
        let mut v = [0u8; 16];
        v[0..4].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        v[4..4 + bytes.len()].copy_from_slice(bytes);
        View(v)
    }

    fn outline(bytes: &[u8], buffer: usize, offset: usize) -> View {
        let mut v = [0u8; 16];
        v[0..4].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
        v[4..8].copy_from_slice(&bytes[..4]);
        v[8..12].copy_from_slice(&(buffer as u32).to_le_bytes());
        v[12..16].copy_from_slice(&(offset as u32).to_le_bytes());
        View(v)
    }
}

/// The views of one vector and the data buffers they point into.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Views {
    pub views: Vec<View>,
    pub buffers: Vec<Arc<Vec<u8>>>,
}

/// The size of one data buffer before a new one is started.
const BUFFER_SIZE: usize = 32 * 1024;

impl Views {
    /// The bytes of view `i`.
    pub fn get(&self, i: usize) -> &[u8] {
        let v = &self.views[i];
        let n = v.len();
        if n <= INLINE_LEN {
            &v.0[4..4 + n]
        } else {
            &self.buffers[v.buffer()][v.offset()..v.offset() + n]
        }
    }

    /// Appends `bytes`.
    pub fn push(&mut self, bytes: &[u8]) {
        if bytes.len() <= INLINE_LEN {
            self.views.push(View::inline(bytes));
            return;
        }
        let need_new = match self.buffers.last() {
            Some(b) => Arc::strong_count(b) > 1 || b.len() + bytes.len() > b.capacity(),
            None => true,
        };
        if need_new {
            self.buffers
                .push(Arc::new(Vec::with_capacity(BUFFER_SIZE.max(bytes.len()))));
        }
        let index = self.buffers.len() - 1;
        let buf = Arc::get_mut(self.buffers.last_mut().unwrap()).expect("unshared buffer");
        let offset = buf.len();
        buf.extend_from_slice(bytes);
        self.views.push(View::outline(bytes, index, offset));
    }

    /// The bytes held in data buffers (for memory accounting).
    pub fn data_bytes(&self) -> usize {
        self.buffers.iter().map(|b| b.capacity()).sum()
    }
}

/// A batch's graph elements, referred to by `NODE`, `EDGE` and `PATH` columns by index (decision 15).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Elements {
    items: Vec<GraphElement>,
    index: HashMap<GraphElement, u32>,
}

impl Elements {
    /// The index of `e`, adding it when new.
    pub fn intern(&mut self, e: &GraphElement) -> u32 {
        if let Some(i) = self.index.get(e) {
            return *i;
        }
        let i = self.items.len() as u32;
        self.items.push(e.clone());
        self.index.insert(e.clone(), i);
        i
    }

    pub fn get(&self, i: u32) -> &GraphElement {
        &self.items[i as usize]
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn items(&self) -> &[GraphElement] {
        &self.items
    }
}

/// A vector's values in their native form.
#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    Bool(Vec<bool>),
    I8(Vec<i8>),
    I16(Vec<i16>),
    I32(Vec<i32>),
    I64(Vec<i64>),
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
    U64(Vec<u64>),
    F16(Vec<u16>),
    F32(Vec<f32>),
    F64(Vec<f64>),
    /// Days since 0001-01-01.
    Date(Vec<i32>),
    /// Ticks since midnight.
    Time(Vec<i64>),
    /// Local ticks since midnight and the offset in minutes.
    TimeTz(Vec<i64>, Vec<i16>),
    /// Ticks since 0001-01-01T00:00:00.
    Timestamp(Vec<i64>),
    /// The UTC instant in ticks and the original offset in minutes.
    TimestampTz(Vec<i64>, Vec<i16>),
    IntervalYm(Vec<i32>),
    IntervalDs(Vec<i64>),
    Uuid(Vec<[u8; 16]>),
    /// `TEXT` (UTF-8), `BINARY`, and the types held as `row-key/1` bytes.
    Views(Views),
    /// `NODE` and `EDGE`: indexes into the batch's element table.
    Elements(Vec<u32>),
}

/// How a type is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Physical {
    Native,
    Text,
    Binary,
    /// `row-key/1` value bytes.
    Encoded,
    /// The Storage-Format variable-width bytes (`row-record/1` value bytes), as the C ABI carries them: `JSON` and
    /// `DOCUMENT`, which have no key encoding (DB 18 decision 231).
    Variable,
    Element,
    Path,
}

/// How values of `ty` are held.
pub fn physical(ty: &Type) -> Physical {
    match ty {
        Type::Text => Physical::Text,
        Type::Binary => Physical::Binary,
        Type::Node | Type::Edge => Physical::Element,
        Type::Path => Physical::Path,
        Type::Json | Type::Document => Physical::Variable,
        Type::Boolean
        | Type::Int8
        | Type::Int16
        | Type::Int32
        | Type::Int64
        | Type::UInt8
        | Type::UInt16
        | Type::UInt32
        | Type::UInt64
        | Type::Float16
        | Type::Float32
        | Type::Float64
        | Type::Date
        | Type::Time
        | Type::TimeTz
        | Type::Timestamp
        | Type::TimestampTz
        | Type::IntervalYm
        | Type::IntervalDs
        | Type::Uuid => Physical::Native,
        _ => Physical::Encoded,
    }
}

impl Data {
    /// An empty buffer for values of `ty`.
    pub fn empty(ty: &Type, cap: usize) -> Data {
        match ty {
            Type::Boolean => Data::Bool(Vec::with_capacity(cap)),
            Type::Int8 => Data::I8(Vec::with_capacity(cap)),
            Type::Int16 => Data::I16(Vec::with_capacity(cap)),
            Type::Int32 => Data::I32(Vec::with_capacity(cap)),
            Type::Int64 => Data::I64(Vec::with_capacity(cap)),
            Type::UInt8 => Data::U8(Vec::with_capacity(cap)),
            Type::UInt16 => Data::U16(Vec::with_capacity(cap)),
            Type::UInt32 => Data::U32(Vec::with_capacity(cap)),
            Type::UInt64 => Data::U64(Vec::with_capacity(cap)),
            Type::Float16 => Data::F16(Vec::with_capacity(cap)),
            Type::Float32 => Data::F32(Vec::with_capacity(cap)),
            Type::Float64 => Data::F64(Vec::with_capacity(cap)),
            Type::Date => Data::Date(Vec::with_capacity(cap)),
            Type::Time => Data::Time(Vec::with_capacity(cap)),
            Type::TimeTz => Data::TimeTz(Vec::with_capacity(cap), Vec::with_capacity(cap)),
            Type::Timestamp => Data::Timestamp(Vec::with_capacity(cap)),
            Type::TimestampTz => {
                Data::TimestampTz(Vec::with_capacity(cap), Vec::with_capacity(cap))
            }
            Type::IntervalYm => Data::IntervalYm(Vec::with_capacity(cap)),
            Type::IntervalDs => Data::IntervalDs(Vec::with_capacity(cap)),
            Type::Uuid => Data::Uuid(Vec::with_capacity(cap)),
            Type::Node | Type::Edge => Data::Elements(Vec::with_capacity(cap)),
            _ => Data::Views(Views {
                views: Vec::with_capacity(cap),
                buffers: Vec::new(),
            }),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Data::Bool(v) => v.len(),
            Data::I8(v) => v.len(),
            Data::I16(v) => v.len(),
            Data::I32(v) | Data::Date(v) | Data::IntervalYm(v) => v.len(),
            Data::I64(v)
            | Data::Time(v)
            | Data::Timestamp(v)
            | Data::IntervalDs(v)
            | Data::TimeTz(v, _)
            | Data::TimestampTz(v, _) => v.len(),
            Data::U8(v) => v.len(),
            Data::U16(v) | Data::F16(v) => v.len(),
            Data::U32(v) | Data::Elements(v) => v.len(),
            Data::U64(v) => v.len(),
            Data::F32(v) => v.len(),
            Data::F64(v) => v.len(),
            Data::Uuid(v) => v.len(),
            Data::Views(v) => v.views.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends the type's zero value (the slot of a NULL).
    fn push_zero(&mut self) {
        match self {
            Data::Bool(v) => v.push(false),
            Data::I8(v) => v.push(0),
            Data::I16(v) => v.push(0),
            Data::I32(v) | Data::Date(v) | Data::IntervalYm(v) => v.push(0),
            Data::I64(v) | Data::Time(v) | Data::Timestamp(v) | Data::IntervalDs(v) => v.push(0),
            Data::TimeTz(a, b) | Data::TimestampTz(a, b) => {
                a.push(0);
                b.push(0);
            }
            Data::U8(v) => v.push(0),
            Data::U16(v) | Data::F16(v) => v.push(0),
            Data::U32(v) | Data::Elements(v) => v.push(0),
            Data::U64(v) => v.push(0),
            Data::F32(v) => v.push(0.0),
            Data::F64(v) => v.push(0.0),
            Data::Uuid(v) => v.push([0; 16]),
            Data::Views(v) => v.views.push(View::default()),
        }
    }

    /// Bytes held (for memory accounting).
    pub fn bytes(&self) -> usize {
        let n = self.len();
        match self {
            Data::Bool(_) | Data::I8(_) | Data::U8(_) => n,
            Data::I16(_) | Data::U16(_) | Data::F16(_) => 2 * n,
            Data::I32(_) | Data::U32(_) | Data::F32(_) | Data::Date(_) | Data::IntervalYm(_) => {
                4 * n
            }
            Data::Elements(_) => 4 * n,
            Data::TimeTz(..) | Data::TimestampTz(..) => 10 * n,
            Data::Uuid(_) => 16 * n,
            Data::Views(v) => 16 * n + v.data_bytes(),
            _ => 8 * n,
        }
    }
}

/// A validity bitmask in DB 4's word layout: bit `i` of word `i / 64` is set when row `i` is not NULL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Validity {
    words: Vec<u64>,
    len: usize,
}

impl Validity {
    pub fn with_capacity(cap: usize) -> Validity {
        Validity {
            words: Vec::with_capacity(cap.div_ceil(64)),
            len: 0,
        }
    }

    pub fn push(&mut self, valid: bool) {
        if self.len.is_multiple_of(64) {
            self.words.push(0);
        }
        if valid {
            *self.words.last_mut().unwrap() |= 1 << (self.len % 64);
        }
        self.len += 1;
    }

    pub fn get(&self, i: usize) -> bool {
        self.words[i / 64] >> (i % 64) & 1 == 1
    }

    pub fn set(&mut self, i: usize, valid: bool) {
        if valid {
            self.words[i / 64] |= 1 << (i % 64);
        } else {
            self.words[i / 64] &= !(1 << (i % 64));
        }
    }

    pub fn words(&self) -> &[u64] {
        &self.words
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether every row is valid.
    pub fn all_valid(&self) -> bool {
        let full = self.len / 64;
        self.words[..full].iter().all(|w| *w == u64::MAX)
            && (self.len.is_multiple_of(64) || {
                let rest = self.len % 64;
                self.words[full] == (1u64 << rest) - 1
            })
    }

    /// Rebuilds from words (spill files).
    pub fn from_words(words: Vec<u64>, len: usize) -> Option<Validity> {
        if words.len() != len.div_ceil(64) {
            return None;
        }
        if !len.is_multiple_of(64) && words[len / 64] >> (len % 64) != 0 {
            return None;
        }
        Some(Validity { words, len })
    }
}

/// One column of a batch.
#[derive(Clone, Debug, PartialEq)]
pub struct Vector {
    pub ty: Type,
    pub data: Data,
    pub validity: Validity,
}

impl Vector {
    pub fn new(ty: Type) -> Vector {
        Vector::with_capacity(ty, VECTOR_SIZE)
    }

    pub fn with_capacity(ty: Type, cap: usize) -> Vector {
        let data = Data::empty(&ty, cap);
        Vector {
            ty,
            data,
            validity: Validity::with_capacity(cap),
        }
    }

    pub fn len(&self) -> usize {
        self.validity.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_null(&self, i: usize) -> bool {
        !self.validity.get(i)
    }

    pub fn push_null(&mut self) {
        self.data.push_zero();
        self.validity.push(false);
    }

    /// The raw bytes of a view-held value (`TEXT`, `BINARY`, encoded types, `PATH`).
    pub fn view_bytes(&self, i: usize) -> &[u8] {
        match &self.data {
            Data::Views(v) => v.get(i),
            _ => panic!("view_bytes on a native vector"),
        }
    }

    /// Appends view bytes as they are (the caller knows they are this type's form).
    pub fn push_view_bytes(&mut self, bytes: &[u8]) {
        match &mut self.data {
            Data::Views(v) => v.push(bytes),
            _ => panic!("push_view_bytes on a native vector"),
        }
        self.validity.push(true);
    }

    /// Appends a value of this vector's type. `elements` is the batch's element table.
    pub fn push(&mut self, v: Option<&Value>, elements: &mut Elements) -> Result<(), ExecError> {
        let Some(v) = v else {
            self.push_null();
            return Ok(());
        };
        let mismatch = || {
            ExecError::internal(format!(
                "a {} value in a {} vector",
                v.kind(),
                self.ty.name()
            ))
        };
        match (&mut self.data, v) {
            (Data::Bool(d), Value::Boolean(x)) => d.push(*x),
            (Data::I8(d), Value::Int8(x)) => d.push(*x),
            (Data::I16(d), Value::Int16(x)) => d.push(*x),
            (Data::I32(d), Value::Int32(x)) => d.push(*x),
            (Data::I64(d), Value::Int64(x)) => d.push(*x),
            (Data::U8(d), Value::UInt8(x)) => d.push(*x),
            (Data::U16(d), Value::UInt16(x)) => d.push(*x),
            (Data::U32(d), Value::UInt32(x)) => d.push(*x),
            (Data::U64(d), Value::UInt64(x)) => d.push(*x),
            (Data::F16(d), Value::Float16(x)) => d.push(x.0),
            (Data::F32(d), Value::Float32(x)) => d.push(*x),
            (Data::F64(d), Value::Float64(x)) => d.push(*x),
            (Data::Date(d), Value::Date(x)) => d.push(x.day()),
            (Data::Time(d), Value::Time(x)) => d.push(x.ticks()),
            (Data::TimeTz(a, b), Value::TimeTz(x)) => {
                a.push(x.ticks());
                b.push(x.offset());
            }
            (Data::Timestamp(d), Value::Timestamp(x)) => d.push(x.ticks()),
            (Data::TimestampTz(a, b), Value::TimestampTz(x)) => {
                a.push(x.utc());
                b.push(x.offset());
            }
            (Data::IntervalYm(d), Value::IntervalYm(x)) => d.push(x.0),
            (Data::IntervalDs(d), Value::IntervalDs(x)) => d.push(x.0),
            (Data::Uuid(d), Value::Uuid(x)) => d.push(x.0),
            (Data::Elements(d), Value::Node(e) | Value::Edge(e)) => d.push(elements.intern(e)),
            (Data::Views(d), Value::Text(s)) if self.ty == Type::Text => d.push(s.as_bytes()),
            (Data::Views(d), Value::Binary(b)) if self.ty == Type::Binary => d.push(b),
            (Data::Views(d), Value::Path(es)) if self.ty == Type::Path => {
                let mut bytes = Vec::with_capacity(es.len() * 4);
                for e in es {
                    bytes.extend_from_slice(&elements.intern(e).to_le_bytes());
                }
                d.push(&bytes);
            }
            (Data::Views(d), v) if physical(&self.ty) == Physical::Encoded => {
                let bytes = encode_value(&self.ty, v)?;
                d.push(&bytes);
            }
            (Data::Views(d), v) if physical(&self.ty) == Physical::Variable => {
                let bytes = crossdb_types::record::encode_value(&self.ty, v)
                    .map_err(|e| ExecError::internal(e.to_string()))?;
                d.push(&bytes);
            }
            _ => return Err(mismatch()),
        }
        self.validity.push(true);
        Ok(())
    }

    /// Row `i`'s value. `elements` is the batch's element table.
    pub fn get(&self, i: usize, elements: &Elements) -> Result<Option<Value>, ExecError> {
        if self.is_null(i) {
            return Ok(None);
        }
        let bad = |e: crossdb_types::error::ValueError| ExecError::internal(e.to_string());
        Ok(Some(match &self.data {
            Data::Bool(d) => Value::Boolean(d[i]),
            Data::I8(d) => Value::Int8(d[i]),
            Data::I16(d) => Value::Int16(d[i]),
            Data::I32(d) => Value::Int32(d[i]),
            Data::I64(d) => Value::Int64(d[i]),
            Data::U8(d) => Value::UInt8(d[i]),
            Data::U16(d) => Value::UInt16(d[i]),
            Data::U32(d) => Value::UInt32(d[i]),
            Data::U64(d) => Value::UInt64(d[i]),
            Data::F16(d) => Value::Float16(F16(d[i])),
            Data::F32(d) => Value::Float32(d[i]),
            Data::F64(d) => Value::Float64(d[i]),
            Data::Date(d) => Value::Date(Date::new(d[i]).map_err(bad)?),
            Data::Time(d) => Value::Time(Time::new(d[i]).map_err(bad)?),
            Data::TimeTz(a, b) => Value::TimeTz(TimeTz::new(a[i], b[i]).map_err(bad)?),
            Data::Timestamp(d) => Value::Timestamp(Timestamp::new(d[i]).map_err(bad)?),
            Data::TimestampTz(a, b) => {
                Value::TimestampTz(TimestampTz::new(a[i], b[i]).map_err(bad)?)
            }
            Data::IntervalYm(d) => Value::IntervalYm(IntervalYm(d[i])),
            Data::IntervalDs(d) => Value::IntervalDs(IntervalDs(d[i])),
            Data::Uuid(d) => Value::Uuid(Uuid(d[i])),
            Data::Elements(d) => {
                let e = elements.get(d[i]).clone();
                if self.ty == Type::Edge {
                    Value::Edge(e)
                } else {
                    Value::Node(e)
                }
            }
            Data::Views(d) => {
                let bytes = d.get(i);
                match physical(&self.ty) {
                    Physical::Text => Value::Text(
                        String::from_utf8(bytes.to_vec())
                            .map_err(|_| ExecError::internal("TEXT vector holds bad UTF-8"))?,
                    ),
                    Physical::Binary => Value::Binary(bytes.to_vec()),
                    Physical::Variable => crossdb_types::record::decode_value(&self.ty, bytes)
                        .map_err(|e| ExecError::internal(e.to_string()))?,
                    Physical::Path => Value::Path(
                        bytes
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|c| elements.get(u32::from_le_bytes(*c)).clone())
                            .collect(),
                    ),
                    _ => decode_value(&self.ty, bytes)?,
                }
            }
        }))
    }

    /// Bytes held (for memory accounting).
    pub fn bytes(&self) -> usize {
        self.data.bytes() + self.validity.words().len() * 8
    }
}

/// Whether `ty` has no `row-key/1` encoding, so its vectors hold `row-record/1` variable-width bytes instead
/// (CrossDB-Storage-Format, "Variable-width values"): `JSON` and `DOCUMENT`, which are never sort or group keys.
fn record_bytes(ty: &Type) -> bool {
    matches!(ty, Type::Json | Type::Document)
}

/// The bytes of a value held encoded: its `row-key/1` bytes, or for `JSON` and `DOCUMENT` its `row-record/1`
/// variable-width bytes.
pub fn encode_value(ty: &Type, v: &Value) -> Result<Vec<u8>, ExecError> {
    if record_bytes(ty) {
        return record::encode_value(ty, v).map_err(|e| ExecError::internal(e.to_string()));
    }
    key::encode(&[KeyColumn::asc(ty.clone())], &[Some(v.clone())])
        .map_err(|e| ExecError::internal(e.to_string()))
}

/// The value of encoded bytes.
pub fn decode_value(ty: &Type, bytes: &[u8]) -> Result<Value, ExecError> {
    if record_bytes(ty) {
        return record::decode_value(ty, bytes).map_err(|e| ExecError::internal(e.to_string()));
    }
    let mut vs = key::decode(&[KeyColumn::asc(ty.clone())], bytes)
        .map_err(|e| ExecError::internal(e.to_string()))?;
    vs.pop()
        .flatten()
        .ok_or_else(|| ExecError::internal("an encoded value decoded to NULL"))
}

/// Up to [`VECTOR_SIZE`] rows: one vector per column, the element table, and the live rows.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    pub columns: Vec<Vector>,
    pub elements: Arc<Elements>,
    /// The rows still live, in order, when not every row is. `None`: rows `0..len`.
    pub sel: Option<Vec<u32>>,
    len: usize,
}

impl Batch {
    /// A batch of `columns`, all of length `len`, every row live.
    pub fn new(columns: Vec<Vector>, elements: Elements, len: usize) -> Batch {
        debug_assert!(columns.iter().all(|c| c.len() == len));
        Batch {
            columns,
            elements: Arc::new(elements),
            sel: None,
            len,
        }
    }

    /// A batch of `columns`, all of `len` physical rows, with a selection vector (`None`: every row live).
    pub fn with_sel(
        columns: Vec<Vector>,
        elements: Arc<Elements>,
        len: usize,
        sel: Option<Vec<u32>>,
    ) -> Batch {
        debug_assert!(columns.iter().all(|c| c.len() == len));
        Batch {
            columns,
            elements,
            sel,
            len,
        }
    }

    /// A batch with columns but no rows read from them (`SELECT 1` with no `FROM`, `COUNT(*)` inputs).
    pub fn rows_only(len: usize) -> Batch {
        Batch {
            columns: Vec::new(),
            elements: Arc::new(Elements::default()),
            sel: None,
            len,
        }
    }

    /// The physical rows (live or not).
    pub fn physical_len(&self) -> usize {
        self.len
    }

    /// The live rows.
    pub fn len(&self) -> usize {
        self.sel.as_ref().map_or(self.len, |s| s.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The physical index of live row `i`.
    pub fn row(&self, i: usize) -> usize {
        self.sel.as_ref().map_or(i, |s| s[i] as usize)
    }

    /// The live rows' physical indexes.
    pub fn live(&self) -> Vec<usize> {
        match &self.sel {
            Some(s) => s.iter().map(|r| *r as usize).collect(),
            None => (0..self.len).collect(),
        }
    }

    /// Keeps only the live rows where `keep(physical row)` holds.
    pub fn select(&mut self, keep: impl Fn(usize) -> bool) {
        let sel: Vec<u32> = match &self.sel {
            Some(s) => s.iter().copied().filter(|r| keep(*r as usize)).collect(),
            None => (0..self.len as u32).filter(|r| keep(*r as usize)).collect(),
        };
        self.sel = Some(sel);
    }

    /// Value of column `c` at physical row `r`, fetched on demand (decision 15's value handles: a cell is decoded
    /// only when asked for).
    pub fn value(&self, c: usize, r: usize) -> Result<Option<Value>, ExecError> {
        self.columns[c].get(r, &self.elements)
    }

    /// Every live row as values.
    pub fn rows(&self) -> Result<Vec<Vec<Option<Value>>>, ExecError> {
        let mut out = Vec::with_capacity(self.len());
        for r in self.live() {
            let mut row = Vec::with_capacity(self.columns.len());
            for c in 0..self.columns.len() {
                row.push(self.value(c, r)?);
            }
            out.push(row);
        }
        Ok(out)
    }

    /// The batch with only its live rows, densely (no selection vector).
    pub fn compact(&self) -> Result<Batch, ExecError> {
        if self.sel.is_none() {
            return Ok(self.clone());
        }
        let types: Vec<Type> = self.columns.iter().map(|c| c.ty.clone()).collect();
        let mut b = BatchBuilder::new(&types);
        for r in self.live() {
            b.push_row_from(self, r)?;
        }
        Ok(b.finish())
    }

    /// Bytes held (for memory grants).
    pub fn bytes(&self) -> usize {
        self.columns.iter().map(Vector::bytes).sum::<usize>()
            + self.elements.len() * 32
            + self.sel.as_ref().map_or(0, |s| s.len() * 4)
    }
}

/// Builds batches row by row, copying cells from other batches (remapping their element indexes).
#[derive(Debug)]
pub struct BatchBuilder {
    types: Vec<Type>,
    columns: Vec<Vector>,
    elements: Elements,
    len: usize,
}

impl BatchBuilder {
    pub fn new(types: &[Type]) -> BatchBuilder {
        BatchBuilder {
            types: types.to_vec(),
            columns: types.iter().map(|t| Vector::new(t.clone())).collect(),
            elements: Elements::default(),
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_full(&self) -> bool {
        self.len >= VECTOR_SIZE
    }

    pub fn types(&self) -> &[Type] {
        &self.types
    }

    /// Appends one cell to column `c`, copied from column `sc` row `r` of `src`.
    pub fn push_cell_from(
        &mut self,
        c: usize,
        src: &Batch,
        sc: usize,
        r: usize,
    ) -> Result<(), ExecError> {
        let from = &src.columns[sc];
        let to = &mut self.columns[c];
        if from.is_null(r) {
            to.push_null();
            return Ok(());
        }
        if from.ty != to.ty {
            let v = from.get(r, &src.elements)?;
            return to.push(v.as_ref(), &mut self.elements);
        }
        match (&mut to.data, &from.data) {
            (Data::Bool(d), Data::Bool(s)) => d.push(s[r]),
            (Data::I8(d), Data::I8(s)) => d.push(s[r]),
            (Data::I16(d), Data::I16(s)) => d.push(s[r]),
            (Data::I32(d), Data::I32(s))
            | (Data::Date(d), Data::Date(s))
            | (Data::IntervalYm(d), Data::IntervalYm(s)) => d.push(s[r]),
            (Data::I64(d), Data::I64(s))
            | (Data::Time(d), Data::Time(s))
            | (Data::Timestamp(d), Data::Timestamp(s))
            | (Data::IntervalDs(d), Data::IntervalDs(s)) => d.push(s[r]),
            (Data::TimeTz(a, b), Data::TimeTz(x, y))
            | (Data::TimestampTz(a, b), Data::TimestampTz(x, y)) => {
                a.push(x[r]);
                b.push(y[r]);
            }
            (Data::U8(d), Data::U8(s)) => d.push(s[r]),
            (Data::U16(d), Data::U16(s)) | (Data::F16(d), Data::F16(s)) => d.push(s[r]),
            (Data::U32(d), Data::U32(s)) => d.push(s[r]),
            (Data::U64(d), Data::U64(s)) => d.push(s[r]),
            (Data::F32(d), Data::F32(s)) => d.push(s[r]),
            (Data::F64(d), Data::F64(s)) => d.push(s[r]),
            (Data::Uuid(d), Data::Uuid(s)) => d.push(s[r]),
            (Data::Elements(d), Data::Elements(s)) => {
                d.push(self.elements.intern(src.elements.get(s[r])))
            }
            (Data::Views(d), Data::Views(s)) => {
                if physical(&to.ty) == Physical::Path {
                    let mut bytes = Vec::new();
                    for ch in s.get(r).as_chunks::<4>().0 {
                        let e = src.elements.get(u32::from_le_bytes(*ch));
                        bytes.extend_from_slice(&self.elements.intern(e).to_le_bytes());
                    }
                    d.push(&bytes);
                } else {
                    d.push(s.get(r));
                }
            }
            _ => return Err(ExecError::internal("vector kinds differ for one type")),
        }
        to.validity.push(true);
        Ok(())
    }

    /// Appends a value to column `c`.
    pub fn push_value(&mut self, c: usize, v: Option<&Value>) -> Result<(), ExecError> {
        self.columns[c].push(v, &mut self.elements)
    }

    /// Appends physical row `r` of `src`, whose columns match this builder's.
    pub fn push_row_from(&mut self, src: &Batch, r: usize) -> Result<(), ExecError> {
        for c in 0..self.columns.len() {
            self.push_cell_from(c, src, c, r)?;
        }
        self.len += 1;
        Ok(())
    }

    /// Ends a row whose cells were pushed one by one.
    pub fn end_row(&mut self) {
        self.len += 1;
        debug_assert!(self.columns.iter().all(|c| c.len() == self.len));
    }

    /// Appends a row of values.
    pub fn push_values(&mut self, row: &[Option<Value>]) -> Result<(), ExecError> {
        for (c, v) in row.iter().enumerate() {
            self.push_value(c, v.as_ref())?;
        }
        self.end_row();
        Ok(())
    }

    /// The batch built so far; the builder starts empty again.
    pub fn finish(&mut self) -> Batch {
        let columns = std::mem::replace(
            &mut self.columns,
            self.types.iter().map(|t| Vector::new(t.clone())).collect(),
        );
        let elements = std::mem::take(&mut self.elements);
        let len = std::mem::replace(&mut self.len, 0);
        if columns.is_empty() {
            return Batch::rows_only(len);
        }
        Batch::new(columns, elements, len)
    }

    /// The batch built so far, if it has rows.
    pub fn take(&mut self) -> Option<Batch> {
        (self.len > 0).then(|| self.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_types::num::Decimal;

    #[test]
    fn views_inline_and_outline() {
        let mut v = Views::default();
        v.push(b"short");
        v.push(b"exactly12byt");
        v.push(b"a value longer than twelve bytes");
        assert_eq!(v.get(0), b"short");
        assert_eq!(v.get(1), b"exactly12byt");
        assert_eq!(v.get(2), b"a value longer than twelve bytes");
        assert_eq!(v.views[2].prefix(), *b"a va");
        assert_eq!(v.buffers.len(), 1);
    }

    #[test]
    fn validity_words_follow_db4_layout() {
        let mut m = Validity::with_capacity(70);
        for i in 0..70 {
            m.push(i % 3 != 0);
        }
        assert!(!m.get(0) && m.get(1) && m.get(2) && !m.get(69));
        assert_eq!(m.words()[0] & 0b111, 0b110);
        assert_eq!(m.words().len(), 2);
        assert!(!m.all_valid());
        let mut all = Validity::default();
        for _ in 0..64 {
            all.push(true);
        }
        assert!(all.all_valid());
    }

    #[test]
    fn values_round_trip_every_physical_kind() {
        let g = GraphElement {
            graph: 1,
            label: 2,
            key: vec![9, 9],
        };
        let cases: Vec<(Type, Value)> = vec![
            (Type::Boolean, Value::Boolean(true)),
            (Type::Int32, Value::Int32(-7)),
            (Type::UInt64, Value::UInt64(u64::MAX)),
            (Type::Float64, Value::Float64(1.5)),
            (Type::Date, Value::Date(Date::new(738_000).unwrap())),
            (
                Type::TimestampTz,
                Value::TimestampTz(TimestampTz::new(638_000_000_000_000_000, -300).unwrap()),
            ),
            (Type::Text, Value::Text("hello, a longer text value".into())),
            (Type::Binary, Value::Binary(vec![0, 1, 2])),
            (
                Type::Decimal {
                    precision: 10,
                    scale: 2,
                },
                Value::Decimal(Decimal::new(12345, 2).unwrap()),
            ),
            (Type::Int128, Value::Int128(-1 << 100)),
            (Type::Node, Value::Node(g.clone())),
            (Type::Edge, Value::Edge(g.clone())),
            (
                Type::Path,
                Value::Path(vec![g.clone(), g.clone(), g.clone()]),
            ),
            (
                Type::Array(Box::new(Type::Int32)),
                Value::Array(vec![Some(Value::Int32(1)), None]),
            ),
        ];
        for (ty, v) in cases {
            let mut els = Elements::default();
            let mut vec = Vector::new(ty.clone());
            vec.push(Some(&v), &mut els).unwrap();
            vec.push(None, &mut els).unwrap();
            assert_eq!(vec.get(0, &els).unwrap(), Some(v.clone()), "{}", ty.name());
            assert_eq!(vec.get(1, &els).unwrap(), None);
        }
    }

    #[test]
    fn builder_remaps_elements_and_selection_compacts() {
        let a = GraphElement {
            graph: 1,
            label: 1,
            key: vec![1],
        };
        let b = GraphElement {
            graph: 1,
            label: 1,
            key: vec![2],
        };
        let mut bb = BatchBuilder::new(&[Type::Node, Type::Int64]);
        bb.push_values(&[Some(Value::Node(a.clone())), Some(Value::Int64(1))])
            .unwrap();
        bb.push_values(&[Some(Value::Node(b.clone())), Some(Value::Int64(2))])
            .unwrap();
        let mut batch = bb.finish();
        batch.select(|r| r == 1);
        assert_eq!(batch.len(), 1);
        let c = batch.compact().unwrap();
        assert_eq!(c.elements.len(), 1);
        assert_eq!(
            c.rows().unwrap(),
            vec![vec![Some(Value::Node(b)), Some(Value::Int64(2))]]
        );
    }
}
