//! Comparisons that produce bitmasks: a column against a constant, a column against another column, and an
//! inclusive BETWEEN. Bit `k` of `out[w]` is the result for row `64 w + k`; bits past the last row are zero.
//!
//! Integers compare as integers. Floats compare under the [`FloatOrder`] given: IEEE 754, or the total order in
//! which NaN equals NaN and is greater than everything else. -0.0 equals +0.0 under both.

use super::{Element, FloatOrder, KernelError, Op, Tier, check_len, mask_words};
use crate::simd::calibrate::{Kernel, tier_for};

/// One bitmask word from up to 64 values: bit `k` is `f(tail[k])`.
#[inline(always)]
pub(crate) fn scalar_word<T: Copy>(tail: &[T], f: impl Fn(T) -> bool) -> u64 {
    let mut acc = 0u64;
    for (k, &x) in tail.iter().enumerate() {
        acc |= u64::from(f(x)) << k;
    }
    acc
}

/// `col[i] op c` for every row, on the fastest tier. `out` has [`mask_words`]`(col.len())` words.
pub fn compare_const<T: Element>(
    col: &[T],
    op: Op,
    c: T,
    order: FloatOrder,
    out: &mut [u64],
) -> Result<(), KernelError> {
    compare_const_with(tier_for(Kernel::Compare), col, op, c, order, out)
}

/// [`compare_const`] on an explicit tier.
pub fn compare_const_with<T: Element>(
    tier: Tier,
    col: &[T],
    op: Op,
    c: T,
    order: FloatOrder,
    out: &mut [u64],
) -> Result<(), KernelError> {
    let tier = tier.require()?;
    check_len("the bitmask", mask_words(col.len()), out.len())?;
    // SAFETY: `require` confirmed the tier is available.
    unsafe { T::cmp_const_on(tier, col, op, c, order, out) };
    Ok(())
}

/// `a[i] op b[i]` for every row, on the fastest tier. `a` and `b` have the same length.
pub fn compare_cols<T: Element>(
    a: &[T],
    b: &[T],
    op: Op,
    order: FloatOrder,
    out: &mut [u64],
) -> Result<(), KernelError> {
    compare_cols_with(tier_for(Kernel::Compare), a, b, op, order, out)
}

/// [`compare_cols`] on an explicit tier.
pub fn compare_cols_with<T: Element>(
    tier: Tier,
    a: &[T],
    b: &[T],
    op: Op,
    order: FloatOrder,
    out: &mut [u64],
) -> Result<(), KernelError> {
    let tier = tier.require()?;
    check_len("the right-hand column", a.len(), b.len())?;
    check_len("the bitmask", mask_words(a.len()), out.len())?;
    // SAFETY: `require` confirmed the tier is available.
    unsafe { T::cmp_cols_on(tier, a, b, op, order, out) };
    Ok(())
}

/// `lo <= col[i] <= hi` for every row, on the fastest tier.
pub fn between<T: Element>(
    col: &[T],
    lo: T,
    hi: T,
    order: FloatOrder,
    out: &mut [u64],
) -> Result<(), KernelError> {
    between_with(tier_for(Kernel::Between), col, lo, hi, order, out)
}

/// [`between`] on an explicit tier.
pub fn between_with<T: Element>(
    tier: Tier,
    col: &[T],
    lo: T,
    hi: T,
    order: FloatOrder,
    out: &mut [u64],
) -> Result<(), KernelError> {
    let tier = tier.require()?;
    check_len("the bitmask", mask_words(col.len()), out.len())?;
    // SAFETY: `require` confirmed the tier is available.
    unsafe { T::between_on(tier, col, lo, hi, order, out) };
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::simd::element::{ALL_OPS, scalar_between, scalar_cmp};
    use crossdb_fuzz::Choices;
    use crossdb_fuzz::prop::{self, Config};
    use crossdb_sys::events::WriterSink;

    /// Runs a kernel property on `cases` cases (1 under Miri). The draws are large (whole columns on every tier), so
    /// a case may read up to 16 MiB of choices instead of the default 64 KiB.
    pub fn check_kernel(
        name: &str,
        cases: u64,
        property: impl Fn(&mut Choices) -> Result<(), String>,
    ) {
        let config = Config {
            cases: if cfg!(miri) { 1 } else { cases },
            max_len: 16 << 20,
            ..Config::default()
        };
        prop::check_with(name, config, &WriterSink::stderr(), property);
    }

    /// A test value: half the time one of a few small values (so equal values are common), otherwise any value.
    pub fn value<T: Element>(c: &mut Choices) -> T {
        let b = c.u64();
        if b & 1 == 0 {
            T::from_bits64(b >> 61)
        } else {
            T::from_bits64(b)
        }
    }

    pub fn column<T: Element>(c: &mut Choices, n: usize) -> Vec<T> {
        (0..n).map(|_| value(c)).collect()
    }

    fn expect(n: usize, f: impl Fn(usize) -> bool) -> Vec<u64> {
        let mut m = vec![0u64; mask_words(n)];
        for i in 0..n {
            m[i / 64] |= u64::from(f(i)) << (i % 64);
        }
        m
    }

    pub const LENGTHS: &[usize] = &[
        0, 1, 2, 3, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 200, 1000,
    ];

    pub fn check_type<T: Element>() {
        let name = format!("compare: every tier == the scalar definition, {}", T::NAME);
        check_kernel(&name, 8, |rng| {
            let lengths: &[usize] = if cfg!(miri) { &[0, 1, 65] } else { LENGTHS };
            for tier in Tier::available() {
                for &n in lengths {
                    let a: Vec<T> = column(rng, n);
                    let b: Vec<T> = column(rng, n);
                    let c = if n > 0 && rng.bool() {
                        a[n / 2]
                    } else {
                        value(rng)
                    };
                    let (lo, hi) = (value::<T>(rng), value::<T>(rng));
                    let mut out = vec![0u64; mask_words(n)];
                    for order in [FloatOrder::Ieee, FloatOrder::Total] {
                        for op in ALL_OPS {
                            compare_const_with(tier, &a, op, c, order, &mut out).unwrap();
                            assert_eq!(
                                out,
                                expect(n, |i| scalar_cmp(op, order, a[i], c)),
                                "{} {tier} {op:?} {order:?} n={n}",
                                T::NAME
                            );
                            compare_cols_with(tier, &a, &b, op, order, &mut out).unwrap();
                            assert_eq!(
                                out,
                                expect(n, |i| scalar_cmp(op, order, a[i], b[i])),
                                "{} {tier} cols {op:?} {order:?} n={n}",
                                T::NAME
                            );
                        }
                        between_with(tier, &a, lo, hi, order, &mut out).unwrap();
                        assert_eq!(
                            out,
                            expect(n, |i| scalar_between(order, a[i], lo, hi)),
                            "{} {tier} between {order:?} n={n}",
                            T::NAME
                        );
                    }
                }
            }
            Ok(())
        });
    }

    #[test]
    fn every_tier_matches_the_scalar_definition_for_every_type() {
        check_type::<i8>();
        check_type::<u8>();
        check_type::<i16>();
        check_type::<u16>();
        check_type::<i32>();
        check_type::<u32>();
        check_type::<i64>();
        check_type::<u64>();
        check_type::<f32>();
        check_type::<f64>();
    }

    #[test]
    fn extremes_and_float_specials() {
        for tier in Tier::available() {
            let col = [i64::MIN, -1, 0, 1, i64::MAX];
            let mut out = [0u64];
            compare_const_with(tier, &col, Op::Lt, 0, FloatOrder::Ieee, &mut out).unwrap();
            assert_eq!(out[0], 0b00011, "{tier}");
            let col = [0u64, 1, u64::MAX / 2, u64::MAX / 2 + 1, u64::MAX];
            compare_const_with(tier, &col, Op::Gt, u64::MAX / 2, FloatOrder::Ieee, &mut out)
                .unwrap();
            assert_eq!(out[0], 0b11000, "{tier}");
            let col = [f64::NAN, -0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY, 1.5];
            compare_const_with(tier, &col, Op::Eq, 0.0, FloatOrder::Ieee, &mut out).unwrap();
            assert_eq!(out[0], 0b000110, "{tier}");
            compare_const_with(
                tier,
                &col,
                Op::Ge,
                f64::INFINITY,
                FloatOrder::Total,
                &mut out,
            )
            .unwrap();
            assert_eq!(out[0], 0b001001, "{tier}");
            compare_const_with(tier, &col, Op::Ne, f64::NAN, FloatOrder::Ieee, &mut out).unwrap();
            assert_eq!(out[0], 0b111111, "{tier}");
            compare_const_with(tier, &col, Op::Ne, f64::NAN, FloatOrder::Total, &mut out).unwrap();
            assert_eq!(out[0], 0b111110, "{tier}");
        }
    }

    #[test]
    fn wrong_lengths_are_refused() {
        let mut out = [0u64; 1];
        assert_eq!(
            compare_const(&[0u8; 65], Op::Eq, 0, FloatOrder::Ieee, &mut out),
            Err(KernelError::Length {
                what: "the bitmask",
                expected: 2,
                actual: 1
            })
        );
        assert_eq!(
            compare_cols(&[0u8; 3], &[0u8; 2], Op::Eq, FloatOrder::Ieee, &mut out),
            Err(KernelError::Length {
                what: "the right-hand column",
                expected: 3,
                actual: 2
            })
        );
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            between_with(Tier::Neon, &[0u8], 0, 1, FloatOrder::Ieee, &mut out),
            Err(KernelError::Tier(crate::simd::TierUnavailable(Tier::Neon)))
        );
    }
}
