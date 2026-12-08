//! The x86-64 tiers: SSE4.2 (128-bit), AVX2 (256-bit) and AVX-512 F/BW/VL (512-bit), written with `std::arch`
//! intrinsics. Every function carries its tier's `#[target_feature]`; the dispatcher (`super::dispatch`) calls
//! them only after `Tier::require` has confirmed the CPU has the features.
//!
//! - Unsigned integer comparisons on SSE4.2 and AVX2 flip the sign bit of both sides and use the signed
//!   comparison; AVX-512 has unsigned comparisons. Float comparisons use the ordered predicates (false when either
//!   side is NaN), and the shared kernel bodies (`super::kernels`) build the total order from them.
//! - `compress` writes whole vectors past the elements it keeps, so its callers give it room for 64 more.
//! - Prefix sums scan within each 128-bit lane with byte shifts, carry across lanes, then add the running carry.
//!   The running carry advances by the block's own total, which does not depend on it, so the loop-carried
//!   dependency is a single vector add.

/// The tail of a wrapping prefix sum after `done` elements were written by a vector loop.
macro_rules! scalar_tail {
    ($input:ident, $out:ident, $done:expr, $exclusive:ident) => {{
        let done = $done;
        let mut acc = if done == 0 {
            0
        } else if $exclusive {
            $out[done - 1].wrapping_add($input[done - 1])
        } else {
            $out[done - 1]
        };
        for (x, o) in $input[done..].iter().zip($out[done..].iter_mut()) {
            acc = acc.wrapping_add(*x);
            *o = if $exclusive {
                acc.wrapping_sub(*x)
            } else {
                acc
            };
        }
    }};
}

/// The shared compression tables and the in-lane "broadcast the last element" `pshufb` controls.
mod luts {
    pub use crate::simd::luts::{LUT4, LUT8};

    /// In-lane "broadcast the last element" `pshufb` controls for 1-, 2-, 4- and 8-byte elements.
    pub const LAST8: [u8; 16] = [15; 16];
    pub const LAST16: [u8; 16] = [
        14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15, 14, 15,
    ];
    pub const LAST32: [u8; 16] = [
        12, 13, 14, 15, 12, 13, 14, 15, 12, 13, 14, 15, 12, 13, 14, 15,
    ];
    pub const LAST64: [u8; 16] = [8, 9, 10, 11, 12, 13, 14, 15, 8, 9, 10, 11, 12, 13, 14, 15];
}

pub mod sse {
    use core::arch::x86_64::*;

    #[target_feature(enable = "sse4.2")]
    #[inline]
    fn mand(a: __m128i, b: __m128i) -> __m128i {
        _mm_and_si128(a, b)
    }
    #[target_feature(enable = "sse4.2")]
    #[inline]
    fn mor(a: __m128i, b: __m128i) -> __m128i {
        _mm_or_si128(a, b)
    }
    #[target_feature(enable = "sse4.2")]
    #[inline]
    fn mandnot(a: __m128i, b: __m128i) -> __m128i {
        _mm_andnot_si128(b, a)
    }
    #[target_feature(enable = "sse4.2")]
    #[inline]
    fn mnot(a: __m128i) -> __m128i {
        _mm_xor_si128(a, _mm_set1_epi32(-1))
    }
    #[target_feature(enable = "sse4.2")]
    #[inline]
    fn bits8(m: __m128i) -> u64 {
        _mm_movemask_epi8(m) as u32 as u64
    }
    #[target_feature(enable = "sse4.2")]
    #[inline]
    fn bits16(m: __m128i) -> u64 {
        (_mm_movemask_epi8(_mm_packs_epi16(m, _mm_setzero_si128())) as u32 & 0xFF) as u64
    }
    #[target_feature(enable = "sse4.2")]
    #[inline]
    fn bits32(m: __m128i) -> u64 {
        _mm_movemask_ps(_mm_castsi128_ps(m)) as u32 as u64
    }
    #[target_feature(enable = "sse4.2")]
    #[inline]
    fn bits64(m: __m128i) -> u64 {
        _mm_movemask_pd(_mm_castsi128_pd(m)) as u32 as u64
    }

    macro_rules! int {
        ($m:ident, $e:ty, $n:literal, $set1:ident, $st:ty, $eq:ident, $gt:ident, $flip:expr, $bits:ident) => {
            pub mod $m {
                use super::{mand as and, mandnot as andnot, mnot as not, mor as or};
                use core::arch::x86_64::*;
                type E = $e;
                type V = __m128i;
                type M = __m128i;
                const N: usize = $n;
                const FLOAT: bool = false;

                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn load(p: &[E; N]) -> V {
                    // SAFETY: `p` holds N elements, 16 readable bytes; `loadu` has no alignment requirement.
                    unsafe { _mm_loadu_si128(p.as_ptr().cast()) }
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn splat(x: E) -> V {
                    $set1(x as $st)
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn eq(a: V, b: V) -> M {
                    $eq(a, b)
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn lt(a: V, b: V) -> M {
                    let f = $set1($flip as $st);
                    $gt(_mm_xor_si128(b, f), _mm_xor_si128(a, f))
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn le(a: V, b: V) -> M {
                    not(lt(b, a))
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn nan(_a: V) -> M {
                    _mm_setzero_si128()
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn bits(m: M) -> u64 {
                    super::$bits(m)
                }
                crate::simd::kernels::cmp_kernels!("sse4.2");
            }
        };
    }

    int!(
        i8,
        i8,
        16,
        _mm_set1_epi8,
        i8,
        _mm_cmpeq_epi8,
        _mm_cmpgt_epi8,
        0i8,
        bits8
    );
    int!(
        u8,
        u8,
        16,
        _mm_set1_epi8,
        i8,
        _mm_cmpeq_epi8,
        _mm_cmpgt_epi8,
        0x80u8,
        bits8
    );
    int!(
        i16,
        i16,
        8,
        _mm_set1_epi16,
        i16,
        _mm_cmpeq_epi16,
        _mm_cmpgt_epi16,
        0i16,
        bits16
    );
    int!(
        u16,
        u16,
        8,
        _mm_set1_epi16,
        i16,
        _mm_cmpeq_epi16,
        _mm_cmpgt_epi16,
        0x8000u16,
        bits16
    );
    int!(
        i32,
        i32,
        4,
        _mm_set1_epi32,
        i32,
        _mm_cmpeq_epi32,
        _mm_cmpgt_epi32,
        0i32,
        bits32
    );
    int!(
        u32,
        u32,
        4,
        _mm_set1_epi32,
        i32,
        _mm_cmpeq_epi32,
        _mm_cmpgt_epi32,
        0x8000_0000u32,
        bits32
    );
    int!(
        i64,
        i64,
        2,
        _mm_set1_epi64x,
        i64,
        _mm_cmpeq_epi64,
        _mm_cmpgt_epi64,
        0i64,
        bits64
    );
    int!(
        u64,
        u64,
        2,
        _mm_set1_epi64x,
        i64,
        _mm_cmpeq_epi64,
        _mm_cmpgt_epi64,
        1u64 << 63,
        bits64
    );

    macro_rules! float {
        ($m:ident, $e:ty, $n:literal, $v:ty, $load:ident, $set1:ident, $eqf:ident, $ltf:ident, $lef:ident,
         $unord:ident, $to:ident, $bits:ident) => {
            pub mod $m {
                use super::{mand as and, mandnot as andnot, mnot as not, mor as or};
                use core::arch::x86_64::*;
                type E = $e;
                type V = $v;
                type M = __m128i;
                const N: usize = $n;
                const FLOAT: bool = true;

                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn load(p: &[E; N]) -> V {
                    // SAFETY: `p` holds N elements, 16 readable bytes; `loadu` has no alignment requirement.
                    unsafe { $load(p.as_ptr()) }
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn splat(x: E) -> V {
                    $set1(x)
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn eq(a: V, b: V) -> M {
                    $to($eqf(a, b))
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn lt(a: V, b: V) -> M {
                    $to($ltf(a, b))
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn le(a: V, b: V) -> M {
                    $to($lef(a, b))
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn nan(a: V) -> M {
                    $to($unord(a, a))
                }
                #[target_feature(enable = "sse4.2")]
                #[inline]
                fn bits(m: M) -> u64 {
                    super::$bits(m)
                }
                crate::simd::kernels::cmp_kernels!("sse4.2");
            }
        };
    }

    float!(
        f32,
        f32,
        4,
        __m128,
        _mm_loadu_ps,
        _mm_set1_ps,
        _mm_cmpeq_ps,
        _mm_cmplt_ps,
        _mm_cmple_ps,
        _mm_cmpunord_ps,
        _mm_castps_si128,
        bits32
    );
    float!(
        f64,
        f64,
        2,
        __m128d,
        _mm_loadu_pd,
        _mm_set1_pd,
        _mm_cmpeq_pd,
        _mm_cmplt_pd,
        _mm_cmple_pd,
        _mm_cmpunord_pd,
        _mm_castpd_si128,
        bits64
    );

    /// Writes the elements of `src` whose bit in `mask` is set to `dst`, in order; returns how many.
    ///
    /// # Safety
    ///
    /// `dst` is valid for `mask.count_ones() + SLACK` `u32` writes: whole 4-lane vectors are stored, so up to 4
    /// lanes past the last kept element are written (with garbage).
    #[target_feature(enable = "sse4.2")]
    pub unsafe fn compress(src: &[u32; 64], mask: u64, dst: *mut u32) -> usize {
        let mut at = 0;
        for (k, part) in src.as_chunks::<4>().0.iter().enumerate() {
            let m = ((mask >> (4 * k)) & 0xF) as usize;
            // SAFETY: `part` and `LUT4[m]` are 16 readable bytes. `at` counts the elements kept before this step,
            // so the 4-lane store ends at most 4 lanes past the last kept element, inside the caller's room.
            unsafe {
                let v = _mm_loadu_si128(part.as_ptr().cast());
                let c = _mm_loadu_si128(super::luts::LUT4[m].as_ptr().cast());
                _mm_storeu_si128(dst.add(at).cast(), _mm_shuffle_epi8(v, c));
            }
            at += m.count_ones() as usize;
        }
        at
    }

    /// Writes `first + i` for every set bit `i` of the bitmask `words` to `dst`, in order; returns how many. Each
    /// nibble adds its in-nibble positions (the first 4 lanes of `LUT8`) to a running base.
    ///
    /// # Safety
    ///
    /// `dst` is valid for (the number of set bits) + `SLACK` `u32` writes.
    #[target_feature(enable = "sse4.2")]
    pub unsafe fn positions(words: &[u64], first: u32, dst: *mut u32) -> usize {
        let mut at = 0;
        let mut base = _mm_set1_epi32(first as i32);
        let four = _mm_set1_epi32(4);
        let sixty_four = _mm_set1_epi32(64);
        for &w in words {
            if w == 0 {
                base = _mm_add_epi32(base, sixty_four);
                continue;
            }
            for k in 0..16 {
                let m = ((w >> (4 * k)) & 0xF) as usize;
                // SAFETY: `LUT8[m]` is 32 readable bytes; the 4-lane store ends at most 4 lanes past the last
                // position written, inside the caller's room.
                unsafe {
                    let idx = _mm_loadu_si128(super::luts::LUT8[m].as_ptr().cast());
                    _mm_storeu_si128(dst.add(at).cast(), _mm_add_epi32(idx, base));
                }
                at += m.count_ones() as usize;
                base = _mm_add_epi32(base, four);
            }
        }
        at
    }

    macro_rules! prefix {
        ($name:ident, $e:ty, $add:ident, $sub:ident, [$($k:literal),*], $last:ident) => {
            /// Wrapping prefix sum of `input` into `out` (same length): inclusive, or exclusive.
            #[target_feature(enable = "sse4.2")]
            pub fn $name(input: &[$e], out: &mut [$e], exclusive: bool) {
                assert_eq!(input.len(), out.len());
                const N: usize = 16 / size_of::<$e>();
                // SAFETY: the table is 16 readable bytes.
                let last = unsafe { _mm_loadu_si128(super::luts::$last.as_ptr().cast()) };
                let mut carry = _mm_setzero_si128();
                let chunks = input.len() / N;
                for (c, o) in input.as_chunks::<N>().0.iter().zip(out.as_chunks_mut::<N>().0.iter_mut()) {
                    // SAFETY: `c` and `o` are N elements, 16 bytes each, with no alignment requirement.
                    let v = unsafe { _mm_loadu_si128(c.as_ptr().cast()) };
                    let mut x = v;
                    $(x = $add(x, _mm_slli_si128::<$k>(x));)*
                    // The block's own total does not depend on the carry, so the carry chain is one add.
                    let total = _mm_shuffle_epi8(x, last);
                    x = $add(x, carry);
                    carry = $add(carry, total);
                    let r = if exclusive { $sub(x, v) } else { x };
                    // SAFETY: as above.
                    unsafe { _mm_storeu_si128(o.as_mut_ptr().cast(), r) };
                }
                scalar_tail!(input, out, chunks * N, exclusive);
            }
        };
    }

    prefix!(
        prefix_u8,
        u8,
        _mm_add_epi8,
        _mm_sub_epi8,
        [1, 2, 4, 8],
        LAST8
    );
    prefix!(
        prefix_u16,
        u16,
        _mm_add_epi16,
        _mm_sub_epi16,
        [2, 4, 8],
        LAST16
    );
    prefix!(
        prefix_u32,
        u32,
        _mm_add_epi32,
        _mm_sub_epi32,
        [4, 8],
        LAST32
    );
    prefix!(prefix_u64, u64, _mm_add_epi64, _mm_sub_epi64, [8], LAST64);
}

pub mod avx2 {
    use core::arch::x86_64::*;

    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[inline]
    fn mand(a: __m256i, b: __m256i) -> __m256i {
        _mm256_and_si256(a, b)
    }
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[inline]
    fn mor(a: __m256i, b: __m256i) -> __m256i {
        _mm256_or_si256(a, b)
    }
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[inline]
    fn mandnot(a: __m256i, b: __m256i) -> __m256i {
        _mm256_andnot_si256(b, a)
    }
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[inline]
    fn mnot(a: __m256i) -> __m256i {
        _mm256_xor_si256(a, _mm256_set1_epi32(-1))
    }
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[inline]
    fn bits8(m: __m256i) -> u64 {
        _mm256_movemask_epi8(m) as u32 as u64
    }
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[inline]
    fn bits16(m: __m256i) -> u64 {
        // Packing puts lanes 0-7 in bytes 0-7 and lanes 8-15 in bytes 16-23.
        let x = _mm256_movemask_epi8(_mm256_packs_epi16(m, _mm256_setzero_si256())) as u32;
        ((x & 0xFF) | ((x >> 8) & 0xFF00)) as u64
    }
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[inline]
    fn bits32(m: __m256i) -> u64 {
        _mm256_movemask_ps(_mm256_castsi256_ps(m)) as u32 as u64
    }
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[inline]
    fn bits64(m: __m256i) -> u64 {
        _mm256_movemask_pd(_mm256_castsi256_pd(m)) as u32 as u64
    }

    macro_rules! int {
        ($m:ident, $e:ty, $n:literal, $set1:ident, $st:ty, $eq:ident, $gt:ident, $flip:expr, $bits:ident) => {
            pub mod $m {
                use super::{mand as and, mandnot as andnot, mnot as not, mor as or};
                use core::arch::x86_64::*;
                type E = $e;
                type V = __m256i;
                type M = __m256i;
                const N: usize = $n;
                const FLOAT: bool = false;

                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn load(p: &[E; N]) -> V {
                    // SAFETY: `p` holds N elements, 32 readable bytes; `loadu` has no alignment requirement.
                    unsafe { _mm256_loadu_si256(p.as_ptr().cast()) }
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn splat(x: E) -> V {
                    $set1(x as $st)
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn eq(a: V, b: V) -> M {
                    $eq(a, b)
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn lt(a: V, b: V) -> M {
                    let f = $set1($flip as $st);
                    $gt(_mm256_xor_si256(b, f), _mm256_xor_si256(a, f))
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn le(a: V, b: V) -> M {
                    not(lt(b, a))
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn nan(_a: V) -> M {
                    _mm256_setzero_si256()
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn bits(m: M) -> u64 {
                    super::$bits(m)
                }
                crate::simd::kernels::cmp_kernels!("avx2,bmi1,bmi2,popcnt");
            }
        };
    }

    int!(
        i8,
        i8,
        32,
        _mm256_set1_epi8,
        i8,
        _mm256_cmpeq_epi8,
        _mm256_cmpgt_epi8,
        0i8,
        bits8
    );
    int!(
        u8,
        u8,
        32,
        _mm256_set1_epi8,
        i8,
        _mm256_cmpeq_epi8,
        _mm256_cmpgt_epi8,
        0x80u8,
        bits8
    );
    int!(
        i16,
        i16,
        16,
        _mm256_set1_epi16,
        i16,
        _mm256_cmpeq_epi16,
        _mm256_cmpgt_epi16,
        0i16,
        bits16
    );
    int!(
        u16,
        u16,
        16,
        _mm256_set1_epi16,
        i16,
        _mm256_cmpeq_epi16,
        _mm256_cmpgt_epi16,
        0x8000u16,
        bits16
    );
    int!(
        i32,
        i32,
        8,
        _mm256_set1_epi32,
        i32,
        _mm256_cmpeq_epi32,
        _mm256_cmpgt_epi32,
        0i32,
        bits32
    );
    int!(
        u32,
        u32,
        8,
        _mm256_set1_epi32,
        i32,
        _mm256_cmpeq_epi32,
        _mm256_cmpgt_epi32,
        0x8000_0000u32,
        bits32
    );
    int!(
        i64,
        i64,
        4,
        _mm256_set1_epi64x,
        i64,
        _mm256_cmpeq_epi64,
        _mm256_cmpgt_epi64,
        0i64,
        bits64
    );
    int!(
        u64,
        u64,
        4,
        _mm256_set1_epi64x,
        i64,
        _mm256_cmpeq_epi64,
        _mm256_cmpgt_epi64,
        1u64 << 63,
        bits64
    );

    macro_rules! float {
        ($m:ident, $e:ty, $n:literal, $v:ty, $load:ident, $set1:ident, $cmp:ident, $to:ident, $bits:ident) => {
            pub mod $m {
                use super::{mand as and, mandnot as andnot, mnot as not, mor as or};
                use core::arch::x86_64::*;
                type E = $e;
                type V = $v;
                type M = __m256i;
                const N: usize = $n;
                const FLOAT: bool = true;

                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn load(p: &[E; N]) -> V {
                    // SAFETY: `p` holds N elements, 32 readable bytes; `loadu` has no alignment requirement.
                    unsafe { $load(p.as_ptr()) }
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn splat(x: E) -> V {
                    $set1(x)
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn eq(a: V, b: V) -> M {
                    $to($cmp::<_CMP_EQ_OQ>(a, b))
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn lt(a: V, b: V) -> M {
                    $to($cmp::<_CMP_LT_OQ>(a, b))
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn le(a: V, b: V) -> M {
                    $to($cmp::<_CMP_LE_OQ>(a, b))
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn nan(a: V) -> M {
                    $to($cmp::<_CMP_UNORD_Q>(a, a))
                }
                #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn bits(m: M) -> u64 {
                    super::$bits(m)
                }
                crate::simd::kernels::cmp_kernels!("avx2,bmi1,bmi2,popcnt");
            }
        };
    }

    float!(
        f32,
        f32,
        8,
        __m256,
        _mm256_loadu_ps,
        _mm256_set1_ps,
        _mm256_cmp_ps,
        _mm256_castps_si256,
        bits32
    );
    float!(
        f64,
        f64,
        4,
        __m256d,
        _mm256_loadu_pd,
        _mm256_set1_pd,
        _mm256_cmp_pd,
        _mm256_castpd_si256,
        bits64
    );

    /// As `sse::compress`, 8 lanes at a time with `vpermd`.
    ///
    /// # Safety
    ///
    /// As `sse::compress` (up to 8 lanes written past the last kept element).
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    pub unsafe fn compress(src: &[u32; 64], mask: u64, dst: *mut u32) -> usize {
        let mut at = 0;
        for (k, part) in src.as_chunks::<8>().0.iter().enumerate() {
            let m = ((mask >> (8 * k)) & 0xFF) as usize;
            // SAFETY: `part` and `LUT8[m]` are 32 readable bytes; the 8-lane store ends at most 8 lanes past the
            // last kept element, inside the caller's room.
            unsafe {
                let v = _mm256_loadu_si256(part.as_ptr().cast());
                let c = _mm256_loadu_si256(super::luts::LUT8[m].as_ptr().cast());
                _mm256_storeu_si256(dst.add(at).cast(), _mm256_permutevar8x32_epi32(v, c));
            }
            at += m.count_ones() as usize;
        }
        at
    }

    /// As `sse::positions`, a byte at a time: `LUT8[byte]` plus the running base.
    ///
    /// # Safety
    ///
    /// As `sse::positions`.
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    pub unsafe fn positions(words: &[u64], first: u32, dst: *mut u32) -> usize {
        let mut at = 0;
        let mut base = _mm256_set1_epi32(first as i32);
        let eight = _mm256_set1_epi32(8);
        let sixty_four = _mm256_set1_epi32(64);
        for &w in words {
            if w == 0 {
                base = _mm256_add_epi32(base, sixty_four);
                continue;
            }
            for k in 0..8 {
                let m = ((w >> (8 * k)) & 0xFF) as usize;
                // SAFETY: `LUT8[m]` is 32 readable bytes; the 8-lane store ends at most 8 lanes past the last
                // position written, inside the caller's room.
                unsafe {
                    let idx = _mm256_loadu_si256(super::luts::LUT8[m].as_ptr().cast());
                    _mm256_storeu_si256(dst.add(at).cast(), _mm256_add_epi32(idx, base));
                }
                at += m.count_ones() as usize;
                base = _mm256_add_epi32(base, eight);
            }
        }
        at
    }

    macro_rules! gather {
        ($name:ident, $e:ty, $n:literal, $load_idx:ident, $gather:ident, $g:ty, $store:ident) => {
            /// `out[i] = values[rows[i]]` with the hardware gather.
            ///
            /// # Safety
            ///
            /// Every row number is below `values.len()`, `values.len() <= i32::MAX as usize` (the instruction
            /// takes signed 32-bit offsets), `rows.len() == out.len()`, and the CPU has AVX2.
            #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
            pub unsafe fn $name(values: &[$e], rows: &[u32], out: &mut [$e]) {
                let chunks = rows.len() / $n;
                for (r, o) in rows.as_chunks::<$n>().0.iter().zip(out.as_chunks_mut::<$n>().0.iter_mut()) {
                    // SAFETY: `r` holds $n readable u32 values and `o` $n writable elements. The caller guarantees
                    // every offset is a valid, non-negative index into `values`, so every lane reads inside it.
                    unsafe {
                        let idx = $load_idx(r.as_ptr().cast());
                        let g = $gather::<{ size_of::<$e>() as i32 }>(values.as_ptr().cast::<$g>(), idx);
                        $store(o.as_mut_ptr().cast(), g);
                    }
                }
                for (r, o) in rows[chunks * $n..].iter().zip(out[chunks * $n..].iter_mut()) {
                    // SAFETY: the caller guarantees every row number is below `values.len()`.
                    *o = unsafe { *values.get_unchecked(*r as usize) };
                }
            }
        };
    }

    gather!(
        gather32,
        u32,
        8,
        _mm256_loadu_si256,
        _mm256_i32gather_epi32,
        i32,
        _mm256_storeu_si256
    );
    gather!(
        gather64,
        u64,
        4,
        _mm_loadu_si128,
        _mm256_i32gather_epi64,
        i64,
        _mm256_storeu_si256
    );

    macro_rules! prefix {
        ($name:ident, $e:ty, $add:ident, $sub:ident, [$($k:literal),*], $last:ident) => {
            /// Wrapping prefix sum of `input` into `out` (same length): inclusive, or exclusive.
            #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
            pub fn $name(input: &[$e], out: &mut [$e], exclusive: bool) {
                assert_eq!(input.len(), out.len());
                const N: usize = 32 / size_of::<$e>();
                // SAFETY: the table is 16 readable bytes.
                let last = _mm256_broadcastsi128_si256(unsafe {
                    _mm_loadu_si128(super::luts::$last.as_ptr().cast())
                });
                let mut carry = _mm256_setzero_si256();
                let chunks = input.len() / N;
                for (c, o) in input.as_chunks::<N>().0.iter().zip(out.as_chunks_mut::<N>().0.iter_mut()) {
                    // SAFETY: `c` and `o` are N elements, 32 bytes each, with no alignment requirement.
                    let v = unsafe { _mm256_loadu_si256(c.as_ptr().cast()) };
                    let mut x = v;
                    $(x = $add(x, _mm256_slli_si256::<$k>(x));)*
                    // Add the low lane's total to every element of the high lane.
                    let t = _mm256_shuffle_epi8(x, last);
                    x = $add(x, _mm256_permute2x128_si256::<0x08>(t, t));
                    // The block's own total does not depend on the carry, so the carry chain is one add.
                    let total = _mm256_permute4x64_epi64::<0xFF>(_mm256_shuffle_epi8(x, last));
                    x = $add(x, carry);
                    carry = $add(carry, total);
                    let r = if exclusive { $sub(x, v) } else { x };
                    // SAFETY: as above.
                    unsafe { _mm256_storeu_si256(o.as_mut_ptr().cast(), r) };
                }
                scalar_tail!(input, out, chunks * N, exclusive);
            }
        };
    }

    prefix!(
        prefix_u8,
        u8,
        _mm256_add_epi8,
        _mm256_sub_epi8,
        [1, 2, 4, 8],
        LAST8
    );
    prefix!(
        prefix_u16,
        u16,
        _mm256_add_epi16,
        _mm256_sub_epi16,
        [2, 4, 8],
        LAST16
    );
    prefix!(
        prefix_u32,
        u32,
        _mm256_add_epi32,
        _mm256_sub_epi32,
        [4, 8],
        LAST32
    );
    prefix!(
        prefix_u64,
        u64,
        _mm256_add_epi64,
        _mm256_sub_epi64,
        [8],
        LAST64
    );
}

pub mod avx512 {
    use core::arch::x86_64::*;

    macro_rules! masks {
        () => {
            const FULL: u64 = if N == 64 { u64::MAX } else { (1u64 << N) - 1 };
            #[inline(always)]
            fn and(a: M, b: M) -> M {
                a & b
            }
            #[inline(always)]
            fn or(a: M, b: M) -> M {
                a | b
            }
            #[inline(always)]
            fn andnot(a: M, b: M) -> M {
                a & !b
            }
            #[inline(always)]
            fn not(a: M) -> M {
                !a & FULL
            }
            #[inline(always)]
            fn bits(m: M) -> u64 {
                m
            }
        };
    }

    macro_rules! int {
        ($m:ident, $e:ty, $n:literal, $set1:ident, $st:ty, $eq:ident, $lt:ident, $le:ident) => {
            pub mod $m {
                use core::arch::x86_64::*;
                type E = $e;
                type V = __m512i;
                type M = u64;
                const N: usize = $n;
                const FLOAT: bool = false;
                masks!();

                #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn load(p: &[E; N]) -> V {
                    // SAFETY: `p` holds N elements, 64 readable bytes; `loadu` has no alignment requirement.
                    unsafe { _mm512_loadu_si512(p.as_ptr().cast()) }
                }
                #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn splat(x: E) -> V {
                    $set1(x as $st)
                }
                #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn eq(a: V, b: V) -> M {
                    $eq(a, b) as u64
                }
                #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn lt(a: V, b: V) -> M {
                    $lt(a, b) as u64
                }
                #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn le(a: V, b: V) -> M {
                    $le(a, b) as u64
                }
                #[inline(always)]
                fn nan(_a: V) -> M {
                    0
                }
                crate::simd::kernels::cmp_kernels!("avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt");
            }
        };
    }

    int!(
        i8,
        i8,
        64,
        _mm512_set1_epi8,
        i8,
        _mm512_cmpeq_epi8_mask,
        _mm512_cmplt_epi8_mask,
        _mm512_cmple_epi8_mask
    );
    int!(
        u8,
        u8,
        64,
        _mm512_set1_epi8,
        i8,
        _mm512_cmpeq_epu8_mask,
        _mm512_cmplt_epu8_mask,
        _mm512_cmple_epu8_mask
    );
    int!(
        i16,
        i16,
        32,
        _mm512_set1_epi16,
        i16,
        _mm512_cmpeq_epi16_mask,
        _mm512_cmplt_epi16_mask,
        _mm512_cmple_epi16_mask
    );
    int!(
        u16,
        u16,
        32,
        _mm512_set1_epi16,
        i16,
        _mm512_cmpeq_epu16_mask,
        _mm512_cmplt_epu16_mask,
        _mm512_cmple_epu16_mask
    );
    int!(
        i32,
        i32,
        16,
        _mm512_set1_epi32,
        i32,
        _mm512_cmpeq_epi32_mask,
        _mm512_cmplt_epi32_mask,
        _mm512_cmple_epi32_mask
    );
    int!(
        u32,
        u32,
        16,
        _mm512_set1_epi32,
        i32,
        _mm512_cmpeq_epu32_mask,
        _mm512_cmplt_epu32_mask,
        _mm512_cmple_epu32_mask
    );
    int!(
        i64,
        i64,
        8,
        _mm512_set1_epi64,
        i64,
        _mm512_cmpeq_epi64_mask,
        _mm512_cmplt_epi64_mask,
        _mm512_cmple_epi64_mask
    );
    int!(
        u64,
        u64,
        8,
        _mm512_set1_epi64,
        i64,
        _mm512_cmpeq_epu64_mask,
        _mm512_cmplt_epu64_mask,
        _mm512_cmple_epu64_mask
    );

    macro_rules! float {
        ($m:ident, $e:ty, $n:literal, $v:ty, $load:ident, $set1:ident, $cmp:ident) => {
            pub mod $m {
                use core::arch::x86_64::*;
                type E = $e;
                type V = $v;
                type M = u64;
                const N: usize = $n;
                const FLOAT: bool = true;
                masks!();

                #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn load(p: &[E; N]) -> V {
                    // SAFETY: `p` holds N elements, 64 readable bytes; `loadu` has no alignment requirement.
                    unsafe { $load(p.as_ptr()) }
                }
                #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn splat(x: E) -> V {
                    $set1(x)
                }
                #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn eq(a: V, b: V) -> M {
                    $cmp::<_CMP_EQ_OQ>(a, b) as u64
                }
                #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn lt(a: V, b: V) -> M {
                    $cmp::<_CMP_LT_OQ>(a, b) as u64
                }
                #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn le(a: V, b: V) -> M {
                    $cmp::<_CMP_LE_OQ>(a, b) as u64
                }
                #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
                #[inline]
                fn nan(a: V) -> M {
                    $cmp::<_CMP_UNORD_Q>(a, a) as u64
                }
                crate::simd::kernels::cmp_kernels!("avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt");
            }
        };
    }

    float!(
        f32,
        f32,
        16,
        __m512,
        _mm512_loadu_ps,
        _mm512_set1_ps,
        _mm512_cmp_ps_mask
    );
    float!(
        f64,
        f64,
        8,
        __m512d,
        _mm512_loadu_pd,
        _mm512_set1_pd,
        _mm512_cmp_pd_mask
    );

    /// As `sse::compress`, 16 lanes at a time with `vpcompressd`.
    ///
    /// # Safety
    ///
    /// As `sse::compress` (up to 16 lanes written past the last kept element).
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
    pub unsafe fn compress(src: &[u32; 64], mask: u64, dst: *mut u32) -> usize {
        let mut at = 0;
        for (k, part) in src.as_chunks::<16>().0.iter().enumerate() {
            let m = ((mask >> (16 * k)) & 0xFFFF) as u16;
            // SAFETY: `part` is 64 readable bytes; the 16-lane store ends at most 16 lanes past the last kept
            // element, inside the caller's room.
            unsafe {
                let v = _mm512_loadu_si512(part.as_ptr().cast());
                _mm512_storeu_si512(dst.add(at).cast(), _mm512_maskz_compress_epi32(m, v));
            }
            at += m.count_ones() as usize;
        }
        at
    }

    /// As `sse::positions`, 16 bits at a time: the lane numbers plus the running base, compressed by the bits.
    ///
    /// # Safety
    ///
    /// As `sse::positions`.
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
    pub unsafe fn positions(words: &[u64], first: u32, dst: *mut u32) -> usize {
        let mut at = 0;
        let mut base = _mm512_add_epi32(
            _mm512_set1_epi32(first as i32),
            _mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15),
        );
        let sixteen = _mm512_set1_epi32(16);
        let sixty_four = _mm512_set1_epi32(64);
        for &w in words {
            if w == 0 {
                base = _mm512_add_epi32(base, sixty_four);
                continue;
            }
            for k in 0..4 {
                let m = ((w >> (16 * k)) & 0xFFFF) as u16;
                // SAFETY: the 16-lane store ends at most 16 lanes past the last position written, inside the
                // caller's room.
                unsafe {
                    _mm512_storeu_si512(dst.add(at).cast(), _mm512_maskz_compress_epi32(m, base));
                }
                at += m.count_ones() as usize;
                base = _mm512_add_epi32(base, sixteen);
            }
        }
        at
    }

    /// `out[i] = values[rows[i]]` for 32-bit elements with the hardware gather.
    ///
    /// # Safety
    ///
    /// Every row number is below `values.len()`, `values.len() <= i32::MAX as usize`, `rows.len() == out.len()`,
    /// and the CPU has AVX-512 F.
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
    pub unsafe fn gather32(values: &[u32], rows: &[u32], out: &mut [u32]) {
        let chunks = rows.len() / 16;
        for (r, o) in rows
            .as_chunks::<16>()
            .0
            .iter()
            .zip(out.as_chunks_mut::<16>().0.iter_mut())
        {
            // SAFETY: `r` holds 16 readable offsets and `o` 16 writable elements; the caller guarantees every
            // offset indexes `values`.
            unsafe {
                let idx = _mm512_loadu_si512(r.as_ptr().cast());
                let g = _mm512_i32gather_epi32::<4>(idx, values.as_ptr().cast());
                _mm512_storeu_si512(o.as_mut_ptr().cast(), g);
            }
        }
        for (r, o) in rows[chunks * 16..]
            .iter()
            .zip(out[chunks * 16..].iter_mut())
        {
            // SAFETY: the caller guarantees every row number is below `values.len()`.
            *o = unsafe { *values.get_unchecked(*r as usize) };
        }
    }

    /// `out[i] = values[rows[i]]` for 64-bit elements with the hardware gather.
    ///
    /// # Safety
    ///
    /// As [`gather32`].
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
    pub unsafe fn gather64(values: &[u64], rows: &[u32], out: &mut [u64]) {
        let chunks = rows.len() / 8;
        for (r, o) in rows
            .as_chunks::<8>()
            .0
            .iter()
            .zip(out.as_chunks_mut::<8>().0.iter_mut())
        {
            // SAFETY: `r` holds 8 readable offsets (32 bytes) and `o` 8 writable elements; the caller guarantees
            // every offset indexes `values`.
            unsafe {
                let idx = _mm256_loadu_si256(r.as_ptr().cast());
                let g = _mm512_i32gather_epi64::<8>(idx, values.as_ptr().cast());
                _mm512_storeu_si512(o.as_mut_ptr().cast(), g);
            }
        }
        for (r, o) in rows[chunks * 8..].iter().zip(out[chunks * 8..].iter_mut()) {
            // SAFETY: the caller guarantees every row number is below `values.len()`.
            *o = unsafe { *values.get_unchecked(*r as usize) };
        }
    }

    macro_rules! prefix {
        ($name:ident, $e:ty, $add:ident, $sub:ident, [$($k:literal),*], $last:ident) => {
            /// Wrapping prefix sum of `input` into `out` (same length): inclusive, or exclusive.
            #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx2,bmi1,bmi2,popcnt")]
            pub fn $name(input: &[$e], out: &mut [$e], exclusive: bool) {
                assert_eq!(input.len(), out.len());
                const N: usize = 64 / size_of::<$e>();
                // SAFETY: the table is 16 readable bytes.
                let last = _mm512_broadcast_i32x4(unsafe {
                    _mm_loadu_si128(super::luts::$last.as_ptr().cast())
                });
                let mut carry = _mm512_setzero_si512();
                let chunks = input.len() / N;
                for (c, o) in input.as_chunks::<N>().0.iter().zip(out.as_chunks_mut::<N>().0.iter_mut()) {
                    // SAFETY: `c` and `o` are N elements, 64 bytes each, with no alignment requirement.
                    let v = unsafe { _mm512_loadu_si512(c.as_ptr().cast()) };
                    let mut x = v;
                    $(x = $add(x, _mm512_bslli_epi128::<$k>(x));)*
                    // Lane totals t0..t3, then their exclusive scan [0, t0, t0+t1, t0+t1+t2] added to each lane.
                    let t = _mm512_shuffle_epi8(x, last);
                    let a = _mm512_maskz_shuffle_i64x2::<0x90>(0xFC, t, t);
                    let b = $add(a, _mm512_maskz_shuffle_i64x2::<0x90>(0xFC, a, a));
                    let c2 = $add(b, _mm512_maskz_shuffle_i64x2::<0x40>(0xF0, b, b));
                    x = $add(x, c2);
                    // The block's own total does not depend on the carry, so the carry chain is one add.
                    let l = _mm512_shuffle_epi8(x, last);
                    let total = _mm512_shuffle_i64x2::<0xFF>(l, l);
                    x = $add(x, carry);
                    carry = $add(carry, total);
                    let r = if exclusive { $sub(x, v) } else { x };
                    // SAFETY: as above.
                    unsafe { _mm512_storeu_si512(o.as_mut_ptr().cast(), r) };
                }
                scalar_tail!(input, out, chunks * N, exclusive);
            }
        };
    }

    prefix!(
        prefix_u8,
        u8,
        _mm512_add_epi8,
        _mm512_sub_epi8,
        [1, 2, 4, 8],
        LAST8
    );
    prefix!(
        prefix_u16,
        u16,
        _mm512_add_epi16,
        _mm512_sub_epi16,
        [2, 4, 8],
        LAST16
    );
    prefix!(
        prefix_u32,
        u32,
        _mm512_add_epi32,
        _mm512_sub_epi32,
        [4, 8],
        LAST32
    );
    prefix!(
        prefix_u64,
        u64,
        _mm512_add_epi64,
        _mm512_sub_epi64,
        [8],
        LAST64
    );
}
