//! The aarch64 tier: Advanced SIMD (NEON), 128-bit vectors, written with `std::arch` intrinsics. NEON is part of
//! the aarch64 base architecture, so the tier is always available there.
//!
//! - NEON has signed and unsigned comparisons for every width, and ordered float comparisons (false when either
//!   side is NaN). A mask becomes a bitmask by AND-ing each lane with its bit weight and adding the lanes
//!   (`vaddv`), since NEON has no `movemask`.
//! - `compress` uses the shared byte-shuffle table with `tbl`.
//! - Prefix sums shift the vector up by whole lanes with `ext` and add, then add the running carry.

pub mod neon {
    use core::arch::aarch64::*;

    static W8: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    static W16: [u16; 8] = [1, 2, 4, 8, 16, 32, 64, 128];
    static W32: [u32; 4] = [1, 2, 4, 8];
    static W64: [u64; 2] = [1, 2];

    macro_rules! mask_ops {
        ($w:ident, $m:ty, $and:ident, $or:ident, $bic:ident, $dup:ident, $eor:ident) => {
            pub mod $w {
                use core::arch::aarch64::*;
                #[target_feature(enable = "neon")]
                #[inline]
                pub fn and(a: $m, b: $m) -> $m {
                    $and(a, b)
                }
                #[target_feature(enable = "neon")]
                #[inline]
                pub fn or(a: $m, b: $m) -> $m {
                    $or(a, b)
                }
                #[target_feature(enable = "neon")]
                #[inline]
                pub fn andnot(a: $m, b: $m) -> $m {
                    $bic(a, b)
                }
                #[target_feature(enable = "neon")]
                #[inline]
                pub fn not(a: $m) -> $m {
                    $eor(a, $dup(!0))
                }
                #[target_feature(enable = "neon")]
                #[inline]
                pub fn zero() -> $m {
                    $dup(0)
                }
            }
        };
    }

    mask_ops!(
        m8, uint8x16_t, vandq_u8, vorrq_u8, vbicq_u8, vdupq_n_u8, veorq_u8
    );
    mask_ops!(
        m16,
        uint16x8_t,
        vandq_u16,
        vorrq_u16,
        vbicq_u16,
        vdupq_n_u16,
        veorq_u16
    );
    mask_ops!(
        m32,
        uint32x4_t,
        vandq_u32,
        vorrq_u32,
        vbicq_u32,
        vdupq_n_u32,
        veorq_u32
    );
    mask_ops!(
        m64,
        uint64x2_t,
        vandq_u64,
        vorrq_u64,
        vbicq_u64,
        vdupq_n_u64,
        veorq_u64
    );

    #[target_feature(enable = "neon")]
    #[inline]
    fn bits8(m: uint8x16_t) -> u64 {
        // SAFETY: `W8` is 16 readable bytes.
        let x = vandq_u8(m, unsafe { vld1q_u8(W8.as_ptr()) });
        u64::from(vaddv_u8(vget_low_u8(x))) | (u64::from(vaddv_u8(vget_high_u8(x))) << 8)
    }
    #[target_feature(enable = "neon")]
    #[inline]
    fn bits16(m: uint16x8_t) -> u64 {
        // SAFETY: `W16` is 8 readable `u16`.
        u64::from(vaddvq_u16(vandq_u16(m, unsafe { vld1q_u16(W16.as_ptr()) })))
    }
    #[target_feature(enable = "neon")]
    #[inline]
    fn bits32(m: uint32x4_t) -> u64 {
        // SAFETY: `W32` is 4 readable `u32`.
        u64::from(vaddvq_u32(vandq_u32(m, unsafe { vld1q_u32(W32.as_ptr()) })))
    }
    #[target_feature(enable = "neon")]
    #[inline]
    fn bits64(m: uint64x2_t) -> u64 {
        // SAFETY: `W64` is 2 readable `u64`.
        vaddvq_u64(vandq_u64(m, unsafe { vld1q_u64(W64.as_ptr()) }))
    }

    macro_rules! elem {
        ($m:ident, $e:ty, $n:literal, $v:ty, $mt:ty, $ops:ident, $bits:ident, $ld:ident, $dup:ident, $eq:ident,
         $lt:ident, $le:ident, float = $float:literal) => {
            pub mod $m {
                use super::$ops::{and, andnot, not, or, zero};
                use core::arch::aarch64::*;
                type E = $e;
                type V = $v;
                type M = $mt;
                const N: usize = $n;
                const FLOAT: bool = $float;

                #[target_feature(enable = "neon")]
                #[inline]
                fn load(p: &[E; N]) -> V {
                    // SAFETY: `p` holds N elements, 16 readable bytes; `vld1q` has no alignment requirement
                    // beyond the element's.
                    unsafe { $ld(p.as_ptr()) }
                }
                #[target_feature(enable = "neon")]
                #[inline]
                fn splat(x: E) -> V {
                    $dup(x)
                }
                #[target_feature(enable = "neon")]
                #[inline]
                fn eq(a: V, b: V) -> M {
                    $eq(a, b)
                }
                #[target_feature(enable = "neon")]
                #[inline]
                fn lt(a: V, b: V) -> M {
                    $lt(a, b)
                }
                #[target_feature(enable = "neon")]
                #[inline]
                fn le(a: V, b: V) -> M {
                    $le(a, b)
                }
                #[target_feature(enable = "neon")]
                #[inline]
                fn nan(a: V) -> M {
                    if FLOAT { not($eq(a, a)) } else { zero() }
                }
                #[target_feature(enable = "neon")]
                #[inline]
                fn bits(m: M) -> u64 {
                    super::$bits(m)
                }
                crate::simd::kernels::cmp_kernels!("neon");
            }
        };
    }

    elem!(
        i8,
        i8,
        16,
        int8x16_t,
        uint8x16_t,
        m8,
        bits8,
        vld1q_s8,
        vdupq_n_s8,
        vceqq_s8,
        vcltq_s8,
        vcleq_s8,
        float = false
    );
    elem!(
        u8,
        u8,
        16,
        uint8x16_t,
        uint8x16_t,
        m8,
        bits8,
        vld1q_u8,
        vdupq_n_u8,
        vceqq_u8,
        vcltq_u8,
        vcleq_u8,
        float = false
    );
    elem!(
        i16,
        i16,
        8,
        int16x8_t,
        uint16x8_t,
        m16,
        bits16,
        vld1q_s16,
        vdupq_n_s16,
        vceqq_s16,
        vcltq_s16,
        vcleq_s16,
        float = false
    );
    elem!(
        u16,
        u16,
        8,
        uint16x8_t,
        uint16x8_t,
        m16,
        bits16,
        vld1q_u16,
        vdupq_n_u16,
        vceqq_u16,
        vcltq_u16,
        vcleq_u16,
        float = false
    );
    elem!(
        i32,
        i32,
        4,
        int32x4_t,
        uint32x4_t,
        m32,
        bits32,
        vld1q_s32,
        vdupq_n_s32,
        vceqq_s32,
        vcltq_s32,
        vcleq_s32,
        float = false
    );
    elem!(
        u32,
        u32,
        4,
        uint32x4_t,
        uint32x4_t,
        m32,
        bits32,
        vld1q_u32,
        vdupq_n_u32,
        vceqq_u32,
        vcltq_u32,
        vcleq_u32,
        float = false
    );
    elem!(
        i64,
        i64,
        2,
        int64x2_t,
        uint64x2_t,
        m64,
        bits64,
        vld1q_s64,
        vdupq_n_s64,
        vceqq_s64,
        vcltq_s64,
        vcleq_s64,
        float = false
    );
    elem!(
        u64,
        u64,
        2,
        uint64x2_t,
        uint64x2_t,
        m64,
        bits64,
        vld1q_u64,
        vdupq_n_u64,
        vceqq_u64,
        vcltq_u64,
        vcleq_u64,
        float = false
    );
    elem!(
        f32,
        f32,
        4,
        float32x4_t,
        uint32x4_t,
        m32,
        bits32,
        vld1q_f32,
        vdupq_n_f32,
        vceqq_f32,
        vcltq_f32,
        vcleq_f32,
        float = true
    );
    elem!(
        f64,
        f64,
        2,
        float64x2_t,
        uint64x2_t,
        m64,
        bits64,
        vld1q_f64,
        vdupq_n_f64,
        vceqq_f64,
        vcltq_f64,
        vcleq_f64,
        float = true
    );

    /// Writes the elements of `src` whose bit in `mask` is set to `dst`, in order; returns how many.
    ///
    /// # Safety
    ///
    /// `dst` is valid for `mask.count_ones() + SLACK` `u32` writes (up to 4 lanes past the last kept element are
    /// written).
    #[target_feature(enable = "neon")]
    pub unsafe fn compress(src: &[u32; 64], mask: u64, dst: *mut u32) -> usize {
        let mut at = 0;
        for (k, part) in src.as_chunks::<4>().0.iter().enumerate() {
            let m = ((mask >> (4 * k)) & 0xF) as usize;
            // SAFETY: `part` and `LUT4[m]` are 16 readable bytes; the 4-lane store ends at most 4 lanes past the
            // last kept element, inside the caller's room.
            unsafe {
                let v = vld1q_u8(part.as_ptr().cast());
                let c = vld1q_u8(crate::simd::luts::LUT4[m].as_ptr());
                vst1q_u8(dst.add(at).cast(), vqtbl1q_u8(v, c));
            }
            at += m.count_ones() as usize;
        }
        at
    }

    /// Writes `first + i` for every set bit `i` of the bitmask `words` to `dst`, in order; returns how many: each
    /// nibble's in-nibble positions (the first 4 lanes of `LUT8`) plus a running base.
    ///
    /// # Safety
    ///
    /// `dst` is valid for (the number of set bits) + `SLACK` `u32` writes.
    #[target_feature(enable = "neon")]
    pub unsafe fn positions(words: &[u64], first: u32, dst: *mut u32) -> usize {
        let mut at = 0;
        let mut base = vdupq_n_u32(first);
        let four = vdupq_n_u32(4);
        let sixty_four = vdupq_n_u32(64);
        for &w in words {
            if w == 0 {
                base = vaddq_u32(base, sixty_four);
                continue;
            }
            for k in 0..16 {
                let m = ((w >> (4 * k)) & 0xF) as usize;
                // SAFETY: `LUT8[m]` is 32 readable bytes; the 4-lane store ends at most 4 lanes past the last
                // position written, inside the caller's room.
                unsafe {
                    let idx = vld1q_u32(crate::simd::luts::LUT8[m].as_ptr());
                    vst1q_u32(dst.add(at), vaddq_u32(idx, base));
                }
                at += m.count_ones() as usize;
                base = vaddq_u32(base, four);
            }
        }
        at
    }

    macro_rules! prefix {
        ($name:ident, $e:ty, $ld:ident, $st:ident, $dup:ident, $add:ident, $sub:ident, $ext:ident,
         [$($k:literal),*], $lane:ident, $last:literal) => {
            /// Wrapping prefix sum of `input` into `out` (same length): inclusive, or exclusive.
            #[target_feature(enable = "neon")]
            pub fn $name(input: &[$e], out: &mut [$e], exclusive: bool) {
                assert_eq!(input.len(), out.len());
                const N: usize = 16 / size_of::<$e>();
                let z = $dup(0);
                let mut carry = z;
                let chunks = input.len() / N;
                for (c, o) in input.as_chunks::<N>().0.iter().zip(out.as_chunks_mut::<N>().0.iter_mut()) {
                    // SAFETY: `c` and `o` are N elements, 16 bytes each.
                    let v = unsafe { $ld(c.as_ptr()) };
                    let mut x = v;
                    // `ext(z, x, N - s)` is `x` moved up by `s` lanes with zeros below.
                    $(x = $add(x, $ext::<$k>(z, x));)*
                    // The block's own total does not depend on the carry, so the carry chain is one add.
                    let total = $lane::<$last>(x);
                    x = $add(x, carry);
                    carry = $add(carry, total);
                    let r = if exclusive { $sub(x, v) } else { x };
                    // SAFETY: as above.
                    unsafe { $st(o.as_mut_ptr(), r) };
                }
                let done = chunks * N;
                let mut acc: $e = if done == 0 {
                    0
                } else if exclusive {
                    out[done - 1].wrapping_add(input[done - 1])
                } else {
                    out[done - 1]
                };
                for (x, o) in input[done..].iter().zip(out[done..].iter_mut()) {
                    acc = acc.wrapping_add(*x);
                    *o = if exclusive { acc.wrapping_sub(*x) } else { acc };
                }
            }
        };
    }

    prefix!(
        prefix_u8,
        u8,
        vld1q_u8,
        vst1q_u8,
        vdupq_n_u8,
        vaddq_u8,
        vsubq_u8,
        vextq_u8,
        [15, 14, 12, 8],
        vdupq_laneq_u8,
        15
    );
    prefix!(
        prefix_u16,
        u16,
        vld1q_u16,
        vst1q_u16,
        vdupq_n_u16,
        vaddq_u16,
        vsubq_u16,
        vextq_u16,
        [7, 6, 4],
        vdupq_laneq_u16,
        7
    );
    prefix!(
        prefix_u32,
        u32,
        vld1q_u32,
        vst1q_u32,
        vdupq_n_u32,
        vaddq_u32,
        vsubq_u32,
        vextq_u32,
        [3, 2],
        vdupq_laneq_u32,
        3
    );
    prefix!(
        prefix_u64,
        u64,
        vld1q_u64,
        vst1q_u64,
        vdupq_n_u64,
        vaddq_u64,
        vsubq_u64,
        vextq_u64,
        [1],
        vdupq_laneq_u64,
        1
    );
}
