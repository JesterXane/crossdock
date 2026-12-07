//! Hardware-limit probes for the benchmarks (CLAUDE.md rule 17): small kernels that do nothing but the bounding
//! operation, so a benchmark can state how far a kernel is from what the machine can do.
//!
//! - [`read_xor_with`]: reads a buffer as fast as the tier's widest loads allow (four independent accumulators, so
//!   load throughput, not add latency, is the bound). Swept over buffer sizes, its plateaus are the L1, L2, L3 and
//!   DRAM read bandwidths.
//! - [`crc32_ceiling`]: eight independent chains of the CPU's CRC32C instruction over a buffer, with no combining:
//!   the throughput of the instruction itself (uops.info lists `CRC32 r64, r64` at a throughput of one per cycle
//!   on recent Intel cores), the ceiling of any CRC that uses only that instruction.

use super::{Tier, TierUnavailable};

/// XOR of every word of `data`, computed with `tier`'s widest loads. The value only defeats dead-code elimination.
pub fn read_xor_with(tier: Tier, data: &[u64]) -> Result<u64, TierUnavailable> {
    let tier = tier.require()?;
    Ok(match tier {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `require` confirmed this CPU has SSE4.2.
        Tier::Sse42 => unsafe { x86::sse(data) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `require` confirmed this CPU has AVX2.
        Tier::Avx2 => unsafe { x86::avx2(data) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `require` confirmed this CPU has AVX-512 F.
        Tier::Avx512 => unsafe { x86::avx512(data) },
        _ => scalar(data),
    })
}

fn scalar(data: &[u64]) -> u64 {
    let mut acc = [0u64; 4];
    let (chunks, tail) = data.as_chunks::<4>();
    for c in chunks {
        for (a, x) in acc.iter_mut().zip(c) {
            *a ^= x;
        }
    }
    tail.iter()
        .fold(acc[0] ^ acc[1] ^ acc[2] ^ acc[3], |a, x| a ^ x)
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::arch::x86_64::*;

    macro_rules! reader {
        ($name:ident, $f:literal, $v:ty, $words:literal, $load:ident, $xor:ident, $zero:ident, $fold:expr) => {
            #[target_feature(enable = $f)]
            pub fn $name(data: &[u64]) -> u64 {
                let mut acc = [$zero(); 4];
                let (blocks, tail) = data.as_chunks::<{ 4 * $words }>();
                for b in blocks {
                    for (k, a) in acc.iter_mut().enumerate() {
                        // SAFETY: `b` holds 4 * $words readable words; part `k` is `$words` of them, one vector.
                        let v = unsafe { $load(b.as_ptr().add(k * $words).cast()) };
                        *a = $xor(*a, v);
                    }
                }
                let v = $xor($xor(acc[0], acc[1]), $xor(acc[2], acc[3]));
                let lanes: [u64; $words] = $fold(v);
                lanes.iter().chain(tail).fold(0, |a, x| a ^ x)
            }
        };
    }

    reader!(
        sse,
        "sse4.2",
        __m128i,
        2,
        _mm_loadu_si128,
        _mm_xor_si128,
        _mm_setzero_si128,
        |v: __m128i| {
            // SAFETY: `__m128i` and `[u64; 2]` have the same size and every bit pattern is valid for both.
            unsafe { core::mem::transmute::<__m128i, [u64; 2]>(v) }
        }
    );
    reader!(
        avx2,
        "avx2",
        __m256i,
        4,
        _mm256_loadu_si256,
        _mm256_xor_si256,
        _mm256_setzero_si256,
        |v: __m256i| {
            // SAFETY: `__m256i` and `[u64; 4]` have the same size and every bit pattern is valid for both.
            unsafe { core::mem::transmute::<__m256i, [u64; 4]>(v) }
        }
    );
    reader!(
        avx512,
        "avx512f",
        __m512i,
        8,
        _mm512_loadu_si512,
        _mm512_xor_si512,
        _mm512_setzero_si512,
        |v: __m512i| {
            // SAFETY: `__m512i` and `[u64; 8]` have the same size and every bit pattern is valid for both.
            unsafe { core::mem::transmute::<__m512i, [u64; 8]>(v) }
        }
    );
}

/// Eight independent CRC32C chains over `data` (word `i` goes to chain `i % 8`), XORed together; `None` when the
/// CPU has no CRC32C instruction. The value is not a CRC of anything; only its speed matters.
pub fn crc32_ceiling(data: &[u64]) -> Option<u32> {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    if std::arch::is_x86_feature_detected!("sse4.2") {
        // SAFETY: SSE4.2 was just detected.
        return Some(unsafe { ceiling_sse42(data) });
    }
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    if std::arch::is_aarch64_feature_detected!("crc") {
        // SAFETY: the CRC extension was just detected.
        return Some(unsafe { ceiling_armv8(data) });
    }
    let _ = data;
    None
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "sse4.2")]
fn ceiling_sse42(data: &[u64]) -> u32 {
    let mut s = [0u64; 8];
    for c in data.as_chunks::<8>().0 {
        for (a, &w) in s.iter_mut().zip(c) {
            *a = core::arch::x86_64::_mm_crc32_u64(*a, w);
        }
    }
    s.iter().fold(0, |a, &x| a ^ x as u32)
}

#[cfg(all(target_arch = "aarch64", not(miri)))]
#[target_feature(enable = "crc")]
fn ceiling_armv8(data: &[u64]) -> u32 {
    let mut s = [0u32; 8];
    for c in data.as_chunks::<8>().0 {
        for (a, &w) in s.iter_mut().zip(c) {
            *a = core::arch::aarch64::__crc32cd(*a, w);
        }
    }
    s.iter().fold(0, |a, &x| a ^ x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tier_reads_the_same_xor() {
        let data: Vec<u64> = (0..1003u64)
            .map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15))
            .collect();
        let want = data.iter().fold(0, |a, x| a ^ x);
        for tier in Tier::available() {
            assert_eq!(read_xor_with(tier, &data), Ok(want), "{tier}");
        }
        let _ = crc32_ceiling(&data);
    }
}
