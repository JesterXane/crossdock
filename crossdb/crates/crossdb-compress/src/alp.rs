//! ALP and ALP_RD floating-point compression (Afroozeh, Kuffó and Boncz, "ALP: Adaptive Lossless floating-Point
//! Compression", SIGMOD 2024; section numbers below are the paper's).
//!
//! **ALP** (§3.1–§3.3) turns doubles that began as decimals into integers. A vector of 1024 values shares one
//! exponent `e` and one factor `f` (`0 ≤ f ≤ e`); each value `n` becomes `d = round(n × 10^e × 10^-f)`
//! (Formula 1) and decodes as `d × 10^f × 10^-e` (Formula 2). A value whose decoded bits differ from the original is an
//! **exception**: it is kept as is, with its position, and its integer slot holds the vector's first successfully
//! encoded integer so it does not widen the bit width (Algorithm 1). The integers are a child column that the
//! chooser codes again (the paper uses FFOR; §3.1 notes that dictionary and RLE cascades are possible).
//!
//! Rounding uses the paper's `fast_double_round`: add and subtract `2^52 + 2^51` (`2^23 + 2^22` for `f32`). It is
//! exact only while the product is below `2^51` (`2^22`) in magnitude, so a larger product is an exception.
//!
//! `e` and `f` are found by the two-level sampling of §3.2 with the parameters of §4: per row-group, 8 equidistant
//! vectors of 32 equidistant values each are searched over every combination, and the 5 combinations that win most
//! often are kept; per vector, 32 equidistant values pick among those 5, stopping early when two successive
//! combinations are no better than the best so far.
//!
//! **ALP_RD** (§3.4), for "real" doubles: each value's bits are cut at position `p`; the right `p` bits are
//! bit-packed and the left `64 − p` bits (at most 16) go through a skewed dictionary of 1, 2, 4 or 8 entries,
//! with left parts not in the dictionary kept as 16-bit exceptions with their positions.
//!
//! Decisions the paper leaves open (each recorded in the report for approval):
//! - exceptions are found by comparing bits, not with `!=`, so `-0.0` and every NaN stay exact;
//! - `e` runs from 0 to 21 for `f64` (the 253 combinations of §2.6) and 0 to 10 for `f32` (§4.4);
//! - the row-group is the block (64 vectors), not the paper's 100 vectors;
//! - a combination's cost is `bit_width(max − min) × count + exceptions × (BITS + 16)`;
//! - ALP_RD's cut is the `p` with the smallest estimated size on the sample; ALP versus ALP_RD is the chooser's
//!   smallest-estimated-size decision.

use std::collections::HashMap;
use std::fmt::Debug;

use crate::block::{Codec, Data, DecodeError, NodeIn, Out, Problem, ValueType, fixed_bits, node};
use crate::choose::Ctx;
use crate::{VECTOR, bit_width};

fn floats<F: Float>(bits: &[u64]) -> Vec<F> {
    bits.iter().map(|&b| F::from_bits64(b)).collect()
}

/// The integer child's type: `i64` for `f64`, `i32` for `f32`.
fn int_type(ty: ValueType) -> ValueType {
    if ty == ValueType::F64 {
        ValueType::I64
    } else {
        ValueType::I32
    }
}

/// The `alp/1` node of `data` (floats): per-vector headers and exceptions, then the integers as the child.
pub(crate) fn encode_node(data: &Data, depth: u8, ctx: &mut Ctx) -> Option<Vec<u8>> {
    let Data::Fixed { ty, bits } = data else {
        return None;
    };
    let (a, width) = match ty {
        ValueType::F64 => (encode::<f64>(&floats(bits)), 8),
        ValueType::F32 => (encode::<f32>(&floats(bits)), 4),
        _ => return None,
    };
    let mut p = Out::default();
    for v in &a.vectors {
        p.u8(v.e).u8(v.f).u16(v.exceptions.len() as u16).zeros(4);
    }
    for v in &a.vectors {
        for &pos in &v.exception_positions {
            p.u16(pos);
        }
        p.pad8();
        for &x in &v.exceptions {
            p.word(x, width);
        }
        p.pad8();
    }
    let ity = int_type(*ty);
    let mask = crate::mask(ity.bits());
    let ints = Data::Fixed {
        ty: ity,
        bits: a
            .vectors
            .iter()
            .flat_map(|v| v.ints.iter().map(|&d| d as u64 & mask))
            .collect(),
    };
    let children = [ctx.child(&ints, depth + 1)];
    Some(node(Codec::Alp, *ty, depth, data.len(), p, &children))
}

/// Reads an `alp/1` node.
pub(crate) fn decode_node(n: &mut NodeIn) -> Result<Data, DecodeError> {
    let ty = n.ty;
    let (max_e, width) = if ty == ValueType::F64 {
        (f64::MAX_EXPONENT, 8)
    } else {
        (f32::MAX_EXPONENT, 4)
    };
    let vectors = n.count.div_ceil(VECTOR);
    let mut heads = Vec::with_capacity(vectors);
    for v in 0..vectors {
        let at = n.pos();
        let e = n.u8("alp exponent")?;
        let f = n.u8("alp factor")?;
        let c = n.u16("alp exception count")? as usize;
        n.reserved(4, "alp reserved")?;
        let len = (n.count - v * VECTOR).min(VECTOR);
        if e > max_e || f > e || c > len {
            let (field, value, max) = if e > max_e {
                ("alp exponent", u64::from(e), u64::from(max_e))
            } else if f > e {
                ("alp factor", u64::from(f), u64::from(e))
            } else {
                ("alp exception count", c as u64, len as u64)
            };
            return Err(n.err_at(at, field, Problem::OutOfRange { value, min: 0, max }));
        }
        heads.push((e, f, c, len));
    }
    let mut exceptions = Vec::with_capacity(vectors);
    for &(_, _, c, len) in &heads {
        let mut positions = Vec::with_capacity(c);
        for _ in 0..c {
            let at = n.pos();
            let p = n.u16("alp exception position")?;
            if usize::from(p) >= len || positions.last().is_some_and(|&q| p <= q) {
                return Err(n.err_at(
                    at,
                    "alp exception position",
                    Problem::OutOfRange {
                        value: u64::from(p),
                        min: positions.last().map_or(0, |&q: &u16| u64::from(q) + 1),
                        max: len as u64 - 1,
                    },
                ));
            }
            positions.push(p);
        }
        n.pad8("alp exception padding")?;
        let mut values = Vec::with_capacity(c);
        for _ in 0..c {
            values.push(n.word(width, "alp exception value")?);
        }
        n.pad8("alp exception padding")?;
        exceptions.push((positions, values));
    }
    let ity = int_type(ty);
    let ints = n.child(ity, Some(n.count), "alp integers")?;
    let ints = fixed_bits(&ints);
    let mut bits = Vec::with_capacity(n.count);
    for (v, ((e, f, _, len), (positions, values))) in heads.into_iter().zip(exceptions).enumerate()
    {
        let d: Vec<i64> = ints[v * VECTOR..v * VECTOR + len]
            .iter()
            .map(|&b| {
                if ity == ValueType::I32 {
                    i64::from(b as u32 as i32)
                } else {
                    b as i64
                }
            })
            .collect();
        // The canonical slot of an exception: the vector's first successfully coded integer, or 0.
        let filler = (0..len)
            .find(|i| positions.binary_search(&(*i as u16)).is_err())
            .map_or(0, |i| d[i]);
        if let Some(&p) = positions.iter().find(|&&p| d[p as usize] != filler) {
            return Err(n.err(
                "alp integers",
                Problem::NonCanonical {
                    index: (v * VECTOR + p as usize) as u64,
                },
            ));
        }
        let vector = AlpVector {
            e,
            f,
            ints: d,
            exception_positions: positions,
            exceptions: values,
        };
        let decoded: Vec<u64> = if ty == ValueType::F64 {
            decode_vector::<f64>(&vector).map(|x| x.iter().map(|v| v.to_bits64()).collect())
        } else {
            decode_vector::<f32>(&vector).map(|x| x.iter().map(|v| v.to_bits64()).collect())
        }
        .map_err(|_| {
            n.err(
                "alp exception position",
                Problem::Mismatch {
                    expected: 0,
                    found: 1,
                },
            )
        })?;
        bits.extend(decoded);
    }
    Ok(Data::Fixed { ty, bits })
}

/// The `alp-rd/1` node of `data` (floats): cut, dictionary and exceptions, then the codes and the right parts as
/// children.
pub(crate) fn encode_rd_node(data: &Data, depth: u8, ctx: &mut Ctx) -> Option<Vec<u8>> {
    let Data::Fixed { ty, bits } = data else {
        return None;
    };
    let r = match ty {
        ValueType::F64 => encode_rd::<f64>(&floats(bits)),
        ValueType::F32 => encode_rd::<f32>(&floats(bits)),
        _ => return None,
    };
    let mut p = Out::default();
    p.u8(r.right_bits as u8)
        .u8(r.dictionary.len() as u8)
        .u16(0)
        .u32(r.exceptions.len() as u32);
    for i in 0..8 {
        p.u16(r.dictionary.get(i).copied().unwrap_or(0));
    }
    for &pos in &r.exception_positions {
        p.u16(pos as u16);
    }
    for &left in &r.exceptions {
        p.u16(left);
    }
    let codes = Data::Fixed {
        ty: ValueType::U8,
        bits: r.codes.iter().map(|&c| u64::from(c)).collect(),
    };
    let right = Data::Fixed {
        ty: ValueType::unsigned(ty.bits()),
        bits: r.right,
    };
    let children = [ctx.child(&codes, depth + 1), ctx.child(&right, depth + 1)];
    Some(node(Codec::AlpRd, *ty, depth, data.len(), p, &children))
}

/// Reads an `alp-rd/1` node.
pub(crate) fn decode_rd_node(n: &mut NodeIn) -> Result<Data, DecodeError> {
    let ty = n.ty;
    let t = ty.bits();
    let at = n.pos();
    let p = u32::from(n.u8("alp-rd cut")?);
    if p < t - RD_MAX_LEFT_BITS || p >= t {
        return Err(n.err_at(
            at,
            "alp-rd cut",
            Problem::OutOfRange {
                value: u64::from(p),
                min: u64::from(t - RD_MAX_LEFT_BITS),
                max: u64::from(t - 1),
            },
        ));
    }
    let at = n.pos();
    let size = usize::from(n.u8("alp-rd dictionary size")?);
    if !matches!(size, 1 | 2 | 4 | 8) {
        return Err(n.err_at(
            at,
            "alp-rd dictionary size",
            Problem::OutOfRange {
                value: size as u64,
                min: 1,
                max: 8,
            },
        ));
    }
    n.reserved(2, "alp-rd reserved")?;
    let at = n.pos();
    let c = n.u32("alp-rd exception count")? as usize;
    if c > n.count {
        return Err(n.err_at(
            at,
            "alp-rd exception count",
            Problem::OutOfRange {
                value: c as u64,
                min: 0,
                max: n.count as u64,
            },
        ));
    }
    let left_max = crate::mask(t - p);
    let mut dictionary = Vec::with_capacity(size);
    for i in 0..8 {
        let at = n.pos();
        let d = n.u16("alp-rd dictionary")?;
        if i >= size && d != 0 {
            return Err(n.err_at(
                at,
                "alp-rd dictionary",
                Problem::NonZeroReserved {
                    value: u64::from(d),
                },
            ));
        }
        if u64::from(d) > left_max {
            return Err(n.err_at(
                at,
                "alp-rd dictionary",
                Problem::OutOfRange {
                    value: u64::from(d),
                    min: 0,
                    max: left_max,
                },
            ));
        }
        if i < size {
            dictionary.push(d);
        }
    }
    let mut positions = Vec::with_capacity(c);
    for _ in 0..c {
        let at = n.pos();
        let q = u32::from(n.u16("alp-rd exception position")?);
        if q as usize >= n.count || positions.last().is_some_and(|&r| q <= r) {
            return Err(n.err_at(
                at,
                "alp-rd exception position",
                Problem::OutOfRange {
                    value: u64::from(q),
                    min: positions.last().map_or(0, |&r: &u32| u64::from(r) + 1),
                    max: n.count as u64 - 1,
                },
            ));
        }
        positions.push(q);
    }
    let mut lefts = Vec::with_capacity(c);
    for _ in 0..c {
        let at = n.pos();
        let l = n.u16("alp-rd exception left part")?;
        if u64::from(l) > left_max {
            return Err(n.err_at(
                at,
                "alp-rd exception left part",
                Problem::OutOfRange {
                    value: u64::from(l),
                    min: 0,
                    max: left_max,
                },
            ));
        }
        lefts.push(l);
    }
    n.pad8("alp-rd padding")?;
    let codes = n.child(ValueType::U8, Some(n.count), "alp-rd codes")?;
    let right = n.child(ValueType::unsigned(t), Some(n.count), "alp-rd right parts")?;
    let codes = fixed_bits(&codes);
    if let Some(&bad) = codes.iter().find(|&&c| c as usize >= size) {
        return Err(n.err(
            "alp-rd codes",
            Problem::OutOfRange {
                value: bad,
                min: 0,
                max: size as u64 - 1,
            },
        ));
    }
    if let Some(&q) = positions.iter().find(|&&q| codes[q as usize] != 0) {
        return Err(n.err(
            "alp-rd codes",
            Problem::NonCanonical {
                index: u64::from(q),
            },
        ));
    }
    let right = fixed_bits(&right);
    if let Some(&bad) = right.iter().find(|&&r| r > crate::mask(p)) {
        return Err(n.err(
            "alp-rd right parts",
            Problem::OutOfRange {
                value: bad,
                min: 0,
                max: crate::mask(p),
            },
        ));
    }
    let r = AlpRd {
        right_bits: p,
        dictionary,
        codes: codes.iter().map(|&c| c as u8).collect(),
        right: right.to_vec(),
        exception_positions: positions,
        exceptions: lefts,
    };
    let bits = if ty == ValueType::F64 {
        decode_rd::<f64>(&r).map(|x| x.iter().map(|v| v.to_bits64()).collect())
    } else {
        decode_rd::<f32>(&r).map(|x| x.iter().map(|v| v.to_bits64()).collect())
    }
    .map_err(|_| {
        n.err(
            "alp-rd codes",
            Problem::Mismatch {
                expected: 0,
                found: 1,
            },
        )
    })?;
    Ok(Data::Fixed { ty, bits })
}

/// Combinations kept from the first sampling level (§4: k = 5).
pub const TOP_COMBINATIONS: usize = 5;
/// Vectors sampled per row-group (§4: 8).
pub const SAMPLED_VECTORS: usize = 8;
/// Values sampled per vector at either level (§4: 32).
pub const SAMPLED_VALUES: usize = 32;
/// ALP_RD's largest left part, in bits (§3.4: the cut is at `p ≥ 48` for doubles).
pub const RD_MAX_LEFT_BITS: u32 = 16;
/// ALP_RD's largest dictionary, as a power of two (§3.4: `2^b` entries, `b ≤ 3`).
pub const RD_MAX_CODE_BITS: u32 = 3;
/// ALP_RD's exception share above which a larger dictionary is tried (§3.4: 10%).
pub const RD_EXCEPTION_PERCENT: usize = 10;

/// A floating-point type ALP codes: `f32` or `f64`.
pub trait Float: Copy + Debug + 'static {
    /// The width in bits.
    const BITS: u32;
    /// The largest exponent `e`.
    const MAX_EXPONENT: u8;
    /// The bits of the value, zero-extended.
    fn to_bits64(self) -> u64;
    /// The value of the low `BITS` bits.
    fn from_bits64(b: u64) -> Self;
    /// `round(self × 10^e × 10^-f)` with the paper's fast rounding, or `None` where it is not exact.
    fn alp_encode(self, e: u8, f: u8) -> Option<i64>;
    /// `d × 10^f × 10^-e`.
    fn alp_decode(d: i64, e: u8, f: u8) -> Self;
}

const F10_64: [f64; 22] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21,
];
const IF10_64: [f64; 22] = [
    1e0, 1e-1, 1e-2, 1e-3, 1e-4, 1e-5, 1e-6, 1e-7, 1e-8, 1e-9, 1e-10, 1e-11, 1e-12, 1e-13, 1e-14,
    1e-15, 1e-16, 1e-17, 1e-18, 1e-19, 1e-20, 1e-21,
];
const F10_32: [f32; 11] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10];
const IF10_32: [f32; 11] = [
    1e0, 1e-1, 1e-2, 1e-3, 1e-4, 1e-5, 1e-6, 1e-7, 1e-8, 1e-9, 1e-10,
];

impl Float for f64 {
    const BITS: u32 = 64;
    const MAX_EXPONENT: u8 = 21;
    fn to_bits64(self) -> u64 {
        self.to_bits()
    }
    fn from_bits64(b: u64) -> Self {
        f64::from_bits(b)
    }
    #[inline]
    fn alp_encode(self, e: u8, f: u8) -> Option<i64> {
        const MAGIC: f64 = 6_755_399_441_055_744.0; // 2^52 + 2^51
        const LIMIT: f64 = 2_251_799_813_685_248.0; // 2^51
        let x = self * F10_64[e as usize] * IF10_64[f as usize];
        (x.abs() < LIMIT).then_some(((x + MAGIC) - MAGIC) as i64)
    }
    #[inline]
    fn alp_decode(d: i64, e: u8, f: u8) -> Self {
        d as f64 * F10_64[f as usize] * IF10_64[e as usize]
    }
}

impl Float for f32 {
    const BITS: u32 = 32;
    const MAX_EXPONENT: u8 = 10;
    fn to_bits64(self) -> u64 {
        u64::from(self.to_bits())
    }
    fn from_bits64(b: u64) -> Self {
        f32::from_bits(b as u32)
    }
    #[inline]
    fn alp_encode(self, e: u8, f: u8) -> Option<i64> {
        const MAGIC: f32 = 12_582_912.0; // 2^23 + 2^22
        const LIMIT: f32 = 4_194_304.0; // 2^22
        let x = self * F10_32[e as usize] * IF10_32[f as usize];
        (x.abs() < LIMIT).then_some(((x + MAGIC) - MAGIC) as i64)
    }
    #[inline]
    fn alp_decode(d: i64, e: u8, f: u8) -> Self {
        d as f32 * F10_32[f as usize] * IF10_32[e as usize]
    }
}

/// An exponent and factor: `(e, f)` with `f ≤ e`.
pub type Combination = (u8, u8);

/// One ALP-coded vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlpVector {
    pub e: u8,
    pub f: u8,
    /// One integer per value; at an exception, the vector's first encoded integer (or 0).
    pub ints: Vec<i64>,
    /// The positions of the exceptions in the vector, ascending.
    pub exception_positions: Vec<u16>,
    /// The exceptions' bits.
    pub exceptions: Vec<u64>,
}

/// An ALP-coded row-group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alp {
    pub vectors: Vec<AlpVector>,
}

/// Codes `values` with `(e, f)`.
pub fn encode_vector<F: Float>(values: &[F], (e, f): Combination) -> AlpVector {
    let mut ints = Vec::with_capacity(values.len());
    let mut exception_positions = Vec::new();
    let mut exceptions = Vec::new();
    let mut first = None;
    for (i, &n) in values.iter().enumerate() {
        match n.alp_encode(e, f) {
            Some(d) if F::alp_decode(d, e, f).to_bits64() == n.to_bits64() => {
                first.get_or_insert(d);
                ints.push(d);
            }
            _ => {
                exception_positions.push(i as u16);
                exceptions.push(n.to_bits64());
                ints.push(0);
            }
        }
    }
    let filler = first.unwrap_or(0);
    for &p in &exception_positions {
        ints[p as usize] = filler;
    }
    AlpVector {
        e,
        f,
        ints,
        exception_positions,
        exceptions,
    }
}

/// Decodes one vector. An exception position past the vector is refused with its index.
pub fn decode_vector<F: Float>(v: &AlpVector) -> Result<Vec<F>, usize> {
    let mut out: Vec<F> = v.ints.iter().map(|&d| F::alp_decode(d, v.e, v.f)).collect();
    for (i, (&p, &bits)) in v.exception_positions.iter().zip(&v.exceptions).enumerate() {
        *out.get_mut(p as usize).ok_or(i)? = F::from_bits64(bits);
    }
    Ok(out)
}

/// The estimated size in bits of `sample` coded with `c` (the cost both sampling levels minimise).
pub fn estimate<F: Float>(sample: &[F], c: Combination) -> u64 {
    let (mut min, mut max, mut exceptions) = (i64::MAX, i64::MIN, 0u64);
    for &n in sample {
        match n.alp_encode(c.0, c.1) {
            Some(d) if F::alp_decode(d, c.0, c.1).to_bits64() == n.to_bits64() => {
                min = min.min(d);
                max = max.max(d);
            }
            _ => exceptions += 1,
        }
    }
    let width = if min > max {
        0
    } else {
        bit_width(max.wrapping_sub(min) as u64)
    };
    u64::from(width) * sample.len() as u64 + exceptions * (u64::from(F::BITS) + 16)
}

/// Up to `count` equidistant elements of `values`.
pub fn equidistant<T: Copy>(values: &[T], count: usize) -> Vec<T> {
    let step = values.len().div_ceil(count).max(1);
    values.iter().step_by(step).copied().collect()
}

/// The best combination for `sample` over the whole search space; ties go to the higher `e`, then the higher `f`
/// (§3.2).
pub fn best_combination<F: Float>(sample: &[F]) -> Combination {
    let mut best = ((0, 0), u64::MAX);
    for e in 0..=F::MAX_EXPONENT {
        for f in 0..=e {
            let cost = estimate(sample, (e, f));
            if cost <= best.1 {
                best = ((e, f), cost);
            }
        }
    }
    best.0
}

/// The first sampling level (§3.2): the combinations that win most often on the sampled vectors of `rowgroup`,
/// at most [`TOP_COMBINATIONS`], most frequent first; ties go to the higher `e`, then the higher `f`.
pub fn first_level<F: Float>(rowgroup: &[F]) -> Vec<Combination> {
    let vectors: Vec<&[F]> = rowgroup.chunks(VECTOR).collect();
    let mut wins: HashMap<Combination, usize> = HashMap::new();
    for v in equidistant(&vectors, SAMPLED_VECTORS) {
        *wins
            .entry(best_combination(&equidistant(v, SAMPLED_VALUES)))
            .or_default() += 1;
    }
    let mut ranked: Vec<(Combination, usize)> = wins.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0)));
    ranked
        .into_iter()
        .take(TOP_COMBINATIONS)
        .map(|(c, _)| c)
        .collect()
}

/// The second sampling level (§3.2): the combination for one vector among `candidates`, with the greedy early
/// exit: stop when two successive candidates are no better than the best so far.
pub fn second_level<F: Float>(vector: &[F], candidates: &[Combination]) -> Combination {
    if candidates.len() == 1 {
        return candidates[0];
    }
    let sample = equidistant(vector, SAMPLED_VALUES);
    let mut best = (candidates[0], estimate(&sample, candidates[0]));
    let mut worse = 0;
    for &c in &candidates[1..] {
        let cost = estimate(&sample, c);
        if cost < best.1 {
            best = (c, cost);
            worse = 0;
        } else {
            worse += 1;
            if worse == 2 {
                break;
            }
        }
    }
    best.0
}

/// Codes a row-group (a block) with ALP.
pub fn encode<F: Float>(rowgroup: &[F]) -> Alp {
    let candidates = first_level(rowgroup);
    Alp {
        vectors: rowgroup
            .chunks(VECTOR)
            .map(|v| encode_vector(v, second_level(v, &candidates)))
            .collect(),
    }
}

/// The values of `a`.
pub fn decode<F: Float>(a: &Alp) -> Result<Vec<F>, usize> {
    let mut out = Vec::new();
    for v in &a.vectors {
        out.extend(decode_vector::<F>(v)?);
    }
    Ok(out)
}

/// An ALP_RD-coded row-group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlpRd {
    /// The cut position `p`: the number of right bits.
    pub right_bits: u32,
    /// The skewed dictionary of left parts, most frequent first; its length is a power of two up to 8.
    pub dictionary: Vec<u16>,
    /// One dictionary code per value; 0 at an exception.
    pub codes: Vec<u8>,
    /// The right part of each value.
    pub right: Vec<u64>,
    /// The positions (in the row-group) of the values whose left part is not in the dictionary, ascending.
    pub exception_positions: Vec<u32>,
    /// Those values' left parts.
    pub exceptions: Vec<u16>,
}

impl AlpRd {
    /// The width of the dictionary codes, `b`.
    pub fn code_bits(&self) -> u32 {
        bit_width(self.dictionary.len().saturating_sub(1) as u64)
    }
}

/// The left parts of `sample` at cut `right_bits`, most frequent first (ties: smaller value first), with counts.
fn left_frequencies<F: Float>(sample: &[F], right_bits: u32) -> Vec<(u16, usize)> {
    let mut counts: HashMap<u16, usize> = HashMap::new();
    for &n in sample {
        *counts
            .entry((n.to_bits64() >> right_bits) as u16)
            .or_default() += 1;
    }
    let mut ranked: Vec<(u16, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    ranked
}

/// The dictionary size exponent `b` for ranked left parts: the smallest `b < 3` whose `2^b` most frequent left
/// parts leave at most 10% of the sample as exceptions, else 3 (§3.4). Returns `b` and the exceptions it leaves.
fn dictionary_bits(ranked: &[(u16, usize)], n: usize) -> (u32, usize) {
    for b in 0..=RD_MAX_CODE_BITS {
        let covered: usize = ranked.iter().take(1 << b).map(|r| r.1).sum();
        let exceptions = n - covered;
        if b == RD_MAX_CODE_BITS || exceptions * 100 <= n * RD_EXCEPTION_PERCENT {
            return (b, exceptions);
        }
    }
    unreachable!("b = 3 always returns")
}

/// The cut for `sample`: the right width, from `BITS − 16` to `BITS − 1`, with the smallest estimated size
/// `count × (p + b) + exceptions × 32`; ties go to the larger `p`.
pub fn rd_cut<F: Float>(sample: &[F]) -> u32 {
    let mut best = (F::BITS - 1, u64::MAX);
    for p in (F::BITS - RD_MAX_LEFT_BITS..F::BITS).rev() {
        let ranked = left_frequencies(sample, p);
        let (b, exceptions) = dictionary_bits(&ranked, sample.len());
        let cost = sample.len() as u64 * u64::from(p + b) + exceptions as u64 * 32;
        if cost < best.1 {
            best = (p, cost);
        }
    }
    best.0
}

/// Codes a row-group with ALP_RD, sampling it as ALP's first level does.
pub fn encode_rd<F: Float>(rowgroup: &[F]) -> AlpRd {
    let vectors: Vec<&[F]> = rowgroup.chunks(VECTOR).collect();
    let sample: Vec<F> = equidistant(&vectors, SAMPLED_VECTORS)
        .into_iter()
        .flat_map(|v| equidistant(v, SAMPLED_VALUES))
        .collect();
    let right_bits = rd_cut(&sample);
    let ranked = left_frequencies(&sample, right_bits);
    let (b, _) = dictionary_bits(&ranked, sample.len());
    let mut dictionary: Vec<u16> = ranked.iter().take(1 << b).map(|r| r.0).collect();
    // The format's dictionary has 1, 2, 4 or 8 entries: pad with zero entries, which no code refers to.
    dictionary.resize(dictionary.len().max(1).next_power_of_two(), 0);
    let right_mask = crate::mask(right_bits);
    let mut out = AlpRd {
        right_bits,
        dictionary,
        codes: Vec::with_capacity(rowgroup.len()),
        right: Vec::with_capacity(rowgroup.len()),
        exception_positions: Vec::new(),
        exceptions: Vec::new(),
    };
    for (i, &n) in rowgroup.iter().enumerate() {
        let bits = n.to_bits64();
        let left = (bits >> right_bits) as u16;
        out.right.push(bits & right_mask);
        match out.dictionary.iter().position(|&d| d == left) {
            Some(code) => out.codes.push(code as u8),
            None => {
                out.codes.push(0);
                out.exception_positions.push(i as u32);
                out.exceptions.push(left);
            }
        }
    }
    out
}

/// The values of `r`. A code outside the dictionary, or an exception position past the end, is refused with the
/// value's index.
pub fn decode_rd<F: Float>(r: &AlpRd) -> Result<Vec<F>, usize> {
    let mut lefts = Vec::with_capacity(r.codes.len());
    for (i, &c) in r.codes.iter().enumerate() {
        lefts.push(*r.dictionary.get(c as usize).ok_or(i)?);
    }
    for (&p, &left) in r.exception_positions.iter().zip(&r.exceptions) {
        *lefts.get_mut(p as usize).ok_or(p as usize)? = left;
    }
    Ok(lefts
        .iter()
        .zip(&r.right)
        .map(|(&l, &right)| F::from_bits64((u64::from(l) << r.right_bits) | right))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same_bits<F: Float>(a: &[F], b: &[F]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits64() == y.to_bits64())
    }

    #[test]
    fn the_papers_example_8_0605() {
        // §2.6: with e = 14 and f = 10, 8.0605 encodes as 80605 and decodes to the same double.
        let d = 8.0605f64.alp_encode(14, 10).unwrap();
        assert_eq!(d, 80605);
        assert_eq!(f64::alp_decode(d, 14, 10).to_bits(), 8.0605f64.to_bits());
        // §2.5: e = 4 alone does not round-trip 8.0605 (the inverse factor 10^-4 is inexact).
        let d4 = 8.0605f64.alp_encode(4, 0).unwrap();
        assert_ne!(f64::alp_decode(d4, 4, 0).to_bits(), 8.0605f64.to_bits());
    }

    #[test]
    fn decimal_doubles_compress_to_small_integers() {
        // Prices from 10.00 to 29.99: k / 100 is the double nearest the decimal, as parsing "12.34" gives.
        let mut rng = crossdb_prims::rng::SplitMix64::new(2024);
        let values: Vec<f64> = (0..5000)
            .map(|_| (1000 + rng.next_u64() % 2000) as f64 / 100.0)
            .collect();
        let a = encode(&values);
        assert_eq!(a.vectors.len(), 5);
        for v in &a.vectors {
            assert!(
                v.exceptions.is_empty(),
                "{:?}: {}",
                (v.e, v.f),
                v.exceptions.len()
            );
            let (min, max) = (v.ints.iter().min().unwrap(), v.ints.iter().max().unwrap());
            assert!(bit_width((max - min) as u64) <= 11);
        }
        assert!(same_bits(&decode::<f64>(&a).unwrap(), &values));
    }

    #[test]
    fn special_values_are_exceptions_and_stay_exact() {
        let mut values: Vec<f64> = (0..1024).map(|i| i as f64 * 0.5).collect();
        values[3] = -0.0;
        values[10] = f64::NAN;
        values[11] = f64::from_bits(0x7FF8_0000_0000_1234); // a NaN payload
        values[20] = f64::INFINITY;
        values[21] = f64::NEG_INFINITY;
        values[30] = 1e300;
        values[40] = f64::MIN_POSITIVE / 3.0; // subnormal
        let a = encode(&values);
        let back = decode::<f64>(&a).unwrap();
        assert!(same_bits(&back, &values));
        let positions = &a.vectors[0].exception_positions;
        for p in [3u16, 10, 11, 20, 21, 30, 40] {
            assert!(positions.contains(&p), "{p}");
        }
    }

    #[test]
    fn floats_round_trip() {
        let values: Vec<f32> = (0..3000).map(|i| (i % 500) as f32 * 0.25 - 40.0).collect();
        let a = encode(&values);
        assert!(same_bits(&decode::<f32>(&a).unwrap(), &values));
        let mut odd = values.clone();
        odd[7] = f32::NAN;
        odd[8] = -0.0;
        assert!(same_bits(&decode::<f32>(&encode(&odd)).unwrap(), &odd));
    }

    #[test]
    fn real_doubles_round_trip_with_alp_rd() {
        let mut rng = crossdb_prims::rng::SplitMix64::new(806);
        let values: Vec<f64> = (0..4000)
            .map(|_| 40.0 + (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64)
            .collect();
        let r = encode_rd(&values);
        assert!(r.right_bits >= 48 && r.right_bits < 64);
        assert!(r.dictionary.len().is_power_of_two() && r.dictionary.len() <= 8);
        assert!(same_bits(&decode_rd::<f64>(&r).unwrap(), &values));
        let f: Vec<f32> = values.iter().map(|&v| v as f32).collect();
        let r32 = encode_rd(&f);
        assert!(r32.right_bits >= 16 && r32.right_bits < 32);
        assert!(same_bits(&decode_rd::<f32>(&r32).unwrap(), &f));
    }

    #[test]
    fn alp_rd_exceptions_round_trip() {
        let mut values: Vec<f64> = (0..2048).map(|i| 1.0 + i as f64 * 1e-9).collect();
        for i in (0..2048).step_by(97) {
            values[i] = -(i as f64) * 1e10 - 0.123; // other signs and exponents: left parts outside the dictionary
        }
        let r = encode_rd(&values);
        assert!(!r.exceptions.is_empty());
        assert!(same_bits(&decode_rd::<f64>(&r).unwrap(), &values));
    }

    #[test]
    fn bad_positions_and_codes_are_refused() {
        let mut v = encode_vector(&[1.5f64, 2.5], (1, 0));
        v.exception_positions.push(9);
        v.exceptions.push(0);
        assert_eq!(decode_vector::<f64>(&v), Err(0));
        let mut r = encode_rd(&[1.0f64, 2.0]);
        r.codes[1] = 200;
        assert_eq!(decode_rd::<f64>(&r), Err(1));
    }

    #[test]
    fn sampling_finds_the_one_best_combination() {
        let values: Vec<f64> = (0..65_536).map(|i| (i % 1000) as f64 / 10.0).collect();
        let c = first_level(&values);
        assert_eq!(c.len(), 1, "{c:?}");
        let v = encode_vector(&values[..VECTOR], c[0]);
        assert!(v.exceptions.is_empty());
        assert_eq!(equidistant(&[1, 2, 3, 4, 5], 2), vec![1, 4]);
    }
}
