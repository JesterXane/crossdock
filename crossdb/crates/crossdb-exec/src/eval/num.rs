//! Numbers: arithmetic, conversion and comparison across every numeric type (DB 23's `Decimal`, `I256`, `U256`
//! and IEEE floats). Each operation computes in the call's result type: exact integers through 256-bit
//! intermediates, decimals exactly at their scale, floats in the result's format with round-to-nearest-even.

use std::cmp::Ordering;

use crossdb_types::num::{Decimal, F16, F128, F256, I256, Ieee, RoundingMode, U256};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::error::{ExecError, Result};

/// How a decimal or float result is rounded to a narrower scale or an integer: half away from zero, as
/// PostgreSQL's `numeric` rounds ([Mathematical Functions](https://www.postgresql.org/docs/current/functions-math.html)).
pub const ROUND: RoundingMode = RoundingMode::AwayFromZero;
/// IEEE 754's default rounding for float arithmetic.
pub const NEAREST: RoundingMode = RoundingMode::ToEven;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

/// The bit width and signedness of an integer type.
pub fn integer(ty: &Type) -> Option<(bool, u32)> {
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

pub fn is_float(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Float16 | Type::Float32 | Type::Float64 | Type::Float128 | Type::Float256
    )
}

pub fn is_numeric(ty: &Type) -> bool {
    integer(ty).is_some() || is_float(ty) || matches!(ty, Type::Decimal { .. })
}

pub fn is_numeric_value(v: &Value) -> bool {
    matches!(
        v,
        Value::Int8(_)
            | Value::Int16(_)
            | Value::Int32(_)
            | Value::Int64(_)
            | Value::Int128(_)
            | Value::Int256(_)
            | Value::UInt8(_)
            | Value::UInt16(_)
            | Value::UInt32(_)
            | Value::UInt64(_)
            | Value::UInt128(_)
            | Value::UInt256(_)
            | Value::Decimal(_)
            | Value::Float16(_)
            | Value::Float32(_)
            | Value::Float64(_)
            | Value::Float128(_)
            | Value::Float256(_)
    )
}

fn range_err(ty: &Type) -> ExecError {
    ExecError::out_of_range(format!("the value is out of range for {}", ty.name()))
}

/// An exact integer value: signed through `I256`, or an unsigned value above `I256::MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Int {
    S(I256),
    U(U256),
}

fn int_of(v: &Value) -> Option<Int> {
    Some(Int::S(match v {
        Value::Int8(x) => I256::from(i64::from(*x)),
        Value::Int16(x) => I256::from(i64::from(*x)),
        Value::Int32(x) => I256::from(i64::from(*x)),
        Value::Int64(x) => I256::from(*x),
        Value::Int128(x) => I256::from(*x),
        Value::Int256(x) => *x,
        Value::UInt8(x) => I256::from(i64::from(*x)),
        Value::UInt16(x) => I256::from(i64::from(*x)),
        Value::UInt32(x) => I256::from(i64::from(*x)),
        Value::UInt64(x) => I256::from(u128::from(*x)),
        Value::UInt128(x) => I256::from(*x),
        Value::UInt256(x) => match I256::try_from(*x) {
            Ok(s) => s,
            Err(_) => return Some(Int::U(*x)),
        },
        Value::Boolean(b) => I256::from(i64::from(*b)),
        _ => return None,
    }))
}

/// The value as an `I256`, if it is an integer that fits.
pub fn to_i256(v: &Value) -> Option<I256> {
    match int_of(v)? {
        Int::S(s) => Some(s),
        Int::U(_) => None,
    }
}

/// The value as an `i64`, if it is an integer that fits.
pub fn to_i64(v: &Value) -> Option<i64> {
    let s = to_i256(v)?;
    i128::try_from(s).ok().and_then(|x| i64::try_from(x).ok())
}

/// An integer type's value from an exact integer; `CQ-RUN-0002` when it doesn't fit.
pub fn int_value(x: I256, ty: &Type) -> Result<Value> {
    let err = || range_err(ty);
    let small = i128::try_from(x).ok();
    Ok(match ty {
        Type::Int8 => Value::Int8(small.and_then(|v| i8::try_from(v).ok()).ok_or_else(err)?),
        Type::Int16 => Value::Int16(small.and_then(|v| i16::try_from(v).ok()).ok_or_else(err)?),
        Type::Int32 => Value::Int32(small.and_then(|v| i32::try_from(v).ok()).ok_or_else(err)?),
        Type::Int64 => Value::Int64(small.and_then(|v| i64::try_from(v).ok()).ok_or_else(err)?),
        Type::Int128 => Value::Int128(small.ok_or_else(err)?),
        Type::Int256 => Value::Int256(x),
        Type::UInt8 => Value::UInt8(small.and_then(|v| u8::try_from(v).ok()).ok_or_else(err)?),
        Type::UInt16 => Value::UInt16(small.and_then(|v| u16::try_from(v).ok()).ok_or_else(err)?),
        Type::UInt32 => Value::UInt32(small.and_then(|v| u32::try_from(v).ok()).ok_or_else(err)?),
        Type::UInt64 => Value::UInt64(small.and_then(|v| u64::try_from(v).ok()).ok_or_else(err)?),
        Type::UInt128 => Value::UInt128(if x.is_negative() {
            return Err(err());
        } else {
            u128::try_from(x.to_bits()).map_err(|_| err())?
        }),
        Type::UInt256 => Value::UInt256(U256::try_from(x).map_err(|_| err())?),
        _ => {
            return Err(ExecError::internal(format!(
                "{} is not an integer type",
                ty.name()
            )));
        }
    })
}

fn int_to_value(x: Int, ty: &Type) -> Result<Value> {
    match x {
        Int::S(s) => int_value(s, ty),
        Int::U(u) if *ty == Type::UInt256 => Ok(Value::UInt256(u)),
        Int::U(_) => Err(range_err(ty)),
    }
}

/// The value as a `Decimal`, exactly: integers and decimals only.
pub fn to_decimal(v: &Value) -> Result<Option<Decimal>> {
    if let Value::Decimal(d) = v {
        return Ok(Some(*d));
    }
    let Some(i) = int_of(v) else {
        return Ok(None);
    };
    let Int::S(s) = i else {
        return Err(range_err(&Type::Decimal {
            precision: 38,
            scale: 0,
        }));
    };
    let c = i128::try_from(s).map_err(|_| {
        range_err(&Type::Decimal {
            precision: 38,
            scale: 0,
        })
    })?;
    Ok(Some(Decimal::new(c, 0)?))
}

/// A `DECIMAL(p, s)` value: rescaled to `s` (rounded half away from zero) and checked against `p`.
pub fn decimal_value(d: Decimal, precision: u8, scale: u8) -> Result<Value> {
    let ty = Type::Decimal { precision, scale };
    let r = d.rescale(scale, ROUND).map_err(|_| range_err(&ty))?;
    if !r.fits_precision(precision) {
        return Err(range_err(&ty));
    }
    Ok(Value::Decimal(r))
}

/// The value in float format `T`, rounded to nearest; `None` for a non-number.
fn float_of<T: Ieee>(v: &Value) -> Option<T> {
    Some(match v {
        Value::Float16(x) => x.convert(NEAREST),
        Value::Float32(x) => x.convert(NEAREST),
        Value::Float64(x) => x.convert(NEAREST),
        Value::Float128(x) => x.convert(NEAREST),
        Value::Float256(x) => x.convert(NEAREST),
        Value::Decimal(d) => T::from_decimal(*d, NEAREST),
        _ => match int_of(v)? {
            Int::S(s) => T::from_i256(s),
            Int::U(u) => T::from_u256(u),
        },
    })
}

/// The value as an `f64` (rounded to nearest), for the FLOAT64 math functions.
pub fn to_f64(v: &Value) -> Option<f64> {
    float_of::<f64>(v)
}

fn float_value<T: Ieee>(x: T, ty: &Type) -> Value {
    match ty {
        Type::Float16 => Value::Float16(x.convert::<F16>(NEAREST)),
        Type::Float32 => Value::Float32(x.convert::<f32>(NEAREST)),
        Type::Float128 => Value::Float128(x.convert::<F128>(NEAREST)),
        Type::Float256 => Value::Float256(x.convert::<F256>(NEAREST)),
        _ => Value::Float64(x.convert::<f64>(NEAREST)),
    }
}

/// A float of type `ty` from an `f64`.
pub fn f64_value(x: f64, ty: &Type) -> Value {
    float_value(x, ty)
}

/// Converts a number to the numeric type `ty`: integers by range check; to a decimal by rounding half away from
/// zero, as PostgreSQL's `numeric` does; floats to integers by rounding to nearest, ties to even, as PostgreSQL's
/// float-to-integer casts do (they call `rint`: `src/backend/utils/adt/float.c`, `dtoi4`).
pub fn convert(v: &Value, ty: &Type) -> Result<Value> {
    if integer(ty).is_some() {
        if let Some(i) = int_of(v) {
            return int_to_value(i, ty);
        }
        if let Value::Decimal(d) = v {
            let r = d.rescale(0, ROUND).map_err(|_| range_err(ty))?;
            return int_value(I256::from(r.coefficient()), ty);
        }
        if is_numeric_value(v) {
            return float_to_int(v, ty);
        }
    } else if let Type::Decimal { precision, scale } = ty {
        if let Some(d) = to_decimal(v)? {
            return decimal_value(d, *precision, *scale);
        }
        if is_numeric_value(v) {
            let d =
                with_float(v, |x| float_to_decimal(x, *scale)).ok_or_else(|| range_err(ty))??;
            return decimal_value(d, *precision, *scale);
        }
    } else if is_float(ty) {
        return Ok(match ty {
            Type::Float16 => Value::Float16(float_of::<F16>(v).ok_or_else(|| mismatch(v, ty))?),
            Type::Float32 => Value::Float32(float_of::<f32>(v).ok_or_else(|| mismatch(v, ty))?),
            Type::Float64 => Value::Float64(float_of::<f64>(v).ok_or_else(|| mismatch(v, ty))?),
            Type::Float128 => Value::Float128(float_of::<F128>(v).ok_or_else(|| mismatch(v, ty))?),
            _ => Value::Float256(float_of::<F256>(v).ok_or_else(|| mismatch(v, ty))?),
        });
    }
    Err(mismatch(v, ty))
}

fn mismatch(v: &Value, ty: &Type) -> ExecError {
    ExecError::internal(format!(
        "can't convert a {} value to {}",
        v.kind(),
        ty.name()
    ))
}

/// Runs `f` on the float value in its own format.
fn with_float<R>(v: &Value, f: impl FnOnce(FloatRef) -> R) -> Option<R> {
    Some(match v {
        Value::Float16(x) => f(FloatRef::F16(*x)),
        Value::Float32(x) => f(FloatRef::F32(*x)),
        Value::Float64(x) => f(FloatRef::F64(*x)),
        Value::Float128(x) => f(FloatRef::F128(*x)),
        Value::Float256(x) => f(FloatRef::F256(*x)),
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum FloatRef {
    F16(F16),
    F32(f32),
    F64(f64),
    F128(F128),
    F256(F256),
}

fn float_to_decimal(x: FloatRef, scale: u8) -> Result<Decimal> {
    let r = match x {
        FloatRef::F16(v) => v.to_decimal(scale, ROUND),
        FloatRef::F32(v) => v.to_decimal(scale, ROUND),
        FloatRef::F64(v) => v.to_decimal(scale, ROUND),
        FloatRef::F128(v) => v.to_decimal(scale, ROUND),
        FloatRef::F256(v) => v.to_decimal(scale, ROUND),
    };
    r.map_err(ExecError::from)
}

/// A float rounded to nearest, ties to even, to an integer of type `ty`.
fn float_to_int(v: &Value, ty: &Type) -> Result<Value> {
    // Round in F256: its 237-bit significand holds every F128 and narrower value exactly.
    let x: F256 = float_of(v).ok_or_else(|| mismatch(v, ty))?;
    if x.is_nan() {
        return Err(range_err(ty));
    }
    let r = round_even(x);
    let (signed, _) = integer(ty).expect("an integer type");
    if signed || r.is_sign_negative() {
        int_value(r.to_i256().map_err(|_| range_err(ty))?, ty)
    } else {
        int_to_value(Int::U(r.to_u256().map_err(|_| range_err(ty))?), ty)
    }
}

/// `a op b` in the numeric type `ty`. Integer division truncates toward zero and `%` takes the dividend's sign,
/// as in PostgreSQL ([Mathematical Operators](https://www.postgresql.org/docs/current/functions-math.html)).
/// Division by zero is `CQ-RUN-0001` for every type, floats included, as PostgreSQL raises it.
pub fn arith(op: Op, a: &Value, b: &Value, ty: &Type) -> Result<Value> {
    if let Some((signed, _)) = integer(ty) {
        let (x, y) = (
            int_of(a).ok_or_else(|| mismatch(a, ty))?,
            int_of(b).ok_or_else(|| mismatch(b, ty))?,
        );
        return match (x, y) {
            (Int::S(x), Int::S(y)) if signed || !matches!(ty, Type::UInt256) => {
                int_value(int_op(op, x, y)?, ty)
            }
            _ => {
                let to_u = |i: Int| match i {
                    Int::S(s) => U256::try_from(s).map_err(|_| range_err(ty)),
                    Int::U(u) => Ok(u),
                };
                let (x, y) = (to_u(x)?, to_u(y)?);
                let r = match op {
                    Op::Add => x.checked_add(y),
                    Op::Sub => x.checked_sub(y),
                    Op::Mul => x.checked_mul(y),
                    Op::Div => x.checked_div(y),
                    Op::Mod => x.checked_rem(y),
                }
                .map_err(|e| map_overflow(e, ty))?;
                int_to_value(Int::U(r), ty)
            }
        };
    }
    if let Type::Decimal { precision, scale } = ty {
        let x = to_decimal(a)?.ok_or_else(|| mismatch(a, ty))?;
        let y = to_decimal(b)?.ok_or_else(|| mismatch(b, ty))?;
        let r = match op {
            Op::Add => x.checked_add(y),
            Op::Sub => x.checked_sub(y),
            Op::Mul => x.checked_mul(y),
            Op::Div => x.checked_div(y, *scale, ROUND),
            Op::Mod => decimal_mod(x, y),
        }
        .map_err(|e| map_overflow(e, ty))?;
        return decimal_value(r, *precision, *scale);
    }
    if is_float(ty) {
        return Ok(match ty {
            Type::Float16 => float_value(float_op::<F16>(op, a, b, ty)?, ty),
            Type::Float32 => float_value(float_op::<f32>(op, a, b, ty)?, ty),
            Type::Float64 => float_value(float_op::<f64>(op, a, b, ty)?, ty),
            Type::Float128 => float_value(float_op::<F128>(op, a, b, ty)?, ty),
            _ => float_value(float_op::<F256>(op, a, b, ty)?, ty),
        });
    }
    Err(ExecError::internal(format!(
        "{} is not a numeric type",
        ty.name()
    )))
}

fn map_overflow(e: crossdb_types::error::ValueError, ty: &Type) -> ExecError {
    match e {
        crossdb_types::error::ValueError::DivisionByZero => {
            ExecError::division_by_zero("division by zero")
        }
        _ => range_err(ty),
    }
}

fn int_op(op: Op, x: I256, y: I256) -> Result<I256> {
    let r = match op {
        Op::Add => x.checked_add(y),
        Op::Sub => x.checked_sub(y),
        Op::Mul => x.checked_mul(y),
        Op::Div => x.checked_div(y),
        Op::Mod => x.checked_rem(y),
    };
    r.map_err(|e| map_overflow(e, &Type::Int256))
}

/// `x − trunc(x / y) × y`, exact.
fn decimal_mod(
    x: Decimal,
    y: Decimal,
) -> std::result::Result<Decimal, crossdb_types::error::ValueError> {
    let q = x.checked_div(y, 0, RoundingMode::ToZero)?;
    x.checked_sub(q.checked_mul(y)?)
}

fn float_op<T: Ieee>(op: Op, a: &Value, b: &Value, ty: &Type) -> Result<T> {
    let x: T = float_of(a).ok_or_else(|| mismatch(a, ty))?;
    let y: T = float_of(b).ok_or_else(|| mismatch(b, ty))?;
    let zero = T::from_i128(0);
    if matches!(op, Op::Div | Op::Mod) && y.ieee_cmp(zero) == Some(Ordering::Equal) {
        return Err(ExecError::division_by_zero("division by zero"));
    }
    Ok(match op {
        Op::Add => x.add(y, NEAREST),
        Op::Sub => x.sub(y, NEAREST),
        Op::Mul => x.mul(y, NEAREST),
        Op::Div => x.div(y, NEAREST),
        Op::Mod => {
            // fmod: x − trunc(x / y) × y, computed with a fused multiply-add.
            let q = x.div(y, RoundingMode::ToZero);
            let t = trunc_float(q);
            t.negate().fma(y, x, NEAREST)
        }
    })
}

/// The float rounded to the nearest integer, ties to even (NaN and infinities are kept).
fn round_even<T: Ieee>(x: T) -> T {
    let t = trunc_float(x);
    let frac = x.sub(t, NEAREST);
    let half = T::from_f64(0.5);
    let one = T::from_i128(1);
    let up = if x.is_sign_negative() {
        t.sub(one, NEAREST)
    } else {
        t.add(one, NEAREST)
    };
    let a = if frac.is_sign_negative() {
        frac.negate()
    } else {
        frac
    };
    match a.ieee_cmp(half) {
        Some(Ordering::Greater) => up,
        Some(Ordering::Equal) => {
            // The even one of t and up.
            let two = T::from_i128(2);
            let h = t.div(two, NEAREST);
            if trunc_float(h).ieee_cmp(h) == Some(Ordering::Equal) {
                t
            } else {
                up
            }
        }
        _ => t,
    }
}

/// The float truncated toward zero (NaN and infinities are kept).
fn trunc_float<T: Ieee>(x: T) -> T {
    match x.to_i256() {
        Ok(i) => {
            let r = T::from_i256(i);
            if r.ieee_cmp(T::from_i128(0)) == Some(Ordering::Equal) && x.is_sign_negative() {
                r.negate()
            } else {
                r
            }
        }
        // NaN, an infinity, or a value so large it is already an integer.
        Err(_) => x,
    }
}

/// `−v` in its own type; `CQ-RUN-0002` for the most negative integer or a non-zero unsigned value.
pub fn neg(v: &Value, ty: &Type) -> Result<Value> {
    if integer(ty).is_some() {
        let x = to_i256(v).ok_or_else(|| range_err(ty))?;
        return int_value(x.checked_neg().map_err(|_| range_err(ty))?, ty);
    }
    Ok(match convert(v, ty)? {
        Value::Decimal(d) => Value::Decimal(-d),
        Value::Float16(x) => Value::Float16(x.negate()),
        Value::Float32(x) => Value::Float32(Ieee::negate(x)),
        Value::Float64(x) => Value::Float64(Ieee::negate(x)),
        Value::Float128(x) => Value::Float128(x.negate()),
        Value::Float256(x) => Value::Float256(x.negate()),
        other => return Err(mismatch(&other, ty)),
    })
}

/// The SQL order of two numbers of any numeric types, exactly: `None` when either is NaN.
pub fn cmp(a: &Value, b: &Value) -> Option<Ordering> {
    let (fa, fb) = (is_float_value(a), is_float_value(b));
    if fa || fb {
        let (x, y): (F256, F256) = (float_of(a)?, float_of(b)?);
        if x.is_nan() || y.is_nan() {
            // SQL orders NaN above every number and equal to itself (PostgreSQL's rule).
            return Some(x.is_nan().cmp(&y.is_nan()));
        }
        // F256 holds every DECIMAL(38) and INT256 value to within its 237-bit significand; exact ties beyond
        // that are not distinguishable here.
        return x.ieee_cmp(y);
    }
    match (a, b) {
        (Value::Decimal(_), _) | (_, Value::Decimal(_)) => {
            let (x, y) = (to_decimal(a).ok()??, to_decimal(b).ok()??);
            let s = x.scale().max(y.scale());
            let ax = I256::from(x.coefficient())
                .checked_mul(pow10(s - x.scale()))
                .ok()?;
            let by = I256::from(y.coefficient())
                .checked_mul(pow10(s - y.scale()))
                .ok()?;
            Some(ax.cmp(&by))
        }
        _ => match (int_of(a)?, int_of(b)?) {
            (Int::S(x), Int::S(y)) => Some(x.cmp(&y)),
            (Int::U(x), Int::U(y)) => Some(x.cmp(&y)),
            (Int::U(_), Int::S(_)) => Some(Ordering::Greater),
            (Int::S(_), Int::U(_)) => Some(Ordering::Less),
        },
    }
}

fn is_float_value(v: &Value) -> bool {
    matches!(
        v,
        Value::Float16(_)
            | Value::Float32(_)
            | Value::Float64(_)
            | Value::Float128(_)
            | Value::Float256(_)
    )
}

fn pow10(n: u8) -> I256 {
    let mut r = I256::ONE;
    for _ in 0..n {
        r = r
            .checked_mul(I256::from(10i64))
            .expect("10^76 fits in I256");
    }
    r
}

/// `v`'s sign as -1, 0 or 1 in its own type (NaN gives NaN).
pub fn sign(v: &Value, ty: &Type) -> Result<Value> {
    if is_float(ty) {
        let x = to_f64(v).unwrap_or(f64::NAN);
        let s = if x.is_nan() {
            f64::NAN
        } else if x > 0.0 {
            1.0
        } else if x < 0.0 {
            -1.0
        } else {
            0.0
        };
        return Ok(f64_value(s, ty));
    }
    let zero = Value::Int32(0);
    let s = match cmp(v, &zero) {
        Some(Ordering::Greater) => 1,
        Some(Ordering::Less) => -1,
        _ => 0,
    };
    convert(&Value::Int32(s), ty)
}

/// `|v|` in its own type.
pub fn abs(v: &Value, ty: &Type) -> Result<Value> {
    if cmp(v, &Value::Int32(0)) == Some(Ordering::Less) {
        neg(v, ty)
    } else if is_float(ty) {
        // −0 gives +0; NaN keeps its payload.
        Ok(match convert(v, ty)? {
            Value::Float64(x) => Value::Float64(x.abs()),
            Value::Float32(x) => Value::Float32(x.abs()),
            other => other,
        })
    } else {
        convert(v, ty)
    }
}

/// How `ROUND`, `TRUNC`, `CEIL` and `FLOOR` round.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rounding {
    Round,
    Trunc,
    Ceil,
    Floor,
}

impl Rounding {
    fn mode(self) -> RoundingMode {
        match self {
            Rounding::Round => RoundingMode::AwayFromZero,
            Rounding::Trunc => RoundingMode::ToZero,
            Rounding::Ceil => RoundingMode::ToPositiveInfinity,
            Rounding::Floor => RoundingMode::ToNegativeInfinity,
        }
    }
}

/// `ROUND(v, places)` and its kin, in `v`'s own type. Integers with negative places round to tens, hundreds, …
/// As in PostgreSQL ([Mathematical Functions](https://www.postgresql.org/docs/current/functions-math.html)),
/// `ROUND` breaks ties away from zero for exact numbers and to even for floats.
pub fn round(v: &Value, places: i32, how: Rounding, ty: &Type) -> Result<Value> {
    if integer(ty).is_some() {
        if places >= 0 {
            return convert(v, ty);
        }
        let x = to_decimal(v)?.ok_or_else(|| mismatch(v, ty))?;
        let r = round_decimal(x, places, how.mode()).map_err(|e| map_overflow(e, ty))?;
        return convert(&Value::Decimal(r), ty);
    }
    if let Type::Decimal { precision, scale } = ty {
        let x = to_decimal(v)?.ok_or_else(|| mismatch(v, ty))?;
        let r = round_decimal(x, places, how.mode()).map_err(|e| map_overflow(e, ty))?;
        return decimal_value(r, *precision, *scale);
    }
    let x = to_f64(v).ok_or_else(|| mismatch(v, ty))?;
    if !x.is_finite() {
        return Ok(f64_value(x, ty));
    }
    let f = 10f64.powi(places);
    let y = x * f;
    let r = match how {
        Rounding::Round => y.round_ties_even(),
        Rounding::Trunc => y.trunc(),
        Rounding::Ceil => y.ceil(),
        Rounding::Floor => y.floor(),
    } / f;
    Ok(f64_value(r, ty))
}

fn round_decimal(
    x: Decimal,
    places: i32,
    mode: RoundingMode,
) -> std::result::Result<Decimal, crossdb_types::error::ValueError> {
    if places >= i32::from(x.scale()) {
        return Ok(x);
    }
    if places >= 0 {
        return x.rescale(places as u8, mode)?.rescale(x.scale(), mode);
    }
    // Round to 10^−places: divide, round to an integer, multiply back.
    let k = (-places).min(76) as u8;
    let unit = Decimal::new(1, 0)?;
    let mut f = unit;
    for _ in 0..k {
        f = f.checked_mul(Decimal::new(10, 0)?)?;
    }
    let q = x.checked_div(f, 0, mode)?;
    q.checked_mul(f)?.rescale(x.scale(), mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(t: &str) -> Value {
        Value::Decimal(Decimal::parse(t).unwrap())
    }

    #[test]
    fn integer_arithmetic_checks_range() {
        assert_eq!(
            arith(
                Op::Add,
                &Value::Int32(i32::MAX),
                &Value::Int32(1),
                &Type::Int64
            )
            .unwrap(),
            Value::Int64(i64::from(i32::MAX) + 1)
        );
        let e = arith(
            Op::Add,
            &Value::Int32(i32::MAX),
            &Value::Int32(1),
            &Type::Int32,
        )
        .unwrap_err();
        assert_eq!(e.code, "CQ-RUN-0002");
        assert_eq!(
            arith(Op::Div, &Value::Int32(-7), &Value::Int32(2), &Type::Int32).unwrap(),
            Value::Int32(-3)
        );
        assert_eq!(
            arith(Op::Mod, &Value::Int32(-7), &Value::Int32(2), &Type::Int32).unwrap(),
            Value::Int32(-1)
        );
        let e = arith(Op::Div, &Value::Int32(1), &Value::Int32(0), &Type::Int32).unwrap_err();
        assert_eq!(e.code, "CQ-RUN-0001");
    }

    #[test]
    fn decimal_arithmetic_is_exact() {
        let ty = Type::Decimal {
            precision: 10,
            scale: 2,
        };
        assert_eq!(
            arith(Op::Add, &d("1.10"), &Value::Int32(2), &ty).unwrap(),
            d("3.10")
        );
        let ty3 = Type::Decimal {
            precision: 38,
            scale: 6,
        };
        assert_eq!(
            arith(Op::Div, &d("1"), &d("3"), &ty3).unwrap(),
            d("0.333333")
        );
        assert_eq!(arith(Op::Mod, &d("7.5"), &d("2"), &ty).unwrap(), d("1.50"));
        let e = arith(Op::Div, &d("1"), &d("0"), &ty).unwrap_err();
        assert_eq!(e.code, "CQ-RUN-0001");
    }

    #[test]
    fn floats_and_comparison() {
        assert_eq!(
            arith(
                Op::Mul,
                &Value::Float64(1.5),
                &Value::Int32(2),
                &Type::Float64
            )
            .unwrap(),
            Value::Float64(3.0)
        );
        assert_eq!(
            arith(
                Op::Mod,
                &Value::Float64(7.5),
                &Value::Float64(2.0),
                &Type::Float64
            )
            .unwrap(),
            Value::Float64(1.5)
        );
        assert_eq!(cmp(&d("1.50"), &Value::Int32(1)), Some(Ordering::Greater));
        assert_eq!(cmp(&d("2.0"), &Value::Int64(2)), Some(Ordering::Equal));
        assert_eq!(
            cmp(&Value::Float64(0.5), &d("0.25")),
            Some(Ordering::Greater)
        );
        assert_eq!(
            cmp(&Value::UInt256(U256::MAX), &Value::Int8(-1)),
            Some(Ordering::Greater)
        );
    }

    #[test]
    fn conversion_and_rounding() {
        assert_eq!(
            convert(&Value::Float64(2.5), &Type::Int32).unwrap(),
            Value::Int32(2)
        );
        assert_eq!(
            convert(&Value::Float64(3.5), &Type::Int32).unwrap(),
            Value::Int32(4)
        );
        assert_eq!(
            convert(&Value::Float64(-2.6), &Type::Int32).unwrap(),
            Value::Int32(-3)
        );
        assert_eq!(
            convert(
                &d("1.005"),
                &Type::Decimal {
                    precision: 5,
                    scale: 2
                }
            )
            .unwrap(),
            d("1.01")
        );
        assert!(convert(&Value::Int64(300), &Type::Int8).is_err());
        let ty = Type::Decimal {
            precision: 10,
            scale: 3,
        };
        assert_eq!(
            round(&d("1.255"), 2, Rounding::Round, &ty).unwrap(),
            d("1.260")
        );
        assert_eq!(
            round(&d("-1.255"), 1, Rounding::Floor, &ty).unwrap(),
            d("-1.300")
        );
        assert_eq!(
            round(&Value::Int32(1250), -2, Rounding::Round, &Type::Int32).unwrap(),
            Value::Int32(1300)
        );
        assert_eq!(
            abs(&Value::Int32(-4), &Type::Int32).unwrap(),
            Value::Int32(4)
        );
        assert_eq!(sign(&d("-0.5"), &ty).unwrap(), d("-1.000"));
    }
}
