//! `fastlanes-pack/1` and `fastlanes-transpose/1` (wiki: CrossDB-Storage-Format).
//!
//! A vector is 1024 values of a type `T` with `BITS` bits, viewed as `LANES = 1024 / BITS` lanes. Value `i` is row
//! `i / LANES` of lane `i % LANES`; each lane's rows are packed one after another, least significant bit first,
//! into `W` words of the lane; packed word `k` of lane `l` is element `k * LANES + l`.
//!
//! The kernels loop over lanes innermost, so every step reads and writes contiguous memory with the same shift:
//! the shape the FastLanes paper designed for vectorization. Unpacking is compiled once per [`Tier`] with
//! `#[target_feature]` and dispatched at run time; packing runs once per write and uses the best tier too.
//!
//! Golden files: `golden/fastlanes-pack/v1/` and `golden/fastlanes-transpose/v1/` (the authors' kernels' output; see `testdata/fastlanes/README.md`).

use crate::simd::calibrate::{Kernel, tier_for};
use std::ops::{BitAnd, BitOr, Shl, Shr};

use super::PackError;
use crate::simd::{Tier, TierUnavailable};

/// Values per vector.
pub const VECTOR: usize = 1024;

/// The tile order of the Unified Transposed Layout ("04261537"). It is its own inverse.
pub const ORDER: [usize; 8] = [0, 4, 2, 6, 1, 5, 3, 7];

/// An unsigned integer type FastLanes packs: `u8`, `u16`, `u32` or `u64`.
pub trait Word:
    Copy
    + Default
    + Eq
    + std::fmt::Debug
    + Shl<u32, Output = Self>
    + Shr<u32, Output = Self>
    + BitAnd<Output = Self>
    + BitOr<Output = Self>
    + Send
    + Sync
    + 'static
{
    const BITS: u32;
    const LANES: usize = VECTOR / Self::BITS as usize;
    fn from_u64(v: u64) -> Self;
    fn to_u64(self) -> u64;
}

macro_rules! word {
    ($($t:ty),*) => {$(
        impl Word for $t {
            const BITS: u32 = <$t>::BITS;
            #[inline(always)]
            fn from_u64(v: u64) -> Self { v as $t }
            #[inline(always)]
            fn to_u64(self) -> u64 { self as u64 }
        }
    )*};
}
word!(u8, u16, u32, u64);

#[inline(always)]
fn mask<T: Word>(width: u32) -> T {
    if width >= T::BITS {
        T::from_u64(u64::MAX)
    } else {
        T::from_u64((1u64 << width) - 1)
    }
}

/// The number of `T` elements a packed vector of `width` bits takes: `width * LANES`.
pub const fn packed_len<T: Word>(width: u32) -> usize {
    width as usize * T::LANES
}

fn check_width<T: Word>(width: u32) -> Result<(), PackError> {
    if width > T::BITS {
        Err(PackError::WidthTooLarge {
            width,
            max: T::BITS,
        })
    } else {
        Ok(())
    }
}

fn check_len(expected: usize, actual: usize) -> Result<(), PackError> {
    if expected == actual {
        Ok(())
    } else {
        Err(PackError::WrongLength { expected, actual })
    }
}

/// Expands `$body` once per row 0 to 63 with `$row` a literal, so the shifts and word indexes the body computes from
/// it are constants; rows at or past `T::BITS` are skipped by a condition on constants that the compiler removes.
macro_rules! unroll_rows {
    ($T:ty, $row:ident => $body:block) => {
        unroll_rows!(@each $T, $row, $body, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63);
    };
    (@each $T:ty, $row:ident, $body:block, $($n:literal),*) => {
        $({
            const $row: usize = $n;
            if $row < <$T as Word>::BITS as usize $body
        })*
    };
}

/// The pack kernel for width `W`: `out` must be zeroed and `packed_len(W)` long; every value must fit `W`. `W` is a
/// constant and the rows are unrolled by [`unroll_rows!`], so every shift and word index is a constant and the kernel
/// is straight-line code: one kernel per width, the method of the FastLanes paper's generated kernels.
#[inline(always)]
fn pack_kernel<T: Word, const W: u32>(values: &[T; VECTOR], out: &mut [T]) {
    let lanes = T::LANES;
    if W == 0 || W > T::BITS {
        return;
    }
    let out = &mut out[..W as usize * lanes];
    unroll_rows!(T, ROW => {
        let row = ROW;
        let bit = row as u32 * W;
        let word = (bit / T::BITS) as usize;
        let shift = bit % T::BITS;
        let src = &values[row * lanes..(row + 1) * lanes];
        {
            let dst = &mut out[word * lanes..(word + 1) * lanes];
            for (d, &v) in dst.iter_mut().zip(src) {
                *d = *d | (v << shift);
            }
        }
        if shift + W > T::BITS {
            let dst = &mut out[(word + 1) * lanes..(word + 2) * lanes];
            for (d, &v) in dst.iter_mut().zip(src) {
                *d = *d | (v >> (T::BITS - shift));
            }
        }
    });
}

/// The unpack kernel for width `W`: `packed` is `packed_len(W)` long. Specialized per width like [`pack_kernel`].
#[inline(always)]
fn unpack_kernel<T: Word, const W: u32>(packed: &[T], out: &mut [T; VECTOR]) {
    let lanes = T::LANES;
    if W == 0 || W > T::BITS {
        out.fill(T::default());
        return;
    }
    let packed = &packed[..W as usize * lanes];
    let m = mask::<T>(W);
    unroll_rows!(T, ROW => {
        let row = ROW;
        let bit = row as u32 * W;
        let word = (bit / T::BITS) as usize;
        let shift = bit % T::BITS;
        let dst = &mut out[row * lanes..(row + 1) * lanes];
        let lo = &packed[word * lanes..(word + 1) * lanes];
        if shift + W > T::BITS {
            let hi = &packed[(word + 1) * lanes..(word + 2) * lanes];
            for ((d, &a), &b) in dst.iter_mut().zip(lo).zip(hi) {
                *d = ((a >> shift) | (b << (T::BITS - shift))) & m;
            }
        } else {
            for (d, &a) in dst.iter_mut().zip(lo) {
                *d = (a >> shift) & m;
            }
        }
    });
}

/// Runs `$body` with the constant `$W` equal to the run-time width `$w` (0 to 64).
macro_rules! by_width {
    ($w:expr, $W:ident => $body:expr) => {
        match $w {
            0 => {
                const $W: u32 = 0;
                $body
            }
            1 => {
                const $W: u32 = 1;
                $body
            }
            2 => {
                const $W: u32 = 2;
                $body
            }
            3 => {
                const $W: u32 = 3;
                $body
            }
            4 => {
                const $W: u32 = 4;
                $body
            }
            5 => {
                const $W: u32 = 5;
                $body
            }
            6 => {
                const $W: u32 = 6;
                $body
            }
            7 => {
                const $W: u32 = 7;
                $body
            }
            8 => {
                const $W: u32 = 8;
                $body
            }
            9 => {
                const $W: u32 = 9;
                $body
            }
            10 => {
                const $W: u32 = 10;
                $body
            }
            11 => {
                const $W: u32 = 11;
                $body
            }
            12 => {
                const $W: u32 = 12;
                $body
            }
            13 => {
                const $W: u32 = 13;
                $body
            }
            14 => {
                const $W: u32 = 14;
                $body
            }
            15 => {
                const $W: u32 = 15;
                $body
            }
            16 => {
                const $W: u32 = 16;
                $body
            }
            17 => {
                const $W: u32 = 17;
                $body
            }
            18 => {
                const $W: u32 = 18;
                $body
            }
            19 => {
                const $W: u32 = 19;
                $body
            }
            20 => {
                const $W: u32 = 20;
                $body
            }
            21 => {
                const $W: u32 = 21;
                $body
            }
            22 => {
                const $W: u32 = 22;
                $body
            }
            23 => {
                const $W: u32 = 23;
                $body
            }
            24 => {
                const $W: u32 = 24;
                $body
            }
            25 => {
                const $W: u32 = 25;
                $body
            }
            26 => {
                const $W: u32 = 26;
                $body
            }
            27 => {
                const $W: u32 = 27;
                $body
            }
            28 => {
                const $W: u32 = 28;
                $body
            }
            29 => {
                const $W: u32 = 29;
                $body
            }
            30 => {
                const $W: u32 = 30;
                $body
            }
            31 => {
                const $W: u32 = 31;
                $body
            }
            32 => {
                const $W: u32 = 32;
                $body
            }
            33 => {
                const $W: u32 = 33;
                $body
            }
            34 => {
                const $W: u32 = 34;
                $body
            }
            35 => {
                const $W: u32 = 35;
                $body
            }
            36 => {
                const $W: u32 = 36;
                $body
            }
            37 => {
                const $W: u32 = 37;
                $body
            }
            38 => {
                const $W: u32 = 38;
                $body
            }
            39 => {
                const $W: u32 = 39;
                $body
            }
            40 => {
                const $W: u32 = 40;
                $body
            }
            41 => {
                const $W: u32 = 41;
                $body
            }
            42 => {
                const $W: u32 = 42;
                $body
            }
            43 => {
                const $W: u32 = 43;
                $body
            }
            44 => {
                const $W: u32 = 44;
                $body
            }
            45 => {
                const $W: u32 = 45;
                $body
            }
            46 => {
                const $W: u32 = 46;
                $body
            }
            47 => {
                const $W: u32 = 47;
                $body
            }
            48 => {
                const $W: u32 = 48;
                $body
            }
            49 => {
                const $W: u32 = 49;
                $body
            }
            50 => {
                const $W: u32 = 50;
                $body
            }
            51 => {
                const $W: u32 = 51;
                $body
            }
            52 => {
                const $W: u32 = 52;
                $body
            }
            53 => {
                const $W: u32 = 53;
                $body
            }
            54 => {
                const $W: u32 = 54;
                $body
            }
            55 => {
                const $W: u32 = 55;
                $body
            }
            56 => {
                const $W: u32 = 56;
                $body
            }
            57 => {
                const $W: u32 = 57;
                $body
            }
            58 => {
                const $W: u32 = 58;
                $body
            }
            59 => {
                const $W: u32 = 59;
                $body
            }
            60 => {
                const $W: u32 = 60;
                $body
            }
            61 => {
                const $W: u32 = 61;
                $body
            }
            62 => {
                const $W: u32 = 62;
                $body
            }
            63 => {
                const $W: u32 = 63;
                $body
            }
            64 => {
                const $W: u32 = 64;
                $body
            }
            _ => unreachable!("widths above 64 are refused before dispatch"),
        }
    };
}

macro_rules! tiered {
    ($name:ident, $kernel:ident, ($($arg:ident : $ty:ty),*)) => {
        mod $name {
            use super::*;

            pub fn scalar<T: Word, const W: u32>($($arg: $ty),*) {
                $kernel::<T, W>($($arg),*)
            }

            #[cfg(target_arch = "x86_64")]
            #[target_feature(enable = "sse4.2")]
            pub fn sse42<T: Word, const W: u32>($($arg: $ty),*) {
                $kernel::<T, W>($($arg),*)
            }

            #[cfg(target_arch = "x86_64")]
            #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
            pub fn avx2<T: Word, const W: u32>($($arg: $ty),*) {
                $kernel::<T, W>($($arg),*)
            }

            #[cfg(target_arch = "x86_64")]
            #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
            pub fn avx512<T: Word, const W: u32>($($arg: $ty),*) {
                $kernel::<T, W>($($arg),*)
            }

            #[cfg(target_arch = "aarch64")]
            #[target_feature(enable = "neon")]
            pub fn neon<T: Word, const W: u32>($($arg: $ty),*) {
                $kernel::<T, W>($($arg),*)
            }

            /// Runs the width-`W` kernel on `tier`, which the caller has checked is available.
            fn run_w<T: Word, const W: u32>(tier: Tier, $($arg: $ty),*) {
                match tier {
                    #[cfg(target_arch = "x86_64")]
                    // SAFETY: the caller checked `tier.is_available()`, so the CPU has SSE4.2.
                    Tier::Sse42 => unsafe { sse42::<T, W>($($arg),*) },
                    #[cfg(target_arch = "x86_64")]
                    // SAFETY: the caller checked `tier.is_available()`, so the CPU has AVX2, BMI1, BMI2 and POPCNT.
                    Tier::Avx2 => unsafe { avx2::<T, W>($($arg),*) },
                    #[cfg(target_arch = "x86_64")]
                    // SAFETY: the caller checked `tier.is_available()`, so the CPU has AVX-512 F, BW, VL and AVX2.
                    Tier::Avx512 => unsafe { avx512::<T, W>($($arg),*) },
                    #[cfg(target_arch = "aarch64")]
                    // SAFETY: NEON is part of the aarch64 base architecture.
                    Tier::Neon => unsafe { neon::<T, W>($($arg),*) },
                    _ => scalar::<T, W>($($arg),*),
                }
            }

            /// Runs the kernel for `width` (at most `T::BITS`, checked by the caller) on `tier`.
            pub fn run<T: Word>(tier: Tier, width: u32, $($arg: $ty),*) {
                by_width!(width, W => run_w::<T, W>(tier, $($arg),*))
            }
        }
    };
}

tiered!(pack_tier, pack_kernel, (values: &[T; VECTOR], out: &mut [T]));
tiered!(unpack_tier, unpack_kernel, (packed: &[T], out: &mut [T; VECTOR]));

/// Packs a full vector into `out`, which must be `packed_len::<T>(width)` long. Every value must fit `width`.
pub fn pack<T: Word>(values: &[T; VECTOR], width: u32, out: &mut [T]) -> Result<(), PackError> {
    pack_with(tier_for(Kernel::FastLanesPack), values, width, out)
        .expect("the best tier is available")
}

/// [`pack`] on an explicit tier.
pub fn pack_with<T: Word>(
    tier: Tier,
    values: &[T; VECTOR],
    width: u32,
    out: &mut [T],
) -> Result<Result<(), PackError>, TierUnavailable> {
    let tier = tier.require()?;
    Ok((|| {
        check_width::<T>(width)?;
        check_len(packed_len::<T>(width), out.len())?;
        let m = mask::<T>(width);
        if let Some(index) = values.iter().position(|&v| v & m != v) {
            return Err(PackError::ValueTooWide { index });
        }
        out.fill(T::default());
        pack_tier::run(tier, width, values, out);
        Ok(())
    })())
}

/// Packs the last, partial vector of a column: `values` (at most 1024) followed by zeros up to 1024.
pub fn pack_partial<T: Word>(values: &[T], width: u32, out: &mut [T]) -> Result<(), PackError> {
    if values.len() > VECTOR {
        return Err(PackError::TooManyValues {
            count: values.len(),
        });
    }
    let mut full = [T::default(); VECTOR];
    full[..values.len()].copy_from_slice(values);
    pack(&full, width, out)
}

/// Unpacks a full vector.
pub fn unpack<T: Word>(packed: &[T], width: u32, out: &mut [T; VECTOR]) -> Result<(), PackError> {
    unpack_with(tier_for(Kernel::FastLanesUnpack), packed, width, out)
        .expect("the best tier is available")
}

/// [`unpack`] on an explicit tier.
pub fn unpack_with<T: Word>(
    tier: Tier,
    packed: &[T],
    width: u32,
    out: &mut [T; VECTOR],
) -> Result<Result<(), PackError>, TierUnavailable> {
    let tier = tier.require()?;
    Ok((|| {
        check_width::<T>(width)?;
        check_len(packed_len::<T>(width), packed.len())?;
        unpack_tier::run(tier, width, packed, out);
        Ok(())
    })())
}

/// Unpacks a vector holding `count` real values and checks that the padding values after them are zero, as the
/// format requires. `out[count..]` is left as the zeros it decoded.
pub fn unpack_partial<T: Word>(
    packed: &[T],
    width: u32,
    count: usize,
    out: &mut [T; VECTOR],
) -> Result<(), PackError> {
    if count > VECTOR {
        return Err(PackError::TooManyValues { count });
    }
    unpack(packed, width, out)?;
    match out[count..].iter().position(|&v| v != T::default()) {
        Some(i) => Err(PackError::NonZeroPadding { index: count + i }),
        None => Ok(()),
    }
}

/// The original position of transposed position `k`: `(k mod 16) * 64 + ORDER[(k / 16) mod 8] * 8 + k / 128`.
pub const fn transposed_source(k: usize) -> usize {
    (k % 16) * 64 + ORDER[(k / 16) % 8] * 8 + k / 128
}

/// The transposed position of original position `i` (the inverse of [`transposed_source`]).
pub const fn transposed_target(i: usize) -> usize {
    let lane = i / 64;
    let order = ORDER[(i / 8) % 8];
    let row = i % 8;
    row * 128 + order * 16 + lane
}

/// `fastlanes-transpose/1`: `out[k] = input[transposed_source(k)]`.
pub fn transpose<T: Copy>(input: &[T; VECTOR], out: &mut [T; VECTOR]) {
    for (k, o) in out.iter_mut().enumerate() {
        *o = input[transposed_source(k)];
    }
}

/// The inverse of [`transpose`].
pub fn untranspose<T: Copy>(input: &[T; VECTOR], out: &mut [T; VECTOR]) {
    for (k, &v) in input.iter().enumerate() {
        out[transposed_source(k)] = v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::SplitMix64;

    const GOLDEN_PACK: &[u8] = include_bytes!("../../golden/fastlanes-pack/v1/fastlanes-pack.bin");
    const GOLDEN_TRANSPOSE: &str =
        include_str!("../../golden/fastlanes-transpose/v1/fastlanes-transpose.txt");

    /// The driver's inputs: value i of vector (T, W) is output i of SplitMix64 seeded with T * 1000 + W, masked.
    fn input<T: Word>(width: u32) -> [T; VECTOR] {
        let mut rng = SplitMix64::new(u64::from(T::BITS) * 1000 + u64::from(width));
        let m = if width == 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        std::array::from_fn(|_| T::from_u64(rng.next_u64() & m))
    }

    fn words_le<T: Word>(bytes: &[u8]) -> Vec<T> {
        let size = (T::BITS / 8) as usize;
        bytes
            .chunks_exact(size)
            .map(|c| T::from_u64(c.iter().rev().fold(0u64, |a, &b| (a << 8) | u64::from(b))))
            .collect()
    }

    /// Checks every (T, W) vector of the golden file on `tier`; returns the bytes consumed.
    fn check_golden<T: Word>(tier: Tier, golden: &[u8]) -> usize {
        let mut at = 0;
        let widths: Vec<u32> = if cfg!(miri) {
            vec![0, 3, T::BITS]
        } else {
            (0..=T::BITS).collect()
        };
        for width in 0..=T::BITS {
            let bytes = packed_len::<T>(width) * (T::BITS / 8) as usize;
            let expected = words_le::<T>(&golden[at..at + bytes]);
            at += bytes;
            if !widths.contains(&width) {
                continue;
            }
            let values = input::<T>(width);
            let mut packed = vec![T::default(); packed_len::<T>(width)];
            pack_with(tier, &values, width, &mut packed)
                .unwrap()
                .unwrap();
            assert_eq!(packed, expected, "pack T={} W={width} on {tier}", T::BITS);
            let mut back = [T::default(); VECTOR];
            unpack_with(tier, &expected, width, &mut back)
                .unwrap()
                .unwrap();
            assert_eq!(back, values, "unpack T={} W={width} on {tier}", T::BITS);
        }
        at
    }

    #[test]
    fn every_tier_reproduces_the_authors_kernels_byte_for_byte() {
        for tier in Tier::available() {
            let mut at = 0;
            at += check_golden::<u8>(tier, &GOLDEN_PACK[at..]);
            at += check_golden::<u16>(tier, &GOLDEN_PACK[at..]);
            at += check_golden::<u32>(tier, &GOLDEN_PACK[at..]);
            at += check_golden::<u64>(tier, &GOLDEN_PACK[at..]);
            assert_eq!(at, GOLDEN_PACK.len());
        }
    }

    #[test]
    fn the_transposition_is_the_authors_for_every_type() {
        let lines: Vec<&str> = GOLDEN_TRANSPOSE.lines().collect();
        assert_eq!(lines.len(), 4);
        for (line, bits) in lines.iter().zip([8, 16, 32, 64]) {
            let parts: Vec<&str> = line.split(' ').collect();
            assert_eq!(parts[0], "transpose");
            assert_eq!(parts[1], bits.to_string());
            let perm: Vec<usize> = parts[2..].iter().map(|p| p.parse().unwrap()).collect();
            assert_eq!(perm.len(), VECTOR);
            for (k, &p) in perm.iter().enumerate() {
                assert_eq!(transposed_source(k), p, "T={bits} k={k}");
                assert_eq!(transposed_target(p), k);
            }
        }
        let input: [u32; VECTOR] = std::array::from_fn(|i| i as u32 * 7);
        let mut t = [0; VECTOR];
        let mut back = [0; VECTOR];
        transpose(&input, &mut t);
        untranspose(&t, &mut back);
        assert_eq!(back, input);
        assert_eq!(&t[..4], &[0, 64 * 7, 128 * 7, 192 * 7]);
    }

    #[test]
    fn the_papers_listing_2_example() {
        // T = 8, W = 3: lane 0 holds values 0, 128, ..., 896. Give them 0..7 and check the three packed words.
        let mut values = [0u8; VECTOR];
        for r in 0..8 {
            values[r * 128] = r as u8;
        }
        let mut packed = vec![0u8; packed_len::<u8>(3)];
        pack(&values, 3, &mut packed).unwrap();
        // The lane's 24-bit stream is 0..7 at 3 bits, LSB first: the same bits as Parquet's example.
        assert_eq!([packed[0], packed[128], packed[256]], [0x88, 0xC6, 0xFA]);
    }

    #[test]
    fn packing_refuses_what_the_format_forbids() {
        let mut values = [0u16; VECTOR];
        values[700] = 8;
        let mut out = vec![0u16; packed_len::<u16>(3)];
        assert_eq!(
            pack(&values, 3, &mut out),
            Err(PackError::ValueTooWide { index: 700 })
        );
        assert_eq!(
            pack(&values, 17, &mut out),
            Err(PackError::WidthTooLarge { width: 17, max: 16 })
        );
        assert_eq!(
            pack(&values, 4, &mut out),
            Err(PackError::WrongLength {
                expected: 256,
                actual: 192
            })
        );
        let mut back = [0u16; VECTOR];
        assert!(unpack(&out, 4, &mut back).is_err());
        assert!(pack_partial(&[0u16; 1025], 4, &mut out).is_err());
    }

    #[test]
    fn partial_vectors_are_padded_with_zeros_and_checked() {
        let values: Vec<u32> = (0..300).collect();
        let mut packed = vec![0u32; packed_len::<u32>(9)];
        pack_partial(&values, 9, &mut packed).unwrap();
        let mut out = [0u32; VECTOR];
        unpack_partial(&packed, 9, 300, &mut out).unwrap();
        assert_eq!(&out[..300], &values[..]);
        // Value 299 is not zero, so a reader told there are only 299 values rejects the vector.
        assert_eq!(
            unpack_partial(&packed, 9, 299, &mut out),
            Err(PackError::NonZeroPadding { index: 299 })
        );
    }

    #[test]
    fn an_unavailable_tier_is_refused() {
        let unavailable = crate::simd::ALL_TIERS
            .into_iter()
            .find(|t| !t.is_available());
        if let Some(t) = unavailable {
            let mut out = [0u8; VECTOR];
            assert_eq!(unpack_with(t, &[], 0, &mut out), Err(TierUnavailable(t)));
        }
    }
}
