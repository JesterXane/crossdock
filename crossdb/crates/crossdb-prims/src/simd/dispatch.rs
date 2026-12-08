//! The tier match: for each element type, which module's kernel runs on which [`Tier`]. Callers (the trait
//! methods of [`Element`](super::Element)) guarantee the tier is available; every other precondition is checked by
//! the public functions before they get here.

use super::Tier;
use super::element::{Element, FloatOrder, Op, scalar_between, scalar_cmp};

/// The scalar kernels: the reference every other tier is tested against, and the code Miri runs.
pub(crate) mod scalar {
    use super::{Element, FloatOrder, Op, scalar_between, scalar_cmp};
    use crate::simd::compare::scalar_word;

    pub fn cmp_const<T: Element>(col: &[T], op: Op, c: T, order: FloatOrder, out: &mut [u64]) {
        for (o, chunk) in out.iter_mut().zip(col.chunks(64)) {
            *o = scalar_word(chunk, |x| scalar_cmp(op, order, x, c));
        }
    }

    pub fn cmp_cols<T: Element>(a: &[T], b: &[T], op: Op, order: FloatOrder, out: &mut [u64]) {
        for ((o, x), y) in out.iter_mut().zip(a.chunks(64)).zip(b.chunks(64)) {
            let mut acc = 0u64;
            for (k, (&p, &q)) in x.iter().zip(y).enumerate() {
                acc |= u64::from(scalar_cmp(op, order, p, q)) << k;
            }
            *o = acc;
        }
    }

    pub fn between<T: Element>(col: &[T], lo: T, hi: T, order: FloatOrder, out: &mut [u64]) {
        for (o, chunk) in out.iter_mut().zip(col.chunks(64)) {
            *o = scalar_word(chunk, |x| scalar_between(order, x, lo, hi));
        }
    }

    /// Appends the elements of `src` whose bit in `mask` is set to `out` at `at`; returns the new `at`.
    /// # Safety
    ///
    /// `dst` is valid for `mask.count_ones()` writes.
    pub unsafe fn compress(src: &[u32; 64], mut mask: u64, dst: *mut u32) -> usize {
        let mut at = 0;
        while mask != 0 {
            // SAFETY: one write per set bit, inside the caller's room.
            unsafe { dst.add(at).write(src[mask.trailing_zeros() as usize]) };
            at += 1;
            mask &= mask - 1;
        }
        at
    }

    /// # Safety
    ///
    /// `dst` is valid for (the number of set bits in `words`) writes.
    pub unsafe fn positions(words: &[u64], first: u32, dst: *mut u32) -> usize {
        let mut at = 0;
        for (i, &w) in words.iter().enumerate() {
            let base = first.wrapping_add((i * 64) as u32);
            let mut m = w;
            while m != 0 {
                // SAFETY: one write per set bit, inside the caller's room.
                unsafe { dst.add(at).write(base.wrapping_add(m.trailing_zeros())) };
                at += 1;
                m &= m - 1;
            }
        }
        at
    }

    /// # Safety
    ///
    /// Every row number is below `values.len()`.
    pub unsafe fn gather<T: Copy>(values: &[T], rows: &[u32], out: &mut [T]) {
        for (r, o) in rows.iter().zip(out.iter_mut()) {
            // SAFETY: the caller guarantees every row number is below `values.len()`.
            *o = unsafe { *values.get_unchecked(*r as usize) };
        }
    }

    macro_rules! int_prefix {
        ($($name:ident: $t:ty),*) => {$(
            pub fn $name(input: &[$t], out: &mut [$t], exclusive: bool) {
                let mut acc: $t = 0;
                for (x, o) in input.iter().zip(out.iter_mut()) {
                    let next = acc.wrapping_add(*x);
                    *o = if exclusive { acc } else { next };
                    acc = next;
                }
            }
        )*};
    }
    int_prefix!(prefix_u8: u8, prefix_u16: u16, prefix_u32: u32, prefix_u64: u64);

    macro_rules! float_prefix {
        ($($name:ident: $t:ty),*) => {$(
            /// Sequential, left to right, so the result is the same on every tier and every run.
            pub fn $name(input: &[$t], out: &mut [$t], exclusive: bool) {
                let mut acc: $t = 0.0;
                for (x, o) in input.iter().zip(out.iter_mut()) {
                    let next = acc + *x;
                    *o = if exclusive { acc } else { next };
                    acc = next;
                }
            }
        )*};
    }
    float_prefix!(prefix_f32: f32, prefix_f64: f64);
}

/// Views a slice of one element type as another of the same size.
///
/// # Safety
///
/// `A` and `B` have the same size and alignment, and every bit pattern of each is a valid value of the other.
unsafe fn view<A, B>(s: &[A]) -> &[B] {
    debug_assert!(size_of::<A>() == size_of::<B>() && align_of::<A>() == align_of::<B>());
    // SAFETY: same length in elements of the same size and alignment; the caller guarantees every bit pattern
    // is valid.
    unsafe { std::slice::from_raw_parts(s.as_ptr().cast(), s.len()) }
}

/// As [`view`], mutable.
///
/// # Safety
///
/// As [`view`].
unsafe fn view_mut<A, B>(s: &mut [A]) -> &mut [B] {
    debug_assert!(size_of::<A>() == size_of::<B>() && align_of::<A>() == align_of::<B>());
    // SAFETY: as in `view`; the borrow of `s` is moved into the result, so nothing else aliases it.
    unsafe { std::slice::from_raw_parts_mut(s.as_mut_ptr().cast(), s.len()) }
}

/// Compresses one 64-row block of a selection on `tier`.
///
/// # Safety
///
/// `tier` is available on this CPU.
pub(crate) unsafe fn compress(tier: Tier, src: &[u32; 64], mask: u64, dst: *mut u32) -> usize {
    match tier {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the caller guarantees this CPU has SSE4.2 and the room in `dst`.
        Tier::Sse42 => unsafe { super::x86::sse::compress(src, mask, dst) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the caller guarantees this CPU has AVX2, BMI1, BMI2 and POPCNT, and the room in `dst`.
        Tier::Avx2 => unsafe { super::x86::avx2::compress(src, mask, dst) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the caller guarantees this CPU has AVX-512 F, BW, VL and AVX2, and the room in `dst`.
        Tier::Avx512 => unsafe { super::x86::avx512::compress(src, mask, dst) },
        #[cfg(target_arch = "aarch64")]
        // SAFETY: NEON is part of the aarch64 base architecture; the caller guarantees the room in `dst`.
        Tier::Neon => unsafe { super::arm::neon::compress(src, mask, dst) },
        // SAFETY: the caller guarantees the room in `dst`.
        _ => unsafe { scalar::compress(src, mask, dst) },
    }
}

/// Writes the positions of the set bits of `words`, plus `first`, to `dst` on `tier`; returns how many.
///
/// # Safety
///
/// `tier` is available on this CPU, and `dst` is valid for (the number of set bits) + [`SLACK`] `u32` writes.
pub(crate) unsafe fn positions(tier: Tier, words: &[u64], first: u32, dst: *mut u32) -> usize {
    match tier {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: as for `compress`.
        Tier::Sse42 => unsafe { super::x86::sse::positions(words, first, dst) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: as for `compress`.
        Tier::Avx2 => unsafe { super::x86::avx2::positions(words, first, dst) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: as for `compress`.
        Tier::Avx512 => unsafe { super::x86::avx512::positions(words, first, dst) },
        #[cfg(target_arch = "aarch64")]
        // SAFETY: as for `compress`.
        Tier::Neon => unsafe { super::arm::neon::positions(words, first, dst) },
        // SAFETY: the caller guarantees the room in `dst`.
        _ => unsafe { scalar::positions(words, first, dst) },
    }
}

/// How many `u32` lanes past the last kept element the vector `compress` and `positions` kernels may write: the
/// widest vector, 16 lanes of AVX-512.
pub(crate) const SLACK: usize = 16;

/// The compare kernels of one element type on every tier.
macro_rules! cmp_dispatch {
    ($t:ident) => {
        /// # Safety
        ///
        /// `tier` is available on this CPU.
        pub unsafe fn cmp_const(
            tier: Tier,
            col: &[$t],
            op: Op,
            c: $t,
            order: FloatOrder,
            out: &mut [u64],
        ) {
            match tier {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has SSE4.2.
                Tier::Sse42 => unsafe { x86::sse::$t::cmp_const(col, op, c, order, out) },
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has AVX2, BMI1, BMI2 and POPCNT.
                Tier::Avx2 => unsafe { x86::avx2::$t::cmp_const(col, op, c, order, out) },
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has AVX-512 F, BW, VL and AVX2.
                Tier::Avx512 => unsafe { x86::avx512::$t::cmp_const(col, op, c, order, out) },
                #[cfg(target_arch = "aarch64")]
                // SAFETY: NEON is part of the aarch64 base architecture.
                Tier::Neon => unsafe { arm::neon::$t::cmp_const(col, op, c, order, out) },
                _ => scalar::cmp_const(col, op, c, order, out),
            }
        }

        /// # Safety
        ///
        /// `tier` is available on this CPU.
        pub unsafe fn cmp_cols(
            tier: Tier,
            a: &[$t],
            b: &[$t],
            op: Op,
            order: FloatOrder,
            out: &mut [u64],
        ) {
            match tier {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has SSE4.2.
                Tier::Sse42 => unsafe { x86::sse::$t::cmp_cols(a, b, op, order, out) },
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has AVX2, BMI1, BMI2 and POPCNT.
                Tier::Avx2 => unsafe { x86::avx2::$t::cmp_cols(a, b, op, order, out) },
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has AVX-512 F, BW, VL and AVX2.
                Tier::Avx512 => unsafe { x86::avx512::$t::cmp_cols(a, b, op, order, out) },
                #[cfg(target_arch = "aarch64")]
                // SAFETY: NEON is part of the aarch64 base architecture.
                Tier::Neon => unsafe { arm::neon::$t::cmp_cols(a, b, op, order, out) },
                _ => scalar::cmp_cols(a, b, op, order, out),
            }
        }

        /// # Safety
        ///
        /// `tier` is available on this CPU.
        pub unsafe fn between(
            tier: Tier,
            col: &[$t],
            lo: $t,
            hi: $t,
            order: FloatOrder,
            out: &mut [u64],
        ) {
            match tier {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has SSE4.2.
                Tier::Sse42 => unsafe { x86::sse::$t::between(col, lo, hi, order, out) },
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has AVX2, BMI1, BMI2 and POPCNT.
                Tier::Avx2 => unsafe { x86::avx2::$t::between(col, lo, hi, order, out) },
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has AVX-512 F, BW, VL and AVX2.
                Tier::Avx512 => unsafe { x86::avx512::$t::between(col, lo, hi, order, out) },
                #[cfg(target_arch = "aarch64")]
                // SAFETY: NEON is part of the aarch64 base architecture.
                Tier::Neon => unsafe { arm::neon::$t::between(col, lo, hi, order, out) },
                _ => scalar::between(col, lo, hi, order, out),
            }
        }
    };
}

/// Gather for a type without a hardware gather (1- and 2-byte elements).
macro_rules! gather_scalar {
    ($t:ident) => {
        /// # Safety
        ///
        /// Every row number is below `values.len()` and `rows.len() == out.len()`.
        pub unsafe fn gather(_tier: Tier, values: &[$t], rows: &[u32], out: &mut [$t]) {
            // SAFETY: the caller's guarantee.
            unsafe { scalar::gather(values, rows, out) }
        }
    };
}

/// Gather for a 4- or 8-byte type, viewed as `$u`, with the AVX2 and AVX-512 hardware gathers.
macro_rules! gather_hw {
    ($t:ident, $u:ty, $avx2:ident, $avx512:ident) => {
        /// # Safety
        ///
        /// `tier` is available on this CPU, every row number is below `values.len()` and
        /// `rows.len() == out.len()`.
        #[allow(unused_variables)]
        pub unsafe fn gather(tier: Tier, values: &[$t], rows: &[u32], out: &mut [$t]) {
            #[cfg(target_arch = "x86_64")]
            if values.len() <= i32::MAX as usize && matches!(tier, Tier::Avx2 | Tier::Avx512) {
                // SAFETY: `$t` and `$u` have the same size and alignment and every bit pattern is valid for both.
                let (v, o) = unsafe { (view::<$t, $u>(values), view_mut::<$t, $u>(out)) };
                if tier == Tier::Avx512 {
                    // SAFETY: the caller guarantees the tier and the row numbers; `values.len()` fits the
                    // instruction's signed 32-bit offsets (checked above).
                    unsafe { x86::avx512::$avx512(v, rows, o) };
                } else {
                    // SAFETY: as above, for AVX2.
                    unsafe { x86::avx2::$avx2(v, rows, o) };
                }
                return;
            }
            // SAFETY: the caller's guarantee.
            unsafe { scalar::gather(values, rows, out) }
        }
    };
}

/// Prefix sums of an integer type, viewed as the unsigned type `$u` of the same width (two's-complement wrapping
/// addition gives the same bits signed or unsigned).
macro_rules! prefix_int {
    ($t:ident, $u:ty, $k:ident) => {
        /// # Safety
        ///
        /// `tier` is available on this CPU.
        pub unsafe fn prefix(tier: Tier, input: &[$t], out: &mut [$t], exclusive: bool) {
            // SAFETY: `$t` and `$u` are integers of the same width; every bit pattern is valid for both.
            let (i, o) = unsafe { (view::<$t, $u>(input), view_mut::<$t, $u>(out)) };
            match tier {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has SSE4.2.
                Tier::Sse42 => unsafe { x86::sse::$k(i, o, exclusive) },
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has AVX2, BMI1, BMI2 and POPCNT.
                Tier::Avx2 => unsafe { x86::avx2::$k(i, o, exclusive) },
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the caller guarantees this CPU has AVX-512 F, BW, VL and AVX2.
                Tier::Avx512 => unsafe { x86::avx512::$k(i, o, exclusive) },
                #[cfg(target_arch = "aarch64")]
                // SAFETY: NEON is part of the aarch64 base architecture.
                Tier::Neon => unsafe { arm::neon::$k(i, o, exclusive) },
                _ => scalar::$k(i, o, exclusive),
            }
        }
    };
}

/// Float prefix sums are sequential on every tier, so every tier gives bit-identical results (a NaN's payload aside).
macro_rules! prefix_float {
    ($t:ident, $k:ident) => {
        /// # Safety
        ///
        /// None beyond the signature; `unsafe` only to match the other types.
        pub unsafe fn prefix(_tier: Tier, input: &[$t], out: &mut [$t], exclusive: bool) {
            scalar::$k(input, out, exclusive)
        }
    };
}

macro_rules! element_dispatch {
    ($t:ident, gather: $g:ident $(($u:ty, $a2:ident, $a5:ident))?, prefix: $p:ident ($($pa:tt)*)) => {
        pub(crate) mod $t {
            #[cfg(target_arch = "aarch64")]
            use crate::simd::arm;
            #[cfg(target_arch = "x86_64")]
            use crate::simd::x86;
            #[allow(unused_imports)]
            use super::{FloatOrder, Op, Tier, scalar, view, view_mut};

            cmp_dispatch!($t);
            $g!($t $(, $u, $a2, $a5)?);
            $p!($t, $($pa)*);
        }
    };
}

element_dispatch!(i8, gather: gather_scalar, prefix: prefix_int(u8, prefix_u8));
element_dispatch!(u8, gather: gather_scalar, prefix: prefix_int(u8, prefix_u8));
element_dispatch!(i16, gather: gather_scalar, prefix: prefix_int(u16, prefix_u16));
element_dispatch!(u16, gather: gather_scalar, prefix: prefix_int(u16, prefix_u16));
element_dispatch!(i32, gather: gather_hw(u32, gather32, gather32), prefix: prefix_int(u32, prefix_u32));
element_dispatch!(u32, gather: gather_hw(u32, gather32, gather32), prefix: prefix_int(u32, prefix_u32));
element_dispatch!(i64, gather: gather_hw(u64, gather64, gather64), prefix: prefix_int(u64, prefix_u64));
element_dispatch!(u64, gather: gather_hw(u64, gather64, gather64), prefix: prefix_int(u64, prefix_u64));
element_dispatch!(f32, gather: gather_hw(u32, gather32, gather32), prefix: prefix_float(prefix_f32));
element_dispatch!(f64, gather: gather_hw(u64, gather64, gather64), prefix: prefix_float(prefix_f64));
