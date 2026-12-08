//! The kernel bodies shared by every tier and element type. Each tier module defines, for one element type, the
//! local items these macros use, then expands them inside a module whose functions carry that tier's
//! `#[target_feature]`:
//!
//! - `E` (the element type), `V` (a vector of `N` elements), `M` (a comparison mask), `N`, `FLOAT`;
//! - `load(&[E; N]) -> V`, `splat(E) -> V`;
//! - `eq`, `lt`, `le` (ordered for floats: false when either side is NaN) and `nan(V) -> M` (all false for
//!   integers);
//! - `and`, `or`, `andnot(a, b)` (= `a & !b`), `not`, and `bits(M) -> u64` (bit `k` = element `k`).
//!
//! The float total order (NaN equal to NaN and greater than everything else; -0.0 = +0.0) is built from the
//! ordered comparisons and the NaN masks: `eq_t = eq | (nan_a & nan_b)`, `lt_t = lt | (nan_b & !nan_a)`,
//! `le_t = le | nan_b`; the other three operators swap or negate those.

/// Compare, column-against-column compare and BETWEEN, all writing bitmasks. `$f` is the tier's target features.
macro_rules! cmp_kernels {
    ($f:literal) => {
        use crate::simd::element::{FloatOrder, Op, scalar_between, scalar_cmp};

        const fn op_of(op: u8) -> Op {
            match op {
                0 => Op::Eq,
                1 => Op::Ne,
                2 => Op::Lt,
                3 => Op::Le,
                4 => Op::Gt,
                _ => Op::Ge,
            }
        }

        const fn order_of(total: bool) -> FloatOrder {
            if total {
                FloatOrder::Total
            } else {
                FloatOrder::Ieee
            }
        }

        #[target_feature(enable = $f)]
        #[inline]
        fn pred<const OP: u8, const TOTAL: bool>(a: V, b: V) -> M {
            if FLOAT && TOTAL {
                let na = nan(a);
                let nb = nan(b);
                match OP {
                    0 => or(eq(a, b), and(na, nb)),
                    1 => not(or(eq(a, b), and(na, nb))),
                    2 => or(lt(a, b), andnot(nb, na)),
                    3 => or(le(a, b), nb),
                    4 => or(lt(b, a), andnot(na, nb)),
                    _ => or(le(b, a), na),
                }
            } else {
                match OP {
                    0 => eq(a, b),
                    1 => not(eq(a, b)),
                    2 => lt(a, b),
                    3 => le(a, b),
                    4 => lt(b, a),
                    _ => le(b, a),
                }
            }
        }

        #[target_feature(enable = $f)]
        fn run_const<const OP: u8, const TOTAL: bool>(col: &[E], c: E, out: &mut [u64]) {
            let cv = splat(c);
            let (words, tail) = col.as_chunks::<64>();
            for (w, o) in words.iter().zip(out.iter_mut()) {
                let mut acc = 0u64;
                for (k, p) in w.as_chunks::<N>().0.iter().enumerate() {
                    acc |= bits(pred::<OP, TOTAL>(load(p), cv)) << (k * N);
                }
                *o = acc;
            }
            if !tail.is_empty() {
                out[words.len()] = crate::simd::compare::scalar_word(tail, |x| {
                    scalar_cmp(op_of(OP), order_of(TOTAL), x, c)
                });
            }
        }

        #[target_feature(enable = $f)]
        fn run_cols<const OP: u8, const TOTAL: bool>(a: &[E], b: &[E], out: &mut [u64]) {
            let (wa, ta) = a.as_chunks::<64>();
            let (wb, tb) = b.as_chunks::<64>();
            for ((x, y), o) in wa.iter().zip(wb).zip(out.iter_mut()) {
                let mut acc = 0u64;
                for (k, (p, q)) in x
                    .as_chunks::<N>()
                    .0
                    .iter()
                    .zip(y.as_chunks::<N>().0)
                    .enumerate()
                {
                    acc |= bits(pred::<OP, TOTAL>(load(p), load(q))) << (k * N);
                }
                *o = acc;
            }
            if !ta.is_empty() {
                let mut acc = 0u64;
                for (k, (&x, &y)) in ta.iter().zip(tb).enumerate() {
                    acc |= u64::from(scalar_cmp(op_of(OP), order_of(TOTAL), x, y)) << k;
                }
                out[wa.len()] = acc;
            }
        }

        #[target_feature(enable = $f)]
        fn run_between<const TOTAL: bool>(col: &[E], lo: E, hi: E, out: &mut [u64]) {
            let (lv, hv) = (splat(lo), splat(hi));
            let (words, tail) = col.as_chunks::<64>();
            for (w, o) in words.iter().zip(out.iter_mut()) {
                let mut acc = 0u64;
                for (k, p) in w.as_chunks::<N>().0.iter().enumerate() {
                    let x = load(p);
                    acc |= bits(and(pred::<3, TOTAL>(lv, x), pred::<3, TOTAL>(x, hv))) << (k * N);
                }
                *o = acc;
            }
            if !tail.is_empty() {
                out[words.len()] = crate::simd::compare::scalar_word(tail, |x| {
                    scalar_between(order_of(TOTAL), x, lo, hi)
                });
            }
        }

        /// `out[w]` bit `k`: whether `col[64 w + k] op c`. `out` has `mask_words(col.len())` words.
        #[target_feature(enable = $f)]
        pub fn cmp_const(col: &[E], op: Op, c: E, order: FloatOrder, out: &mut [u64]) {
            let total = FLOAT && order == FloatOrder::Total;
            match (op, total) {
                (Op::Eq, false) => run_const::<0, false>(col, c, out),
                (Op::Ne, false) => run_const::<1, false>(col, c, out),
                (Op::Lt, false) => run_const::<2, false>(col, c, out),
                (Op::Le, false) => run_const::<3, false>(col, c, out),
                (Op::Gt, false) => run_const::<4, false>(col, c, out),
                (Op::Ge, false) => run_const::<5, false>(col, c, out),
                (Op::Eq, true) => run_const::<0, true>(col, c, out),
                (Op::Ne, true) => run_const::<1, true>(col, c, out),
                (Op::Lt, true) => run_const::<2, true>(col, c, out),
                (Op::Le, true) => run_const::<3, true>(col, c, out),
                (Op::Gt, true) => run_const::<4, true>(col, c, out),
                (Op::Ge, true) => run_const::<5, true>(col, c, out),
            }
        }

        /// `out[w]` bit `k`: whether `a[i] op b[i]` for `i = 64 w + k`. `a` and `b` have the same length.
        #[target_feature(enable = $f)]
        pub fn cmp_cols(a: &[E], b: &[E], op: Op, order: FloatOrder, out: &mut [u64]) {
            let total = FLOAT && order == FloatOrder::Total;
            match (op, total) {
                (Op::Eq, false) => run_cols::<0, false>(a, b, out),
                (Op::Ne, false) => run_cols::<1, false>(a, b, out),
                (Op::Lt, false) => run_cols::<2, false>(a, b, out),
                (Op::Le, false) => run_cols::<3, false>(a, b, out),
                (Op::Gt, false) => run_cols::<4, false>(a, b, out),
                (Op::Ge, false) => run_cols::<5, false>(a, b, out),
                (Op::Eq, true) => run_cols::<0, true>(a, b, out),
                (Op::Ne, true) => run_cols::<1, true>(a, b, out),
                (Op::Lt, true) => run_cols::<2, true>(a, b, out),
                (Op::Le, true) => run_cols::<3, true>(a, b, out),
                (Op::Gt, true) => run_cols::<4, true>(a, b, out),
                (Op::Ge, true) => run_cols::<5, true>(a, b, out),
            }
        }

        /// `out[w]` bit `k`: whether `lo <= col[64 w + k] <= hi`.
        #[target_feature(enable = $f)]
        pub fn between(col: &[E], lo: E, hi: E, order: FloatOrder, out: &mut [u64]) {
            if FLOAT && order == FloatOrder::Total {
                run_between::<true>(col, lo, hi, out)
            } else {
                run_between::<false>(col, lo, hi, out)
            }
        }
    };
}

pub(crate) use cmp_kernels;
