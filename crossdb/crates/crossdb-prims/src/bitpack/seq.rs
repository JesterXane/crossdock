//! `seq-pack/1` (wiki: CrossDB-Storage-Format): `n` values of `W` bits one after another, least significant bit
//! first, the bit order of Parquet's RLE/bit-packing hybrid. The run takes `ceil(n * W / 8)` bytes; the unused high
//! bits of the last byte are zero, and the reader checks them.
//!
//! Unpacking is specialized per width: eight values of `W` bits take exactly `W` bytes, so each group of eight
//! decodes with constant offsets and shifts, one unaligned little-endian load per value and no branches. The kernel
//! is compiled per [`Tier`] like the FastLanes unpack.

use super::PackError;
use crate::simd::calibrate::{Kernel, tier_for};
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

/// Reads value `j` without assuming any bytes past the end of the run.
fn load_tail(bytes: &[u8], bit: usize, m: u64) -> u64 {
    let mut word = [0u8; 16];
    let at = bit / 8;
    let end = bytes.len().min(at + 16);
    word[..end - at].copy_from_slice(&bytes[at..end]);
    ((u128::from_le_bytes(word) >> (bit % 8)) as u64) & m
}

/// The unpack kernel for width `W`. Eight values of `W` bits take exactly `W` bytes, so group `g` starts at byte
/// `g * W` and value `k` of a group starts at the constant bit `k * W` of it: with `W` a constant, every offset,
/// shift and mask is a constant and the group decodes as straight-line code. Widths up to 56 read each value with
/// one 8-byte load (`shift + W <= 63`); wider values use a 16-byte load. Groups whose loads would pass the end of
/// the run, and a last partial group, are read with [`load_tail`].
#[inline(always)]
fn unpack_kernel<const W: u32>(bytes: &[u8], out: &mut [u64]) {
    if W == 0 {
        out.fill(0);
        return;
    }
    let m = mask(W);
    let w = W as usize;
    let load = if W <= 56 { 8 } else { 16 };
    // Group g is fast if its last load ends inside the run: g * W + (7 * W) / 8 + load <= len.
    let reach = (7 * w) / 8 + load;
    let groups = out.len() / 8;
    let fast = if bytes.len() >= reach {
        ((bytes.len() - reach) / w + 1).min(groups)
    } else {
        0
    };
    let (chunks, _) = out.as_chunks_mut::<8>();
    for (g, o) in chunks[..fast].iter_mut().enumerate() {
        let span = &bytes[g * w..g * w + reach];
        for (k, v) in o.iter_mut().enumerate() {
            let bit = k * w;
            let at = bit / 8;
            *v = if W <= 56 {
                (u64::from_le_bytes(span[at..at + 8].try_into().unwrap()) >> (bit % 8)) & m
            } else {
                ((u128::from_le_bytes(span[at..at + 16].try_into().unwrap()) >> (bit % 8)) as u64)
                    & m
            };
        }
    }
    for (j, o) in out.iter_mut().enumerate().skip(fast * 8) {
        *o = load_tail(bytes, j * w, m);
    }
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

#[cfg(target_arch = "x86_64")]
mod x86 {
    #[target_feature(enable = "sse4.2")]
    pub fn sse42<const W: u32>(bytes: &[u8], out: &mut [u64]) {
        super::unpack_kernel::<W>(bytes, out)
    }

    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    pub fn avx2<const W: u32>(bytes: &[u8], out: &mut [u64]) {
        super::unpack_kernel::<W>(bytes, out)
    }

    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
    pub fn avx512<const W: u32>(bytes: &[u8], out: &mut [u64]) {
        super::unpack_kernel::<W>(bytes, out)
    }
}

#[cfg(target_arch = "aarch64")]
mod arm {
    #[target_feature(enable = "neon")]
    pub fn neon<const W: u32>(bytes: &[u8], out: &mut [u64]) {
        super::unpack_kernel::<W>(bytes, out)
    }
}

/// Runs the width-`W` kernel on `tier`, which the caller has checked is available.
fn run_w<const W: u32>(tier: Tier, bytes: &[u8], out: &mut [u64]) {
    match tier {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the caller checked `tier.require()`, so the CPU has SSE4.2.
        Tier::Sse42 => unsafe { x86::sse42::<W>(bytes, out) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the caller checked `tier.require()`, so the CPU has AVX2, BMI1, BMI2 and POPCNT.
        Tier::Avx2 => unsafe { x86::avx2::<W>(bytes, out) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the caller checked `tier.require()`, so the CPU has AVX-512 F, BW, VL and AVX2.
        Tier::Avx512 => unsafe { x86::avx512::<W>(bytes, out) },
        #[cfg(target_arch = "aarch64")]
        // SAFETY: NEON is part of the aarch64 base architecture.
        Tier::Neon => unsafe { arm::neon::<W>(bytes, out) },
        _ => unpack_kernel::<W>(bytes, out),
    }
}

/// Unpacks `out.len()` values at `width` bits from `bytes`, which must be exactly the run.
pub fn unpack(bytes: &[u8], width: u32, out: &mut [u64]) -> Result<(), PackError> {
    unpack_with(tier_for(Kernel::SeqUnpack), bytes, width, out).expect("the best tier is available")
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
        by_width!(width, W => run_w::<W>(tier, bytes, out));
        Ok(())
    })())
}

/// The golden run for width `w`: 1000 values, value `j` is output `j` of SplitMix64 seeded with `w`, masked.
pub fn golden_values(width: u32) -> Vec<u64> {
    let mut rng = crate::rng::SplitMix64::new(u64::from(width));
    (0..1000).map(|_| rng.next_u64() & mask(width)).collect()
}

/// The whole golden file `golden/seq-pack/v1/seq-pack.bin`: the runs for widths 0 to 64, one after another.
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
