//! Numbers: conversions between the numeric types, the arithmetic operators and the rounding functions.
//!
//! - Integers are computed in 256 bits (`I256` or `U256`) and range-checked against the result type, so an
//!   overflow is CQ-RUN-0002 (22003) and a zero divisor CQ-RUN-0001 (22012). Division truncates toward zero and the
//!   remainder takes the dividend's sign, as PostgreSQL's integer operators do.
//! - `DECIMAL` results are computed exactly on 256-bit coefficients and rounded once to the result type's scale, a
//!   half away from zero (decision 114); a result with more digits than the type's precision is 22003.
//! - Floats run through `crossdb-types`' IEEE 754 core in round-to-nearest-even. As PostgreSQL's float operators
//!   (decision 112), division by zero is 22012 and a finite operation whose result overflows to an infinity, or a
//!   non-zero product or quotient that underflows to zero, is 22003.

use crate::error::EvalError;
use crossdb_types::num::{Decimal, F16, F128, F256, I256, Ieee, RoundingMode, U256};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

/// An arithmetic operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

/// An integer of any width: sign and magnitude. Zero is never negative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Int {
    pub neg: bool,
    pub mag: U256,
}

impl Int {
    pub(crate) fn new(neg: bool, mag: U256) -> Int {
        Int {
            neg: neg && !mag.is_zero(),
            mag,
        }
    }

    fn from_i128(v: i128) -> Int {
        Int::new(v < 0, U256::from(v.unsigned_abs()))
    }

    fn from_i256(v: I256) -> Int {
        Int::new(v.is_negative(), v.unsigned_abs())
    }

    fn to_i256(self, ty: &Type) -> Result<I256, EvalError> {
        I256::from_sign_magnitude(self.neg, self.mag)
            .map_err(|_| EvalError::out_of_range(ty, "the value needs more than 256 bits"))
    }
}

/// Whether the type is signed and its width, for the integer types.
pub(crate) fn int_bits(ty: &Type) -> Option<(bool, u32)> {
    Some(match ty {
        Type::Int8 => (true, 8),
        Type::Int16 => (true, 16),
        Type::Int32 => (true, 32),
        Type::Int64 => (true, 64),
        Type::Int128 => (true, 128),
        Type::Int256 => (true, 256),
        Type::UInt8 => (false, 8),
        Type::UInt16 => (false, 16),
        Type::UInt32 => (false, 32),
        Type::UInt64 => (false, 64),
        Type::UInt128 => (false, 128),
        Type::UInt256 => (false, 256),
        _ => return None,
    })
}

pub(crate) fn is_float(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Float16 | Type::Float32 | Type::Float64 | Type::Float128 | Type::Float256
    )
}

pub(crate) fn is_numeric(ty: &Type) -> bool {
    int_bits(ty).is_some() || is_float(ty) || matches!(ty, Type::Decimal { .. })
}

/// The integer in an integer value.
pub(crate) fn as_int(v: &Value) -> Option<Int> {
    Some(match v {
        Value::Int8(x) => Int::from_i128((*x).into()),
        Value::Int16(x) => Int::from_i128((*x).into()),
        Value::Int32(x) => Int::from_i128((*x).into()),
        Value::Int64(x) => Int::from_i128((*x).into()),
        Value::Int128(x) => Int::from_i128(*x),
        Value::Int256(x) => Int::from_i256(*x),
        Value::UInt8(x) => Int::new(false, U256::from(u128::from(*x))),
        Value::UInt16(x) => Int::new(false, U256::from(u128::from(*x))),
        Value::UInt32(x) => Int::new(false, U256::from(u128::from(*x))),
        Value::UInt64(x) => Int::new(false, U256::from(u128::from(*x))),
        Value::UInt128(x) => Int::new(false, U256::from(*x)),
        Value::UInt256(x) => Int::new(false, *x),
        _ => return None,
    })
}

/// The integer as a value of integer type `ty`, or 22003 if it is outside the type's range.
pub(crate) fn int_value(i: Int, ty: &Type) -> Result<Value, EvalError> {
    let (signed, bits) =
        int_bits(ty).ok_or_else(|| EvalError::invalid(format!("{ty} is not an integer type")))?;
    let limit = if signed {
        let half = U256::ONE << (bits - 1);
        if i.neg {
            half
        } else {
            half.wrapping_sub(U256::ONE)
        }
    } else if i.neg {
        return Err(EvalError::out_of_range(ty, "a negative value"));
    } else if bits == 256 {
        U256::MAX
    } else {
        (U256::ONE << bits).wrapping_sub(U256::ONE)
    };
    if i.mag > limit {
        return Err(EvalError::out_of_range(ty, "the value doesn't fit"));
    }
    if bits == 256 {
        return Ok(if signed {
            Value::Int256(i.to_i256(ty)?)
        } else {
            Value::UInt256(i.mag)
        });
    }
    let mag = u128::try_from(i.mag)
        .map_err(|_| EvalError::invalid("a checked magnitude above 128 bits"))?;
    if signed {
        let v = if i.neg {
            (mag as i128).wrapping_neg()
        } else {
            mag as i128
        };
        Ok(match bits {
            8 => Value::Int8(v as i8),
            16 => Value::Int16(v as i16),
            32 => Value::Int32(v as i32),
            64 => Value::Int64(v as i64),
            _ => Value::Int128(v),
        })
    } else {
        Ok(match bits {
            8 => Value::UInt8(mag as u8),
            16 => Value::UInt16(mag as u16),
            32 => Value::UInt32(mag as u32),
            64 => Value::UInt64(mag as u64),
            _ => Value::UInt128(mag),
        })
    }
}

fn pow10_u256(k: u32) -> Option<U256> {
    let mut p = U256::ONE;
    for _ in 0..k {
        p = p.checked_mul(U256::from(10u128)).ok()?;
    }
    Some(p)
}

fn pow10_i256(k: u32) -> Option<I256> {
    pow10_u256(k).and_then(|p| I256::try_from(p).ok())
}

/// Whether a magnitude truncated to `q` goes up by one: `half` is whether the dropped part is at least half a
/// unit, `beyond` whether it is more than exactly half (`RoundingMode`'s meanings).
fn rounds_up(
    mode: RoundingMode,
    neg: bool,
    odd: bool,
    half: bool,
    beyond: bool,
    nonzero: bool,
) -> bool {
    match mode {
        RoundingMode::ToEven => half && (beyond || odd),
        RoundingMode::AwayFromZero => half,
        RoundingMode::ToZero => false,
        RoundingMode::ToNegativeInfinity => neg && nonzero,
        RoundingMode::ToPositiveInfinity => !neg && nonzero,
    }
}

/// `mag` rounded to a multiple of 10^k with `mode` (`neg` is the value's sign); `None` if the result needs more
/// than 256 bits.
fn round_mag(mag: U256, neg: bool, k: u32, mode: RoundingMode) -> Option<U256> {
    if k == 0 || mag.is_zero() {
        return Some(mag);
    }
    let Some(unit) = pow10_u256(k) else {
        // 10^k is above 2^256 > 2 × mag: the result is zero, or one unit for a directed rounding away from zero.
        return match rounds_up(mode, neg, false, false, false, true) {
            true => None,
            false => Some(U256::ZERO),
        };
    };
    let (q, r) = mag.div_rem(unit)?;
    let twice = r.checked_add(r).ok();
    let (half, beyond) = match twice {
        Some(t) => (t >= unit, t > unit),
        None => (true, true),
    };
    let lowest_odd = q.bit(0);
    let q = if rounds_up(mode, neg, lowest_odd, half, beyond, !r.is_zero()) {
        q.checked_add(U256::ONE).ok()?
    } else {
        q
    };
    q.checked_mul(unit).ok()
}

/// A `DECIMAL` coefficient at scale `from` rounded to scale `to` with `mode`.
fn rescale_i256(
    c: I256,
    from: u32,
    to: u32,
    mode: RoundingMode,
    ty: &Type,
) -> Result<I256, EvalError> {
    if to >= from {
        let p =
            pow10_i256(to - from).ok_or_else(|| EvalError::out_of_range(ty, "too many digits"))?;
        return c
            .checked_mul(p)
            .map_err(|_| EvalError::out_of_range(ty, "too many digits"));
    }
    let k = from - to;
    let neg = c.is_negative();
    let mag = round_mag(c.unsigned_abs(), neg, k, mode)
        .ok_or_else(|| EvalError::out_of_range(ty, "too many digits"))?;
    let unit = pow10_u256(k).ok_or_else(|| EvalError::out_of_range(ty, "too many digits"))?;
    let (q, _) = mag
        .div_rem(unit)
        .ok_or_else(|| EvalError::invalid("10^k is zero"))?;
    I256::from_sign_magnitude(neg, q).map_err(|_| EvalError::out_of_range(ty, "too many digits"))
}

/// A coefficient at the type's scale as a `DECIMAL(p, s)` value, or 22003 if it has more than p digits.
fn decimal_value(c: I256, ty: &Type) -> Result<Value, EvalError> {
    let Type::Decimal { precision, scale } = ty else {
        return Err(EvalError::invalid(format!("{ty} is not DECIMAL")));
    };
    let limit = pow10_u256(u32::from(*precision))
        .ok_or_else(|| EvalError::invalid("precision above 77"))?;
    if c.unsigned_abs() >= limit {
        return Err(EvalError::out_of_range(
            ty,
            format!("more than {precision} digits"),
        ));
    }
    let c = i128::try_from(c).map_err(|_| EvalError::out_of_range(ty, "more than 38 digits"))?;
    Decimal::new(c, *scale)
        .map(Value::Decimal)
        .map_err(|e| EvalError::from_value(e, ty))
}

/// A numeric value as an exact decimal (integers at scale 0); 22003 for an integer of more than 38 digits.
fn as_decimal(v: &Value, ty: &Type) -> Result<Decimal, EvalError> {
    match v {
        Value::Decimal(d) => Ok(*d),
        _ => {
            let i = as_int(v).ok_or_else(|| {
                EvalError::invalid(format!("{} is not an exact number", v.kind()))
            })?;
            let c = i.to_i256(ty)?;
            let c = i128::try_from(c)
                .map_err(|_| EvalError::out_of_range(ty, "more than 38 digits"))?;
            Decimal::new(c, 0).map_err(|e| EvalError::from_value(e, ty))
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Floats, through the `Ieee` trait.

/// The fields of a float: sign, biased exponent and trailing significand.
fn fields<T: Ieee>(x: T) -> (bool, u64, U256) {
    let t = T::FRACTION_BITS;
    let w = T::EXPONENT_BITS;
    let bits = x.to_bits256();
    let frac = (bits << (256 - t)) >> (256 - t);
    let exp = ((bits >> t) << (256 - w)) >> (256 - w);
    (bits.bit(w + t), exp.0[0], frac)
}

fn max_exp<T: Ieee>() -> u64 {
    (1u64 << T::EXPONENT_BITS) - 1
}

fn bias<T: Ieee>() -> i64 {
    (1i64 << (T::EXPONENT_BITS - 1)) - 1
}

pub(crate) fn is_inf<T: Ieee>(x: T) -> bool {
    let (_, e, f) = fields(x);
    e == max_exp::<T>() && f.is_zero()
}

pub(crate) fn is_zero<T: Ieee>(x: T) -> bool {
    let (_, e, f) = fields(x);
    e == 0 && f.is_zero()
}

fn is_finite<T: Ieee>(x: T) -> bool {
    fields(x).1 != max_exp::<T>()
}

/// A finite non-zero float's magnitude as m × 2^e, m an integer (not normalized).
fn mant_exp<T: Ieee>(x: T) -> (U256, i64) {
    let (_, e, f) = fields(x);
    let t = i64::from(T::FRACTION_BITS);
    if e == 0 {
        (f, 1 - bias::<T>() - t)
    } else {
        (
            f | (U256::ONE << T::FRACTION_BITS),
            e as i64 - bias::<T>() - t,
        )
    }
}

/// a | b, limb by limb.
fn or(a: U256, b: U256) -> U256 {
    let mut r = [0u64; 4];
    for (i, v) in r.iter_mut().enumerate() {
        *v = a.0[i] | b.0[i];
    }
    U256(r)
}

/// The float with this sign, magnitude r × 2^e, which must be exactly representable (r may be zero).
fn exact_float<T: Ieee>(neg: bool, r: U256, e: i64) -> T {
    let t = T::FRACTION_BITS;
    let w = T::EXPONENT_BITS;
    let sign = if neg {
        U256::ONE << (w + t)
    } else {
        U256::ZERO
    };
    if r.is_zero() {
        return T::from_bits256(sign);
    }
    let len = i64::from(r.bit_len());
    let p = i64::from(t) + 1;
    let top = e + len - 1;
    let emin = 1 - bias::<T>();
    let bits = if top >= emin {
        let m = r << ((p - len) as u32);
        let frac = m.wrapping_sub(U256::ONE << t);
        let biased = U256::from((top + bias::<T>()) as u128) << t;
        or(or(sign, biased), frac)
    } else {
        // The value is representable, so when e is below the subnormal exponent the low bits of r are zero.
        let shift = e - (emin - i64::from(t));
        let frac = if shift >= 0 {
            r << (shift as u32)
        } else {
            r >> ((-shift) as u32)
        };
        or(sign, frac)
    };
    T::from_bits256(bits)
}

fn nan<T: Ieee>() -> T {
    let z = T::from_f64(0.0);
    z.div(z, RoundingMode::ToEven)
}

fn abs_float<T: Ieee>(x: T) -> T {
    if x.is_sign_negative() { x.negate() } else { x }
}

/// The exact remainder of x ÷ y truncated toward zero (C's `fmod`): the sign of x, |r| < |y|.
pub(crate) fn fmod<T: Ieee>(x: T, y: T) -> T {
    if x.is_nan() || y.is_nan() {
        return x.add(y, RoundingMode::ToEven);
    }
    if is_inf(x) || is_zero(y) {
        return nan();
    }
    if is_inf(y) || is_zero(x) {
        return x;
    }
    if abs_float(x).ieee_cmp(abs_float(y)) == Some(std::cmp::Ordering::Less) {
        return x;
    }
    let p = T::FRACTION_BITS + 1;
    let norm = |v: T| {
        let (m, e) = mant_exp(v);
        let s = p - m.bit_len();
        (m << s, e - i64::from(s))
    };
    let (mx, ex) = norm(x);
    let (my, ey) = norm(y);
    let rem = |a: U256| a.div_rem(my).map(|(_, r)| r).unwrap_or(U256::ZERO);
    let mut r = rem(mx);
    let mut d = ex - ey;
    let step = i64::from(255 - p);
    while d > 0 && !r.is_zero() {
        let s = d.min(step);
        r = rem(r << (s as u32));
        d -= s;
    }
    exact_float::<T>(x.is_sign_negative(), r, ey)
}

/// The float rounded to an integral value with `mode`; zero keeps the sign, NaNs and infinities stay.
pub(crate) fn round_integral<T: Ieee>(x: T, mode: RoundingMode) -> T {
    if !is_finite(x) || is_zero(x) {
        return x;
    }
    let (m, e) = mant_exp(x);
    if e >= 0 {
        return x;
    }
    let neg = x.is_sign_negative();
    let k = (-e) as u64;
    let (q, half, beyond, nonzero) = if k >= 256 {
        (U256::ZERO, false, false, true)
    } else {
        let k = k as u32;
        let q = m >> k;
        let dropped = m.wrapping_sub(q << k);
        let halfway = U256::ONE << (k - 1);
        (q, dropped >= halfway, dropped > halfway, !dropped.is_zero())
    };
    let q = if rounds_up(mode, neg, q.bit(0), half, beyond, nonzero) {
        q.wrapping_add(U256::ONE)
    } else {
        q
    };
    let r = T::from_u256(q);
    if neg { r.negate() } else { r }
}

/// A float type, for dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FloatTy {
    F16,
    F32,
    F64,
    F128,
    F256,
}

pub(crate) fn float_ty(ty: &Type) -> Option<FloatTy> {
    Some(match ty {
        Type::Float16 => FloatTy::F16,
        Type::Float32 => FloatTy::F32,
        Type::Float64 => FloatTy::F64,
        Type::Float128 => FloatTy::F128,
        Type::Float256 => FloatTy::F256,
        _ => return None,
    })
}

/// Runs `$body` with `$x` bound to the float in `$v` (any float variant) as its own type `T`, and wraps a returned
/// `T` back into the value variant.
macro_rules! on_float {
    ($v:expr, |$x:ident| $body:expr) => {
        match $v {
            Value::Float16($x) => Value::Float16($body),
            Value::Float32($x) => Value::Float32($body),
            Value::Float64($x) => Value::Float64($body),
            Value::Float128($x) => Value::Float128($body),
            Value::Float256($x) => Value::Float256($body),
            _ => unreachable!("on_float on a non-float"),
        }
    };
}

/// A float value as type `T`, from any float value.
fn float_as<T: Ieee>(v: &Value) -> Option<T> {
    Some(match v {
        Value::Float16(x) => x.convert::<T>(RoundingMode::ToEven),
        Value::Float32(x) => x.convert::<T>(RoundingMode::ToEven),
        Value::Float64(x) => x.convert::<T>(RoundingMode::ToEven),
        Value::Float128(x) => x.convert::<T>(RoundingMode::ToEven),
        Value::Float256(x) => x.convert::<T>(RoundingMode::ToEven),
        _ => return None,
    })
}

/// Any numeric value converted to the float type `T` (decision 112: an infinity from a finite value, or zero from
/// a non-zero value, is 22003).
fn to_float<T: Ieee>(v: &Value, ty: &Type) -> Result<T, EvalError> {
    let r: T = if let Some(i) = as_int(v) {
        if i.neg {
            T::from_i256(i.to_i256(ty)?)
        } else {
            T::from_u256(i.mag)
        }
    } else if let Value::Decimal(d) = v {
        T::from_decimal(*d, RoundingMode::ToEven)
    } else if let Some(r) = float_as::<T>(v) {
        let finite_in = match v {
            Value::Float16(x) => is_finite(*x) && !is_zero(*x),
            Value::Float32(x) => is_finite(*x) && !is_zero(*x),
            Value::Float64(x) => is_finite(*x) && !is_zero(*x),
            Value::Float128(x) => is_finite(*x) && !is_zero(*x),
            Value::Float256(x) => is_finite(*x) && !is_zero(*x),
            _ => false,
        };
        if finite_in && is_zero(r) {
            return Err(EvalError::out_of_range(ty, "underflow"));
        }
        if finite_in && is_inf(r) {
            return Err(EvalError::out_of_range(ty, "overflow"));
        }
        return Ok(r);
    } else {
        return Err(EvalError::invalid(format!("{} is not a number", v.kind())));
    };
    if is_inf(r) {
        return Err(EvalError::out_of_range(ty, "overflow"));
    }
    Ok(r)
}

/// Any numeric value as a value of float type `ty`.
fn float_value(v: &Value, ty: &Type) -> Result<Value, EvalError> {
    let ft = float_ty(ty).ok_or_else(|| EvalError::invalid(format!("{ty} is not a float type")))?;
    Ok(match ft {
        FloatTy::F16 => Value::Float16(to_float::<F16>(v, ty)?),
        FloatTy::F32 => Value::Float32(to_float::<f32>(v, ty)?),
        FloatTy::F64 => Value::Float64(to_float::<f64>(v, ty)?),
        FloatTy::F128 => Value::Float128(to_float::<F128>(v, ty)?),
        FloatTy::F256 => Value::Float256(to_float::<F256>(v, ty)?),
    })
}

/// A float rounded to an integer with `mode`, as an [`Int`]; 22003 for NaN, an infinity or more than 256 bits.
fn float_to_int<T: Ieee>(x: T, mode: RoundingMode, ty: &Type) -> Result<Int, EvalError> {
    if !is_finite(x) {
        return Err(EvalError::out_of_range(
            ty,
            "NaN or an infinity has no integer value",
        ));
    }
    let r = round_integral(x, mode);
    if is_zero(r) {
        return Ok(Int::new(false, U256::ZERO));
    }
    let (m, e) = mant_exp(r);
    let mag = if e >= 0 {
        if i64::from(m.bit_len()) + e > 256 {
            return Err(EvalError::out_of_range(ty, "the value doesn't fit"));
        }
        m << (e as u32)
    } else {
        m >> ((-e) as u32)
    };
    Ok(Int::new(r.is_sign_negative(), mag))
}

// ---------------------------------------------------------------------------------------------------------------
// Conversions.

/// A numeric value converted to the numeric type `to` (`CAST` and the operands of arithmetic). Floats round to an
/// integer to nearest, ties to even, and `DECIMAL`s a half away from zero (decision 114, PostgreSQL's float and
/// numeric casts); a value outside the target's range is 22003.
pub(crate) fn convert(v: &Value, to: &Type) -> Result<Value, EvalError> {
    if int_bits(to).is_some() {
        let i = if let Some(i) = as_int(v) {
            i
        } else if let Value::Decimal(d) = v {
            let r = d
                .rescale(0, RoundingMode::AwayFromZero)
                .map_err(|e| EvalError::from_value(e, to))?;
            Int::from_i128(r.coefficient())
        } else {
            match v {
                Value::Float16(x) => float_to_int(*x, RoundingMode::ToEven, to)?,
                Value::Float32(x) => float_to_int(*x, RoundingMode::ToEven, to)?,
                Value::Float64(x) => float_to_int(*x, RoundingMode::ToEven, to)?,
                Value::Float128(x) => float_to_int(*x, RoundingMode::ToEven, to)?,
                Value::Float256(x) => float_to_int(*x, RoundingMode::ToEven, to)?,
                _ => return Err(EvalError::invalid(format!("{} is not a number", v.kind()))),
            }
        };
        return int_value(i, to);
    }
    if let Type::Decimal { scale, .. } = to {
        let s = u32::from(*scale);
        let c = if let Some(i) = as_int(v) {
            rescale_i256(i.to_i256(to)?, 0, s, RoundingMode::AwayFromZero, to)?
        } else if let Value::Decimal(d) = v {
            rescale_i256(
                I256::from(d.coefficient()),
                u32::from(d.scale()),
                s,
                RoundingMode::AwayFromZero,
                to,
            )?
        } else {
            let d = match v {
                Value::Float16(x) => x.to_decimal(*scale, RoundingMode::AwayFromZero),
                Value::Float32(x) => x.to_decimal(*scale, RoundingMode::AwayFromZero),
                Value::Float64(x) => x.to_decimal(*scale, RoundingMode::AwayFromZero),
                Value::Float128(x) => x.to_decimal(*scale, RoundingMode::AwayFromZero),
                Value::Float256(x) => x.to_decimal(*scale, RoundingMode::AwayFromZero),
                _ => return Err(EvalError::invalid(format!("{} is not a number", v.kind()))),
            }
            .map_err(|e| EvalError::from_value(e, to))?;
            I256::from(d.coefficient())
        };
        return decimal_value(c, to);
    }
    if is_float(to) {
        return float_value(v, to);
    }
    Err(EvalError::invalid(format!("{to} is not a numeric type")))
}

// ---------------------------------------------------------------------------------------------------------------
// Arithmetic.

/// `a op b` with result type `ty`, the binder's arithmetic result type. The operands may be of other numeric
/// types: they are converted to it, or, for a `DECIMAL` result, computed with exactly.
pub(crate) fn arith(op: Arith, a: &Value, b: &Value, ty: &Type) -> Result<Value, EvalError> {
    if let Some((signed, _)) = int_bits(ty) {
        let x = as_int(&convert(a, ty)?).ok_or_else(|| EvalError::invalid("not an integer"))?;
        let y = as_int(&convert(b, ty)?).ok_or_else(|| EvalError::invalid("not an integer"))?;
        let err = |e| EvalError::from_value(e, ty);
        let r = if signed {
            let (x, y) = (x.to_i256(ty)?, y.to_i256(ty)?);
            Int::from_i256(
                match op {
                    Arith::Add => x.checked_add(y),
                    Arith::Sub => x.checked_sub(y),
                    Arith::Mul => x.checked_mul(y),
                    Arith::Div => x.checked_div(y),
                    Arith::Mod => x.checked_rem(y),
                }
                .map_err(err)?,
            )
        } else {
            let (x, y) = (x.mag, y.mag);
            Int::new(
                false,
                match op {
                    Arith::Add => x.checked_add(y),
                    Arith::Sub => x.checked_sub(y),
                    Arith::Mul => x.checked_mul(y),
                    Arith::Div => x.checked_div(y),
                    Arith::Mod => x.checked_rem(y),
                }
                .map_err(err)?,
            )
        };
        return int_value(r, ty);
    }
    if let Type::Decimal { scale, .. } = ty {
        let x = as_decimal(a, ty)?;
        let y = as_decimal(b, ty)?;
        let s = u32::from(*scale);
        let too_big = |_| EvalError::out_of_range(ty, "too many digits");
        let (cx, sx) = (I256::from(x.coefficient()), u32::from(x.scale()));
        let (cy, sy) = (I256::from(y.coefficient()), u32::from(y.scale()));
        let c = match op {
            Arith::Add | Arith::Sub | Arith::Mod => {
                let k = sx.max(sy);
                let ax = rescale_i256(cx, sx, k, RoundingMode::ToZero, ty)?;
                let ay = rescale_i256(cy, sy, k, RoundingMode::ToZero, ty)?;
                let r = match op {
                    Arith::Add => ax.checked_add(ay).map_err(too_big)?,
                    Arith::Sub => ax.checked_sub(ay).map_err(too_big)?,
                    _ => ax
                        .checked_rem(ay)
                        .map_err(|e| EvalError::from_value(e, ty))?,
                };
                rescale_i256(r, k, s, RoundingMode::AwayFromZero, ty)?
            }
            Arith::Mul => {
                let r = cx.checked_mul(cy).map_err(too_big)?;
                rescale_i256(r, sx + sy, s, RoundingMode::AwayFromZero, ty)?
            }
            Arith::Div => {
                let q = x
                    .checked_div(y, *scale, RoundingMode::AwayFromZero)
                    .map_err(|e| EvalError::from_value(e, ty))?;
                I256::from(q.coefficient())
            }
        };
        return decimal_value(c, ty);
    }
    let ft = float_ty(ty).ok_or_else(|| EvalError::invalid(format!("arithmetic on {ty}")))?;
    Ok(match ft {
        FloatTy::F16 => Value::Float16(float_arith(
            op,
            to_float::<F16>(a, ty)?,
            to_float(b, ty)?,
            ty,
        )?),
        FloatTy::F32 => Value::Float32(float_arith(
            op,
            to_float::<f32>(a, ty)?,
            to_float(b, ty)?,
            ty,
        )?),
        FloatTy::F64 => Value::Float64(float_arith(
            op,
            to_float::<f64>(a, ty)?,
            to_float(b, ty)?,
            ty,
        )?),
        FloatTy::F128 => Value::Float128(float_arith(
            op,
            to_float::<F128>(a, ty)?,
            to_float(b, ty)?,
            ty,
        )?),
        FloatTy::F256 => Value::Float256(float_arith(
            op,
            to_float::<F256>(a, ty)?,
            to_float(b, ty)?,
            ty,
        )?),
    })
}

/// Float `a op b` with PostgreSQL's checks (decision 112).
pub(crate) fn float_arith<T: Ieee>(op: Arith, a: T, b: T, ty: &Type) -> Result<T, EvalError> {
    let m = RoundingMode::ToEven;
    if matches!(op, Arith::Div | Arith::Mod) && is_zero(b) && !a.is_nan() {
        return Err(EvalError::DivisionByZero);
    }
    let r = match op {
        Arith::Add => a.add(b, m),
        Arith::Sub => a.sub(b, m),
        Arith::Mul => a.mul(b, m),
        Arith::Div => a.div(b, m),
        Arith::Mod => fmod(a, b),
    };
    check_float(r, &[a, b], op, ty)
}

/// 22003 when a finite computation overflowed to an infinity, or a product or quotient of non-zero finite values
/// underflowed to zero.
fn check_float<T: Ieee>(r: T, args: &[T], op: Arith, ty: &Type) -> Result<T, EvalError> {
    if is_inf(r) && args.iter().all(|a| is_finite(*a)) {
        return Err(EvalError::out_of_range(ty, "overflow"));
    }
    if is_zero(r) {
        let under = match op {
            Arith::Mul => args.iter().all(|a| !is_zero(*a) && is_finite(*a)),
            Arith::Div => !is_zero(args[0]) && is_finite(args[0]) && !is_inf(args[1]),
            _ => false,
        };
        if under {
            return Err(EvalError::out_of_range(ty, "underflow"));
        }
    }
    Ok(r)
}

/// `-a`.
pub(crate) fn neg(a: &Value, ty: &Type) -> Result<Value, EvalError> {
    if int_bits(ty).is_some() {
        let i = as_int(&convert(a, ty)?).ok_or_else(|| EvalError::invalid("not an integer"))?;
        return int_value(Int::new(!i.neg, i.mag), ty);
    }
    if let Value::Decimal(d) = convert(a, ty)? {
        return Ok(Value::Decimal(-d));
    }
    let v = convert(a, ty)?;
    if !is_float(ty) {
        return Err(EvalError::invalid(format!("negation of {ty}")));
    }
    Ok(on_float!(v, |x| x.negate()))
}

/// `ABS(a)`: 22003 for the most negative integer.
pub(crate) fn abs(a: &Value, ty: &Type) -> Result<Value, EvalError> {
    let v = convert(a, ty)?;
    if let Some(i) = as_int(&v) {
        return int_value(Int::new(false, i.mag), ty);
    }
    if let Value::Decimal(d) = v {
        return Ok(Value::Decimal(if d.is_negative() { -d } else { d }));
    }
    Ok(on_float!(v, |x| abs_float(x)))
}

/// `SIGN(a)`: −1, 0 or 1 in the argument's type. A float NaN gives 0, as PostgreSQL's float `sign` does.
pub(crate) fn sign(a: &Value, ty: &Type) -> Result<Value, EvalError> {
    let v = convert(a, ty)?;
    if let Some(i) = as_int(&v) {
        let s = if i.mag.is_zero() {
            0
        } else if i.neg {
            -1
        } else {
            1
        };
        return int_value(Int::from_i128(s), ty);
    }
    if let Value::Decimal(d) = v {
        let s: i128 = if d.is_zero() {
            0
        } else if d.is_negative() {
            -1
        } else {
            1
        };
        return decimal_value(
            rescale_i256(
                I256::from(s),
                0,
                u32::from(d.scale()),
                RoundingMode::ToZero,
                ty,
            )?,
            ty,
        );
    }
    Ok(on_float!(v, |x| {
        let zero = Ieee::from_f64(0.0);
        match x.ieee_cmp(zero) {
            Some(std::cmp::Ordering::Greater) => Ieee::from_f64(1.0),
            Some(std::cmp::Ordering::Less) => Ieee::from_f64(-1.0),
            _ => zero,
        }
    }))
}

/// `ROUND`, `TRUNC`, `CEIL` and `FLOOR` with `places` decimal places (0 when absent; negative rounds to tens,
/// hundreds, …), in the argument's type. `mode` is `AwayFromZero` for `ROUND` on exact types and `ToEven` on
/// floats (decision 114), `ToZero` for `TRUNC`, and the directed modes for `CEIL` and `FLOOR`.
pub(crate) fn round(
    a: &Value,
    ty: &Type,
    places: i64,
    mode: RoundingMode,
) -> Result<Value, EvalError> {
    let v = convert(a, ty)?;
    if let Some(i) = as_int(&v) {
        if places >= 0 {
            return Ok(v);
        }
        let k = u32::try_from(-places).unwrap_or(u32::MAX);
        let mag = round_mag(i.mag, i.neg, k.min(1000), mode)
            .ok_or_else(|| EvalError::out_of_range(ty, "the rounded value doesn't fit"))?;
        return int_value(Int::new(i.neg, mag), ty);
    }
    if let Value::Decimal(d) = v {
        let s = i64::from(d.scale());
        if places >= s {
            return Ok(v);
        }
        let k = u32::try_from(s - places).unwrap_or(u32::MAX).min(1000);
        let c = d.coefficient();
        let mag = round_mag(U256::from(c.unsigned_abs()), c < 0, k, mode)
            .ok_or_else(|| EvalError::out_of_range(ty, "the rounded value doesn't fit"))?;
        let c = I256::from_sign_magnitude(c < 0, mag)
            .map_err(|_| EvalError::out_of_range(ty, "too many digits"))?;
        return decimal_value(c, ty);
    }
    let float_mode = match mode {
        RoundingMode::AwayFromZero => RoundingMode::ToEven,
        m => m,
    };
    let r = match v {
        Value::Float16(x) => Value::Float16(round_float(x, places, float_mode, ty)?),
        Value::Float32(x) => Value::Float32(round_float(x, places, float_mode, ty)?),
        Value::Float64(x) => Value::Float64(round_float(x, places, float_mode, ty)?),
        Value::Float128(x) => Value::Float128(round_float(x, places, float_mode, ty)?),
        Value::Float256(x) => Value::Float256(round_float(x, places, float_mode, ty)?),
        _ => return Err(EvalError::invalid(format!("rounding {ty}"))),
    };
    Ok(r)
}

/// A float rounded to `places` decimal places: the exact value rounded once with `mode` (the binary value, not its
/// shortest decimal text, so 2.675, which is 2.67499999…, rounds to 2.67), then correctly rounded back to `T`.
fn round_float<T: Ieee>(x: T, places: i64, mode: RoundingMode, ty: &Type) -> Result<T, EvalError> {
    if places == 0 {
        return Ok(round_integral(x, mode));
    }
    if !is_finite(x) || is_zero(x) {
        return Ok(x);
    }
    let (m, e) = mant_exp(x);
    let neg = x.is_sign_negative();
    let sign = if neg { "-" } else { "" };
    let text = if places > 0 {
        if e >= 0 || places >= -e {
            return Ok(x);
        }
        // q = round(m × 10^places / 2^-e).
        let mut a = crate::big::Big::from_u256(m);
        a.mul_pow10(places as u64);
        let (q, half, beyond, nonzero) = a.shr_round((-e) as u64);
        let q = if rounds_up(mode, neg, q.is_odd(), half, beyond, nonzero) {
            q.add_one()
        } else {
            q
        };
        format!("{sign}{}e-{places}", q.to_decimal())
    } else {
        let n = places.unsigned_abs();
        // q = round(m × 2^e / 10^n): q' = floor(value / 10^(n−1)), then its last digit decides.
        let mut a = crate::big::Big::from_u256(m);
        let mut sticky = false;
        if e >= 0 {
            a.shl(e as u64);
        } else {
            let (q, half, _, nonzero) = a.shr_round((-e) as u64);
            sticky = half || nonzero;
            a = q;
        }
        sticky |= a.div_pow10(n - 1);
        let d = a.div_small(10);
        let half = d >= 5;
        let beyond = d > 5 || (d == 5 && sticky);
        let nonzero = d != 0 || sticky;
        let q = if rounds_up(mode, neg, a.is_odd(), half, beyond, nonzero) {
            a.add_one()
        } else {
            a
        };
        format!("{sign}{}e{n}", q.to_decimal())
    };
    let r = T::parse(&text).map_err(|e| EvalError::from_value(e, ty))?;
    if is_inf(r) {
        return Err(EvalError::out_of_range(ty, "overflow"));
    }
    Ok(r)
}

/// For tests: the generic float helpers on `f64`.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmod_matches_the_hardware_remainder() {
        let cases = [
            (5.5, 2.0),
            (-5.5, 2.0),
            (1e300, 3.0),
            (5e-324, 3e-324),
            (1.0, 1e-300),
            (7.0, -2.5),
            (0.1, 0.03),
            (1e308, 1e-308),
        ];
        for (x, y) in cases {
            let ours: f64 = fmod(x, y);
            assert_eq!(ours.to_bits(), (x % y).to_bits(), "{x} % {y}");
        }
    }

    #[test]
    fn round_integral_follows_the_mode() {
        let r = |x: f64, m| round_integral(x, m);
        assert_eq!(r(2.5, RoundingMode::ToEven), 2.0);
        assert_eq!(r(3.5, RoundingMode::ToEven), 4.0);
        assert_eq!(r(-2.5, RoundingMode::ToEven), -2.0);
        assert_eq!(r(2.5, RoundingMode::ToZero), 2.0);
        assert_eq!(r(-2.1, RoundingMode::ToNegativeInfinity), -3.0);
        assert_eq!(r(2.1, RoundingMode::ToPositiveInfinity), 3.0);
        assert!(r(-0.4, RoundingMode::ToEven).is_sign_negative());
        assert_eq!(
            r(4503599627370497.0, RoundingMode::ToEven),
            4503599627370497.0
        );
        assert_eq!(r(1e-300, RoundingMode::ToPositiveInfinity), 1.0);
    }

    #[test]
    fn exact_float_builds_subnormals_and_normals() {
        let x: f64 = exact_float(false, U256::ONE, -1074);
        assert_eq!(x, 5e-324);
        let y: f64 = exact_float(true, U256::from(3u128), -1);
        assert_eq!(y, -1.5);
    }
}
