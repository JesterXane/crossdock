//! Prefix sums. Integers add with two's-complement wrapping, scanned in SIMD registers (a log-step scan inside
//! each vector, then the running carry); floats add sequentially, left to right, on every tier, so a float prefix
//! sum gives the same bits whatever CPU runs it, except the payload of a NaN, which Rust leaves unspecified
//! (<https://doc.rust-lang.org/std/primitive.f64.html#nan-bit-patterns>): a NaN result is a NaN on every tier.
//!
//! Inclusive: `out[i] = x[0] + ... + x[i]`. Exclusive: `out[i] = x[0] + ... + x[i-1]`, and `out[0] = 0`.

use super::{Element, KernelError, Tier, check_len};
use crate::simd::calibrate::{Kernel, tier_for};

/// Whether each output includes its own input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scan {
    Inclusive,
    Exclusive,
}

/// The prefix sum of `input` into `out` (same length), on the fastest tier.
pub fn prefix_sum<T: Element>(input: &[T], out: &mut [T], scan: Scan) -> Result<(), KernelError> {
    prefix_sum_with(tier_for(Kernel::PrefixSum), input, out, scan)
}

/// [`prefix_sum`] on an explicit tier.
pub fn prefix_sum_with<T: Element>(
    tier: Tier,
    input: &[T],
    out: &mut [T],
    scan: Scan,
) -> Result<(), KernelError> {
    let tier = tier.require()?;
    check_len("the output", input.len(), out.len())?;
    // SAFETY: the tier is available and the lengths match.
    unsafe { T::prefix_on(tier, input, out, scan == Scan::Exclusive) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::SplitMix64;
    use crate::simd::compare::tests::{LENGTHS, column};

    macro_rules! int_check {
        ($($t:ty: $seed:literal),*) => {$({
            let mut rng = SplitMix64::new($seed);
            for tier in Tier::available() {
                for &n in LENGTHS {
                    let x: Vec<$t> = column(&mut rng, n);
                    for scan in [Scan::Inclusive, Scan::Exclusive] {
                        let mut out = vec![0 as $t; n];
                        prefix_sum_with(tier, &x, &mut out, scan).unwrap();
                        let mut acc: $t = 0;
                        for i in 0..n {
                            let next = acc.wrapping_add(x[i]);
                            assert_eq!(out[i], if scan == Scan::Exclusive { acc } else { next },
                                "{} {tier} {scan:?} n={n} i={i}", stringify!($t));
                            acc = next;
                        }
                    }
                }
            }
        })*};
    }

    #[test]
    fn integer_prefix_sums_wrap_and_match_on_every_tier() {
        int_check!(i8: 41, u8: 42, i16: 43, u16: 44, i32: 45, u32: 46, i64: 47, u64: 48);
        let mut out = [0u8; 3];
        prefix_sum(&[200u8, 100, 1], &mut out, Scan::Inclusive).unwrap();
        assert_eq!(out, [200, 44, 45]);
    }

    #[test]
    fn float_prefix_sums_are_identical_on_every_tier() {
        let mut rng = SplitMix64::new(49);
        let x: Vec<f64> = column(&mut rng, 1000);
        let mut reference = vec![0.0; 1000];
        prefix_sum_with(Tier::Scalar, &x, &mut reference, Scan::Inclusive).unwrap();
        for tier in Tier::available() {
            let mut out = vec![0.0; 1000];
            prefix_sum_with(tier, &x, &mut out, Scan::Inclusive).unwrap();
            assert!(
                out.iter()
                    .zip(&reference)
                    .all(|(a, b)| a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())),
                "{tier}"
            );
        }
        let mut out = [0.0f32; 3];
        prefix_sum(&[1.5f32, 2.0, -0.5], &mut out, Scan::Exclusive).unwrap();
        assert_eq!(out, [0.0, 1.5, 3.5]);
        assert_eq!(
            prefix_sum(&[1u32], &mut [], Scan::Inclusive),
            Err(KernelError::Length {
                what: "the output",
                expected: 1,
                actual: 0
            })
        );
    }
}
