//! The built-in functions of `grammar/functions-1.txt` that the evaluator runs. Their semantics are PostgreSQL's
//! (the catalogue's `pg-math` and `pg-cond` sources), with CrossDB's rounding (decision 114) and errors
//! (decisions 112 and 115). The transcendental functions use `crossdb-prims`' libm (decision 104).

use crate::error::EvalError;
use crate::eval::{Bindings, Datum, Evaluator, compare};
use crate::num::{self, Arith};
use crossdb_ir::{ExprId, Ir};
use crossdb_prims::libm;
use crossdb_types::num::{Ieee, RoundingMode};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use std::borrow::Borrow;
use std::cmp::Ordering;

/// The `fn.<name>` functions this evaluator runs.
pub const FUNCTIONS: &[&str] = &[
    "abs", "acos", "asin", "atan", "atan2", "ceil", "ceiling", "coalesce", "cos", "exp", "floor",
    "greatest", "least", "ln", "log", "log10", "mod", "nullif", "pi", "power", "round", "sign",
    "sin", "sqrt", "tan", "trunc",
];

pub(crate) fn call<R: Borrow<Ir>>(
    ev: &Evaluator<R>,
    name: &str,
    ty: &Type,
    args: &[ExprId],
    b: &dyn Bindings,
) -> Result<Datum, EvalError> {
    match name {
        "coalesce" => {
            for a in args {
                if let Some(v) = ev.eval(*a, b)? {
                    return Ok(Some(v));
                }
            }
            return Ok(None);
        }
        "nullif" => {
            let coll = ev.operands_collation(args);
            let Some(x) = ev.eval(args[0], b)? else {
                return Ok(None);
            };
            return match ev.eval(args[1], b)? {
                Some(y) if crate::eval::equal(&x, &y, coll)? == Some(true) => Ok(None),
                _ => Ok(Some(x)),
            };
        }
        // NULL arguments are ignored; the result is NULL only when every argument is (PostgreSQL's GREATEST and
        // LEAST).
        "greatest" | "least" => {
            let coll = ev.operands_collation(args);
            let want = if name == "greatest" {
                Ordering::Greater
            } else {
                Ordering::Less
            };
            let mut best: Option<Value> = None;
            for a in args {
                if let Some(v) = ev.eval(*a, b)? {
                    best = match best {
                        Some(cur) if compare(&v, &cur, coll)? != Some(want) => Some(cur),
                        _ => Some(v),
                    };
                }
            }
            return Ok(best);
        }
        _ => {}
    }
    if !FUNCTIONS.contains(&name) {
        return Err(EvalError::not_built(format!("fn.{name}")));
    }
    // The rest are strict: a NULL argument gives NULL.
    let mut vals = Vec::with_capacity(args.len());
    for a in args {
        match ev.eval(*a, b)? {
            None => return Ok(None),
            Some(v) => vals.push(v),
        }
    }
    let places = |i: usize| -> Result<i64, EvalError> {
        match vals.get(i) {
            None => Ok(0),
            Some(v) => num::as_int(v)
                .map(|n| {
                    let m = i64::try_from(n.mag.0[0]).unwrap_or(i64::MAX);
                    if n.neg { -m } else { m }
                })
                .ok_or_else(|| EvalError::invalid("rounding places are not an integer")),
        }
    };
    match name {
        "abs" => num::abs(&vals[0], ty).map(Some),
        "sign" => num::sign(&vals[0], ty).map(Some),
        "ceil" | "ceiling" => {
            num::round(&vals[0], ty, 0, RoundingMode::ToPositiveInfinity).map(Some)
        }
        "floor" => num::round(&vals[0], ty, 0, RoundingMode::ToNegativeInfinity).map(Some),
        "round" => num::round(&vals[0], ty, places(1)?, RoundingMode::AwayFromZero).map(Some),
        "trunc" => num::round(&vals[0], ty, places(1)?, RoundingMode::ToZero).map(Some),
        "mod" => num::arith(Arith::Mod, &vals[0], &vals[1], ty).map(Some),
        _ => {
            let f = |i: usize| -> Result<f64, EvalError> {
                match num::convert(&vals[i], &Type::Float64)? {
                    Value::Float64(x) => Ok(x),
                    _ => Err(EvalError::invalid("not FLOAT64")),
                }
            };
            let r = match name {
                "pi" => std::f64::consts::PI,
                "sqrt" => sqrt(f(0)?)?,
                "exp" => exp(f(0)?)?,
                "ln" => log_arg(f(0)?)?.map_or_else(|x| x, libm::ln),
                "log10" => log_arg(f(0)?)?.map_or_else(|x| x, libm::log10),
                "log" => log(f(0)?, f(1)?)?,
                "power" => power(f(0)?, f(1)?)?,
                "sin" | "cos" | "tan" => {
                    let x = f(0)?;
                    if x.is_infinite() {
                        return Err(EvalError::out_of_range(
                            Type::Float64,
                            "input is out of range",
                        ));
                    }
                    match name {
                        "sin" => libm::sin(x),
                        "cos" => libm::cos(x),
                        _ => libm::tan(x),
                    }
                }
                "asin" | "acos" => {
                    let x = f(0)?;
                    if x.abs() > 1.0 {
                        return Err(EvalError::out_of_range(
                            Type::Float64,
                            "input is out of range",
                        ));
                    }
                    if name == "asin" {
                        libm::asin(x)
                    } else {
                        libm::acos(x)
                    }
                }
                "atan" => libm::atan(f(0)?),
                "atan2" => libm::atan2(f(0)?, f(1)?),
                _ => return Err(EvalError::not_built(format!("fn.{name}"))),
            };
            num::convert(&Value::Float64(r), ty).map(Some)
        }
    }
}

/// `SQRT`: 2201F for a negative number; the IEEE 754 square root, correctly rounded.
fn sqrt(x: f64) -> Result<f64, EvalError> {
    if x < 0.0 {
        return Err(EvalError::Power {
            reason: "cannot take square root of a negative number",
        });
    }
    Ok(Ieee::sqrt(x, RoundingMode::ToEven))
}

/// `EXP`: 22003 when a finite argument overflows to infinity or underflows to zero.
fn exp(x: f64) -> Result<f64, EvalError> {
    let r = libm::exp(x);
    if x.is_finite() && r.is_infinite() {
        return Err(EvalError::out_of_range(Type::Float64, "overflow"));
    }
    if x.is_finite() && r == 0.0 {
        return Err(EvalError::out_of_range(Type::Float64, "underflow"));
    }
    Ok(r)
}

/// The argument of `LN` and `LOG10`: 2201E for zero or a negative number; `Err(x)` passes a NaN through.
fn log_arg(x: f64) -> Result<Result<f64, f64>, EvalError> {
    if x.is_nan() {
        return Ok(Err(x));
    }
    if x == 0.0 {
        return Err(EvalError::Logarithm {
            reason: "cannot take logarithm of zero",
        });
    }
    if x < 0.0 {
        return Err(EvalError::Logarithm {
            reason: "cannot take logarithm of a negative number",
        });
    }
    Ok(Ok(x))
}

/// `LOG(b, x)`, the logarithm of x to base b: ln x ÷ ln b. 2201E for a base or argument of zero or below, 22012 for
/// base 1 (PostgreSQL's `log(b, x)`).
fn log(base: f64, x: f64) -> Result<f64, EvalError> {
    let (Ok(lb), Ok(lx)) = (log_arg(base)?, log_arg(x)?) else {
        return Ok(f64::NAN);
    };
    if lb == 1.0 {
        return Err(EvalError::DivisionByZero);
    }
    Ok(libm::ln(lx) / libm::ln(lb))
}

/// `POWER(x, y)`: PostgreSQL's checks (2201F for zero to a negative power and for a negative number to a
/// non-integer power; 22003 when finite arguments overflow, or underflow to zero from a non-zero base).
fn power(x: f64, y: f64) -> Result<f64, EvalError> {
    if x.is_nan() || y.is_nan() {
        return Ok(libm::pow(x, y));
    }
    if x == 0.0 && y < 0.0 {
        return Err(EvalError::Power {
            reason: "zero raised to a negative power is undefined",
        });
    }
    if x < 0.0 && num::round_integral(y, RoundingMode::ToNegativeInfinity) != y {
        return Err(EvalError::Power {
            reason: "a negative number raised to a non-integer power yields a complex result",
        });
    }
    let r = libm::pow(x, y);
    if r.is_infinite() && x.is_finite() && y.is_finite() {
        return Err(EvalError::out_of_range(Type::Float64, "overflow"));
    }
    if r == 0.0 && x != 0.0 && x.is_finite() && y.is_finite() {
        return Err(EvalError::out_of_range(Type::Float64, "underflow"));
    }
    Ok(r)
}
