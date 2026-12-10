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

/// Appends to `out` the elements of `src` whose bit is set in `mask`. The vector tiers write whole vectors into
/// `out`'s spare capacity, past the elements kept; only the kept ones become part of `out`.
#[inline]
fn compress_block(tier: Tier, src: &[u32; 64], mask: u64, out: &mut Vec<u32>) {
    match mask {
        0 => {}
        u64::MAX => out.extend_from_slice(src),
        _ => {
            // At most 63 kept elements plus the slack.
            out.reserve(64 + dispatch::SLACK);
            let len = out.len();
            // SAFETY: `tier` was confirmed available by the public function that called this one, and the
            // reserve above leaves room for every kept element plus SLACK in the spare capacity after `len`. The
            // kernel initializes the `n` elements it reports, so `len + n` elements are initialized.
            unsafe {
                let n = dispatch::compress(tier, src, mask, out.as_mut_ptr().add(len));
                out.set_len(len + n);
            }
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
    // The whole words, then the last partial word with the bits past `rows` cleared.
    let full = rows / 64;
    let tail = (!rows.is_multiple_of(64)).then(|| [mask[full] & ((1u64 << (rows % 64)) - 1)]);
    let tail: &[u64] = tail.as_ref().map_or(&[], |t| t.as_slice());
    let total = mask[..full]
        .iter()
        .chain(tail)
        .map(|w| w.count_ones() as usize)
        .sum::<usize>();
    out.reserve(total + dispatch::SLACK);
    let len = out.len();
    // SAFETY: `tier` is available (checked above), and the reserve leaves room for all `total` positions plus
    // SLACK in the spare capacity after `len`. The kernels initialize the positions they report, `total` in all, so
    // `len + total` elements are initialized.
    unsafe {
        let dst = out.as_mut_ptr().add(len);
        let n = dispatch::positions(tier, &mask[..full], 0, dst);
        let n = n + dispatch::positions(tier, tail, (full * 64) as u32, dst.add(n));
        debug_assert_eq!(n, total);
        out.set_len(len + n);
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

/// Rows per batch of a filter: one gather and one compare call per batch, then one compress per 64 rows. 1024
/// rows of 8-byte values are 8 KiB, which stays in L1 next to the column's cache lines.
const BATCH: usize = 1024;

/// Gathers the selected values a batch at a time, compares them into mask words and compresses the selection by
/// each word.
fn filter<T: Element>(
    tier: Tier,
    col: &[T],
    sel: &[u32],
    out: &mut Vec<u32>,
    cmp: impl Fn(Tier, &[T], &mut [u64]) -> Result<(), KernelError>,
) -> Result<(), KernelError> {
    let tier = tier.require()?;
    gather::check_rows(col.len(), sel)?;
    // Room for every row passing, so `compress_block`'s own reserve never reallocates.
    out.reserve(sel.len() + 64 + dispatch::SLACK);
    let mut vals = [T::default(); BATCH];
    let mut mask = [0u64; BATCH / 64];
    for batch in sel.chunks(BATCH) {
        let n = batch.len();
        // SAFETY: every row number was checked against `col.len()` above and the tier is available.
        unsafe { T::gather_on(tier, col, batch, &mut vals[..n]) };
        cmp(tier, &vals[..n], &mut mask[..mask_words(n)])?;
        let (blocks, tail) = batch.as_chunks::<64>();
        for (block, &m) in blocks.iter().zip(&mask) {
            compress_block(tier, block, m, out);
        }
        if !tail.is_empty() {
            let mut src = [0u32; 64];
            src[..tail.len()].copy_from_slice(tail);
            compress_block(tier, &src, mask[blocks.len()], out);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simd::compare::tests::{LENGTHS, check_kernel, column, value};
    use crate::simd::element::{scalar_between, scalar_cmp};

    fn reference(mask: &[u64], rows: usize) -> Vec<u32> {
        (0..rows as u32)
            .filter(|&i| mask[i as usize / 64] >> (i % 64) & 1 == 1)
            .collect()
    }

    #[test]
    fn every_tier_selects_like_the_reference() {
        check_kernel("select: every tier == the reference", 8, |rng| {
            for tier in Tier::available() {
                for &rows in LENGTHS {
                    for density in [0u32, 1, 2, 3, 64] {
                        let mask: Vec<u64> = (0..mask_words(rows))
                            .map(|_| match density {
                                0 => 0,
                                64 => u64::MAX,
                                d => (0..d).fold(u64::MAX, |m, _| m & rng.u64()),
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
            Ok(())
        });
    }

    #[test]
    fn bits_past_the_last_row_are_ignored() {
        let mut out = Vec::new();
        select(&[u64::MAX], 3, &mut out).unwrap();
        assert_eq!(out, [0, 1, 2]);
    }

    fn check_filters<T: Element>() {
        let name = format!("select: filters == the reference, {}", T::NAME);
        check_kernel(&name, 8, |rng| {
            // Past one batch too: 1024 rows per batch, plus a partial batch with a partial block.
            let lengths = LENGTHS.iter().copied().chain([1024, 1025, 3000]);
            for tier in Tier::available() {
                for n in lengths.clone() {
                    let col: Vec<T> = column(rng, n.max(1));
                    let sel: Vec<u32> = (0..n)
                        .map(|_| rng.index(col.len()) as u32)
                        .collect::<Vec<_>>();
                    let c = value::<T>(rng);
                    let (lo, hi) = (value::<T>(rng), value::<T>(rng));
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
            Ok(())
        });
    }

    #[test]
    fn filters_chain_on_selection_vectors() {
        check_filters::<i8>();
        check_filters::<u16>();
        check_filters::<i32>();
        check_filters::<u64>();
        check_filters::<f32>();
        check_filters::<f64>();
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
