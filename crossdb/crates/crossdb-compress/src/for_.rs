//! Frame-of-reference (FOR) coding: each value is stored as its offset from a base, the column's minimum, in the
//! fewest bits that hold the largest offset (BtrBlocks, SIGMOD 2023, §2.2 "FOR & Bit-packing"; FastLanes, PVLDB
//! 16(9), 2023, §1). The offsets are bit-packed afterwards.
//!
//! Values are in the ordered form of [`crate::Int`], so the offset of any value from the minimum fits in the type's
//! width.

use crossdb_prims::bitpack::fastlanes::{self, Word};

use crate::VECTOR;
use crate::bit_width;
use crate::block::{Codec, Data, DecodeError, NodeIn, Out, Problem, key, node, unkey};

/// Packs `offsets` (at most 1024, each below `2^width`) as one `fastlanes-pack/1` vector of `T` words, padded with
/// zero offsets, and appends its little-endian bytes.
fn pack_vector<T: Word>(offsets: &[u64], width: u32, out: &mut Out) {
    let values: Vec<T> = offsets.iter().map(|&o| T::from_u64(o)).collect();
    let mut packed = vec![T::default(); fastlanes::packed_len::<T>(width)];
    fastlanes::pack_partial(&values, width, &mut packed).expect("offsets fit the width");
    for w in packed {
        out.word(w.to_u64(), T::BITS as usize / 8);
    }
}

/// Unpacks one vector of `count` real offsets from `bytes`, checking the padding offsets are zero.
fn unpack_vector<T: Word>(
    bytes: &[u8],
    width: u32,
    count: usize,
) -> Result<Vec<u64>, crossdb_prims::bitpack::PackError> {
    let w = T::BITS as usize / 8;
    let packed: Vec<T> = bytes
        .chunks_exact(w)
        .map(|c| {
            let mut b = [0u8; 8];
            b[..w].copy_from_slice(c);
            T::from_u64(u64::from_le_bytes(b))
        })
        .collect();
    let mut out = [T::default(); VECTOR];
    fastlanes::unpack_partial(&packed, width, count, &mut out)?;
    Ok(out[..count].iter().map(|v| v.to_u64()).collect())
}

/// The `for/1` node of `data` (integers).
pub(crate) fn encode_node(data: &Data, depth: u8) -> Option<Vec<u8>> {
    let Data::Fixed { ty, bits } = data else {
        return None;
    };
    let keys: Vec<u64> = bits.iter().map(|&b| key(*ty, b)).collect();
    let f = encode(&keys);
    let mut p = Out::default();
    p.u64(unkey(*ty, f.base)).u8(f.width as u8).zeros(7);
    for chunk in f.offsets.chunks(VECTOR) {
        match ty.bits() {
            8 => pack_vector::<u8>(chunk, f.width, &mut p),
            16 => pack_vector::<u16>(chunk, f.width, &mut p),
            32 => pack_vector::<u32>(chunk, f.width, &mut p),
            _ => pack_vector::<u64>(chunk, f.width, &mut p),
        }
    }
    Some(node(Codec::For, *ty, depth, data.len(), p, &[]))
}

/// Reads a `for/1` node.
pub(crate) fn decode_node(n: &mut NodeIn) -> Result<Data, DecodeError> {
    let t = n.ty.bits();
    let at = n.pos();
    let base = n.u64("for base")?;
    if base & !crate::mask(t) != 0 {
        return Err(n.err_at(
            at,
            "for base",
            Problem::NonZeroReserved {
                value: base & !crate::mask(t),
            },
        ));
    }
    let at = n.pos();
    let width = u32::from(n.u8("for bit width")?);
    if width > t {
        return Err(n.err_at(
            at,
            "for bit width",
            Problem::OutOfRange {
                value: u64::from(width),
                min: 0,
                max: u64::from(t),
            },
        ));
    }
    n.reserved(7, "for reserved")?;
    let mut bits = Vec::with_capacity(n.count);
    let mut left = n.count;
    while left > 0 {
        let real = left.min(VECTOR);
        let at = n.pos();
        let bytes = n.take(width as usize * 128, "for packed vector")?;
        let offsets = match t {
            8 => unpack_vector::<u8>(bytes, width, real),
            16 => unpack_vector::<u16>(bytes, width, real),
            32 => unpack_vector::<u32>(bytes, width, real),
            _ => unpack_vector::<u64>(bytes, width, real),
        }
        .map_err(|e| {
            n.err_at(
                at,
                "for packed vector",
                match e {
                    crossdb_prims::bitpack::PackError::NonZeroPadding { index } => {
                        Problem::NonZeroReserved {
                            value: index as u64,
                        }
                    }
                    _ => Problem::Mismatch {
                        expected: 0,
                        found: 1,
                    },
                },
            )
        })?;
        bits.extend(
            offsets
                .into_iter()
                .map(|o| base.wrapping_add(o) & crate::mask(t)),
        );
        left -= real;
    }
    Ok(Data::Fixed { ty: n.ty, bits })
}

/// A frame-of-reference coded column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct For {
    /// The minimum value (ordered form).
    pub base: u64,
    /// The bit width of the largest offset.
    pub width: u32,
    /// `value - base` for each value.
    pub offsets: Vec<u64>,
}

/// Codes `values` (ordered forms). An empty column has base 0 and width 0.
pub fn encode(values: &[u64]) -> For {
    let base = values.iter().copied().min().unwrap_or(0);
    let max = values.iter().copied().max().unwrap_or(0);
    For {
        base,
        width: bit_width(max - base),
        offsets: values.iter().map(|&v| v - base).collect(),
    }
}

/// The values of `f`, in `bits`-bit wrapping arithmetic (`bits` is the value type's width).
pub fn decode(f: &For, bits: u32) -> Vec<u64> {
    f.offsets.iter().map(|&o| add(f.base, o, bits)).collect()
}

/// Value `i` of `f`, or `None` past the end.
pub fn get(f: &For, i: usize, bits: u32) -> Option<u64> {
    f.offsets.get(i).map(|&o| add(f.base, o, bits))
}

#[inline(always)]
fn add(base: u64, offset: u64, bits: u32) -> u64 {
    base.wrapping_add(offset) & crate::mask(bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Int, from_ordered, to_ordered};

    #[test]
    fn the_btrblocks_example() {
        // BtrBlocks §2.2: {105, 101, 113} with base 100 become {5, 1, 13}; our base is the minimum, 101.
        let f = encode(&[105, 101, 113]);
        assert_eq!(
            (f.base, f.width, f.offsets.clone()),
            (101, 4, vec![4, 0, 12])
        );
        assert_eq!(decode(&f, 8), vec![105, 101, 113]);
        assert_eq!(get(&f, 2, 8), Some(113));
        assert_eq!(get(&f, 3, 8), None);
    }

    fn round_trip<T: Int>(values: &[T]) {
        let f = encode(&to_ordered(values));
        assert!(f.width <= T::BITS);
        assert_eq!(from_ordered::<T>(&decode(&f, T::BITS)), values);
    }

    #[test]
    fn every_integer_type_round_trips_at_its_extremes() {
        round_trip(&[i8::MIN, 0, i8::MAX]);
        round_trip(&[i16::MIN, i16::MAX]);
        round_trip(&[i32::MIN, -5, i32::MAX]);
        round_trip(&[i64::MIN, i64::MAX, 0]);
        round_trip(&[0u8, 255]);
        round_trip(&[u64::MAX, 0, 1]);
        round_trip::<u32>(&[]);
        let f = encode(&to_ordered(&[i64::MIN, i64::MAX]));
        assert_eq!(f.width, 64);
    }
}
