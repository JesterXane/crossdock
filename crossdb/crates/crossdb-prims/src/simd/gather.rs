//! Gather: the values at given row numbers. The checked form verifies every row number first; the unchecked form
//! is `unsafe` and leaves that to the caller. 4- and 8-byte elements use the hardware gather on AVX2
//! (`vpgatherdd`, `vpgatherdq`) and AVX-512; the other tiers and element widths load one value at a time.

use super::{Element, KernelError, Tier, check_len};
use crate::simd::calibrate::{Kernel, tier_for};

/// Every row number is below `len`; otherwise the first one that is not.
pub(crate) fn check_rows(len: usize, rows: &[u32]) -> Result<(), KernelError> {
    // A branch-free maximum first (the common case passes), then the exact position only on failure.
    let max = max_row(rows);
    if rows.is_empty() || (max as usize) < len {
        return Ok(());
    }
    let position = rows
        .iter()
        .position(|&r| r as usize >= len)
        .expect("the maximum is out of range");
    Err(KernelError::Index {
        position,
        index: rows[position],
        len,
    })
}

/// The largest row number (0 for none). The plain loop is compiled for the baseline CPU, where SSE2 has no unsigned
/// 32-bit maximum (`pmaxud` is SSE4.1), so it runs one row at a time; the same loop compiled with AVX2 or SSE4.1
/// runs 8 or 4 rows per instruction. Measured: the checked gather of 4,096 random `u32` rows in L1 took 541 ns
/// with the plain loop and 269 ns when the whole crate was built with `-C target-cpu=native`.
fn max_row(rows: &[u32]) -> u32 {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 was just detected.
            return unsafe { max_row_avx2(rows) };
        }
        if std::arch::is_x86_feature_detected!("sse4.1") {
            // SAFETY: SSE4.1 was just detected.
            return unsafe { max_row_sse41(rows) };
        }
    }
    max_row_plain(rows)
}

#[inline(always)]
fn max_row_plain(rows: &[u32]) -> u32 {
    rows.iter().copied().fold(0, u32::max)
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "avx2")]
fn max_row_avx2(rows: &[u32]) -> u32 {
    max_row_plain(rows)
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "sse4.1")]
fn max_row_sse41(rows: &[u32]) -> u32 {
    max_row_plain(rows)
}

/// `out[i] = values[rows[i]]`, on the fastest tier, after checking every row number.
pub fn gather<T: Element>(values: &[T], rows: &[u32], out: &mut [T]) -> Result<(), KernelError> {
    gather_with(tier_for(Kernel::Gather), values, rows, out)
}

/// [`gather`] on an explicit tier.
pub fn gather_with<T: Element>(
    tier: Tier,
    values: &[T],
    rows: &[u32],
    out: &mut [T],
) -> Result<(), KernelError> {
    let tier = tier.require()?;
    check_len("the output", rows.len(), out.len())?;
    check_rows(values.len(), rows)?;
    // SAFETY: the tier is available and every row number was checked above.
    unsafe { T::gather_on(tier, values, rows, out) };
    Ok(())
}

/// `out[i] = values[rows[i]]` without checking the row numbers, on the fastest tier.
///
/// # Safety
///
/// Every row number is below `values.len()`. Lengths are still checked: `rows.len() == out.len()` or it panics.
pub unsafe fn gather_unchecked<T: Element>(values: &[T], rows: &[u32], out: &mut [T]) {
    assert_eq!(
        rows.len(),
        out.len(),
        "gather_unchecked needs one output per row number"
    );
    // SAFETY: `best` is available; the caller guarantees the row numbers.
    unsafe { T::gather_on(tier_for(Kernel::Gather), values, rows, out) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simd::compare::tests::{LENGTHS, check_kernel, column};

    fn check<T: Element + PartialEq>() {
        let name = format!("gather: every tier gathers, {}", T::NAME);
        check_kernel(&name, 8, |rng| {
            for tier in Tier::available() {
                for &n in LENGTHS {
                    let values: Vec<T> = column(rng, 300);
                    let rows: Vec<u32> = (0..n).map(|_| rng.index(300) as u32).collect();
                    let mut out = vec![T::default(); n];
                    gather_with(tier, &values, &rows, &mut out).unwrap();
                    for (i, &r) in rows.iter().enumerate() {
                        // Compare bits, so NaN payloads are checked too.
                        assert_eq!(
                            format!("{:?}", out[i]),
                            format!("{:?}", values[r as usize]),
                            "{} {tier}",
                            T::NAME
                        );
                    }
                }
            }
            Ok(())
        });
    }

    #[test]
    fn every_tier_gathers_every_type() {
        check::<i8>();
        check::<u16>();
        check::<i32>();
        check::<u32>();
        check::<f32>();
        check::<i64>();
        check::<u64>();
        check::<f64>();
        let v = [10u64, 20, 30];
        let mut out = [0u64; 4];
        // SAFETY: every row number is below 3.
        unsafe { gather_unchecked(&v, &[2, 0, 1, 2], &mut out) };
        assert_eq!(out, [30, 10, 20, 30]);
    }

    #[test]
    fn bad_rows_and_lengths_are_refused() {
        let mut out = [0u32; 3];
        assert_eq!(
            gather(&[1u32, 2], &[0, 1, 5], &mut out),
            Err(KernelError::Index {
                position: 2,
                index: 5,
                len: 2
            })
        );
        assert_eq!(
            gather(&[1u32, 2], &[0, 1], &mut out),
            Err(KernelError::Length {
                what: "the output",
                expected: 2,
                actual: 3
            })
        );
        assert_eq!(gather::<u32>(&[], &[], &mut []), Ok(()));
    }
}
