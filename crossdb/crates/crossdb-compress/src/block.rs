//! `compressed-block/1`: the block envelope, its node framing, `plain/1`, and the public API (wiki:
//! CrossDB-Storage-Format, "Compression formats").
//!
//! - [`encode`], [`encode_with_stats`] and [`encode_forced`] write a block; the chooser ([`crate::choose`]) picks the
//!   codecs.
//! - [`decode`] reads a whole block, [`get`] one value, and [`view`] the root's encoded form (DB 81's views).
//!
//! Every decoder rejects bad bytes with a [`DecodeError`] naming the byte offset (from the caller's base), the
//! field and the problem, and never panics. Every decode call takes the caller's maximum output size (the bomb
//! guard).

use std::fmt;

use crate::stats::Stats;

/// The most values a block holds.
pub const MAX_VALUES: usize = 65_536;
/// The deepest node.
pub const MAX_DEPTH: u8 = 3;
/// The length of the block header and of every node header.
pub const HEADER_LEN: usize = 16;

/// A column's value type (the format's type byte).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ValueType {
    U8 = 1,
    U16 = 2,
    U32 = 3,
    U64 = 4,
    I8 = 5,
    I16 = 6,
    I32 = 7,
    I64 = 8,
    F32 = 9,
    F64 = 10,
    Bytes = 11,
}

impl ValueType {
    /// Every type, in code order.
    pub const ALL: [ValueType; 11] = [
        ValueType::U8,
        ValueType::U16,
        ValueType::U32,
        ValueType::U64,
        ValueType::I8,
        ValueType::I16,
        ValueType::I32,
        ValueType::I64,
        ValueType::F32,
        ValueType::F64,
        ValueType::Bytes,
    ];

    /// The type of code `b`.
    pub fn from_code(b: u8) -> Option<ValueType> {
        ValueType::ALL.get(usize::from(b).wrapping_sub(1)).copied()
    }

    /// The width in bits of a fixed-width type, 0 for byte strings.
    pub const fn bits(self) -> u32 {
        match self {
            ValueType::U8 | ValueType::I8 => 8,
            ValueType::U16 | ValueType::I16 => 16,
            ValueType::U32 | ValueType::I32 | ValueType::F32 => 32,
            ValueType::U64 | ValueType::I64 | ValueType::F64 => 64,
            ValueType::Bytes => 0,
        }
    }

    /// The width in bytes of a fixed-width type, 0 for byte strings.
    pub const fn width(self) -> usize {
        self.bits() as usize / 8
    }

    pub const fn is_int(self) -> bool {
        matches!(self as u8, 1..=8)
    }

    pub const fn is_signed(self) -> bool {
        matches!(self as u8, 5..=8)
    }

    pub const fn is_float(self) -> bool {
        matches!(self, ValueType::F32 | ValueType::F64)
    }

    /// The unsigned integer type of `bits` bits.
    pub const fn unsigned(bits: u32) -> ValueType {
        match bits {
            8 => ValueType::U8,
            16 => ValueType::U16,
            32 => ValueType::U32,
            _ => ValueType::U64,
        }
    }

    /// The short name used in golden file names: `u8` … `f64`, `bytes`.
    pub const fn name(self) -> &'static str {
        match self {
            ValueType::U8 => "u8",
            ValueType::U16 => "u16",
            ValueType::U32 => "u32",
            ValueType::U64 => "u64",
            ValueType::I8 => "i8",
            ValueType::I16 => "i16",
            ValueType::I32 => "i32",
            ValueType::I64 => "i64",
            ValueType::F32 => "f32",
            ValueType::F64 => "f64",
            ValueType::Bytes => "bytes",
        }
    }
}

/// A codec (the format's codec ID).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Codec {
    Constant = 1,
    Dict = 2,
    Rle = 3,
    FlRle = 4,
    Frequency = 5,
    For = 6,
    Delta = 7,
    Fsst = 8,
    Alp = 9,
    AlpRd = 10,
    Plain = 11,
}

impl Codec {
    /// Every codec, in ID order.
    pub const ALL: [Codec; 11] = [
        Codec::Constant,
        Codec::Dict,
        Codec::Rle,
        Codec::FlRle,
        Codec::Frequency,
        Codec::For,
        Codec::Delta,
        Codec::Fsst,
        Codec::Alp,
        Codec::AlpRd,
        Codec::Plain,
    ];

    /// The codec of ID `b`.
    pub fn from_id(b: u8) -> Option<Codec> {
        Codec::ALL.get(usize::from(b).wrapping_sub(1)).copied()
    }

    /// The format ID, for example `fl-rle`.
    pub const fn format(self) -> &'static str {
        match self {
            Codec::Constant => "constant",
            Codec::Dict => "dict",
            Codec::Rle => "rle",
            Codec::FlRle => "fl-rle",
            Codec::Frequency => "frequency",
            Codec::For => "for",
            Codec::Delta => "delta",
            Codec::Fsst => "fsst",
            Codec::Alp => "alp",
            Codec::AlpRd => "alp-rd",
            Codec::Plain => "plain",
        }
    }

    /// Whether the codec codes columns of type `ty`.
    pub const fn allows(self, ty: ValueType) -> bool {
        match self {
            Codec::For | Codec::Delta => ty.is_int(),
            Codec::Fsst => matches!(ty, ValueType::Bytes),
            Codec::Alp | Codec::AlpRd => ty.is_float(),
            _ => true,
        }
    }

    /// Whether the codec's nodes have children.
    pub const fn has_children(self) -> bool {
        !matches!(self, Codec::Constant | Codec::For | Codec::Plain)
    }

    /// The chooser's tie order: lower decodes faster (wiki, "The chooser", step 4).
    pub const fn speed_rank(self) -> u8 {
        match self {
            Codec::Constant => 0,
            Codec::For => 1,
            Codec::Delta => 2,
            Codec::Dict => 3,
            Codec::FlRle => 4,
            Codec::Rle => 5,
            Codec::Frequency => 6,
            Codec::Alp => 7,
            Codec::AlpRd => 8,
            Codec::Fsst => 9,
            Codec::Plain => 10,
        }
    }
}

/// A decoded column.
#[derive(Debug, Clone, PartialEq)]
pub enum Column {
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
    U64(Vec<u64>),
    I8(Vec<i8>),
    I16(Vec<i16>),
    I32(Vec<i32>),
    I64(Vec<i64>),
    F32(Vec<f32>),
    F64(Vec<f64>),
    Bytes(Vec<Vec<u8>>),
}

/// One value of a column.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    Bytes(Vec<u8>),
}

/// A column in the codecs' working form: fixed-width values as their bits, zero-extended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Data {
    Fixed { ty: ValueType, bits: Vec<u64> },
    Bytes(Vec<Vec<u8>>),
}

impl Data {
    pub(crate) fn ty(&self) -> ValueType {
        match self {
            Data::Fixed { ty, .. } => *ty,
            Data::Bytes(_) => ValueType::Bytes,
        }
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Data::Fixed { bits, .. } => bits.len(),
            Data::Bytes(s) => s.len(),
        }
    }

    /// The decoded size the format declares: count × width, or the strings' bytes plus 4 per string.
    pub(crate) fn decoded_size(&self) -> u64 {
        match self {
            Data::Fixed { ty, bits } => (bits.len() * ty.width()) as u64,
            Data::Bytes(s) => s.iter().map(|x| x.len() as u64 + 4).sum(),
        }
    }

    pub(crate) fn fixed(ty: ValueType, bits: Vec<u64>) -> Data {
        if ty == ValueType::Bytes {
            Data::Bytes(Vec::new())
        } else {
            Data::Fixed { ty, bits }
        }
    }

    /// The values `start..end` (for sampling).
    pub(crate) fn slice(&self, start: usize, end: usize) -> Data {
        match self {
            Data::Fixed { ty, bits } => Data::Fixed {
                ty: *ty,
                bits: bits[start..end].to_vec(),
            },
            Data::Bytes(s) => Data::Bytes(s[start..end].to_vec()),
        }
    }

    /// Concatenates columns of one type.
    pub(crate) fn concat(ty: ValueType, parts: Vec<Data>) -> Data {
        match ty {
            ValueType::Bytes => Data::Bytes(
                parts
                    .into_iter()
                    .flat_map(|p| match p {
                        Data::Bytes(s) => s,
                        Data::Fixed { .. } => Vec::new(),
                    })
                    .collect(),
            ),
            _ => Data::Fixed {
                ty,
                bits: parts
                    .into_iter()
                    .flat_map(|p| match p {
                        Data::Fixed { bits, .. } => bits,
                        Data::Bytes(_) => Vec::new(),
                    })
                    .collect(),
            },
        }
    }
}

/// The order key of a fixed-width value's bits: a bijection on `T`-bit values whose unsigned order is the
/// format's order (integers by value, floats by IEEE 754 totalOrder).
pub(crate) fn key(ty: ValueType, bits: u64) -> u64 {
    let t = ty.bits();
    let sign = 1u64 << (t - 1);
    if ty.is_signed() {
        bits ^ sign
    } else if ty.is_float() {
        if bits & sign != 0 {
            !bits & crate::mask(t)
        } else {
            bits | sign
        }
    } else {
        bits
    }
}

/// The inverse of [`key`].
pub(crate) fn unkey(ty: ValueType, k: u64) -> u64 {
    let t = ty.bits();
    let sign = 1u64 << (t - 1);
    if ty.is_signed() {
        k ^ sign
    } else if ty.is_float() {
        if k & sign != 0 {
            k ^ sign
        } else {
            !k & crate::mask(t)
        }
    } else {
        k
    }
}

impl Column {
    pub fn value_type(&self) -> ValueType {
        match self {
            Column::U8(_) => ValueType::U8,
            Column::U16(_) => ValueType::U16,
            Column::U32(_) => ValueType::U32,
            Column::U64(_) => ValueType::U64,
            Column::I8(_) => ValueType::I8,
            Column::I16(_) => ValueType::I16,
            Column::I32(_) => ValueType::I32,
            Column::I64(_) => ValueType::I64,
            Column::F32(_) => ValueType::F32,
            Column::F64(_) => ValueType::F64,
            Column::Bytes(_) => ValueType::Bytes,
        }
    }

    pub fn len(&self) -> usize {
        self.to_data().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The decoded size the format declares for this column.
    pub fn decoded_size(&self) -> u64 {
        self.to_data().decoded_size()
    }

    /// Value `i`, or `None` past the end.
    pub fn value(&self, i: usize) -> Option<Value> {
        Some(match self {
            Column::U8(v) => Value::U8(*v.get(i)?),
            Column::U16(v) => Value::U16(*v.get(i)?),
            Column::U32(v) => Value::U32(*v.get(i)?),
            Column::U64(v) => Value::U64(*v.get(i)?),
            Column::I8(v) => Value::I8(*v.get(i)?),
            Column::I16(v) => Value::I16(*v.get(i)?),
            Column::I32(v) => Value::I32(*v.get(i)?),
            Column::I64(v) => Value::I64(*v.get(i)?),
            Column::F32(v) => Value::F32(*v.get(i)?),
            Column::F64(v) => Value::F64(*v.get(i)?),
            Column::Bytes(v) => Value::Bytes(v.get(i)?.clone()),
        })
    }

    /// Whether two columns hold the same bits (floats compare by bits, so NaNs and `-0.0` are exact).
    pub fn same_bits(&self, other: &Column) -> bool {
        self.to_data() == other.to_data()
    }

    pub(crate) fn to_data(&self) -> Data {
        fn f<T: Copy>(ty: ValueType, v: &[T], g: impl Fn(T) -> u64) -> Data {
            Data::Fixed {
                ty,
                bits: v.iter().map(|&x| g(x)).collect(),
            }
        }
        match self {
            Column::U8(v) => f(ValueType::U8, v, u64::from),
            Column::U16(v) => f(ValueType::U16, v, u64::from),
            Column::U32(v) => f(ValueType::U32, v, u64::from),
            Column::U64(v) => f(ValueType::U64, v, |x| x),
            Column::I8(v) => f(ValueType::I8, v, |x| u64::from(x as u8)),
            Column::I16(v) => f(ValueType::I16, v, |x| u64::from(x as u16)),
            Column::I32(v) => f(ValueType::I32, v, |x| u64::from(x as u32)),
            Column::I64(v) => f(ValueType::I64, v, |x| x as u64),
            Column::F32(v) => f(ValueType::F32, v, |x| u64::from(x.to_bits())),
            Column::F64(v) => f(ValueType::F64, v, f64::to_bits),
            Column::Bytes(v) => Data::Bytes(v.clone()),
        }
    }

    pub(crate) fn from_data(d: Data) -> Column {
        match d {
            Data::Bytes(s) => Column::Bytes(s),
            Data::Fixed { ty, bits } => {
                let b = bits.into_iter();
                match ty {
                    ValueType::U8 => Column::U8(b.map(|x| x as u8).collect()),
                    ValueType::U16 => Column::U16(b.map(|x| x as u16).collect()),
                    ValueType::U32 => Column::U32(b.map(|x| x as u32).collect()),
                    ValueType::U64 => Column::U64(b.collect()),
                    ValueType::I8 => Column::I8(b.map(|x| x as u8 as i8).collect()),
                    ValueType::I16 => Column::I16(b.map(|x| x as u16 as i16).collect()),
                    ValueType::I32 => Column::I32(b.map(|x| x as u32 as i32).collect()),
                    ValueType::I64 => Column::I64(b.map(|x| x as i64).collect()),
                    ValueType::F32 => Column::F32(b.map(|x| f32::from_bits(x as u32)).collect()),
                    ValueType::F64 => Column::F64(b.map(f64::from_bits).collect()),
                    ValueType::Bytes => Column::Bytes(Vec::new()),
                }
            }
        }
    }
}

/// What is wrong with the bytes at [`DecodeError::offset`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// The input ends before the field does.
    Truncated { needed: u64, available: u64 },
    /// A reserved or padding byte that is not zero.
    NonZeroReserved { value: u64 },
    /// A value outside the range the format allows.
    OutOfRange { value: u64, min: u64, max: u64 },
    /// A value other than the one the format requires here.
    Mismatch { expected: u64, found: u64 },
    /// A codec ID that no codec has.
    UnknownCodec { id: u8 },
    /// A codec that does not code this node's type, or that has no room for children at this depth.
    CodecNotAllowed { id: u8, value_type: u8 },
    /// A version this binary has no decoder for.
    UnknownVersion { version: u8 },
    /// The declared decoded size is above the caller's maximum output size.
    DeclaredTooLarge { declared: u64, max: u64 },
    /// Decoding the node would produce more bytes than the block allows.
    OutputTooLarge { size: u64, max: u64 },
    /// Values that must be strictly ascending are not.
    NotAscending { index: u64 },
    /// Bytes that decode but are not the format's one encoding of the values (wiki: "Compression formats"); `index`
    /// is the offending element of the field.
    NonCanonical { index: u64 },
    /// Bytes left over at the end of a node or block.
    TrailingBytes { count: u64 },
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Problem::Truncated { needed, available } => {
                write!(f, "truncated: needs {needed} bytes, {available} available")
            }
            Problem::NonZeroReserved { value } => {
                write!(f, "reserved bytes are {value:#x}, must be zero")
            }
            Problem::OutOfRange { value, min, max } => {
                write!(f, "{value} is outside {min}..={max}")
            }
            Problem::Mismatch { expected, found } => {
                write!(f, "{found} where {expected} is required")
            }
            Problem::UnknownCodec { id } => write!(f, "codec ID {id} is unknown"),
            Problem::CodecNotAllowed { id, value_type } => {
                write!(
                    f,
                    "codec {id} is not allowed here for value type {value_type}"
                )
            }
            Problem::UnknownVersion { version } => {
                write!(f, "version {version} is unknown; this binary reads 1")
            }
            Problem::DeclaredTooLarge { declared, max } => {
                write!(
                    f,
                    "declared decoded size {declared} is above the maximum {max}"
                )
            }
            Problem::OutputTooLarge { size, max } => {
                write!(
                    f,
                    "decoding would produce {size} bytes, above the bound {max}"
                )
            }
            Problem::NotAscending { index } => {
                write!(f, "value {index} is not above the one before it")
            }
            Problem::NonCanonical { index } => {
                write!(f, "element {index} is not the canonical encoding")
            }
            Problem::TrailingBytes { count } => write!(f, "{count} bytes left over"),
        }
    }
}

/// A rejected block: the byte offset (the caller's base plus the position in the block), the field and the problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeError {
    pub offset: u64,
    pub field: &'static str,
    pub problem: Problem,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "offset {} ({}): {}",
            self.offset, self.field, self.problem
        )
    }
}

impl std::error::Error for DecodeError {}

/// Why a column cannot be written as one block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    /// A block holds 1 to 65,536 values.
    Count { count: usize },
    /// Byte-string offsets are `u32`: the strings of one block hold less than 4 GiB.
    TooManyBytes { bytes: u64 },
    /// The forced codec does not code this column (wrong type, or for `constant/1`, values that differ).
    CodecNotApplicable { codec: Codec },
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncodeError::Count { count } => {
                write!(f, "a block holds 1 to 65,536 values, not {count}")
            }
            EncodeError::TooManyBytes { bytes } => {
                write!(f, "{bytes} string bytes do not fit u32 offsets")
            }
            EncodeError::CodecNotApplicable { codec } => {
                write!(f, "{}/1 does not code this column", codec.format())
            }
        }
    }
}

impl std::error::Error for EncodeError {}

// ---------------------------------------------------------------------------------------------------------------
// Writing.

/// A little-endian byte writer.
#[derive(Default)]
pub(crate) struct Out(pub(crate) Vec<u8>);

impl Out {
    pub(crate) fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    pub(crate) fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub(crate) fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub(crate) fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    /// The low `width` bytes of `v`, little-endian.
    pub(crate) fn word(&mut self, v: u64, width: usize) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes()[..width]);
        self
    }
    pub(crate) fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }
    pub(crate) fn zeros(&mut self, n: usize) -> &mut Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
    pub(crate) fn pad8(&mut self) -> &mut Self {
        let n = self.0.len().next_multiple_of(8) - self.0.len();
        self.zeros(n)
    }
}

/// A whole node: header, payload padded to 8, then the children.
pub(crate) fn node(
    codec: Codec,
    ty: ValueType,
    depth: u8,
    count: usize,
    payload: Out,
    children: &[Vec<u8>],
) -> Vec<u8> {
    let mut p = payload;
    p.pad8();
    let len = HEADER_LEN + p.0.len() + children.iter().map(Vec::len).sum::<usize>();
    let mut out = Out(Vec::with_capacity(len));
    out.u8(codec as u8)
        .u8(1)
        .u8(ty as u8)
        .u8(depth)
        .u32(count as u32)
        .u64(len as u64)
        .bytes(&p.0);
    for c in children {
        out.bytes(c);
    }
    out.0
}

/// Writes a fixed-width value's bits (zero-extended to 8 bytes) or a string (`u32` length, bytes, padded to 8), as
/// `constant/1` and `frequency/1` store one value.
pub(crate) fn write_value(out: &mut Out, data: &Data, i: usize) {
    match data {
        Data::Fixed { bits, .. } => {
            out.u64(bits[i]);
        }
        Data::Bytes(s) => {
            out.u32(s[i].len() as u32).bytes(&s[i]).pad8();
        }
    }
}

/// The `plain/1` node of `data`.
pub(crate) fn encode_plain(data: &Data, depth: u8) -> Vec<u8> {
    let mut p = Out::default();
    match data {
        Data::Fixed { ty, bits } => {
            for &b in bits {
                p.word(b, ty.width());
            }
        }
        Data::Bytes(s) => {
            let mut end = 0u32;
            p.u32(0);
            for x in s {
                end += x.len() as u32;
                p.u32(end);
            }
            for x in s {
                p.bytes(x);
            }
        }
    }
    node(Codec::Plain, data.ty(), depth, data.len(), p, &[])
}

// ---------------------------------------------------------------------------------------------------------------
// Reading.

/// The block-wide limits a decode runs under.
pub(crate) struct Limits {
    /// The caller's base offset.
    pub(crate) base: u64,
    /// The most bytes any one node may decode to: the declared decoded size, or 8 KiB per vector if larger.
    pub(crate) bound: u64,
}

/// A node being read: its bytes, where it starts, its header and a cursor into its payload.
pub(crate) struct NodeIn<'a> {
    buf: &'a [u8],
    at: u64,
    pub(crate) ty: ValueType,
    pub(crate) depth: u8,
    pub(crate) count: usize,
    pos: usize,
    pub(crate) limits: &'a Limits,
}

impl<'a> NodeIn<'a> {
    /// The cursor's position in the node.
    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    pub(crate) fn err(&self, field: &'static str, problem: Problem) -> DecodeError {
        self.err_at(self.pos, field, problem)
    }

    pub(crate) fn err_at(&self, pos: usize, field: &'static str, problem: Problem) -> DecodeError {
        DecodeError {
            offset: self.limits.base + self.at + pos as u64,
            field,
            problem,
        }
    }

    pub(crate) fn take(&mut self, n: usize, field: &'static str) -> Result<&'a [u8], DecodeError> {
        let avail = self.buf.len() - self.pos;
        if n > avail {
            return Err(self.err(
                field,
                Problem::Truncated {
                    needed: n as u64,
                    available: avail as u64,
                },
            ));
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub(crate) fn u8(&mut self, field: &'static str) -> Result<u8, DecodeError> {
        Ok(self.take(1, field)?[0])
    }
    pub(crate) fn u16(&mut self, field: &'static str) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(
            self.take(2, field)?.try_into().expect("2 bytes"),
        ))
    }
    pub(crate) fn u32(&mut self, field: &'static str) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(
            self.take(4, field)?.try_into().expect("4 bytes"),
        ))
    }
    pub(crate) fn u64(&mut self, field: &'static str) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(
            self.take(8, field)?.try_into().expect("8 bytes"),
        ))
    }
    /// `width` bytes, little-endian, zero-extended.
    pub(crate) fn word(&mut self, width: usize, field: &'static str) -> Result<u64, DecodeError> {
        let mut b = [0u8; 8];
        b[..width].copy_from_slice(self.take(width, field)?);
        Ok(u64::from_le_bytes(b))
    }

    /// `n` zero bytes.
    pub(crate) fn reserved(&mut self, n: usize, field: &'static str) -> Result<(), DecodeError> {
        let at = self.pos;
        let b = self.take(n, field)?;
        let mut v = 0u64;
        for (i, &x) in b.iter().enumerate().take(8) {
            v |= u64::from(x) << (8 * i);
        }
        if b.iter().any(|&x| x != 0) {
            return Err(self.err_at(at, field, Problem::NonZeroReserved { value: v }));
        }
        Ok(())
    }

    /// Zero padding up to the next multiple of 8 (from the node's start, which is 8-aligned).
    pub(crate) fn pad8(&mut self, field: &'static str) -> Result<(), DecodeError> {
        let n = self.pos.next_multiple_of(8) - self.pos;
        self.reserved(n, field)
    }

    /// Checks that `size` decoded bytes fit the block's bound.
    pub(crate) fn check_size(&self, size: u64, field: &'static str) -> Result<(), DecodeError> {
        if size > self.limits.bound {
            return Err(self.err(
                field,
                Problem::OutputTooLarge {
                    size,
                    max: self.limits.bound,
                },
            ));
        }
        Ok(())
    }

    /// A value as `constant/1` stores it.
    pub(crate) fn value(&mut self, field: &'static str) -> Result<Value1, DecodeError> {
        if self.ty == ValueType::Bytes {
            let len = self.u32(field)? as usize;
            let s = self.take(len, field)?.to_vec();
            self.pad8(field)?;
            Ok(Value1::Bytes(s))
        } else {
            let at = self.pos;
            let v = self.u64(field)?;
            let m = crate::mask(self.ty.bits());
            if v & !m != 0 {
                return Err(self.err_at(at, field, Problem::NonZeroReserved { value: v & !m }));
            }
            Ok(Value1::Fixed(v))
        }
    }

    /// Reads the next child node: type `ty`, depth one below this node, and `count` values if given.
    pub(crate) fn child(
        &mut self,
        ty: ValueType,
        count: Option<usize>,
        field: &'static str,
    ) -> Result<Data, DecodeError> {
        self.child_with(ty, count, None, field)
    }

    /// Reads the next child node, whose count must be in `min..=max` (checked from its header, before decoding).
    pub(crate) fn child_in(
        &mut self,
        ty: ValueType,
        min: usize,
        max: usize,
        field: &'static str,
    ) -> Result<Data, DecodeError> {
        let rest = &self.buf[self.pos..];
        let (data, len) = decode_node(
            rest,
            self.at + self.pos as u64,
            Expect {
                ty,
                depth: self.depth + 1,
                count: None,
                range: Some((min, max)),
                codec: None,
            },
            self.limits,
            field,
        )?;
        self.pos += len;
        Ok(data)
    }

    /// [`NodeIn::child`], with the child's codec fixed to `codec` if given.
    pub(crate) fn child_with(
        &mut self,
        ty: ValueType,
        count: Option<usize>,
        codec: Option<Codec>,
        field: &'static str,
    ) -> Result<Data, DecodeError> {
        let rest = &self.buf[self.pos..];
        let (data, len) = decode_node(
            rest,
            self.at + self.pos as u64,
            Expect {
                ty,
                depth: self.depth + 1,
                count,
                codec,
                range: None,
            },
            self.limits,
            field,
        )?;
        self.pos += len;
        Ok(data)
    }
}

/// A value read by [`NodeIn::value`].
pub(crate) enum Value1 {
    Fixed(u64),
    Bytes(Vec<u8>),
}

/// What a node's parent requires of it.
pub(crate) struct Expect {
    pub(crate) ty: ValueType,
    pub(crate) depth: u8,
    pub(crate) count: Option<usize>,
    /// The allowed range of the count, when the parent does not fix it.
    pub(crate) range: Option<(usize, usize)>,
    pub(crate) codec: Option<Codec>,
}

/// Decodes the node at the start of `buf` (which starts `at` bytes into the block). Returns the data and the node
/// length.
pub(crate) fn decode_node(
    buf: &[u8],
    at: u64,
    expect: Expect,
    limits: &Limits,
    field: &'static str,
) -> Result<(Data, usize), DecodeError> {
    let e = |pos: u64, f: &'static str, problem| DecodeError {
        offset: limits.base + at + pos,
        field: f,
        problem,
    };
    if buf.len() < HEADER_LEN {
        return Err(e(
            0,
            field,
            Problem::Truncated {
                needed: HEADER_LEN as u64,
                available: buf.len() as u64,
            },
        ));
    }
    let id = buf[0];
    let codec = Codec::from_id(id).ok_or(e(0, "node codec", Problem::UnknownCodec { id }))?;
    if buf[1] != 1 {
        return Err(e(
            1,
            "node codec version",
            Problem::UnknownVersion { version: buf[1] },
        ));
    }
    if buf[2] != expect.ty as u8 {
        return Err(e(
            2,
            "node value type",
            Problem::Mismatch {
                expected: expect.ty as u64,
                found: u64::from(buf[2]),
            },
        ));
    }
    if buf[3] != expect.depth {
        return Err(e(
            3,
            "node depth",
            Problem::Mismatch {
                expected: u64::from(expect.depth),
                found: u64::from(buf[3]),
            },
        ));
    }
    let allowed = codec.allows(expect.ty)
        && (expect.depth < MAX_DEPTH || !codec.has_children())
        && expect.codec.is_none_or(|c| c == codec);
    if !allowed {
        return Err(e(
            0,
            "node codec",
            Problem::CodecNotAllowed {
                id,
                value_type: expect.ty as u8,
            },
        ));
    }
    let count = u32::from_le_bytes(buf[4..8].try_into().expect("4 bytes")) as usize;
    if let Some(c) = expect.count
        && c != count
    {
        return Err(e(
            4,
            "node value count",
            Problem::Mismatch {
                expected: c as u64,
                found: count as u64,
            },
        ));
    }
    if let Some((min, max)) = expect.range
        && !(min..=max).contains(&count)
    {
        return Err(e(
            4,
            "node value count",
            Problem::OutOfRange {
                value: count as u64,
                min: min as u64,
                max: max as u64,
            },
        ));
    }
    let len = u64::from_le_bytes(buf[8..16].try_into().expect("8 bytes"));
    if len < HEADER_LEN as u64 || len % 8 != 0 || len > buf.len() as u64 {
        return Err(e(
            8,
            "node length",
            Problem::OutOfRange {
                value: len,
                min: HEADER_LEN as u64,
                max: buf.len() as u64 / 8 * 8,
            },
        ));
    }
    let len = len as usize;
    {
        // A byte string counts at least 4 bytes (its length), so this bounds every allocation from the count.
        let size = count as u64
            * if expect.ty == ValueType::Bytes {
                4
            } else {
                expect.ty.width() as u64
            };
        if size > limits.bound {
            return Err(e(
                4,
                "node value count",
                Problem::OutputTooLarge {
                    size,
                    max: limits.bound,
                },
            ));
        }
    }
    let mut n = NodeIn {
        buf: &buf[..len],
        at,
        ty: expect.ty,
        depth: expect.depth,
        count,
        pos: HEADER_LEN,
        limits,
    };
    let data = match codec {
        Codec::Constant => crate::constant::decode_node(&mut n)?,
        Codec::Dict => crate::dict::decode_node(&mut n)?,
        Codec::Rle => crate::rle::decode_node(&mut n)?,
        Codec::FlRle => crate::rle::decode_fl_node(&mut n)?,
        Codec::Frequency => crate::frequency::decode_node(&mut n)?,
        Codec::For => crate::for_::decode_node(&mut n)?,
        Codec::Delta => crate::delta::decode_node(&mut n)?,
        Codec::Fsst => crate::fsst::decode_node(&mut n)?,
        Codec::Alp => crate::alp::decode_node(&mut n)?,
        Codec::AlpRd => crate::alp::decode_rd_node(&mut n)?,
        Codec::Plain => decode_plain(&mut n)?,
    };
    if n.pos != len {
        return Err(n.err(
            "node end",
            Problem::TrailingBytes {
                count: (len - n.pos) as u64,
            },
        ));
    }
    if let Data::Bytes(s) = &data {
        n.check_size(s.iter().map(|x| x.len() as u64 + 4).sum(), "node strings")?;
    }
    Ok((data, len))
}

fn decode_plain(n: &mut NodeIn) -> Result<Data, DecodeError> {
    let count = n.count;
    if n.ty == ValueType::Bytes {
        let mut offsets = Vec::with_capacity(count + 1);
        for i in 0..=count {
            let at = n.pos;
            let o = n.u32("plain offsets")?;
            let prev = offsets.last().copied().unwrap_or(0);
            if (i == 0 && o != 0) || o < prev {
                return Err(n.err_at(
                    at,
                    "plain offsets",
                    Problem::OutOfRange {
                        value: u64::from(o),
                        min: u64::from(prev),
                        max: u64::from(u32::MAX),
                    },
                ));
            }
            offsets.push(o);
        }
        let total = u64::from(*offsets.last().expect("count + 1 offsets"));
        n.check_size(total + 4 * count as u64, "plain bytes")?;
        let bytes = n.take(total as usize, "plain bytes")?;
        let strings = offsets
            .windows(2)
            .map(|w| bytes[w[0] as usize..w[1] as usize].to_vec())
            .collect();
        n.pad8("plain padding")?;
        Ok(Data::Bytes(strings))
    } else {
        let w = n.ty.width();
        let raw = n.take(count * w, "plain values")?;
        let bits = raw
            .chunks_exact(w)
            .map(|c| {
                let mut b = [0u8; 8];
                b[..w].copy_from_slice(c);
                u64::from_le_bytes(b)
            })
            .collect();
        n.pad8("plain padding")?;
        Ok(Data::Fixed { ty: n.ty, bits })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The public API.

fn check_column(column: &Column) -> Result<Data, EncodeError> {
    let data = column.to_data();
    let count = data.len();
    if count == 0 || count > MAX_VALUES {
        return Err(EncodeError::Count { count });
    }
    if let Data::Bytes(s) = &data {
        let bytes: u64 = s.iter().map(|x| x.len() as u64).sum();
        if bytes > u64::from(u32::MAX) {
            return Err(EncodeError::TooManyBytes { bytes });
        }
    }
    Ok(data)
}

fn block(data: &Data, root: Vec<u8>) -> Vec<u8> {
    let mut out = Out(Vec::with_capacity(HEADER_LEN + root.len()));
    out.u8(1)
        .u8(data.ty() as u8)
        .u16(0)
        .u32(data.len() as u32)
        .u64(data.decoded_size())
        .bytes(&root);
    out.0
}

/// Writes `column` (1 to 65,536 values) as one block, the chooser picking every codec.
pub fn encode(column: &Column) -> Result<Vec<u8>, EncodeError> {
    encode_with_stats(column).map(|(b, _)| b)
}

/// [`encode`], with the encoder's statistics: bytes in and out, time and the chooser's choices.
pub fn encode_with_stats(column: &Column) -> Result<(Vec<u8>, Stats), EncodeError> {
    let started = std::time::Instant::now();
    let data = check_column(column)?;
    let mut ctx = crate::choose::Ctx::new(true);
    let root = crate::choose::encode_column(&data, 0, None, &mut ctx)
        .expect("the chooser always finds a codec");
    let bytes = block(&data, root);
    let stats = Stats {
        value_type: data.ty(),
        values: data.len(),
        bytes_in: data.decoded_size(),
        bytes_out: bytes.len() as u64,
        nanos: started.elapsed().as_nanos() as u64,
        choices: ctx.choices,
    };
    Ok((bytes, stats))
}

/// Writes `column` with `codec` at the root; the chooser picks the children's codecs.
pub fn encode_forced(column: &Column, codec: Codec) -> Result<Vec<u8>, EncodeError> {
    let data = check_column(column)?;
    let mut ctx = crate::choose::Ctx::new(false);
    let root = crate::choose::encode_column(&data, 0, Some(codec), &mut ctx)
        .ok_or(EncodeError::CodecNotApplicable { codec })?;
    Ok(block(&data, root))
}

/// Reads the block header and returns the root's limits, type, count and the declared size.
fn header(
    bytes: &[u8],
    base: u64,
    max_out: u64,
) -> Result<(ValueType, usize, u64, Limits), DecodeError> {
    let e = |pos: u64, field: &'static str, problem| DecodeError {
        offset: base + pos,
        field,
        problem,
    };
    if bytes.len() < HEADER_LEN {
        return Err(e(
            0,
            "block header",
            Problem::Truncated {
                needed: HEADER_LEN as u64,
                available: bytes.len() as u64,
            },
        ));
    }
    if bytes[0] != 1 {
        return Err(e(
            0,
            "block version",
            Problem::UnknownVersion { version: bytes[0] },
        ));
    }
    let ty = ValueType::from_code(bytes[1]).ok_or(e(
        1,
        "block value type",
        Problem::OutOfRange {
            value: u64::from(bytes[1]),
            min: 1,
            max: 11,
        },
    ))?;
    let reserved = u16::from_le_bytes([bytes[2], bytes[3]]);
    if reserved != 0 {
        return Err(e(
            2,
            "block reserved",
            Problem::NonZeroReserved {
                value: u64::from(reserved),
            },
        ));
    }
    let count = u32::from_le_bytes(bytes[4..8].try_into().expect("4 bytes")) as usize;
    if count == 0 || count > MAX_VALUES {
        return Err(e(
            4,
            "block value count",
            Problem::OutOfRange {
                value: count as u64,
                min: 1,
                max: MAX_VALUES as u64,
            },
        ));
    }
    let declared = u64::from_le_bytes(bytes[8..16].try_into().expect("8 bytes"));
    if declared > max_out {
        return Err(e(
            8,
            "block declared decoded size",
            Problem::DeclaredTooLarge {
                declared,
                max: max_out,
            },
        ));
    }
    if ty != ValueType::Bytes && declared != (count * ty.width()) as u64 {
        return Err(e(
            8,
            "block declared decoded size",
            Problem::Mismatch {
                expected: (count * ty.width()) as u64,
                found: declared,
            },
        ));
    }
    let bound = declared.max(8 * 1024 * count.div_ceil(1024) as u64);
    Ok((ty, count, declared, Limits { base, bound }))
}

/// Decodes a whole block. `base` is the block's offset in the caller's file or stream (errors report offsets from
/// it), and `max_out` is the most bytes the caller accepts (the declared decoded size is checked against it before
/// anything is allocated).
pub fn decode(bytes: &[u8], base: u64, max_out: u64) -> Result<Column, DecodeError> {
    let (ty, count, declared, limits) = header(bytes, base, max_out)?;
    let (data, len) = decode_node(
        &bytes[HEADER_LEN..],
        HEADER_LEN as u64,
        Expect {
            ty,
            depth: 0,
            count: Some(count),
            codec: None,
            range: None,
        },
        &limits,
        "root node",
    )?;
    if HEADER_LEN + len != bytes.len() {
        return Err(DecodeError {
            offset: base + (HEADER_LEN + len) as u64,
            field: "block end",
            problem: Problem::TrailingBytes {
                count: (bytes.len() - HEADER_LEN - len) as u64,
            },
        });
    }
    if data.decoded_size() != declared {
        return Err(DecodeError {
            offset: base + 8,
            field: "block declared decoded size",
            problem: Problem::Mismatch {
                expected: data.decoded_size(),
                found: declared,
            },
        });
    }
    Ok(Column::from_data(data))
}

/// Value `i` of a block (random access), or `None` past the end. The block is checked as [`decode`] checks it.
pub fn get(bytes: &[u8], base: u64, max_out: u64, i: usize) -> Result<Option<Value>, DecodeError> {
    decode(bytes, base, max_out).map(|c| c.value(i))
}

/// The root of a block in its encoded form, for operators that work on compressed data (DB 81).
#[derive(Debug, Clone, PartialEq)]
pub enum View {
    /// `dict/1`: the dictionary (ascending) and the codes.
    Dict { dictionary: Column, codes: Vec<u16> },
    /// `rle/1` or `fl-rle/1`: the run values and each run's exclusive end.
    Runs { values: Column, ends: Vec<u32> },
    /// `for/1`: the base's bits, the bit width and the `fastlanes-pack/1` vectors of offsets.
    For {
        base: u64,
        width: u8,
        packed: Vec<u8>,
    },
    /// Any other codec: the root's codec and the decoded values.
    Other { codec: Codec, values: Column },
}

/// The root of a block as a [`View`]. The block is checked as [`decode`] checks it.
pub fn view(bytes: &[u8], base: u64, max_out: u64) -> Result<View, DecodeError> {
    let values = decode(bytes, base, max_out)?;
    let codec = Codec::from_id(bytes[HEADER_LEN]).expect("decode checked the codec");
    let root = &bytes[HEADER_LEN..];
    let ty = values.value_type();
    let (_, _, _, limits) = header(bytes, base, max_out)?;
    let mut n = NodeIn {
        buf: root,
        at: HEADER_LEN as u64,
        ty,
        depth: 0,
        count: values.len(),
        pos: HEADER_LEN,
        limits: &limits,
    };
    Ok(match codec {
        Codec::Dict => {
            let dictionary = n.child(ty, None, "dict dictionary")?;
            let codes = n.child(ValueType::U16, Some(values.len()), "dict codes")?;
            View::Dict {
                dictionary: Column::from_data(dictionary),
                codes: fixed_bits(&codes).iter().map(|&c| c as u16).collect(),
            }
        }
        Codec::Rle | Codec::FlRle => {
            let data = values.to_data();
            let runs = crate::rle::encode_data_runs(&data);
            View::Runs {
                values: Column::from_data(runs.0),
                ends: runs.1,
            }
        }
        Codec::For => {
            let base_bits = n.u64("for base")?;
            let width = n.u8("for width")?;
            n.reserved(7, "for reserved")?;
            let packed = root[n.pos..].to_vec();
            View::For {
                base: base_bits,
                width,
                packed,
            }
        }
        other => View::Other {
            codec: other,
            values,
        },
    })
}

pub(crate) fn fixed_bits(d: &Data) -> &[u64] {
    match d {
        Data::Fixed { bits, .. } => bits,
        Data::Bytes(_) => &[],
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Golden inputs (rule 14): the columns the golden files of `golden/<format>/v1/` are written from.

/// The number of values in each codec's golden blocks: three vectors, the last one partial.
pub const GOLDEN_VALUES: usize = 3000;
/// The number of values in `compressed-block/1`'s golden blocks: a whole block.
pub const GOLDEN_BLOCK_VALUES: usize = MAX_VALUES;

/// The value of type `ty` for the number `m`: integers take `m`'s low bits, floats are `m mod 100000` hundredths
/// (decimals, as parsing "12.34" gives), byte strings are `s<m>` in ASCII.
fn golden_value(ty: ValueType, m: u64) -> Vec<u8> {
    match ty {
        ValueType::F64 => ((m % 100_000) as f64 / 100.0)
            .to_bits()
            .to_le_bytes()
            .to_vec(),
        ValueType::F32 => ((m % 100_000) as f32 / 100.0)
            .to_bits()
            .to_le_bytes()
            .to_vec(),
        ValueType::Bytes => format!("s{m}").into_bytes(),
        _ => (m & crate::mask(ty.bits())).to_le_bytes().to_vec(),
    }
}

fn golden_column(ty: ValueType, ms: impl Iterator<Item = u64>) -> Column {
    let data = match ty {
        ValueType::Bytes => Data::Bytes(ms.map(|m| golden_value(ty, m)).collect()),
        _ => Data::Fixed {
            ty,
            bits: ms
                .map(|m| {
                    let mut b = [0u8; 8];
                    let v = golden_value(ty, m);
                    b[..v.len().min(8)].copy_from_slice(&v[..v.len().min(8)]);
                    u64::from_le_bytes(b)
                })
                .collect(),
        },
    };
    Column::from_data(data)
}

/// The golden input of `codec`'s golden block for type `ty`: [`GOLDEN_VALUES`] values from SplitMix64 seeded with
/// `codec ID × 256 + type code`, shaped so that the codec applies (one value for `constant/1`, sorted values for
/// `delta/1`, runs for the RLE codecs, a dominant value for `frequency/1`, decimals for `alp/1`, real numbers for
/// `alp-rd/1`, URLs for `fsst/1`).
pub fn golden_input(codec: Codec, ty: ValueType) -> Column {
    use crossdb_prims::rng::SplitMix64;
    let mut rng = SplitMix64::new(codec as u64 * 256 + ty as u64);
    let n = GOLDEN_VALUES;
    let mut r = move || rng.next_u64();
    match codec {
        Codec::Constant => {
            let v = r() % 1000;
            golden_column(ty, std::iter::repeat_n(v, n))
        }
        Codec::For => {
            let base = r() % 100_000;
            golden_column(ty, (0..n).map(|_| base + r() % 1000))
        }
        Codec::Delta => {
            let mut v = r() % 1000;
            golden_column(
                ty,
                (0..n).map(|_| {
                    v += r() % 4;
                    v
                }),
            )
        }
        Codec::Dict => {
            let pool: Vec<u64> = (0..37).map(|_| r() % 100_000).collect();
            golden_column(ty, (0..n).map(|_| pool[(r() % 37) as usize]))
        }
        Codec::Rle | Codec::FlRle => {
            let mut out = Vec::with_capacity(n);
            while out.len() < n {
                let v = r() % 50;
                let len = 1 + (r() % 40) as usize;
                out.extend(std::iter::repeat_n(v, len.min(n - out.len())));
            }
            golden_column(ty, out.into_iter())
        }
        Codec::Frequency => {
            let top = r() % 1000;
            golden_column(
                ty,
                (0..n).map(|_| if r() % 10 == 0 { r() % 100_000 } else { top }),
            )
        }
        Codec::Alp => golden_column(ty, (0..n).map(|_| 1000 + r() % 5000)),
        Codec::AlpRd => {
            let bits: Vec<u64> = (0..n)
                .map(|_| {
                    let x = 40.0 + (r() >> 11) as f64 / (1u64 << 53) as f64;
                    if ty == ValueType::F32 {
                        u64::from((x as f32).to_bits())
                    } else {
                        x.to_bits()
                    }
                })
                .collect();
            Column::from_data(Data::Fixed { ty, bits })
        }
        Codec::Fsst => Column::Bytes(
            (0..n)
                .map(|_| {
                    format!("http://www.example{}.org/page/{}", r() % 17, r() % 100_000)
                        .into_bytes()
                })
                .collect(),
        ),
        Codec::Plain => golden_column(ty, (0..n).map(|_| r())),
    }
}

/// The golden input of `compressed-block/1`'s golden block for type `ty`: a whole block of [`GOLDEN_BLOCK_VALUES`]
/// values whose quarters have different shapes (runs, a few distinct values, a narrow range, a wider range), written
/// by the chooser.
pub fn golden_block_input(ty: ValueType) -> Column {
    use crossdb_prims::rng::SplitMix64;
    let mut rng = SplitMix64::new(0x0C0F_FEE0 + ty as u64);
    let q = GOLDEN_BLOCK_VALUES / 4;
    let mut out = Vec::with_capacity(GOLDEN_BLOCK_VALUES);
    for i in 0..GOLDEN_BLOCK_VALUES {
        let m = match i / q {
            0 => (i as u64 / 100) % 7,
            1 => rng.next_u64() % 12,
            2 => 5000 + rng.next_u64() % 3000,
            _ => rng.next_u64() % 1_000_000,
        };
        out.push(m);
    }
    golden_column(ty, out.into_iter())
}

/// The types a codec's golden directory has a block for.
pub fn golden_types(codec: Codec) -> Vec<ValueType> {
    ValueType::ALL
        .iter()
        .copied()
        .filter(|&t| codec.allows(t))
        .collect()
}

/// The format IDs of `crossdb-compress`, in `formats.txt` order.
pub const FORMATS: [&str; 12] = [
    "compressed-block",
    "constant",
    "dict",
    "rle",
    "fl-rle",
    "frequency",
    "for",
    "delta",
    "fsst",
    "alp",
    "alp-rd",
    "plain",
];

/// One golden block: the file name in the format's `v1/` directory, its input and its bytes.
pub struct GoldenBlock {
    pub file: String,
    pub input: Column,
    pub bytes: Vec<u8>,
}

/// The golden blocks of format `id` (one of [`FORMATS`]), or `None` for another ID.
pub fn golden_blocks(id: &str) -> Option<Vec<GoldenBlock>> {
    if id == "compressed-block" {
        return Some(
            ValueType::ALL
                .iter()
                .map(|&ty| {
                    let input = golden_block_input(ty);
                    let bytes = encode(&input).expect("a whole block encodes");
                    GoldenBlock {
                        file: format!("{}.bin", ty.name()),
                        input,
                        bytes,
                    }
                })
                .collect(),
        );
    }
    let codec = Codec::ALL.into_iter().find(|c| c.format() == id)?;
    Some(
        golden_types(codec)
            .into_iter()
            .map(|ty| {
                let input = golden_input(codec, ty);
                let bytes = encode_forced(&input, codec).expect("the golden input fits its codec");
                GoldenBlock {
                    file: format!("{}.bin", ty.name()),
                    input,
                    bytes,
                }
            })
            .collect(),
    )
}
