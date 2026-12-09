//! CrossDB platform: std-only columnar compression (DB 79, JAM-806). Layer: platform.
//!
//! **Status: codec cores only.** Each module holds one codec's in-memory transform (the values it produces and
//! consumes), following its paper, with round-trip tests. The byte formats (`compressed-block/1` and one format per
//! codec, rule 14) are specified on the wiki page CrossDB-Storage-Format before their code is written, so the
//! encoders and decoders of bytes, the decompression-bomb guard, golden files and the cascade chooser follow once
//! those sections are approved.
//!
//! - [`constant`]: one value repeated (BtrBlocks' "One Value").
//! - [`for_`]: frame of reference, the minimum as base and offsets from it.
//! - [`delta`]: delta coding in FastLanes' Unified Transposed Layout (Afroozeh and Boncz, PVLDB 16(9), 2023, §2.3
//!   and §2.4).
//! - [`dict`]: dictionary coding, a sorted dictionary of the distinct values and one code per value.
//! - [`rle`]: classic run-length coding (run values and run lengths) and FastLanes-RLE (paper, §2.4).
//! - [`frequency`]: BtrBlocks' frequency coding: the top value, a bitmap of its positions and the other values
//!   (Kuschewski et al., SIGMOD 2023, §2.2).
//! - [`fsst`]: Fast Static Symbol Table string compression (Boncz, Neumann and Leis, PVLDB 13(11), 2020).
//! - [`alp`]: ALP and ALP_RD floating-point compression (Afroozeh, Kuffó and Boncz, SIGMOD 2024).
//!
//! Integer values of every width are handled as `u64` in a common **ordered form** ([`Int::to_ordered`]), so one
//! implementation of each codec serves all eight integer types.
#![forbid(unsafe_code)]

pub mod alp;
pub mod constant;
pub mod delta;
pub mod dict;
pub mod for_;
pub mod frequency;
pub mod fsst;
pub mod rle;

/// The number of values in a FastLanes vector.
pub const VECTOR: usize = crossdb_prims::bitpack::fastlanes::VECTOR;

/// An integer value type: `u8` to `u64` and `i8` to `i64`.
///
/// [`Int::to_ordered`] maps a value to a `u64` that keeps its order and fits in [`Int::BITS`] bits: unsigned values
/// are unchanged, and signed values have their sign bit flipped (so `i8::MIN` becomes 0 and `i8::MAX` becomes 255).
/// The difference of two ordered values therefore always fits in `BITS` bits.
pub trait Int: Copy + Ord + Default + std::fmt::Debug + 'static {
    /// The width of the type in bits: 8, 16, 32 or 64.
    const BITS: u32;
    /// Whether the type is signed.
    const SIGNED: bool;
    /// The order-preserving `BITS`-bit form of the value.
    fn to_ordered(self) -> u64;
    /// The inverse of [`Int::to_ordered`]. Bits above `BITS` are ignored.
    fn from_ordered(u: u64) -> Self;
}

macro_rules! unsigned {
    ($($t:ty),*) => {$(
        impl Int for $t {
            const BITS: u32 = <$t>::BITS;
            const SIGNED: bool = false;
            #[inline(always)]
            fn to_ordered(self) -> u64 { self as u64 }
            #[inline(always)]
            fn from_ordered(u: u64) -> Self { u as $t }
        }
    )*};
}
unsigned!(u8, u16, u32, u64);

macro_rules! signed {
    ($($t:ty => $u:ty),*) => {$(
        impl Int for $t {
            const BITS: u32 = <$t>::BITS;
            const SIGNED: bool = true;
            #[inline(always)]
            fn to_ordered(self) -> u64 { ((self as $u) ^ (1 << (<$t>::BITS - 1))) as u64 }
            #[inline(always)]
            fn from_ordered(u: u64) -> Self { ((u as $u) ^ (1 << (<$t>::BITS - 1))) as $t }
        }
    )*};
}
signed!(i8 => u8, i16 => u16, i32 => u32, i64 => u64);

/// The mask of the low `bits` bits (all 64 for `bits >= 64`).
#[inline(always)]
pub const fn mask(bits: u32) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    }
}

/// The number of bits `v` needs: 0 for 0, otherwise the position of its highest set bit plus one.
#[inline(always)]
pub const fn bit_width(v: u64) -> u32 {
    64 - v.leading_zeros()
}

/// The ordered forms of `values`.
pub fn to_ordered<T: Int>(values: &[T]) -> Vec<u64> {
    values.iter().map(|v| v.to_ordered()).collect()
}

/// The values of the ordered forms `ordered`.
pub fn from_ordered<T: Int>(ordered: &[u64]) -> Vec<T> {
    ordered.iter().map(|&u| T::from_ordered(u)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keeps_order<T: Int>(samples: &[T]) {
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let ordered = to_ordered(&sorted);
        assert!(ordered.windows(2).all(|w| w[0] <= w[1]), "{sorted:?}");
        assert!(ordered.iter().all(|&u| u <= mask(T::BITS)));
        assert_eq!(from_ordered::<T>(&ordered), sorted);
    }

    #[test]
    fn the_ordered_form_keeps_order_and_round_trips() {
        keeps_order(&[0u8, 1, 127, 128, 255]);
        keeps_order(&[i8::MIN, -1, 0, 1, i8::MAX]);
        keeps_order(&[i16::MIN, -300, 0, 300, i16::MAX]);
        keeps_order(&[i32::MIN, -1, 0, i32::MAX]);
        keeps_order(&[i64::MIN, -1, 0, 1, i64::MAX]);
        keeps_order(&[0u64, 1, u64::MAX]);
        assert_eq!(i8::MIN.to_ordered(), 0);
        assert_eq!(i8::MAX.to_ordered(), 255);
        assert_eq!((-1i64).to_ordered(), 0x7FFF_FFFF_FFFF_FFFF);
    }

    #[test]
    fn widths_and_masks() {
        assert_eq!(bit_width(0), 0);
        assert_eq!(bit_width(1), 1);
        assert_eq!(bit_width(255), 8);
        assert_eq!(bit_width(u64::MAX), 64);
        assert_eq!(mask(0), 0);
        assert_eq!(mask(3), 7);
        assert_eq!(mask(64), u64::MAX);
    }
}
