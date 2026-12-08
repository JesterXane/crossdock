//! The element types the kernels take, and their scalar comparison rules (the reference every tier must match).

use std::cmp::Ordering;

use super::Tier;

/// How floating-point values compare. Integers ignore it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FloatOrder {
    /// IEEE 754: every comparison with NaN is false except `!=`, which is true; -0.0 equals +0.0.
    Ieee,
    /// A total order: every NaN equals every NaN and is greater than every other value (PostgreSQL's documented
    /// ordering, §8.1.3 of its manual); -0.0 equals +0.0.
    Total,
}

/// A comparison operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

pub const ALL_OPS: [Op; 6] = [Op::Eq, Op::Ne, Op::Lt, Op::Le, Op::Gt, Op::Ge];

impl Op {
    pub const fn symbol(self) -> &'static str {
        match self {
            Op::Eq => "=",
            Op::Ne => "!=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
        }
    }
}

mod sealed {
    pub trait Sealed {}
}

/// A column element type: `i8` to `i64`, `u8` to `u64`, `f32` and `f64`.
pub trait Element:
    Copy + Default + PartialOrd + std::fmt::Debug + Send + Sync + 'static + sealed::Sealed
{
    const NAME: &'static str;
    const IS_FLOAT: bool;
    fn is_nan(self) -> bool;
    /// A value from 64 random bits, covering the type's whole range (and, for floats, NaNs, infinities, zeros of
    /// both signs and subnormals).
    fn from_bits64(bits: u64) -> Self;

    /// Kernel entry point; call [`crate::simd::compare::compare_const`] instead.
    ///
    /// # Safety
    ///
    /// `tier` is available on this CPU.
    #[doc(hidden)]
    unsafe fn cmp_const_on(
        tier: Tier,
        col: &[Self],
        op: Op,
        c: Self,
        order: FloatOrder,
        out: &mut [u64],
    );

    /// Kernel entry point; call [`crate::simd::compare::compare_cols`] instead.
    ///
    /// # Safety
    ///
    /// `tier` is available on this CPU.
    #[doc(hidden)]
    unsafe fn cmp_cols_on(
        tier: Tier,
        a: &[Self],
        b: &[Self],
        op: Op,
        order: FloatOrder,
        out: &mut [u64],
    );

    /// Kernel entry point; call [`crate::simd::compare::between`] instead.
    ///
    /// # Safety
    ///
    /// `tier` is available on this CPU.
    #[doc(hidden)]
    unsafe fn between_on(
        tier: Tier,
        col: &[Self],
        lo: Self,
        hi: Self,
        order: FloatOrder,
        out: &mut [u64],
    );

    /// Kernel entry point; call [`crate::simd::gather::gather`] instead.
    ///
    /// # Safety
    ///
    /// `tier` is available on this CPU, every row number is below `values.len()` and `rows.len() == out.len()`.
    #[doc(hidden)]
    unsafe fn gather_on(tier: Tier, values: &[Self], rows: &[u32], out: &mut [Self]);

    /// Kernel entry point; call [`crate::simd::prefix::prefix_sum`] instead.
    ///
    /// # Safety
    ///
    /// `tier` is available on this CPU and `input.len() == out.len()`.
    #[doc(hidden)]
    unsafe fn prefix_on(tier: Tier, input: &[Self], out: &mut [Self], exclusive: bool);
}

/// Forwards the kernel entry points of `Element` to the type's dispatch module.
macro_rules! kernel_methods {
    ($t:ident) => {
        /// # Safety
        ///
        /// As the trait method.
        unsafe fn cmp_const_on(
            tier: Tier,
            col: &[$t],
            op: Op,
            c: $t,
            order: FloatOrder,
            out: &mut [u64],
        ) {
            // SAFETY: the caller's guarantee is the dispatcher's.
            unsafe { super::dispatch::$t::cmp_const(tier, col, op, c, order, out) }
        }
        /// # Safety
        ///
        /// As the trait method.
        unsafe fn cmp_cols_on(
            tier: Tier,
            a: &[$t],
            b: &[$t],
            op: Op,
            order: FloatOrder,
            out: &mut [u64],
        ) {
            // SAFETY: the caller's guarantee is the dispatcher's.
            unsafe { super::dispatch::$t::cmp_cols(tier, a, b, op, order, out) }
        }
        /// # Safety
        ///
        /// As the trait method.
        unsafe fn between_on(
            tier: Tier,
            col: &[$t],
            lo: $t,
            hi: $t,
            order: FloatOrder,
            out: &mut [u64],
        ) {
            // SAFETY: the caller's guarantee is the dispatcher's.
            unsafe { super::dispatch::$t::between(tier, col, lo, hi, order, out) }
        }
        /// # Safety
        ///
        /// As the trait method.
        unsafe fn gather_on(tier: Tier, values: &[$t], rows: &[u32], out: &mut [$t]) {
            // SAFETY: the caller's guarantee is the dispatcher's.
            unsafe { super::dispatch::$t::gather(tier, values, rows, out) }
        }
        /// # Safety
        ///
        /// As the trait method.
        unsafe fn prefix_on(tier: Tier, input: &[$t], out: &mut [$t], exclusive: bool) {
            // SAFETY: the caller's guarantee is the dispatcher's.
            unsafe { super::dispatch::$t::prefix(tier, input, out, exclusive) }
        }
    };
}

macro_rules! int_element {
    ($($t:ident),*) => {$(
        impl sealed::Sealed for $t {}
        impl Element for $t {
            const NAME: &'static str = stringify!($t);
            const IS_FLOAT: bool = false;
            #[inline(always)]
            fn is_nan(self) -> bool { false }
            fn from_bits64(bits: u64) -> Self { bits as $t }
            kernel_methods!($t);
        }
    )*};
}
int_element!(i8, i16, i32, i64, u8, u16, u32, u64);

impl sealed::Sealed for f32 {}
impl Element for f32 {
    const NAME: &'static str = "f32";
    const IS_FLOAT: bool = true;
    #[inline(always)]
    fn is_nan(self) -> bool {
        self.is_nan()
    }
    fn from_bits64(bits: u64) -> Self {
        // One in eight values is special, so NaNs and signed zeros are frequent enough to be compared often.
        match bits >> 61 {
            0 => [
                f32::NAN,
                -f32::NAN,
                0.0,
                -0.0,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::MIN_POSITIVE / 2.0,
                1.0,
            ][(bits & 7) as usize],
            1 => f32::from_bits(bits as u32), // any bit pattern: other NaN payloads, subnormals
            _ => ((bits >> 8) as i32 % 1000) as f32 / 8.0, // small values, so equal values are common
        }
    }
    kernel_methods!(f32);
}

impl sealed::Sealed for f64 {}
impl Element for f64 {
    const NAME: &'static str = "f64";
    const IS_FLOAT: bool = true;
    #[inline(always)]
    fn is_nan(self) -> bool {
        self.is_nan()
    }
    fn from_bits64(bits: u64) -> Self {
        match bits >> 61 {
            0 => [
                f64::NAN,
                -f64::NAN,
                0.0,
                -0.0,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::MIN_POSITIVE / 2.0,
                1.0,
            ][(bits & 7) as usize],
            1 => f64::from_bits(bits.rotate_left(3)),
            _ => ((bits >> 8) as i32 % 1000) as f64 / 8.0,
        }
    }
    kernel_methods!(f64);
}

/// The scalar comparison: the definition every SIMD tier is tested against.
#[inline(always)]
pub fn scalar_cmp<T: Element>(op: Op, order: FloatOrder, a: T, b: T) -> bool {
    if T::IS_FLOAT && order == FloatOrder::Total {
        let ord = match (a.is_nan(), b.is_nan()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            // Neither is NaN, so `partial_cmp` is defined; it treats -0.0 and +0.0 as equal.
            (false, false) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
        };
        return match op {
            Op::Eq => ord == Ordering::Equal,
            Op::Ne => ord != Ordering::Equal,
            Op::Lt => ord == Ordering::Less,
            Op::Le => ord != Ordering::Greater,
            Op::Gt => ord == Ordering::Greater,
            Op::Ge => ord != Ordering::Less,
        };
    }
    match op {
        Op::Eq => a == b,
        Op::Ne => a != b,
        Op::Lt => a < b,
        Op::Le => a <= b,
        Op::Gt => a > b,
        Op::Ge => a >= b,
    }
}

/// The scalar inclusive BETWEEN: `lo <= x && x <= hi` under `order`.
#[inline(always)]
pub fn scalar_between<T: Element>(order: FloatOrder, x: T, lo: T, hi: T) -> bool {
    scalar_cmp(Op::Le, order, lo, x) && scalar_cmp(Op::Le, order, x, hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ieee_and_total_orders() {
        let nan = f64::NAN;
        for op in ALL_OPS {
            assert_eq!(
                scalar_cmp(op, FloatOrder::Ieee, nan, nan),
                op == Op::Ne,
                "{op:?}"
            );
        }
        assert!(scalar_cmp(Op::Eq, FloatOrder::Total, nan, -nan));
        assert!(scalar_cmp(Op::Gt, FloatOrder::Total, nan, f64::INFINITY));
        assert!(scalar_cmp(Op::Lt, FloatOrder::Total, f64::INFINITY, nan));
        assert!(scalar_cmp(Op::Eq, FloatOrder::Total, -0.0, 0.0));
        assert!(scalar_cmp(Op::Eq, FloatOrder::Ieee, -0.0f32, 0.0));
        assert!(!scalar_cmp(Op::Lt, FloatOrder::Total, -0.0, 0.0));
        assert!(scalar_between(FloatOrder::Total, nan, 0.0, nan));
        assert!(!scalar_between(FloatOrder::Ieee, nan, 0.0, nan));
        assert!(scalar_cmp(Op::Lt, FloatOrder::Total, -7i32, 3));
    }
}
