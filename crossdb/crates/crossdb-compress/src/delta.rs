//! Delta coding in FastLanes' Unified Transposed Layout (Afroozeh and Boncz, "The FastLanes Compression Layout",
//! PVLDB 16(9), 2023, §2.3 and §2.4, Figures 4 and 6).
//!
//! A column is cut into vectors of 1024 values. Each vector is first put in the `fastlanes-transpose/1` order
//! (`crossdb_prims::bitpack::fastlanes::transpose`). For a value type of `T` bits, the transposed vector is then
//! read as `L = 1024 / T` lanes of `T` rows: row `r` of lane `l` is transposed position
//! `ORDER[r / 8] * 16 + (r % 8) * 128 + l`, the order of the FastLanes kernels. Each lane holds `T` consecutive
//! values of the original vector (the test [`tests::each_lane_holds_consecutive_values`] checks this for every
//! `T`), so its deltas are differences between neighbours, and the `L` lanes decode independently, one SIMD lane
//! each.
//!
//! Each lane's first value is its **base**; every value is stored as its difference from the value before it in
//! its lane, in `T`-bit wrapping arithmetic, so a lane's first delta is 0. A vector therefore has `L` bases and 1024
//! deltas. The last vector of a column is padded to 1024 values with copies of its last value, which give zero
//! deltas.

use crossdb_prims::bitpack::fastlanes::{ORDER, transpose, untranspose};

use crate::block::{Codec, Data, DecodeError, NodeIn, Out, ValueType, fixed_bits, node};
use crate::choose::Ctx;
use crate::{VECTOR, mask};

/// The `delta/1` node of `data` (integers): bases and deltas as children, of the unsigned type of the same width.
pub(crate) fn encode_node(data: &Data, depth: u8, ctx: &mut Ctx) -> Option<Vec<u8>> {
    let Data::Fixed { ty, bits } = data else {
        return None;
    };
    let d = encode(bits, ty.bits());
    let uty = ValueType::unsigned(ty.bits());
    let children = [
        ctx.child(
            &Data::Fixed {
                ty: uty,
                bits: d.bases,
            },
            depth + 1,
        ),
        ctx.child(
            &Data::Fixed {
                ty: uty,
                bits: d.deltas,
            },
            depth + 1,
        ),
    ];
    Some(node(
        Codec::Delta,
        *ty,
        depth,
        data.len(),
        Out::default(),
        &children,
    ))
}

/// Reads a `delta/1` node.
pub(crate) fn decode_node(n: &mut NodeIn) -> Result<Data, DecodeError> {
    let t = n.ty.bits();
    let uty = ValueType::unsigned(t);
    let vectors = n.count.div_ceil(VECTOR);
    let bases = n.child(uty, Some(vectors * lanes(t)), "delta bases")?;
    let deltas = n.child(uty, Some(vectors * VECTOR), "delta deltas")?;
    let bits = decode_checked(
        t,
        n.count,
        fixed_bits(&bases),
        fixed_bits(&deltas),
        |_, _| Ok(()),
    )
    .map_err(|(field, index)| {
        n.err(
            field,
            crate::block::Problem::NonCanonical {
                index: index as u64,
            },
        )
    })?;
    Ok(Data::Fixed { ty: n.ty, bits })
}

/// A delta-coded column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta {
    /// The value type's width: 8, 16, 32 or 64.
    pub bits: u32,
    /// The number of values (the last vector's padding not counted).
    pub count: usize,
    /// `1024 / bits` bases per vector, lane by lane.
    pub bases: Vec<u64>,
    /// 1024 deltas per vector, in transposed positions.
    pub deltas: Vec<u64>,
}

/// The transposed position of row `row` of lane `lane`.
#[inline(always)]
pub const fn position(row: usize, lane: usize) -> usize {
    ORDER[row / 8] * 16 + (row % 8) * 128 + lane
}

/// The number of lanes (and bases per vector) for a `bits`-bit type.
pub const fn lanes(bits: u32) -> usize {
    VECTOR / bits as usize
}

fn check_bits(bits: u32) {
    assert!(
        matches!(bits, 8 | 16 | 32 | 64),
        "delta coding needs an 8, 16, 32 or 64-bit type, not {bits}"
    );
}

/// Codes `values`, each of which fits in `bits` bits.
pub fn encode(values: &[u64], bits: u32) -> Delta {
    check_bits(bits);
    let m = mask(bits);
    let l = lanes(bits);
    let vectors = values.len().div_ceil(VECTOR);
    let mut bases = Vec::with_capacity(vectors * l);
    let mut deltas = Vec::with_capacity(vectors * VECTOR);
    let mut vector = [0u64; VECTOR];
    let mut t = [0u64; VECTOR];
    for chunk in values.chunks(VECTOR) {
        vector[..chunk.len()].copy_from_slice(chunk);
        let last = chunk[chunk.len() - 1];
        vector[chunk.len()..].fill(last);
        transpose(&vector, &mut t);
        let mut d = [0u64; VECTOR];
        for lane in 0..l {
            let mut prev = t[position(0, lane)];
            bases.push(prev);
            for row in 0..bits as usize {
                let i = position(row, lane);
                d[i] = t[i].wrapping_sub(prev) & m;
                prev = t[i];
            }
        }
        deltas.extend_from_slice(&d);
    }
    Delta {
        bits,
        count: values.len(),
        bases,
        deltas,
    }
}

/// Decodes one vector: `bases` (`1024 / bits` of them) and `deltas` (1024, transposed) into `out`.
pub fn decode_vector(bits: u32, bases: &[u64], deltas: &[u64], out: &mut [u64; VECTOR]) {
    check_bits(bits);
    let m = mask(bits);
    let mut t = [0u64; VECTOR];
    for (lane, &base) in bases.iter().enumerate().take(lanes(bits)) {
        let mut prev = base;
        for row in 0..bits as usize {
            let i = position(row, lane);
            prev = prev.wrapping_add(deltas[i]) & m;
            t[i] = prev;
        }
    }
    untranspose(&t, out);
}

/// Decodes `count` values from `bases` and `deltas` (whole vectors), checking that the bytes are the canonical
/// encoding: every lane's row-0 delta is 0, and the last vector's padding repeats its last real value. Each vector
/// (all 1024 values, padding included) is passed to `each`. On a non-canonical encoding, returns the field and the
/// index into `deltas`.
pub(crate) fn decode_checked(
    bits: u32,
    count: usize,
    bases: &[u64],
    deltas: &[u64],
    mut each: impl FnMut(usize, &[u64; VECTOR]) -> Result<(), (&'static str, usize)>,
) -> Result<Vec<u64>, (&'static str, usize)> {
    let l = lanes(bits);
    let mut out = Vec::with_capacity(count);
    let mut vector = [0u64; VECTOR];
    for (v, d) in deltas.chunks(VECTOR).enumerate() {
        if let Some(lane) = (0..l).find(|&lane| d[position(0, lane)] != 0) {
            return Err(("delta deltas", v * VECTOR + position(0, lane)));
        }
        decode_vector(bits, &bases[v * l..(v + 1) * l], d, &mut vector);
        let take = (count - v * VECTOR).min(VECTOR);
        if let Some(i) = (take..VECTOR).find(|&i| vector[i] != vector[take - 1]) {
            let at = crossdb_prims::bitpack::fastlanes::transposed_target(i);
            return Err(("delta padding", v * VECTOR + at));
        }
        each(v, &vector)?;
        out.extend_from_slice(&vector[..take]);
    }
    Ok(out)
}

/// The values of `d`.
pub fn decode(d: &Delta) -> Vec<u64> {
    let l = lanes(d.bits);
    let mut out = Vec::with_capacity(d.count);
    let mut vector = [0u64; VECTOR];
    for (v, deltas) in d.deltas.chunks(VECTOR).enumerate() {
        decode_vector(d.bits, &d.bases[v * l..(v + 1) * l], deltas, &mut vector);
        let take = (d.count - v * VECTOR).min(VECTOR);
        out.extend_from_slice(&vector[..take]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_prims::bitpack::fastlanes::transposed_source;

    #[test]
    fn each_lane_holds_consecutive_values() {
        for bits in [8u32, 16, 32, 64] {
            let mut seen = vec![false; VECTOR];
            for lane in 0..lanes(bits) {
                let start = transposed_source(position(0, lane));
                for row in 0..bits as usize {
                    let k = position(row, lane);
                    assert!(!seen[k], "T={bits}: position {k} is used twice");
                    seen[k] = true;
                    assert_eq!(
                        transposed_source(k),
                        start + row,
                        "T={bits} lane {lane} row {row}"
                    );
                }
            }
            assert!(
                seen.iter().all(|&s| s),
                "T={bits}: every position is a row of a lane"
            );
        }
    }

    #[test]
    fn sorted_data_gives_small_deltas() {
        let values: Vec<u64> = (0..5000u64).map(|i| 1_000_000 + 3 * i).collect();
        let d = encode(&values, 32);
        assert_eq!(d.bases.len(), 5 * 32);
        assert!(d.deltas.iter().all(|&x| x == 0 || x == 3));
        assert_eq!(decode(&d), values);
    }

    #[test]
    fn every_width_round_trips_wrapping_and_partial_vectors() {
        let mut rng = crossdb_prims::rng::SplitMix64::new(79);
        for bits in [8u32, 16, 32, 64] {
            for n in [0usize, 1, 1023, 1024, 1025, 3000] {
                let values: Vec<u64> = (0..n).map(|_| rng.next_u64() & mask(bits)).collect();
                let d = encode(&values, bits);
                assert_eq!(d.deltas.len(), n.div_ceil(VECTOR) * VECTOR);
                assert_eq!(decode(&d), values, "T={bits} n={n}");
            }
        }
    }

    #[test]
    fn padding_gives_zero_deltas() {
        let d = encode(&[5, 9], 64);
        let nonzero = d.deltas.iter().filter(|&&x| x != 0).count();
        assert_eq!(nonzero, 1);
    }
}
