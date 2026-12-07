//! Selection vectors: the `u32` row numbers whose bit is set in a bitmask, in ascending order, and filters that
//! take a selection vector and return the subset that passes, so filters chain without materializing a bitmask
//! over the whole column.
//!
//! Each 64-row block is compressed with the tier's instruction: `vpcompressd` on AVX-512, a `vpermd` table on
//! AVX2, a byte-shuffle table on SSE4.2 and NEON, and a trailing-zero loop on the scalar tier. Empty blocks are
//! skipped and full blocks are written directly.

use super::{
    Element, FloatOrder, KernelError, Op, Tier, check_len, compare, dispatch, gather, mask_words,
};
use crate::simd::calibrate::{Kernel, tier_for};

/// The largest number of rows a selection vector can address.
pub const MAX_ROWS: usize = u32::MAX as usize + 1;

fn check_rows(rows: usize) -> Result<(), KernelError> {
    if rows > MAX_ROWS {
        Err(KernelError::Length {
            what: "the column",
            expected: MAX_ROWS,
            actual: rows,
        })
    } else {
        Ok(())
    }
}

/// Appends to `out` the elements of `src` whose bit is set in `mask`. `out` gets 64 elements of slack while it
/// runs, because the vector tiers write whole vectors; the slack is cut off before returning.
fn compress_block(tier: Tier, src: &[u32; 64], mask: u64, out: &mut Vec<u32>) {
    match mask {
        0 => {}
        u64::MAX => out.extend_from_slice(src),
        _ => {
            let at = out.len();
            out.resize(at + 64, 0);
            // SAFETY: `tier` was confirmed available by the public function that called this one.
            let end = unsafe { dispatch::compress(tier, src, mask, out, at) };
            out.truncate(end);
        }
    }
}

/// Appends to `out` the row numbers `i < rows` whose bit is set in `mask`, on the fastest tier. `mask` has
/// [`mask_words`]`(rows)` words; bits past `rows` are ignored.
pub fn select(mask: &[u64], rows: usize, out: &mut Vec<u32>) -> Result<(), KernelError> {
    select_with(tier_for(Kernel::Select), mask, rows, out)
}

/// [`select`] on an explicit tier.
pub fn select_with(
    tier: Tier,
    mask: &[u64],
    rows: usize,
    out: &mut Vec<u32>,
) -> Result<(), KernelError> {
    let tier = tier.require()?;
    check_rows(rows)?;
    check_len("the bitmask", mask_words(rows), mask.len())?;
    out.reserve(mask.iter().map(|w| w.count_ones() as usize).sum());
    for (w, &word) in mask.iter().enumerate() {
        let left = rows - w * 64;
        let word = if left < 64 {
            word & ((1u64 << left) - 1)
        } else {
            word
        };
        let base = (w * 64) as u32;
        let src: [u32; 64] = std::array::from_fn(|k| base.wrapping_add(k as u32));
        compress_block(tier, &src, word, out);
    }
    Ok(())
}

/// Appends to `out` the rows of `sel` whose value passes `col[row] op c`, keeping their order, on the fastest tier.
pub fn filter_const<T: Element>(
    col: &[T],
    sel: &[u32],
    op: Op,
    c: T,
    order: FloatOrder,
    out: &mut Vec<u32>,
) -> Result<(), KernelError> {
    filter_const_with(tier_for(Kernel::Filter), col, sel, op, c, order, out)
}

/// [`filter_const`] on an explicit tier.
pub fn filter_const_with<T: Element>(
    tier: Tier,
    col: &[T],
    sel: &[u32],
    op: Op,
    c: T,
    order: FloatOrder,
    out: &mut Vec<u32>,
) -> Result<(), KernelError> {
    filter(tier, col, sel, out, |tier, vals, mask| {
        compare::compare_const_with(tier, vals, op, c, order, mask)
    })
}

/// Appends to `out` the rows of `sel` whose value is between `lo` and `hi` inclusive, keeping their order.
pub fn filter_between<T: Element>(
    col: &[T],
    sel: &[u32],
    lo: T,
    hi: T,
    order: FloatOrder,
    out: &mut Vec<u32>,
) -> Result<(), KernelError> {
    filter_between_with(tier_for(Kernel::Filter), col, sel, lo, hi, order, out)
}

/// [`filter_between`] on an explicit tier.
pub fn filter_between_with<T: Element>(
    tier: Tier,
    col: &[T],
    sel: &[u32],
    lo: T,
    hi: T,
    order: FloatOrder,
    out: &mut Vec<u32>,
) -> Result<(), KernelError> {
    filter(tier, col, sel, out, |tier, vals, mask| {
        compare::between_with(tier, vals, lo, hi, order, mask)
    })
}

/// Gathers the selected values 64 at a time, compares them into one mask word and compresses the selection by it.
fn filter<T: Element>(
    tier: Tier,
    col: &[T],
    sel: &[u32],
    out: &mut Vec<u32>,
    cmp: impl Fn(Tier, &[T], &mut [u64]) -> Result<(), KernelError>,
) -> Result<(), KernelError> {
    let tier = tier.require()?;
    gather::check_rows(col.len(), sel)?;
    let mut vals = [T::default(); 64];
    let mut mask = [0u64; 1];
    let (blocks, tail) = sel.as_chunks::<64>();
    for block in blocks {
        // SAFETY: every row number was checked against `col.len()` above and the tier is available.
        unsafe { T::gather_on(tier, col, block, &mut vals) };
        cmp(tier, &vals, &mut mask)?;
        compress_block(tier, block, mask[0], out);
    }
    if !tail.is_empty() {
        let n = tail.len();
        // SAFETY: as above.
        unsafe { T::gather_on(tier, col, tail, &mut vals[..n]) };
        cmp(tier, &vals[..n], &mut mask)?;
        let mut src = [0u32; 64];
        src[..n].copy_from_slice(tail);
        compress_block(tier, &src, mask[0], out);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::SplitMix64;
    use crate::simd::compare::tests::{LENGTHS, column, value};
    use crate::simd::element::{scalar_between, scalar_cmp};

    fn reference(mask: &[u64], rows: usize) -> Vec<u32> {
        (0..rows as u32)
            .filter(|&i| mask[i as usize / 64] >> (i % 64) & 1 == 1)
            .collect()
    }

    #[test]
    fn every_tier_selects_like_the_reference() {
        let mut rng = SplitMix64::new(11);
        for tier in Tier::available() {
            for &rows in LENGTHS {
                for density in [0u32, 1, 2, 3, 64] {
                    let mask: Vec<u64> = (0..mask_words(rows))
                        .map(|_| match density {
                            0 => 0,
                            64 => u64::MAX,
                            d => (0..d).fold(u64::MAX, |m, _| m & rng.next_u64()),
                        })
                        .collect();
                    let mut out = vec![7, 8];
                    select_with(tier, &mask, rows, &mut out).unwrap();
                    assert_eq!(&out[..2], [7, 8]);
                    assert_eq!(
                        out[2..],
                        reference(&mask, rows),
                        "{tier} rows {rows} density {density}"
                    );
                }
            }
        }
    }

    #[test]
    fn bits_past_the_last_row_are_ignored() {
        let mut out = Vec::new();
        select(&[u64::MAX], 3, &mut out).unwrap();
        assert_eq!(out, [0, 1, 2]);
    }

    fn check_filters<T: Element>(seed: u64) {
        let mut rng = SplitMix64::new(seed);
        for tier in Tier::available() {
            for &n in LENGTHS {
                let col: Vec<T> = column(&mut rng, n.max(1));
                let sel: Vec<u32> = (0..n)
                    .map(|_| (rng.next_u64() % col.len() as u64) as u32)
                    .collect::<Vec<_>>();
                let c = value::<T>(&mut rng);
                let (lo, hi) = (value::<T>(&mut rng), value::<T>(&mut rng));
                for order in [FloatOrder::Ieee, FloatOrder::Total] {
                    for op in crate::simd::element::ALL_OPS {
                        let mut out = Vec::new();
                        filter_const_with(tier, &col, &sel, op, c, order, &mut out).unwrap();
                        let want: Vec<u32> = sel
                            .iter()
                            .copied()
                            .filter(|&r| scalar_cmp(op, order, col[r as usize], c))
                            .collect();
                        assert_eq!(out, want, "{} {tier} {op:?} {order:?} n={n}", T::NAME);
                    }
                    let mut out = Vec::new();
                    filter_between_with(tier, &col, &sel, lo, hi, order, &mut out).unwrap();
                    let want: Vec<u32> = sel
                        .iter()
                        .copied()
                        .filter(|&r| scalar_between(order, col[r as usize], lo, hi))
                        .collect();
                    assert_eq!(out, want, "{} {tier} between {order:?} n={n}", T::NAME);
                }
            }
        }
    }

    #[test]
    fn filters_chain_on_selection_vectors() {
        check_filters::<i8>(21);
        check_filters::<u16>(22);
        check_filters::<i32>(23);
        check_filters::<u64>(24);
        check_filters::<f32>(25);
        check_filters::<f64>(26);
        // Two filters chained: rows 0..1000 with 100 <= x and x % 2 == 0 via a second column.
        let x: Vec<i32> = (0..1000).collect();
        let parity: Vec<u8> = (0..1000).map(|i| (i % 2) as u8).collect();
        let mut all = Vec::new();
        select(&vec![u64::MAX; mask_words(1000)], 1000, &mut all).unwrap();
        let mut a = Vec::new();
        filter_const(&x, &all, Op::Ge, 100, FloatOrder::Ieee, &mut a).unwrap();
        let mut b = Vec::new();
        filter_const(&parity, &a, Op::Eq, 0, FloatOrder::Ieee, &mut b).unwrap();
        assert_eq!(b, (100..1000).step_by(2).collect::<Vec<u32>>());
    }

    #[test]
    fn out_of_range_rows_are_refused() {
        let mut out = Vec::new();
        assert_eq!(
            filter_const(&[1u8, 2], &[0, 2], Op::Eq, 1, FloatOrder::Ieee, &mut out),
            Err(KernelError::Index {
                position: 1,
                index: 2,
                len: 2
            })
        );
        assert_eq!(
            select(&[0], 65, &mut out),
            Err(KernelError::Length {
                what: "the bitmask",
                expected: 2,
                actual: 1
            })
        );
    }
}
