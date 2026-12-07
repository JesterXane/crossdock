//! `seq-pack/1` (wiki: CrossDB-Storage-Format): `n` values of `W` bits one after another, least significant bit
//! first, the bit order of Parquet's RLE/bit-packing hybrid. The run takes `ceil(n * W / 8)` bytes; the unused high
//! bits of the last byte are zero, and the reader checks them.
//!
//! Unpacking reads each value with one unaligned little-endian load at the byte that holds its first bit, so the
//! main loop has no branches; the kernel is compiled per [`Tier`] like the FastLanes unpack.

use super::PackError;
use crate::simd::{Tier, TierUnavailable};

/// The bytes a run of `n` values at `width` bits takes.
pub const fn packed_len(n: usize, width: u32) -> usize {
    (n * width as usize).div_ceil(8)
}

fn check_width(width: u32) -> Result<(), PackError> {
    if width > 64 {
        Err(PackError::WidthTooLarge { width, max: 64 })
    } else {
        Ok(())
    }
}

fn mask(width: u32) -> u64 {
    if width == 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    }
}

/// Appends the run of `values` at `width` bits to `out`.
pub fn pack(values: &[u64], width: u32, out: &mut Vec<u8>) -> Result<(), PackError> {
    check_width(width)?;
    let m = mask(width);
    if let Some(index) = values.iter().position(|&v| v & m != v) {
        return Err(PackError::ValueTooWide { index });
    }
    let start = out.len();
    out.resize(start + packed_len(values.len(), width), 0);
    let bytes = &mut out[start..];
    // A 128-bit accumulator: up to 64 bits of a value plus up to 7 bits not yet written.
    let mut acc: u128 = 0;
    let mut held = 0u32;
    let mut at = 0;
    for &v in values {
        acc |= u128::from(v) << held;
        held += width;
        while held >= 8 {
            bytes[at] = acc as u8;
            at += 1;
            acc >>= 8;
            held -= 8;
        }
    }
    if held > 0 {
        bytes[at] = acc as u8;
    }
    Ok(())
}

/// The value starting at stream bit `bit`, for a run whose byte slice is at least 16 bytes past `bit / 8`.
#[inline(always)]
fn load(bytes: &[u8], bit: usize, m: u64) -> u64 {
    let at = bit / 8;
    let word = u128::from_le_bytes(bytes[at..at + 16].try_into().unwrap());
    ((word >> (bit % 8)) as u64) & m
}

/// Reads value `j` without assuming any bytes past the end of the run.
fn load_tail(bytes: &[u8], bit: usize, m: u64) -> u64 {
    let mut word = [0u8; 16];
    let at = bit / 8;
    let end = bytes.len().min(at + 16);
    word[..end - at].copy_from_slice(&bytes[at..end]);
    ((u128::from_le_bytes(word) >> (bit % 8)) as u64) & m
}

#[inline(always)]
fn unpack_kernel(bytes: &[u8], width: u32, out: &mut [u64]) {
    if width == 0 {
        out.fill(0);
        return;
    }
    let m = mask(width);
    let w = width as usize;
    // Values whose 16-byte load stays inside the run take the branch-free path.
    let fast = if bytes.len() >= 16 {
        ((bytes.len() - 16) * 8 / w + 1).min(out.len())
    } else {
        0
    };
    for (j, o) in out[..fast].iter_mut().enumerate() {
        *o = load(bytes, j * w, m);
    }
    for (j, o) in out.iter_mut().enumerate().skip(fast) {
        *o = load_tail(bytes, j * w, m);
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    #[target_feature(enable = "sse4.2")]
    pub fn sse42(bytes: &[u8], width: u32, out: &mut [u64]) {
        super::unpack_kernel(bytes, width, out)
    }

    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    pub fn avx2(bytes: &[u8], width: u32, out: &mut [u64]) {
        super::unpack_kernel(bytes, width, out)
    }

    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
    pub fn avx512(bytes: &[u8], width: u32, out: &mut [u64]) {
        super::unpack_kernel(bytes, width, out)
    }
}

#[cfg(target_arch = "aarch64")]
mod arm {
    #[target_feature(enable = "neon")]
    pub fn neon(bytes: &[u8], width: u32, out: &mut [u64]) {
        super::unpack_kernel(bytes, width, out)
    }
}

/// Unpacks `out.len()` values at `width` bits from `bytes`, which must be exactly the run.
pub fn unpack(bytes: &[u8], width: u32, out: &mut [u64]) -> Result<(), PackError> {
    unpack_with(Tier::best(), bytes, width, out).expect("the best tier is available")
}

/// [`unpack`] on an explicit tier.
pub fn unpack_with(
    tier: Tier,
    bytes: &[u8],
    width: u32,
    out: &mut [u64],
) -> Result<Result<(), PackError>, TierUnavailable> {
    let tier = tier.require()?;
    Ok((|| {
        check_width(width)?;
        let expected = packed_len(out.len(), width);
        if bytes.len() != expected {
            return Err(PackError::WrongLength {
                expected,
                actual: bytes.len(),
            });
        }
        let used = out.len() * width as usize;
        if !used.is_multiple_of(8) && bytes[used / 8] >> (used % 8) != 0 {
            return Err(PackError::NonZeroPadding { index: used / 8 });
        }
        match tier {
            #[cfg(target_arch = "x86_64")]
            // SAFETY: `tier.require()` confirmed this CPU has SSE4.2.
            Tier::Sse42 => unsafe { x86::sse42(bytes, width, out) },
            #[cfg(target_arch = "x86_64")]
            // SAFETY: `tier.require()` confirmed this CPU has AVX2, BMI1, BMI2 and POPCNT.
            Tier::Avx2 => unsafe { x86::avx2(bytes, width, out) },
            #[cfg(target_arch = "x86_64")]
            // SAFETY: `tier.require()` confirmed this CPU has AVX-512 F, BW, VL and AVX2.
            Tier::Avx512 => unsafe { x86::avx512(bytes, width, out) },
            #[cfg(target_arch = "aarch64")]
            // SAFETY: NEON is part of the aarch64 base architecture.
            Tier::Neon => unsafe { arm::neon(bytes, width, out) },
            _ => unpack_kernel(bytes, width, out),
        }
        Ok(())
    })())
}

/// The golden run for width `w`: 1000 values, value `j` is output `j` of SplitMix64 seeded with `w`, masked.
pub fn golden_values(width: u32) -> Vec<u64> {
    let mut rng = crate::rng::SplitMix64::new(u64::from(width));
    (0..1000).map(|_| rng.next_u64() & mask(width)).collect()
}

/// The whole golden file `golden/seq-pack/seq-pack.bin`: the runs for widths 0 to 64, one after another.
pub fn golden_file() -> Vec<u8> {
    let mut out = Vec::new();
    for width in 0..=64 {
        pack(&golden_values(width), width, &mut out).expect("golden values fit");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parquets_worked_example() {
        let mut out = Vec::new();
        pack(&[0, 1, 2, 3, 4, 5, 6, 7], 3, &mut out).unwrap();
        assert_eq!(out, [0x88, 0xC6, 0xFA]);
        let mut back = [0u64; 8];
        unpack(&out, 3, &mut back).unwrap();
        assert_eq!(back, [0, 1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn every_tier_round_trips_every_width_and_length() {
        let lengths: &[usize] = if cfg!(miri) {
            &[0, 1, 9, 40]
        } else {
            &[0, 1, 2, 7, 8, 9, 15, 16, 17, 63, 64, 65, 200, 1000]
        };
        for tier in Tier::available() {
            for width in 0..=64 {
                let all = golden_values(width);
                for &n in lengths {
                    let mut bytes = Vec::new();
                    pack(&all[..n], width, &mut bytes).unwrap();
                    assert_eq!(bytes.len(), packed_len(n, width));
                    let mut back = vec![0u64; n];
                    unpack_with(tier, &bytes, width, &mut back)
                        .unwrap()
                        .unwrap();
                    assert_eq!(back, &all[..n], "tier {tier} width {width} n {n}");
                }
            }
        }
    }

    #[test]
    fn the_reader_refuses_what_the_format_forbids() {
        let mut bytes = Vec::new();
        pack(&[5, 1, 7], 3, &mut bytes).unwrap();
        assert_eq!(bytes.len(), 2);
        let mut out = [0u64; 3];
        let mut dirty = bytes.clone();
        dirty[1] |= 0x80; // bit 15: past the 9 used bits
        assert_eq!(
            unpack(&dirty, 3, &mut out),
            Err(PackError::NonZeroPadding { index: 1 })
        );
        assert_eq!(
            unpack(&bytes[..1], 3, &mut out),
            Err(PackError::WrongLength {
                expected: 2,
                actual: 1
            })
        );
        assert_eq!(
            pack(&[8], 3, &mut Vec::new()),
            Err(PackError::ValueTooWide { index: 0 })
        );
        assert_eq!(
            pack(&[0], 65, &mut Vec::new()),
            Err(PackError::WidthTooLarge { width: 65, max: 64 })
        );
    }
}
