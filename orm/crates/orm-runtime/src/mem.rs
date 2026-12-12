//! An in-memory batch in DB 41's layout and an in-memory executor, for tests and the demo (decisions 1 and 6).
//!
//! [`MemBatch`] owns its buffers and lends them out as a [`BatchRef`], exactly as an executor batch would.
//! [`MemExecutor`] answers each run text with batches or an affected-row count registered beforehand, and records the
//! parameters it was given.

use std::collections::HashMap;

use crossdb_types::key::{self, KeyColumn};
use crossdb_types::value::{GraphElement, Value};

use crate::batch::{BatchRef, ColumnData, ColumnRef, INLINE_LEN, Views};
use crate::exec::{Execute, Param, ResultSet};
use crate::kind::Kind;

/// The size of one view data buffer before a new one is started (DB 41's `BUFFER_SIZE`).
const BUFFER_SIZE: usize = 32 * 1024;

#[derive(Debug, Clone)]
enum Owned {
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
    Date(Vec<i32>),
    Time(Vec<i64>),
    TimeTz(Vec<i64>, Vec<i16>),
    Timestamp(Vec<i64>),
    TimestampTz(Vec<i64>, Vec<i16>),
    IntervalYm(Vec<i32>),
    IntervalDs(Vec<i64>),
    Uuid(Vec<[u8; 16]>),
    Views(Vec<[u8; 16]>, Vec<Vec<u8>>),
    Elements(Vec<u32>),
}

#[derive(Debug, Clone)]
struct MemColumn {
    kind: Kind,
    data: Owned,
    validity: Vec<u64>,
}

/// A batch that owns its buffers.
#[derive(Debug, Clone)]
pub struct MemBatch {
    columns: Vec<MemColumn>,
    elements: Vec<GraphElement>,
    sel: Option<Vec<u32>>,
    len: usize,
}

impl MemBatch {
    /// An empty batch of columns of these kinds.
    pub fn new(kinds: &[Kind]) -> MemBatch {
        MemBatch {
            columns: kinds
                .iter()
                .map(|k| MemColumn {
                    kind: *k,
                    data: empty(k),
                    validity: Vec::new(),
                })
                .collect(),
            elements: Vec::new(),
            sel: None,
            len: 0,
        }
    }

    /// Appends a row. Panics if a value isn't of its column's kind, or the row's width is wrong.
    pub fn push(&mut self, row: &[Option<Value>]) -> &mut MemBatch {
        assert_eq!(row.len(), self.columns.len(), "the row's width");
        let r = self.len;
        for (c, v) in row.iter().enumerate() {
            let col = &mut self.columns[c];
            if r.is_multiple_of(64) {
                col.validity.push(0);
            }
            if v.is_some() {
                col.validity[r / 64] |= 1 << (r % 64);
            }
            push(col, v.as_ref(), &mut self.elements);
        }
        self.len += 1;
        self
    }

    /// Keeps only these physical rows live (a selection vector).
    pub fn select(&mut self, rows: &[u32]) -> &mut MemBatch {
        self.sel = Some(rows.to_vec());
        self
    }

    /// The batch, borrowed.
    pub fn as_ref(&self) -> BatchRef<'_> {
        BatchRef {
            columns: self
                .columns
                .iter()
                .map(|c| ColumnRef {
                    data: borrow(&c.data),
                    validity: &c.validity,
                })
                .collect(),
            elements: &self.elements,
            sel: self.sel.as_deref(),
            len: self.len,
        }
    }
}

fn empty(k: &Kind) -> Owned {
    match k {
        Kind::Boolean => Owned::Bool(Vec::new()),
        Kind::Int8 => Owned::I8(Vec::new()),
        Kind::Int16 => Owned::I16(Vec::new()),
        Kind::Int32 => Owned::I32(Vec::new()),
        Kind::Int64 => Owned::I64(Vec::new()),
        Kind::UInt8 => Owned::U8(Vec::new()),
        Kind::UInt16 => Owned::U16(Vec::new()),
        Kind::UInt32 => Owned::U32(Vec::new()),
        Kind::UInt64 => Owned::U64(Vec::new()),
        Kind::Float16 => Owned::F16(Vec::new()),
        Kind::Float32 => Owned::F32(Vec::new()),
        Kind::Float64 => Owned::F64(Vec::new()),
        Kind::Date => Owned::Date(Vec::new()),
        Kind::Time => Owned::Time(Vec::new()),
        Kind::TimeTz => Owned::TimeTz(Vec::new(), Vec::new()),
        Kind::Timestamp => Owned::Timestamp(Vec::new()),
        Kind::TimestampTz => Owned::TimestampTz(Vec::new(), Vec::new()),
        Kind::IntervalYm => Owned::IntervalYm(Vec::new()),
        Kind::IntervalDs => Owned::IntervalDs(Vec::new()),
        Kind::Uuid => Owned::Uuid(Vec::new()),
        Kind::Node | Kind::Edge => Owned::Elements(Vec::new()),
        _ => Owned::Views(Vec::new(), Vec::new()),
    }
}

fn push(col: &mut MemColumn, v: Option<&Value>, elements: &mut Vec<GraphElement>) {
    let kind = col.kind;
    match (&mut col.data, v) {
        (Owned::Bool(d), None) => d.push(false),
        (Owned::Bool(d), Some(Value::Boolean(x))) => d.push(*x),
        (Owned::I8(d), None) => d.push(0),
        (Owned::I8(d), Some(Value::Int8(x))) => d.push(*x),
        (Owned::I16(d), None) => d.push(0),
        (Owned::I16(d), Some(Value::Int16(x))) => d.push(*x),
        (Owned::I32(d), None) => d.push(0),
        (Owned::I32(d), Some(Value::Int32(x))) => d.push(*x),
        (Owned::I64(d), None) => d.push(0),
        (Owned::I64(d), Some(Value::Int64(x))) => d.push(*x),
        (Owned::U8(d), None) => d.push(0),
        (Owned::U8(d), Some(Value::UInt8(x))) => d.push(*x),
        (Owned::U16(d), None) => d.push(0),
        (Owned::U16(d), Some(Value::UInt16(x))) => d.push(*x),
        (Owned::U32(d), None) => d.push(0),
        (Owned::U32(d), Some(Value::UInt32(x))) => d.push(*x),
        (Owned::U64(d), None) => d.push(0),
        (Owned::U64(d), Some(Value::UInt64(x))) => d.push(*x),
        (Owned::F16(d), None) => d.push(0),
        (Owned::F16(d), Some(Value::Float16(x))) => d.push(x.0),
        (Owned::F32(d), None) => d.push(0.0),
        (Owned::F32(d), Some(Value::Float32(x))) => d.push(*x),
        (Owned::F64(d), None) => d.push(0.0),
        (Owned::F64(d), Some(Value::Float64(x))) => d.push(*x),
        (Owned::Date(d), None) => d.push(0),
        (Owned::Date(d), Some(Value::Date(x))) => d.push(x.day()),
        (Owned::Time(d), None) => d.push(0),
        (Owned::Time(d), Some(Value::Time(x))) => d.push(x.ticks()),
        (Owned::TimeTz(t, o), None) => {
            t.push(0);
            o.push(0);
        }
        (Owned::TimeTz(t, o), Some(Value::TimeTz(x))) => {
            t.push(x.ticks());
            o.push(x.offset());
        }
        (Owned::Timestamp(d), None) => d.push(0),
        (Owned::Timestamp(d), Some(Value::Timestamp(x))) => d.push(x.ticks()),
        (Owned::TimestampTz(t, o), None) => {
            t.push(0);
            o.push(0);
        }
        (Owned::TimestampTz(t, o), Some(Value::TimestampTz(x))) => {
            t.push(x.utc());
            o.push(x.offset());
        }
        (Owned::IntervalYm(d), None) => d.push(0),
        (Owned::IntervalYm(d), Some(Value::IntervalYm(x))) => d.push(x.0),
        (Owned::IntervalDs(d), None) => d.push(0),
        (Owned::IntervalDs(d), Some(Value::IntervalDs(x))) => d.push(x.0),
        (Owned::Uuid(d), None) => d.push([0; 16]),
        (Owned::Uuid(d), Some(Value::Uuid(x))) => d.push(x.0),
        (Owned::Elements(d), None) => d.push(0),
        (Owned::Elements(d), Some(Value::Node(e) | Value::Edge(e))) => {
            let i = match elements.iter().position(|x| x == e) {
                Some(i) => i,
                None => {
                    elements.push(e.clone());
                    elements.len() - 1
                }
            };
            d.push(i as u32);
        }
        (Owned::Views(views, buffers), v) => {
            let bytes = match (kind, v) {
                (_, None) => Vec::new(),
                (Kind::Text, Some(Value::Text(s))) => s.as_bytes().to_vec(),
                (Kind::Binary, Some(Value::Binary(b))) => b.clone(),
                (k, Some(v)) if k.is_encoded() => {
                    key::encode(&[KeyColumn::asc(k.ty())], &[Some(v.clone())])
                        .unwrap_or_else(|e| panic!("{e}"))
                }
                _ => bad(&kind, v),
            };
            views.push(view(&bytes, buffers));
        }
        _ => bad(&kind, v),
    }
}

fn bad(kind: &Kind, v: Option<&Value>) -> ! {
    panic!("a {v:?} value in a {} column", kind.name())
}

/// A view of `bytes`, appending them to the last buffer, or a new one, when they don't fit inline.
fn view(bytes: &[u8], buffers: &mut Vec<Vec<u8>>) -> [u8; 16] {
    let mut v = [0u8; 16];
    v[0..4].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    if bytes.len() <= INLINE_LEN {
        v[4..4 + bytes.len()].copy_from_slice(bytes);
        return v;
    }
    if buffers
        .last()
        .is_none_or(|b| b.len() + bytes.len() > b.capacity())
    {
        buffers.push(Vec::with_capacity(BUFFER_SIZE.max(bytes.len())));
    }
    let index = buffers.len() - 1;
    let buf = &mut buffers[index];
    let offset = buf.len();
    buf.extend_from_slice(bytes);
    v[4..8].copy_from_slice(&bytes[..4]);
    v[8..12].copy_from_slice(&(index as u32).to_le_bytes());
    v[12..16].copy_from_slice(&(offset as u32).to_le_bytes());
    v
}

fn borrow(d: &Owned) -> ColumnData<'_> {
    match d {
        Owned::Bool(x) => ColumnData::Bool(x),
        Owned::I8(x) => ColumnData::I8(x),
        Owned::I16(x) => ColumnData::I16(x),
        Owned::I32(x) => ColumnData::I32(x),
        Owned::I64(x) => ColumnData::I64(x),
        Owned::U8(x) => ColumnData::U8(x),
        Owned::U16(x) => ColumnData::U16(x),
        Owned::U32(x) => ColumnData::U32(x),
        Owned::U64(x) => ColumnData::U64(x),
        Owned::F16(x) => ColumnData::F16(x),
        Owned::F32(x) => ColumnData::F32(x),
        Owned::F64(x) => ColumnData::F64(x),
        Owned::Date(x) => ColumnData::Date(x),
        Owned::Time(x) => ColumnData::Time(x),
        Owned::TimeTz(t, o) => ColumnData::TimeTz(t, o),
        Owned::Timestamp(x) => ColumnData::Timestamp(x),
        Owned::TimestampTz(t, o) => ColumnData::TimestampTz(t, o),
        Owned::IntervalYm(x) => ColumnData::IntervalYm(x),
        Owned::IntervalDs(x) => ColumnData::IntervalDs(x),
        Owned::Uuid(x) => ColumnData::Uuid(x),
        Owned::Views(v, b) => ColumnData::Views(Views {
            views: v,
            buffers: b.iter().map(Vec::as_slice).collect(),
        }),
        Owned::Elements(x) => ColumnData::Elements(x),
    }
}

/// A query result held in memory.
#[derive(Debug, Clone, Default)]
pub struct MemResult(pub Vec<MemBatch>);

impl ResultSet for MemResult {
    fn batch_count(&self) -> usize {
        self.0.len()
    }

    fn batch(&self, i: usize) -> BatchRef<'_> {
        self.0[i].as_ref()
    }
}

/// A parameter as the executor received it, owned.
#[derive(Debug, Clone, PartialEq)]
pub enum Received {
    Null,
    Value(String),
}

/// The in-memory executor's error: a run text with no registered answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unanswered(pub String);

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no answer registered for {:?}", self.0)
    }
}

impl std::error::Error for Unanswered {}

/// Answers run texts with registered batches or row counts, and records each call.
#[derive(Debug, Default)]
pub struct MemExecutor {
    queries: HashMap<&'static str, MemResult>,
    changes: HashMap<&'static str, u64>,
    /// Each call's run text and parameters, in order (parameters as `Debug` text).
    pub calls: Vec<(&'static str, Vec<String>)>,
}

impl MemExecutor {
    pub fn new() -> MemExecutor {
        MemExecutor::default()
    }

    /// Registers the batches a query's run text returns.
    pub fn answer(&mut self, text: &'static str, batches: Vec<MemBatch>) -> &mut MemExecutor {
        self.queries.insert(text, MemResult(batches));
        self
    }

    /// Registers the row count a data change's run text returns.
    pub fn answer_change(&mut self, text: &'static str, rows: u64) -> &mut MemExecutor {
        self.changes.insert(text, rows);
        self
    }

    fn record(&mut self, text: &'static str, params: &[Param<'_>]) {
        self.calls
            .push((text, params.iter().map(|p| format!("{p:?}")).collect()));
    }
}

impl Execute for MemExecutor {
    type Error = Unanswered;
    type Result = MemResult;

    fn query(&mut self, text: &'static str, params: &[Param<'_>]) -> Result<MemResult, Unanswered> {
        self.record(text, params);
        self.queries
            .get(text)
            .cloned()
            .ok_or_else(|| Unanswered(text.to_string()))
    }

    fn change(&mut self, text: &'static str, params: &[Param<'_>]) -> Result<u64, Unanswered> {
        self.record(text, params);
        self.changes
            .get(text)
            .copied()
            .ok_or_else(|| Unanswered(text.to_string()))
    }
}
