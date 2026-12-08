//! CRC32C (Castagnoli, reflected polynomial 0x82F63B78), the checksum of iSCSI (RFC 3720), of Kafka's record batch
//! v2 and of the broker's segment logs.
//!
//! Every path computes the same value; [`path`] names the one in use (also in the `prims.dispatch` event):
//!
//! - `sse4.2+vpclmulqdq` (x86_64 with AVX2 and VPCLMULQDQ): large inputs are cut into superblocks of 200 bytes
//!   per iteration. 128 bytes go to four 256-bit lanes folded forward with the carry-less multiply (two 64-bit
//!   multiplies per instruction), and 3 x 24 bytes go to three independent `crc32` instruction chains, so the
//!   carry-less multiplier and the CRC unit work at the same time. The parts are joined at the end by shifting
//!   each partial CRC with a carry-less multiply by `x^k mod P`;
//! - `sse4.2+pclmulqdq` (x86_64 with PCLMULQDQ): the same fused superblock, 152 bytes per iteration, with five
//!   128-bit lanes;
//! - `sse4.2`: three `crc32` chains over three blocks joined by a carry-less multiply when PCLMULQDQ is present,
//!   otherwise one chain;
//! - `armv8-crc`: the ARMv8 CRC32C instructions on aarch64;
//! - `software`: a table-driven "slicing-by-8" loop, used when the CPU has no CRC instruction.
//!
//! Inputs too short for the fused superblock fall through to the smaller steps (three chains, then one chain). The
//! folding constants `x^k mod P` are computed at compile time by [`x_pow_mod_p`].
//!
//! [`append`] picks the fastest available path. Tests check every path against the RFC 3720 appendix B.4 vectors,
//! a bit-by-bit reference, and each other at every length up to 20,000 bytes.

/// The reflected Castagnoli polynomial.
pub const POLYNOMIAL: u32 = 0x82F6_3B78;

/// The CRC32C of `data`.
pub fn crc32c(data: &[u8]) -> u32 {
    append(0, data)
}

/// Continues a CRC32C: `append(crc32c(a), b) == crc32c(a ++ b)`.
pub fn append(crc: u32, data: &[u8]) -> u32 {
    match append_hardware(crc, data) {
        Some(value) => value,
        None => append_software(crc, data),
    }
}

/// The path [`append`] takes on this CPU: `sse4.2+vpclmulqdq` (256-bit carry-less folding fused with three `crc32`
/// chains), `sse4.2+pclmulqdq` (the same with 128-bit folding), `sse4.2` (one chain), `armv8-crc`, or `software`.
pub fn path() -> &'static str {
    if !hardware_available() {
        "software"
    } else if cfg!(target_arch = "aarch64") {
        "armv8-crc"
    } else if hardware::wide() {
        "sse4.2+vpclmulqdq"
    } else if hardware::three_chains() {
        "sse4.2+pclmulqdq"
    } else {
        "sse4.2"
    }
}

/// Whether this CPU has a CRC32C instruction that [`append_hardware`] uses.
pub fn hardware_available() -> bool {
    hardware::available()
}

/// The hardware path, or `None` when the CPU has no CRC32C instruction. Under Miri, x86_64 reports SSE4.2 only
/// when the code is compiled with it (`-C target-feature=+sse4.2`), and the aarch64 path is not built.
pub fn append_hardware(crc: u32, data: &[u8]) -> Option<u32> {
    hardware::append(crc, data)
}

/// The software path: table-driven, slicing by 8 bytes.
pub fn append_software(crc: u32, data: &[u8]) -> u32 {
    let mut state = !crc;
    let (chunks, remainder) = data.as_chunks::<8>();
    for chunk in chunks {
        let low = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ state;
        let high = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        state = TABLES[7][(low & 0xFF) as usize]
            ^ TABLES[6][((low >> 8) & 0xFF) as usize]
            ^ TABLES[5][((low >> 16) & 0xFF) as usize]
            ^ TABLES[4][(low >> 24) as usize]
            ^ TABLES[3][(high & 0xFF) as usize]
            ^ TABLES[2][((high >> 8) & 0xFF) as usize]
            ^ TABLES[1][((high >> 16) & 0xFF) as usize]
            ^ TABLES[0][(high >> 24) as usize];
    }
    for &byte in remainder {
        state = TABLES[0][((state ^ byte as u32) & 0xFF) as usize] ^ (state >> 8);
    }
    !state
}

/// `TABLES[0]` is the classic byte table; `TABLES[k][i]` is the CRC of byte `i` followed by `k` zero bytes.
static TABLES: [[u32; 256]; 8] = build_tables();

const fn build_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ POLYNOMIAL
            } else {
                crc >> 1
            };
            bit += 1;
        }
        tables[0][i] = crc;
        i += 1;
    }
    let mut k = 1;
    while k < 8 {
        let mut i = 0;
        while i < 256 {
            let previous = tables[k - 1][i];
            tables[k][i] = (previous >> 8) ^ tables[0][(previous & 0xFF) as usize];
            i += 1;
        }
        k += 1;
    }
    tables
}

#[cfg(target_arch = "x86_64")]
mod hardware {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_clmulepi64_si128, _mm_crc32_u8, _mm_crc32_u64, _mm_cvtsi32_si128,
        _mm_cvtsi128_si64, _mm_extract_epi64, _mm_loadu_si128, _mm_set_epi64x, _mm_xor_si128,
        _mm256_castsi256_si128, _mm256_clmulepi64_epi128, _mm256_extracti128_si256,
        _mm256_loadu_si256, _mm256_set_epi64x, _mm256_xor_si256,
    };

    pub fn available() -> bool {
        std::arch::is_x86_feature_detected!("sse4.2")
    }

    pub fn append(crc: u32, data: &[u8]) -> Option<u32> {
        if !available() {
            return None;
        }
        // SAFETY: `append_sse42` only requires the `sse4.2` target feature, and `is_x86_feature_detected!` has just
        // confirmed that this CPU supports it.
        Some(unsafe { append_sse42(crc, data) })
    }

    #[target_feature(enable = "sse4.2")]
    fn append_sse42(crc: u32, data: &[u8]) -> u32 {
        if data.len() < 3 * super::TINY {
            // Too short for parallel chains: one chain, without the feature checks below.
            return !chain(!crc, data);
        }
        if wide() {
            // SAFETY: `wide` has just confirmed AVX2, VPCLMULQDQ and PCLMULQDQ; the caller confirmed SSE4.2.
            return !unsafe { streams_wide(!crc, data) };
        }
        if clmul_available() {
            // SAFETY: `clmul_available` has just confirmed PCLMULQDQ; the caller confirmed SSE4.2.
            return !unsafe { streams_sse42(!crc, data) };
        }
        !chain(!crc, data)
    }

    fn clmul_available() -> bool {
        std::arch::is_x86_feature_detected!("pclmulqdq")
    }

    pub fn three_chains() -> bool {
        clmul_available()
    }

    /// Every x86_64 hardware path this CPU has, by name, for tests that check each one whatever [`append`] picks.
    /// Not under Miri, where the test that calls it checks only the dispatched path.
    #[cfg(all(test, not(miri)))]
    pub fn every_path(crc: u32, data: &[u8]) -> Vec<(&'static str, u32)> {
        let mut out = Vec::new();
        if !available() {
            return out;
        }
        // SAFETY: SSE4.2 was just confirmed; PCLMULQDQ, AVX2 and VPCLMULQDQ are confirmed before their paths run.
        unsafe {
            out.push(("sse4.2", !one_chain(!crc, data)));
            if clmul_available() {
                out.push(("sse4.2+pclmulqdq", !streams_sse42(!crc, data)));
            }
            if wide() {
                out.push(("sse4.2+vpclmulqdq", !streams_wide(!crc, data)));
            }
        }
        out
    }

    #[cfg(all(test, not(miri)))]
    #[target_feature(enable = "sse4.2")]
    fn one_chain(state: u32, data: &[u8]) -> u32 {
        chain(state, data)
    }

    /// Whether the 256-bit fused path runs: AVX2 and VPCLMULQDQ (carry-less multiplies on 256-bit registers).
    pub fn wide() -> bool {
        std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("vpclmulqdq")
            && clmul_available()
    }

    /// One dependent chain of `crc32` instructions over `data`, from the raw (not inverted) register `state`.
    #[inline(always)]
    fn chain(state: u32, data: &[u8]) -> u32 {
        let mut state = u64::from(state);
        let (chunks, remainder) = data.as_chunks::<8>();
        for &chunk in chunks {
            // SAFETY: the callers carry the `sse4.2` target feature.
            state = unsafe { _mm_crc32_u64(state, u64::from_le_bytes(chunk)) };
        }
        let mut state = state as u32;
        for &byte in remainder {
            // SAFETY: as above.
            state = unsafe { _mm_crc32_u8(state, byte) };
        }
        state
    }

    /// `state * x^(8n) mod P` for a block of `n` bytes, given `k = x^(8n - 33) mod P` (see `super::shift_constant`):
    /// the carry-less product of the reflected values is 63 bits, and `crc32` of it multiplies by `x^32` and
    /// reduces, which together make up the 33.
    #[inline(always)]
    fn shift(state: u32, k: u32) -> u32 {
        // SAFETY: the callers carry the `sse4.2` and `pclmulqdq` target features.
        unsafe {
            let p = _mm_clmulepi64_si128::<0>(
                _mm_cvtsi32_si128(state as i32),
                _mm_cvtsi32_si128(k as i32),
            );
            _mm_crc32_u64(0, _mm_cvtsi128_si64(p) as u64) as u32
        }
    }

    /// Three independent chains over three consecutive blocks of `B` bytes, joined by [`shift`]: the `crc32`
    /// instruction has a latency of 3 cycles and a throughput of 1 per cycle, so three chains keep it busy every
    /// cycle where one chain uses a third of it.
    #[inline(always)]
    fn blocks<const B: usize>(mut state: u32, data: &mut &[u8], k1: u32, k2: u32) -> u32 {
        while data.len() >= 3 * B {
            let (block, rest) = data.split_at(3 * B);
            let (a, b, c) = (&block[..B], &block[B..2 * B], &block[2 * B..]);
            let (mut x, mut y, mut z) = (u64::from(state), 0u64, 0u64);
            for ((wa, wb), wc) in a
                .as_chunks::<8>()
                .0
                .iter()
                .zip(b.as_chunks::<8>().0)
                .zip(c.as_chunks::<8>().0)
            {
                // SAFETY: the callers carry the `sse4.2` target feature.
                unsafe {
                    x = _mm_crc32_u64(x, u64::from_le_bytes(*wa));
                    y = _mm_crc32_u64(y, u64::from_le_bytes(*wb));
                    z = _mm_crc32_u64(z, u64::from_le_bytes(*wc));
                }
            }
            state = shift(x as u32, k2) ^ shift(y as u32, k1) ^ z as u32;
            *data = rest;
        }
        state
    }

    /// The path with PCLMULQDQ from the raw register `state`: fused superblocks, then three-chain blocks, then one
    /// chain for the rest.
    #[target_feature(enable = "sse4.2,pclmulqdq")]
    fn streams_sse42(state: u32, data: &[u8]) -> u32 {
        use super::{SMALL, SMALL_K1, SMALL_K2, TINY, TINY_K1, TINY_K2};
        let mut rest = data;
        let state = fused(state, &mut rest);
        let state = blocks::<SMALL>(state, &mut rest, SMALL_K1, SMALL_K2);
        let state = blocks::<TINY>(state, &mut rest, TINY_K1, TINY_K2);
        chain(state, rest)
    }

    /// The path with VPCLMULQDQ: wide fused superblocks, then 128-byte folded rows, then three-chain blocks and one
    /// chain.
    #[target_feature(enable = "sse4.2,pclmulqdq,avx2,vpclmulqdq")]
    fn streams_wide(state: u32, data: &[u8]) -> u32 {
        use super::{SMALL, SMALL_K1, SMALL_K2, TINY, TINY_K1, TINY_K2};
        let mut rest = data;
        let state = fused_wide(state, &mut rest);
        let state = fold_rows_wide(state, &mut rest);
        let state = blocks::<SMALL>(state, &mut rest, SMALL_K1, SMALL_K2);
        let state = blocks::<TINY>(state, &mut rest, TINY_K1, TINY_K2);
        chain(state, rest)
    }

    /// [`fold`] on both 128-bit halves of a 256-bit register.
    #[inline(always)]
    fn fold_wide(x: __m256i, k: __m256i) -> __m256i {
        // SAFETY: the callers carry the `avx2` and `vpclmulqdq` target features.
        unsafe {
            _mm256_xor_si256(
                _mm256_clmulepi64_epi128::<0x00>(x, k),
                _mm256_clmulepi64_epi128::<0x11>(x, k),
            )
        }
    }

    #[inline(always)]
    fn constants_wide(lo_hi: (u32, u32)) -> __m256i {
        let (lo, hi) = (i64::from(lo_hi.0), i64::from(lo_hi.1));
        // SAFETY: the callers carry the `avx2` target feature.
        unsafe { _mm256_set_epi64x(hi, lo, hi, lo) }
    }

    /// The four 256-bit lanes of a 128-byte row.
    #[inline(always)]
    fn row_lanes(row: &[u8; 128]) -> [__m256i; 4] {
        std::array::from_fn(|j| {
            // SAFETY: bytes 32 j to 32 j + 32 of the 128-byte row are readable; the load is unaligned. The callers
            // carry the `avx2` target feature.
            unsafe { _mm256_loadu_si256(row[32 * j..32 * j + 32].as_ptr().cast()) }
        })
    }

    /// The lanes of the first row of a folded region, with the CRC register so far added to its first bytes.
    #[inline(always)]
    fn first_row(row: &[u8; 128], state: u32) -> [__m256i; 4] {
        let mut y = row_lanes(row);
        // SAFETY: the callers carry the `avx2` target feature.
        y[0] = unsafe { _mm256_xor_si256(y[0], _mm256_set_epi64x(0, 0, 0, i64::from(state))) };
        y
    }

    /// The CRC register after a folded region whose last row is in `y`: the four lanes fold into one 256-bit
    /// value, its halves into one 128-bit value, and two `crc32` instructions reduce that to 32 bits.
    #[inline(always)]
    fn reduce_wide(y: [__m256i; 4]) -> u32 {
        use super::{FOLD_16, FOLD_32};
        let k32 = constants_wide(FOLD_32);
        // SAFETY: AVX2, PCLMULQDQ and SSE4.2 (with SSE4.1's `pextrq`) are available to the callers.
        unsafe {
            let r = _mm256_xor_si256(fold_wide(y[0], k32), y[1]);
            let r = _mm256_xor_si256(fold_wide(r, k32), y[2]);
            let r = _mm256_xor_si256(fold_wide(r, k32), y[3]);
            // The low half sits 16 bytes before the high half.
            let x = _mm_xor_si128(
                fold(_mm256_castsi256_si128(r), constants(FOLD_16)),
                _mm256_extracti128_si256::<1>(r),
            );
            let lo = _mm_cvtsi128_si64(x) as u64;
            let hi = _mm_extract_epi64::<1>(x) as u64;
            _mm_crc32_u64(_mm_crc32_u64(0, lo), hi) as u32
        }
    }

    /// Folds every whole 128-byte row when there are at least two (256 to 799 bytes after the fused superblocks):
    /// for short inputs the four lanes' parallel multiplies beat three `crc32` chains, which need joining.
    #[inline(always)]
    fn fold_rows_wide(state: u32, data: &mut &[u8]) -> u32 {
        use super::FOLD_128;
        let n = data.len() / 128;
        if n < 2 {
            return state;
        }
        let (block, rest) = data.split_at(128 * n);
        let rows = block.as_chunks::<128>().0;
        let mut y = first_row(&rows[0], state);
        let k128 = constants_wide(FOLD_128);
        for row in &rows[1..] {
            let next = row_lanes(row);
            for j in 0..4 {
                // SAFETY: the callers carry the `avx2` target feature.
                y[j] = unsafe { _mm256_xor_si256(fold_wide(y[j], k128), next[j]) };
            }
        }
        *data = rest;
        reduce_wide(y)
    }

    /// [`fused`] with 256-bit folding: iterations of 200 bytes, a 128-byte vector row (four 256-bit lanes, eight
    /// carry-less multiplies) and three 24-byte chain steps (nine `crc32`s), so the vector port and the `crc32`
    /// port each have about nine cycles of work per iteration.
    #[inline(always)]
    fn fused_wide(mut state: u32, data: &mut &[u8]) -> u32 {
        use super::{
            FOLD_128, FUSED_MAX_ITERATIONS, FUSED_MIN_ITERATIONS, FUSED_SHIFTS, WIDE_STRIDE,
        };
        while data.len() >= WIDE_STRIDE * FUSED_MIN_ITERATIONS {
            let n = (data.len() / WIDE_STRIDE).min(FUSED_MAX_ITERATIONS);
            let (block, rest) = data.split_at(n * WIDE_STRIDE);
            let (vector, chains) = block.split_at(128 * n);
            let (a, bc) = chains.split_at(24 * n);
            let (b, c) = bc.split_at(24 * n);
            let rows = vector.as_chunks::<128>().0;
            let (ra, rb, rc) = (
                a.as_chunks::<24>().0,
                b.as_chunks::<24>().0,
                c.as_chunks::<24>().0,
            );
            let mut y = first_row(&rows[0], state);
            let k128 = constants_wide(FOLD_128);
            let (mut sa, mut sb, mut sc) = (0u64, 0u64, 0u64);
            let step = |sa: &mut u64, sb: &mut u64, sc: &mut u64, i: usize| {
                for w in 0..3 {
                    let word = |r: &[u8; 24]| {
                        u64::from_le_bytes(r[8 * w..8 * w + 8].try_into().expect("8 bytes"))
                    };
                    // SAFETY: the callers carry the `sse4.2` target feature.
                    unsafe {
                        *sa = _mm_crc32_u64(*sa, word(&ra[i]));
                        *sb = _mm_crc32_u64(*sb, word(&rb[i]));
                        *sc = _mm_crc32_u64(*sc, word(&rc[i]));
                    }
                }
            };
            for (i, row) in rows.iter().enumerate().skip(1) {
                let next = row_lanes(row);
                for j in 0..4 {
                    // SAFETY: the callers carry the `avx2` target feature.
                    y[j] = unsafe { _mm256_xor_si256(fold_wide(y[j], k128), next[j]) };
                }
                step(&mut sa, &mut sb, &mut sc, i - 1);
            }
            step(&mut sa, &mut sb, &mut sc, n - 1);
            let v = reduce_wide(y);
            let [k1, k2, k3] = FUSED_SHIFTS[n];
            state = shift(v, k3) ^ shift(sa as u32, k2) ^ shift(sb as u32, k1) ^ sc as u32;
            *data = rest;
        }
        state
    }

    /// One 128-bit lane moved forward over `d` bytes of zeros, with `k` = `fold_constants(d)`: its low 64 bits
    /// times `x^(8(d+8) - 33)` plus its high 64 bits times `x^(8d - 33)`, unreduced (the product is congruent).
    #[inline(always)]
    fn fold(x: __m128i, k: __m128i) -> __m128i {
        // SAFETY: the callers carry the `pclmulqdq` target feature (and SSE2, part of the x86-64 baseline).
        unsafe {
            _mm_xor_si128(
                _mm_clmulepi64_si128::<0x00>(x, k),
                _mm_clmulepi64_si128::<0x11>(x, k),
            )
        }
    }

    #[inline(always)]
    fn constants(lo_hi: (u32, u32)) -> __m128i {
        // SAFETY: SSE2 is part of the x86-64 baseline.
        unsafe { _mm_set_epi64x(i64::from(lo_hi.1), i64::from(lo_hi.0)) }
    }

    #[inline(always)]
    fn load(lane: &[u8; 16]) -> __m128i {
        // SAFETY: `lane` is 16 readable bytes; the load is unaligned.
        unsafe { _mm_loadu_si128(lane.as_ptr().cast()) }
    }

    /// The fused path: superblocks of `n` iterations (`FUSED_MIN_ITERATIONS..=FUSED_MAX_ITERATIONS`) of 152 bytes.
    /// A superblock is a vector region of 80 n bytes, folded by five independent PCLMULQDQ lanes, followed by three
    /// chain regions of 24 n bytes each, run by three `crc32` chains; every iteration advances all eight. The
    /// carry-less multiplies run on the vector unit and the `crc32` instructions on the integer unit, so both are
    /// busy at once (the technique of Intel's ISA-L `crc32_iscsi_01` and corsix/fast-crc32). At the end the five
    /// lanes fold into one, two `crc32` instructions reduce it to 32 bits, and the four partial CRCs are joined by
    /// [`shift`] with the compile-time constants of `super::FUSED_SHIFTS`.
    #[inline(always)]
    fn fused(mut state: u32, data: &mut &[u8]) -> u32 {
        use super::{
            FOLD_16, FOLD_32, FOLD_80, FUSED_MAX_ITERATIONS, FUSED_MIN_ITERATIONS, FUSED_SHIFTS,
            FUSED_STRIDE,
        };
        while data.len() >= FUSED_STRIDE * FUSED_MIN_ITERATIONS {
            let n = (data.len() / FUSED_STRIDE).min(FUSED_MAX_ITERATIONS);
            let (block, rest) = data.split_at(n * FUSED_STRIDE);
            let (vector, chains) = block.split_at(80 * n);
            let (a, bc) = chains.split_at(24 * n);
            let (b, c) = bc.split_at(24 * n);
            let rows = vector.as_chunks::<80>().0;
            let (ra, rb, rc) = (
                a.as_chunks::<24>().0,
                b.as_chunks::<24>().0,
                c.as_chunks::<24>().0,
            );
            let lanes = |row: &[u8; 80]| -> [__m128i; 5] {
                std::array::from_fn(|j| {
                    load(row[16 * j..16 * j + 16].try_into().expect("16 bytes"))
                })
            };
            let mut x = lanes(&rows[0]);
            // SAFETY: SSE2 is part of the x86-64 baseline.
            x[0] = unsafe { _mm_xor_si128(x[0], _mm_cvtsi32_si128(state as i32)) };
            let k80 = constants(FOLD_80);
            let (mut sa, mut sb, mut sc) = (0u64, 0u64, 0u64);
            let step = |sa: &mut u64, sb: &mut u64, sc: &mut u64, i: usize| {
                for w in 0..3 {
                    let word = |r: &[u8; 24]| {
                        u64::from_le_bytes(r[8 * w..8 * w + 8].try_into().expect("8 bytes"))
                    };
                    // SAFETY: the callers carry the `sse4.2` target feature.
                    unsafe {
                        *sa = _mm_crc32_u64(*sa, word(&ra[i]));
                        *sb = _mm_crc32_u64(*sb, word(&rb[i]));
                        *sc = _mm_crc32_u64(*sc, word(&rc[i]));
                    }
                }
            };
            for (i, row) in rows.iter().enumerate().skip(1) {
                let next = lanes(row);
                for j in 0..5 {
                    // SAFETY: SSE2 is part of the x86-64 baseline.
                    x[j] = unsafe { _mm_xor_si128(fold(x[j], k80), next[j]) };
                }
                step(&mut sa, &mut sb, &mut sc, i - 1);
            }
            step(&mut sa, &mut sb, &mut sc, n - 1);
            let (k16, k32) = (constants(FOLD_16), constants(FOLD_32));
            // SAFETY: SSE2 and SSE4.1 (`pextrq`, implied by SSE4.2) are available to the callers.
            let v = unsafe {
                let r01 = _mm_xor_si128(fold(x[0], k16), x[1]);
                let r23 = _mm_xor_si128(fold(x[2], k16), x[3]);
                let r = _mm_xor_si128(fold(r01, k32), r23);
                let r = _mm_xor_si128(fold(r, k16), x[4]);
                let lo = _mm_cvtsi128_si64(r) as u64;
                let hi = _mm_extract_epi64::<1>(r) as u64;
                _mm_crc32_u64(_mm_crc32_u64(0, lo), hi) as u32
            };
            let [k1, k2, k3] = FUSED_SHIFTS[n];
            state = shift(v, k3) ^ shift(sa as u32, k2) ^ shift(sb as u32, k1) ^ sc as u32;
            *data = rest;
        }
        state
    }
}

/// Bytes per fused iteration: five 16-byte vector lanes and three 24-byte chain steps.
#[cfg(target_arch = "x86_64")]
const FUSED_STRIDE: usize = 152;
/// The fewest and most iterations per fused superblock (608 to 4864 bytes). Fewer than the minimum leave the
/// joining work too large a share; more than the maximum would need constants for every length.
#[cfg(target_arch = "x86_64")]
const FUSED_MIN_ITERATIONS: usize = 4;
#[cfg(target_arch = "x86_64")]
const FUSED_MAX_ITERATIONS: usize = 32;

/// `fold_constants(d)`: the multipliers that move a 128-bit lane `d` bytes forward, for its low and high halves.
#[cfg(target_arch = "x86_64")]
const fn fold_constants(d: usize) -> (u32, u32) {
    (shift_constant(d + 8), shift_constant(d))
}
#[cfg(target_arch = "x86_64")]
const FOLD_16: (u32, u32) = fold_constants(16);
#[cfg(target_arch = "x86_64")]
const FOLD_32: (u32, u32) = fold_constants(32);
#[cfg(target_arch = "x86_64")]
const FOLD_80: (u32, u32) = fold_constants(80);
#[cfg(target_arch = "x86_64")]
const FOLD_128: (u32, u32) = fold_constants(128);
/// Bytes per wide fused iteration: a 128-byte vector row and three 24-byte chain steps.
#[cfg(target_arch = "x86_64")]
const WIDE_STRIDE: usize = 200;

/// `FUSED_SHIFTS[n]`: the shift constants past one, two and three chain regions (24 n bytes each) of an n-iteration
/// superblock.
#[cfg(target_arch = "x86_64")]
static FUSED_SHIFTS: [[u32; 3]; FUSED_MAX_ITERATIONS + 1] = {
    let mut t = [[0u32; 3]; FUSED_MAX_ITERATIONS + 1];
    let mut n = 1;
    while n <= FUSED_MAX_ITERATIONS {
        t[n] = [
            shift_constant(24 * n),
            shift_constant(48 * n),
            shift_constant(72 * n),
        ];
        n += 1;
    }
    t
};

/// Bytes per chain in the three-chain blocks, used for what the fused superblocks leave: blocks of 3 x 128 bytes,
/// then of 3 x 32 bytes.
#[cfg(target_arch = "x86_64")]
const SMALL: usize = 128;
#[cfg(target_arch = "x86_64")]
const TINY: usize = 32;
#[cfg(target_arch = "x86_64")]
const TINY_K1: u32 = shift_constant(TINY);
#[cfg(target_arch = "x86_64")]
const TINY_K2: u32 = shift_constant(2 * TINY);
#[cfg(target_arch = "x86_64")]
const SMALL_K1: u32 = shift_constant(SMALL);
#[cfg(target_arch = "x86_64")]
const SMALL_K2: u32 = shift_constant(2 * SMALL);

/// The constant that shifts a CRC register past `n` bytes with one carry-less multiply: `x^(8n - 33) mod P`.
#[cfg(target_arch = "x86_64")]
const fn shift_constant(n: usize) -> u32 {
    x_pow_mod_p(8 * n as u64 - 33)
}

/// `a * b mod P` in the reflected representation, where bit 31 holds the coefficient of `x^0` and bit 0 that of
/// `x^31`. Bit by bit: for each set coefficient of `a`, from `x^0` upward, add `b` times that power of `x`.
#[cfg(any(test, target_arch = "x86_64"))]
const fn mul_mod_p(a: u32, b: u32) -> u32 {
    let mut product = 0;
    let mut b = b;
    let mut bit = 31;
    loop {
        if a >> bit & 1 == 1 {
            product ^= b;
        }
        if bit == 0 {
            return product;
        }
        bit -= 1;
        // b *= x: in the reflected representation, a right shift, reduced by P when x^31 overflows to x^32.
        b = if b & 1 == 1 {
            (b >> 1) ^ POLYNOMIAL
        } else {
            b >> 1
        };
    }
}

/// `x^n mod P` in the reflected representation, by square and multiply.
#[cfg(any(test, target_arch = "x86_64"))]
const fn x_pow_mod_p(n: u64) -> u32 {
    let mut result = 0x8000_0000; // x^0
    let mut base = 0x4000_0000; // x^1
    let mut n = n;
    while n > 0 {
        if n & 1 == 1 {
            result = mul_mod_p(result, base);
        }
        base = mul_mod_p(base, base);
        n >>= 1;
    }
    result
}

#[cfg(all(target_arch = "aarch64", not(miri)))]
mod hardware {
    use core::arch::aarch64::{__crc32cb, __crc32cd};

    pub fn available() -> bool {
        std::arch::is_aarch64_feature_detected!("crc")
    }

    pub fn three_chains() -> bool {
        false
    }

    pub fn wide() -> bool {
        false
    }

    pub fn append(crc: u32, data: &[u8]) -> Option<u32> {
        if !available() {
            return None;
        }
        // SAFETY: `append_armv8` only requires the `crc` target feature, and `is_aarch64_feature_detected!` has
        // just confirmed that this CPU supports it.
        Some(unsafe { append_armv8(crc, data) })
    }

    #[target_feature(enable = "crc")]
    fn append_armv8(crc: u32, data: &[u8]) -> u32 {
        let mut state = !crc;
        let (chunks, remainder) = data.as_chunks::<8>();
        for &chunk in chunks {
            let word = u64::from_le_bytes(chunk);
            state = __crc32cd(state, word);
        }
        for &byte in remainder {
            state = __crc32cb(state, byte);
        }
        !state
    }
}

#[cfg(any(
    all(miri, target_arch = "aarch64"),
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
mod hardware {
    pub fn available() -> bool {
        false
    }

    pub fn three_chains() -> bool {
        false
    }

    pub fn wide() -> bool {
        false
    }

    pub fn append(_crc: u32, _data: &[u8]) -> Option<u32> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `crc32c` line of the shared vector file, written by .NET through Crossdock.Messaging's `Crc32C`.
    #[test]
    fn every_crc32c_line_of_the_shared_vector_file_matches_dotnet() {
        let mut checked = 0;
        for v in crate::vectors::shared_vectors() {
            if v.algorithm == "crc32c" {
                assert_eq!(format!("{:08x}", crc32c(&v.input)), v.output, "{}", v.line);
                assert_eq!(
                    format!("{:08x}", append_software(0, &v.input)),
                    v.output,
                    "{}",
                    v.line
                );
                checked += 1;
            }
        }
        assert_eq!(checked, 268);
    }

    /// RFC 3720 (iSCSI), appendix B.4, plus the common "123456789" check value.
    fn vectors() -> Vec<(&'static str, Vec<u8>, u32)> {
        vec![
            ("empty", vec![], 0x0000_0000),
            ("123456789", b"123456789".to_vec(), 0xE306_9283),
            ("32 bytes of zeros", vec![0; 32], 0x8A91_36AA),
            ("32 bytes of 0xFF", vec![0xFF; 32], 0x62A8_AB43),
            ("32 incrementing bytes", (0..32u8).collect(), 0x46DD_794E),
            (
                "32 decrementing bytes",
                (0..32u8).rev().collect(),
                0x113F_DB5C,
            ),
            (
                "iSCSI read command PDU",
                vec![
                    0x01, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                    0x00, 0x00, 0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
                    0x00, 0x14, 0x00, 0x00, 0x00, 0x18, 0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                    0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                ],
                0xD996_3A56,
            ),
        ]
    }

    /// Bit by bit, straight from the definition.
    fn reference(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in data {
            crc ^= byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ POLYNOMIAL
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn the_shift_arithmetic_matches_appending_zeros() {
        // Appending n zero bytes to a raw register multiplies it by x^(8n) mod P.
        for (state, n) in [
            (0x1234_5678u32, 1usize),
            (0xFFFF_FFFF, 7),
            (0x8000_0001, 128),
            (0xDEAD_BEEF, 1000),
        ] {
            let mut raw = state;
            for _ in 0..n {
                raw = TABLES[0][(raw & 0xFF) as usize] ^ (raw >> 8);
            }
            assert_eq!(mul_mod_p(state, x_pow_mod_p(8 * n as u64)), raw, "n={n}");
        }
        assert_eq!(x_pow_mod_p(0), 0x8000_0000);
        assert_eq!(mul_mod_p(0x8000_0000, 0x1234_5678), 0x1234_5678);
    }

    #[test]
    fn hardware_matches_software_at_every_length_up_to_20000() {
        if !hardware_available() {
            return;
        }
        let mut s = 0x0123_4567_89AB_CDEFu64;
        let data: Vec<u8> = (0..20_000)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                s as u8
            })
            .collect();
        let step = if cfg!(miri) { 997 } else { 1 };
        for len in (0..=data.len()).step_by(step) {
            for seed in [0u32, 0xFFFF_FFFF, 0x1357_9BDF] {
                let want = append_software(seed, &data[..len]);
                assert_eq!(append_hardware(seed, &data[..len]), Some(want), "len={len}");
                #[cfg(all(target_arch = "x86_64", not(miri)))]
                for (path, got) in hardware::every_path(seed, &data[..len]) {
                    assert_eq!(got, want, "{path} len={len}");
                }
            }
        }
    }

    #[test]
    fn software_matches_the_published_vectors() {
        for (name, data, expected) in vectors() {
            assert_eq!(append_software(0, &data), expected, "{name}");
        }
    }

    #[test]
    fn the_dispatcher_matches_the_published_vectors() {
        for (name, data, expected) in vectors() {
            assert_eq!(crc32c(&data), expected, "{name}");
        }
    }

    #[test]
    fn hardware_matches_the_published_vectors_when_present() {
        if !hardware_available() {
            assert_eq!(append_hardware(0, b"x"), None);
            return;
        }
        for (name, data, expected) in vectors() {
            assert_eq!(append_hardware(0, &data), Some(expected), "{name}");
        }
    }

    #[test]
    fn both_paths_match_the_bitwise_reference_at_every_length_and_alignment() {
        let buffer: Vec<u8> = (0..300u32).map(|i| (i * 31 + 7) as u8).collect();
        let lengths: &[usize] = if cfg!(miri) {
            &[0, 1, 7, 8, 9, 15, 16, 17, 64]
        } else {
            &[
                0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 100, 255, 256,
                257, 290,
            ]
        };
        for &length in lengths {
            for start in 0..8 {
                let data = &buffer[start..start + length];
                let expected = reference(data);
                assert_eq!(append_software(0, data), expected, "software, len {length}");
                if let Some(hw) = append_hardware(0, data) {
                    assert_eq!(hw, expected, "hardware, len {length}");
                }
            }
        }
    }

    #[test]
    fn append_continues_a_checksum() {
        let data = b"The quick brown fox jumps over the lazy dog";
        for split in 0..=data.len() {
            let (a, b) = data.split_at(split);
            assert_eq!(append(crc32c(a), b), crc32c(data));
            assert_eq!(append_software(append_software(0, a), b), crc32c(data));
        }
    }
}
