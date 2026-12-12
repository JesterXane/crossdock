//! Borrowed batches (decisions 1 and 17; wiki ORM-Rust-Output, "Batches").
//!
//! A [`BatchRef`] is a read-only view of one columnar batch in DB 41's layout (JAM-768, decisions 2, 3, 4 and 26):
//! one buffer of values per column in the type's native form, a validity bitmask of `u64` words (bit `i % 64` of word
//! `i / 64` set when row `i` is not NULL, DB 4's layout), 16-byte views for `TEXT`, `BINARY` and every type with no
//! fixed native form, `u32` element indexes for `NODE` and `EDGE`, and an optional selection vector of the live rows.
//! It only borrows: any batch in that layout (DB 41's executor batch, DB 27's C ABI result batch, [`crate::mem`]'s
//! test batch) converts to it in O(columns) without copying a value.
//!
//! [`BatchRef::check`] validates a batch against the column kinds a generated row type expects. After it passes, the
//! typed accessors cannot fail: every value is in range, every view is in bounds, every `TEXT` cell is UTF-8 and every
//! encoded cell decodes.

use crossdb_types::key::{self, KeyColumn};
use crossdb_types::value::{GraphElement, Value};

use crate::kind::Kind;

/// The longest value a view keeps inline (DB 41's `INLINE_LEN`).
pub const INLINE_LEN: usize = 12;

/// One column's values, borrowed, in their native form (DB 41's `Data`).
#[derive(Debug, Clone)]
pub enum ColumnData<'b> {
    Bool(&'b [bool]),
    I8(&'b [i8]),
    I16(&'b [i16]),
    I32(&'b [i32]),
    I64(&'b [i64]),
    U8(&'b [u8]),
    U16(&'b [u16]),
    U32(&'b [u32]),
    U64(&'b [u64]),
    /// `FLOAT16` as its IEEE 754 bits.
    F16(&'b [u16]),
    F32(&'b [f32]),
    F64(&'b [f64]),
    /// Days since 0001-01-01.
    Date(&'b [i32]),
    /// Ticks since midnight.
    Time(&'b [i64]),
    /// Local ticks since midnight, and the offset in minutes.
    TimeTz(&'b [i64], &'b [i16]),
    /// Ticks since 0001-01-01T00:00:00.
    Timestamp(&'b [i64]),
    /// The UTC instant in ticks, and the original offset in minutes.
    TimestampTz(&'b [i64], &'b [i16]),
    IntervalYm(&'b [i32]),
    IntervalDs(&'b [i64]),
    Uuid(&'b [[u8; 16]]),
    /// `TEXT` (UTF-8), `BINARY`, and the types held as `row-key/1` value bytes.
    Views(Views<'b>),
    /// `NODE` and `EDGE`: indexes into the batch's element table.
    Elements(&'b [u32]),
}

/// A column's 16-byte views and the data buffers they point into.
///
/// A view is `len` (u32 little-endian), then the value's bytes inline when `len <= 12`, else a 4-byte prefix, the
/// buffer index (u32 little-endian) and the offset into that buffer (u32 little-endian).
#[derive(Debug, Clone)]
pub struct Views<'b> {
    pub views: &'b [[u8; 16]],
    pub buffers: Vec<&'b [u8]>,
}

impl<'b> Views<'b> {
    /// The bytes of view `i`, or `None` when the view points outside its buffers.
    pub fn try_get(&self, i: usize) -> Option<&'b [u8]> {
        let v: &'b [u8; 16] = self.views.get(i)?;
        let n = u32::from_le_bytes([v[0], v[1], v[2], v[3]]) as usize;
        if n <= INLINE_LEN {
            return Some(&v[4..4 + n]);
        }
        let buffer = u32::from_le_bytes([v[8], v[9], v[10], v[11]]) as usize;
        let offset = u32::from_le_bytes([v[12], v[13], v[14], v[15]]) as usize;
        let data: &'b [u8] = self.buffers.get(buffer)?;
        let bytes = data.get(offset..offset.checked_add(n)?)?;
        (bytes[..4] == v[4..8]).then_some(bytes)
    }

    /// The bytes of view `i`. Panics on a view [`BatchRef::check`] would refuse.
    pub fn get(&self, i: usize) -> &'b [u8] {
        self.try_get(i).expect("a view checked by BatchRef::check")
    }
}

/// One column: its values and its validity bitmask.
#[derive(Debug, Clone)]
pub struct ColumnRef<'b> {
    pub data: ColumnData<'b>,
    /// Bit `i % 64` of word `i / 64` is set when row `i` is not NULL.
    pub validity: &'b [u64],
}

/// A read-only, borrowed batch (decision 17).
#[derive(Debug, Clone)]
pub struct BatchRef<'b> {
    pub columns: Vec<ColumnRef<'b>>,
    /// The batch's graph elements, referenced by `NODE` and `EDGE` columns.
    pub elements: &'b [GraphElement],
    /// The live rows, in order, when not every row is. `None`: rows `0..len`.
    pub sel: Option<&'b [u32]>,
    /// The physical rows.
    pub len: usize,
}

/// Why a batch doesn't fit the row type that reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeError(pub String);

impl std::fmt::Display for ShapeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the batch doesn't fit its row type: {}", self.0)
    }
}

impl std::error::Error for ShapeError {}

impl<'b> BatchRef<'b> {
    /// The live rows.
    pub fn live_len(&self) -> usize {
        self.sel.map_or(self.len, <[u32]>::len)
    }

    /// The physical index of live row `i`.
    pub fn row(&self, i: usize) -> usize {
        self.sel.map_or(i, |s| s[i] as usize)
    }

    /// Whether column `c` is NULL at physical row `r`.
    pub fn is_null(&self, c: usize, r: usize) -> bool {
        self.columns[c].validity[r / 64] >> (r % 64) & 1 == 0
    }

    /// Checks the batch against the kinds a row type reads, in column order, and every live, non-NULL cell's value.
    pub fn check(&self, kinds: &[Kind]) -> Result<(), ShapeError> {
        let fail = |why: String| Err(ShapeError(why));
        if self.columns.len() != kinds.len() {
            return fail(format!(
                "{} column(s), the row type reads {}",
                self.columns.len(),
                kinds.len()
            ));
        }
        if let Some(sel) = self.sel {
            let mut last = None;
            for &r in sel {
                if r as usize >= self.len || last.is_some_and(|l| l >= r) {
                    return fail(format!(
                        "the selection vector lists row {r}, out of order or past {}",
                        self.len
                    ));
                }
                last = Some(r);
            }
        }
        for (c, (col, kind)) in self.columns.iter().zip(kinds).enumerate() {
            if col.validity.len() != self.len.div_ceil(64) {
                return fail(format!(
                    "column {c} has {} validity word(s) for {} rows",
                    col.validity.len(),
                    self.len
                ));
            }
            let n = data_len(&col.data);
            if n != self.len {
                return fail(format!("column {c} has {n} value(s) for {} rows", self.len));
            }
            if !kind.fits(&col.data) {
                return fail(format!("column {c} isn't held as a {} column", kind.name()));
            }
            for i in 0..self.live_len() {
                let r = self.row(i);
                if self.is_null(c, r) {
                    continue;
                }
                if let Err(why) = self.check_cell(c, r, kind) {
                    return fail(format!("column {c}, row {r}: {why}"));
                }
            }
        }
        Ok(())
    }

    fn check_cell(&self, c: usize, r: usize, kind: &Kind) -> Result<(), String> {
        use crossdb_types::time::{Date, Time, TimeTz, Timestamp, TimestampTz};
        let e = |x: crossdb_types::ValueError| x.to_string();
        match &self.columns[c].data {
            ColumnData::Date(d) => Date::new(d[r]).map(drop).map_err(e),
            ColumnData::Time(d) => Time::new(d[r]).map(drop).map_err(e),
            ColumnData::TimeTz(t, o) => TimeTz::new(t[r], o[r]).map(drop).map_err(e),
            ColumnData::Timestamp(d) => Timestamp::new(d[r]).map(drop).map_err(e),
            ColumnData::TimestampTz(t, o) => TimestampTz::new(t[r], o[r]).map(drop).map_err(e),
            ColumnData::Views(v) => {
                let bytes = v
                    .try_get(r)
                    .ok_or_else(|| "a view outside its buffers".to_string())?;
                match kind {
                    Kind::Text => std::str::from_utf8(bytes)
                        .map(drop)
                        .map_err(|_| "TEXT bytes that aren't UTF-8".to_string()),
                    Kind::Binary => Ok(()),
                    _ => decode(kind, bytes).map(drop),
                }
            }
            ColumnData::Elements(d) => {
                if (d[r] as usize) < self.elements.len() {
                    Ok(())
                } else {
                    Err(format!(
                        "element {} of a table of {}",
                        d[r],
                        self.elements.len()
                    ))
                }
            }
            _ => Ok(()),
        }
    }

    /// The bytes of view column `c` at physical row `r`.
    pub fn bytes(&self, c: usize, r: usize) -> &'b [u8] {
        match &self.columns[c].data {
            ColumnData::Views(v) => v.get(r),
            _ => unreachable!("column {c} is checked to be a view column"),
        }
    }

    /// The text of view column `c` at physical row `r` (decision 20: validated with `std::str::from_utf8`).
    pub fn text(&self, c: usize, r: usize) -> &'b str {
        std::str::from_utf8(self.bytes(c, r)).expect("TEXT checked by BatchRef::check")
    }

    /// The decoded value of an encoded column (decision 15).
    pub fn decoded(&self, c: usize, r: usize, kind: &Kind) -> Value {
        decode(kind, self.bytes(c, r)).expect("an encoded value checked by BatchRef::check")
    }

    /// The graph element of a `NODE` or `EDGE` column.
    pub fn element(&self, c: usize, r: usize) -> &'b GraphElement {
        match &self.columns[c].data {
            ColumnData::Elements(d) => &self.elements[d[r] as usize],
            _ => unreachable!("column {c} is checked to be an element column"),
        }
    }
}

/// Decodes one cell held as `row-key/1` value bytes, as DB 41 encodes them (one ascending key column).
pub fn decode(kind: &Kind, bytes: &[u8]) -> Result<Value, String> {
    let mut vs = key::decode(&[KeyColumn::asc(kind.ty())], bytes).map_err(|e| e.to_string())?;
    match vs.pop() {
        Some(Some(v)) => Ok(v),
        _ => Err("encoded bytes that decode to NULL".to_string()),
    }
}

fn data_len(d: &ColumnData<'_>) -> usize {
    match d {
        ColumnData::Bool(x) => x.len(),
        ColumnData::I8(x) => x.len(),
        ColumnData::I16(x) => x.len(),
        ColumnData::I32(x) | ColumnData::Date(x) | ColumnData::IntervalYm(x) => x.len(),
        ColumnData::I64(x)
        | ColumnData::Time(x)
        | ColumnData::Timestamp(x)
        | ColumnData::IntervalDs(x) => x.len(),
        ColumnData::U8(x) => x.len(),
        ColumnData::U16(x) | ColumnData::F16(x) => x.len(),
        ColumnData::U32(x) | ColumnData::Elements(x) => x.len(),
        ColumnData::U64(x) => x.len(),
        ColumnData::F32(x) => x.len(),
        ColumnData::F64(x) => x.len(),
        ColumnData::TimeTz(t, o) | ColumnData::TimestampTz(t, o) => {
            if t.len() == o.len() {
                t.len()
            } else {
                usize::MAX
            }
        }
        ColumnData::Uuid(x) => x.len(),
        ColumnData::Views(v) => v.views.len(),
    }
}

/// Typed accessors for fixed-width columns: `BatchRef::<name>(column, physical row)`.
macro_rules! native {
    ($($name:ident: $variant:ident -> $t:ty, |$x:ident| $conv:expr;)*) => {
        impl<'b> BatchRef<'b> {
            $(
                #[doc = concat!("The `", stringify!($variant), "` value of column `c` at physical row `r`.")]
                pub fn $name(&self, c: usize, r: usize) -> $t {
                    match &self.columns[c].data {
                        ColumnData::$variant(d) => {
                            let $x = d[r];
                            $conv
                        }
                        _ => unreachable!("column {c} is checked to be {}", stringify!($variant)),
                    }
                }
            )*
        }
    };
}

native! {
    bool_at: Bool -> bool, |x| x;
    i8_at: I8 -> i8, |x| x;
    i16_at: I16 -> i16, |x| x;
    i32_at: I32 -> i32, |x| x;
    i64_at: I64 -> i64, |x| x;
    u8_at: U8 -> u8, |x| x;
    u16_at: U16 -> u16, |x| x;
    u32_at: U32 -> u32, |x| x;
    u64_at: U64 -> u64, |x| x;
    f16_at: F16 -> crossdb_types::num::F16, |x| crossdb_types::num::F16(x);
    f32_at: F32 -> f32, |x| x;
    f64_at: F64 -> f64, |x| x;
    date_at: Date -> crossdb_types::time::Date, |x| crossdb_types::time::Date::new(x).expect("checked");
    time_at: Time -> crossdb_types::time::Time, |x| crossdb_types::time::Time::new(x).expect("checked");
    timestamp_at: Timestamp -> crossdb_types::time::Timestamp,
        |x| crossdb_types::time::Timestamp::new(x).expect("checked");
    interval_ym_at: IntervalYm -> crossdb_types::time::IntervalYm, |x| crossdb_types::time::IntervalYm(x);
    interval_ds_at: IntervalDs -> crossdb_types::time::IntervalDs, |x| crossdb_types::time::IntervalDs(x);
    uuid_at: Uuid -> crossdb_types::uuid::Uuid, |x| crossdb_types::uuid::Uuid(x);
}

impl<'b> BatchRef<'b> {
    /// The `TIME WITH TIME ZONE` value of column `c` at physical row `r`.
    pub fn time_tz_at(&self, c: usize, r: usize) -> crossdb_types::time::TimeTz {
        match &self.columns[c].data {
            ColumnData::TimeTz(t, o) => {
                crossdb_types::time::TimeTz::new(t[r], o[r]).expect("checked")
            }
            _ => unreachable!("column {c} is checked to be TimeTz"),
        }
    }

    /// The `TIMESTAMP WITH TIME ZONE` value of column `c` at physical row `r`.
    pub fn timestamp_tz_at(&self, c: usize, r: usize) -> crossdb_types::time::TimestampTz {
        match &self.columns[c].data {
            ColumnData::TimestampTz(t, o) => {
                crossdb_types::time::TimestampTz::new(t[r], o[r]).expect("checked")
            }
            _ => unreachable!("column {c} is checked to be TimestampTz"),
        }
    }
}

/// Typed accessors for kinds held as `row-key/1` bytes (decision 15): the cell decoded to its value.
macro_rules! encoded {
    ($($name:ident: $kind:expr => $variant:ident -> $t:ty;)*) => {
        impl<'b> BatchRef<'b> {
            $(
                #[doc = concat!("The decoded `", stringify!($variant), "` value of column `c` at physical row `r`.")]
                pub fn $name(&self, c: usize, r: usize) -> $t {
                    match self.decoded(c, r, &$kind) {
                        Value::$variant(x) => x,
                        v => unreachable!("column {c} decoded to {v:?}"),
                    }
                }
            )*
        }
    };
}

encoded! {
    i128_at: Kind::Int128 => Int128 -> i128;
    i256_at: Kind::Int256 => Int256 -> crossdb_types::num::I256;
    u128_at: Kind::UInt128 => UInt128 -> u128;
    u256_at: Kind::UInt256 => UInt256 -> crossdb_types::num::U256;
    f128_at: Kind::Float128 => Float128 -> crossdb_types::num::F128;
    f256_at: Kind::Float256 => Float256 -> crossdb_types::num::F256;
    json_at: Kind::Json => Json -> String;
    document_at: Kind::Document => Document -> crossdb_types::document::Document;
    hierarchy_at: Kind::Hierarchy => Hierarchy -> crossdb_types::hierarchy::Hierarchy;
}

impl<'b> BatchRef<'b> {
    /// The decoded `DECIMAL(precision, scale)` value of column `c` at physical row `r`.
    pub fn decimal_at(
        &self,
        c: usize,
        r: usize,
        precision: u8,
        scale: u8,
    ) -> crossdb_types::num::Decimal {
        match self.decoded(c, r, &Kind::Decimal { precision, scale }) {
            Value::Decimal(x) => x,
            v => unreachable!("column {c} decoded to {v:?}"),
        }
    }
}
