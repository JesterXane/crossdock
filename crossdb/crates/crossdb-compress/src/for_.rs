//! Frame-of-reference (FOR) coding: each value is stored as its offset from a base, the column's minimum, in the
//! fewest bits that hold the largest offset (BtrBlocks, SIGMOD 2023, §2.2 "FOR & Bit-packing"; FastLanes, PVLDB
//! 16(9), 2023, §1). The offsets are bit-packed afterwards.
//!
//! Values are in the ordered form of [`crate::Int`], so the offset of any value from the minimum fits in the type's
//! width.

use crate::bit_width;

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
