//! `DECIMAL(p, s)`: exact decimals, coefficient × 10^−scale with |coefficient| < 10^38 and scale 0 to 38
//! (wiki CrossDB-Storage-Format, "Values and types"). Arithmetic is exact or fails: no operation rounds unless it
//! is given a [`RoundingMode`].

use crate::error::ValueError;
use crate::num::big::Big;
use crate::num::{I256, U256};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

/// The largest precision: 38 digits.
pub const MAX_PRECISION: u8 = 38;

const TY: &str = "DECIMAL";

/// 10^38: every coefficient's magnitude is below it.
const LIMIT: i128 = 100_000_000_000_000_000_000_000_000_000_000_000_000;

/// How a result that needs rounding is rounded. The names and meanings are .NET's `MidpointRounding`
/// (<https://learn.microsoft.com/en-us/dotnet/api/system.midpointrounding>): `ToEven` and `AwayFromZero` round to
/// the nearest value and differ only at a midpoint (to the even neighbour, or to the neighbour farther from zero);
/// `ToZero`, `ToNegativeInfinity` and `ToPositiveInfinity` are directed roundings. For the binary floats they are
/// IEEE 754-2019's rounding-direction attributes (section 4.3): roundTiesToEven, roundTiesToAway,
/// roundTowardZero, roundTowardNegative and roundTowardPositive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RoundingMode {
    ToEven,
    AwayFromZero,
    ToZero,
    ToNegativeInfinity,
    ToPositiveInfinity,
}

impl RoundingMode {
    /// Whether a magnitude truncated to `kept` is increased by one unit. `negative` is the result's sign, `odd`
    /// whether the truncated magnitude is odd, `half` whether the dropped part is at least half a unit and `rest`
    /// whether anything beyond that half is non-zero (so dropped part = half exactly when `half && !rest`).
    pub(crate) fn rounds_up(self, negative: bool, odd: bool, half: bool, rest: bool) -> bool {
        match self {
            RoundingMode::ToEven => half && (rest || odd),
            RoundingMode::AwayFromZero => half,
            RoundingMode::ToZero => false,
            RoundingMode::ToNegativeInfinity => negative && (half || rest),
            RoundingMode::ToPositiveInfinity => !negative && (half || rest),
        }
    }

    /// [`RoundingMode::rounds_up`] for a quotient: remainder `r` of a division by `d` (r < d).
    fn rounds_up_rem(self, negative: bool, odd: bool, r: &Big, d: &Big) -> bool {
        if r.is_zero() {
            return false;
        }
        let (half, rest) = match r.shl(1).cmp(d) {
            Ordering::Less => (false, true),
            Ordering::Equal => (true, false),
            Ordering::Greater => (true, true),
        };
        self.rounds_up(negative, odd, half, rest)
    }
}

/// An exact decimal: `coefficient × 10^−scale`, |coefficient| < 10^38, scale 0 to 38.
///
/// Equality, ordering and hashing are numeric: `1.0 == 1.00`.
#[derive(Debug, Clone, Copy)]
pub struct Decimal {
    coefficient: i128,
    scale: u8,
}

fn pow10_i128(k: u32) -> i128 {
    10i128.pow(k)
}

fn pow10_u256(k: u32) -> U256 {
    let mut v = U256::ONE;
    for _ in 0..k {
        v = v.wrapping_mul(U256::from_u64(10));
    }
    v
}

fn out_of_range(reason: &'static str) -> ValueError {
    ValueError::OutOfRange { ty: TY, reason }
}

fn overflow() -> ValueError {
    ValueError::Overflow { ty: TY }
}

fn check_scale(scale: u8) -> Result<(), ValueError> {
    if scale > MAX_PRECISION {
        Err(out_of_range("scale above 38"))
    } else {
        Ok(())
    }
}

/// The decimal digit count of a magnitude (0 for zero).
fn digit_count(mut v: u128) -> u8 {
    let mut n = 0;
    while v > 0 {
        v /= 10;
        n += 1;
    }
    n
}

impl Decimal {
    pub const ZERO: Decimal = Decimal {
        coefficient: 0,
        scale: 0,
    };

    /// `coefficient × 10^−scale`; `OutOfRange` if |coefficient| ≥ 10^38 or scale > 38.
    pub fn new(coefficient: i128, scale: u8) -> Result<Decimal, ValueError> {
        check_scale(scale)?;
        if coefficient.unsigned_abs() >= LIMIT as u128 {
            return Err(out_of_range("more than 38 digits"));
        }
        Ok(Decimal { coefficient, scale })
    }

    pub fn coefficient(self) -> i128 {
        self.coefficient
    }

    pub fn scale(self) -> u8 {
        self.scale
    }

    pub fn is_zero(self) -> bool {
        self.coefficient == 0
    }

    pub fn is_negative(self) -> bool {
        self.coefficient < 0
    }

    /// Whether the value fits `DECIMAL(precision, scale)` as it is: |coefficient| < 10^precision.
    pub fn fits_precision(self, precision: u8) -> bool {
        precision <= MAX_PRECISION && self.digits() <= precision
    }

    /// Parses the canonical text exactly, keeping the written scale (`"12.50"` has scale 2): an optional `-`, the
    /// integer digits (`0` or digits without a leading zero), then optionally `.` and one or more fraction digits.
    /// No `+`, no exponent, no whitespace. `-0` and `-0.00` are zero (a decimal has no negative zero).
    pub fn parse(text: &str) -> Result<Decimal, ValueError> {
        let bad = |reason: &'static str| ValueError::Parse {
            ty: TY,
            text: text.to_string(),
            reason,
        };
        let (neg, body) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (int, frac) = match body.split_once('.') {
            Some((i, f)) => (i, Some(f)),
            None => (body, None),
        };
        let all_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if int.is_empty() {
            return Err(bad("no digits before the decimal point"));
        }
        if !all_digits(int) {
            return Err(bad(
                "only digits, one optional '.' and a leading '-' are allowed",
            ));
        }
        if int.len() > 1 && int.starts_with('0') {
            return Err(bad("leading zero"));
        }
        let frac = frac.unwrap_or("");
        if body.contains('.') && frac.is_empty() {
            return Err(bad("no digits after the decimal point"));
        }
        if !all_digits(frac) {
            return Err(bad(
                "only digits, one optional '.' and a leading '-' are allowed",
            ));
        }
        if frac.len() > usize::from(MAX_PRECISION) {
            return Err(out_of_range("scale above 38"));
        }
        let mut c: i128 = 0;
        for b in int.bytes().chain(frac.bytes()) {
            c = c * 10 + i128::from(b - b'0');
            if c >= LIMIT {
                return Err(out_of_range("more than 38 digits"));
            }
        }
        Ok(Decimal {
            coefficient: if neg { -c } else { c },
            scale: frac.len() as u8,
        })
    }

    /// The value at scale `scale`, rounded with `mode`. `Overflow` if that needs more than 38 digits;
    /// `OutOfRange` if `scale` > 38.
    pub fn rescale(self, scale: u8, mode: RoundingMode) -> Result<Decimal, ValueError> {
        check_scale(scale)?;
        if scale >= self.scale {
            let k = u32::from(scale - self.scale);
            let c = self
                .coefficient
                .checked_mul(pow10_i128(k))
                .filter(|c| c.unsigned_abs() < LIMIT as u128);
            return c
                .map(|coefficient| Decimal { coefficient, scale })
                .ok_or_else(overflow);
        }
        let d = pow10_i128(u32::from(self.scale - scale));
        let q = self.coefficient / d;
        let r = (self.coefficient % d).unsigned_abs();
        let up = RoundingMode::rounds_up_rem(
            mode,
            self.coefficient < 0,
            q % 2 != 0,
            &Big::from_u128(r),
            &Big::from_u128(d as u128),
        );
        let mag = q.unsigned_abs() + u128::from(up);
        let coefficient = if self.coefficient < 0 {
            -(mag as i128)
        } else {
            mag as i128
        };
        Decimal::new(coefficient, scale).map_err(|_| overflow())
    }

    /// The value at scale `scale`, or `Inexact` if that would drop a non-zero digit.
    pub fn rescale_exact(self, scale: u8) -> Result<Decimal, ValueError> {
        check_scale(scale)?;
        if scale < self.scale && self.coefficient % pow10_i128(u32::from(self.scale - scale)) != 0 {
            return Err(ValueError::Inexact { ty: TY });
        }
        self.rescale(scale, RoundingMode::ToZero)
    }

    /// Number of significant digits of the coefficient (0 for zero): the decimal length of |coefficient|, so
    /// `12.50` (coefficient 1250) has 4.
    pub fn digits(self) -> u8 {
        digit_count(self.coefficient.unsigned_abs())
    }

    /// For the key: `None` for zero, else (negative, E, digits d1..dn with no leading or trailing zero) so that the
    /// value is ±0.d1…dn × 10^E. The digits are numbers 0 to 9, not ASCII.
    pub fn normalized(self) -> Option<(bool, i32, Vec<u8>)> {
        if self.coefficient == 0 {
            return None;
        }
        let mut mag = self.coefficient.unsigned_abs();
        let len = i32::from(digit_count(mag));
        while mag.is_multiple_of(10) {
            mag /= 10;
        }
        let mut digits = Vec::new();
        while mag > 0 {
            digits.push((mag % 10) as u8);
            mag /= 10;
        }
        digits.reverse();
        Some((self.coefficient < 0, len - i32::from(self.scale), digits))
    }

    /// The inverse of [`Decimal::normalized`], at scale `scale`: the value ±0.d1…dn × 10^E. Rejects digits that
    /// are not normalized (empty, a digit above 9, a leading or trailing zero) with `OutOfRange`, a value that
    /// needs more than 38 digits at that scale with `OutOfRange`, and a value that has digits below the scale
    /// with `Inexact`.
    pub fn from_normalized(
        negative: bool,
        exponent: i32,
        digits: &[u8],
        scale: u8,
    ) -> Result<Decimal, ValueError> {
        check_scale(scale)?;
        if digits.is_empty()
            || digits.iter().any(|&d| d > 9)
            || digits[0] == 0
            || digits[digits.len() - 1] == 0
        {
            return Err(out_of_range("digits are not normalized"));
        }
        // value = D × 10^(E − n), with D the digits as an integer; at scale s the coefficient is
        // D × 10^(E − n + s).
        let shift = i64::from(exponent) - digits.len() as i64 + i64::from(scale);
        if shift < 0 {
            return Err(ValueError::Inexact { ty: TY });
        }
        if digits.len() as i64 + shift > i64::from(MAX_PRECISION) {
            return Err(out_of_range("more than 38 digits"));
        }
        let mut c: i128 = 0;
        for &d in digits {
            c = c * 10 + i128::from(d);
        }
        c *= pow10_i128(shift as u32);
        Decimal::new(if negative { -c } else { c }, scale)
    }

    /// The coefficient at scale `scale` ≥ self.scale, as a 256-bit integer (exact: at most 76 digits).
    fn aligned(self, scale: u8) -> I256 {
        let m = pow10_u256(u32::from(scale - self.scale))
            .wrapping_mul(U256::from(self.coefficient.unsigned_abs()));
        I256::from_sign_magnitude(self.coefficient < 0, m).expect("below 10^76")
    }

    fn from_i256(v: I256, scale: u8) -> Result<Decimal, ValueError> {
        let mag = v.unsigned_abs();
        if mag >= U256::from(LIMIT as u128) {
            return Err(overflow());
        }
        let c = i128::try_from(v).map_err(|_| overflow())?;
        Decimal::new(c, scale)
    }

    /// The exact sum at scale max(self.scale, other.scale); `Overflow` if it needs more than 38 digits.
    pub fn checked_add(self, other: Decimal) -> Result<Decimal, ValueError> {
        let s = self.scale.max(other.scale);
        let sum = self
            .aligned(s)
            .checked_add(other.aligned(s))
            .map_err(|_| overflow())?;
        Decimal::from_i256(sum, s)
    }

    /// The exact difference at scale max(self.scale, other.scale); `Overflow` if it needs more than 38 digits.
    pub fn checked_sub(self, other: Decimal) -> Result<Decimal, ValueError> {
        let s = self.scale.max(other.scale);
        let diff = self
            .aligned(s)
            .checked_sub(other.aligned(s))
            .map_err(|_| overflow())?;
        Decimal::from_i256(diff, s)
    }

    /// The exact product at scale self.scale + other.scale. If that scale is above 38 or the coefficient needs
    /// more than 38 digits, trailing zero digits are dropped (lowering the scale) until it fits; if a non-zero
    /// digit would have to go, the result is `Overflow`. The product is never rounded.
    pub fn checked_mul(self, other: Decimal) -> Result<Decimal, ValueError> {
        let limit = U256::from(LIMIT as u128);
        let mut p = U256::from(self.coefficient.unsigned_abs())
            .wrapping_mul(U256::from(other.coefficient.unsigned_abs()));
        let mut s = u32::from(self.scale) + u32::from(other.scale);
        while (s > u32::from(MAX_PRECISION) || p >= limit) && s > 0 {
            let (q, r) = p.div_rem_u64(10);
            if r != 0 {
                break;
            }
            p = q;
            s -= 1;
        }
        if s > u32::from(MAX_PRECISION) || p >= limit {
            return Err(overflow());
        }
        let mag = u128::try_from(p).expect("below 10^38") as i128;
        let neg = (self.coefficient < 0) != (other.coefficient < 0);
        Decimal::new(if neg { -mag } else { mag }, s as u8)
    }

    /// self ÷ other at scale `scale`, rounded with `mode`. `DivisionByZero` if `other` is zero, `Overflow` if the
    /// quotient needs more than 38 digits at that scale, `OutOfRange` if `scale` > 38.
    pub fn checked_div(
        self,
        other: Decimal,
        scale: u8,
        mode: RoundingMode,
    ) -> Result<Decimal, ValueError> {
        check_scale(scale)?;
        if other.coefficient == 0 {
            return Err(ValueError::DivisionByZero);
        }
        // (a × 10^−sa) / (b × 10^−sb) × 10^s = a × 10^(s + sb − sa) / b.
        let k = i64::from(scale) + i64::from(other.scale) - i64::from(self.scale);
        let mut num = Big::from_u128(self.coefficient.unsigned_abs());
        let mut den = Big::from_u128(other.coefficient.unsigned_abs());
        if k >= 0 {
            num = num.mul(&Big::pow10(k as u64));
        } else {
            den = den.mul(&Big::pow10((-k) as u64));
        }
        let (q, r) = num.divmod(&den);
        let neg = (self.coefficient < 0) != (other.coefficient < 0);
        let q = if mode.rounds_up_rem(neg, q.is_odd(), &r, &den) {
            q.add_u64(1)
        } else {
            q
        };
        match q.to_u128() {
            Some(m) if m < LIMIT as u128 => {
                Decimal::new(if neg { -(m as i128) } else { m as i128 }, scale)
            }
            _ => Err(overflow()),
        }
    }

    /// The normalized form: trailing zero digits removed from the coefficient (zero is 0 at scale 0).
    fn reduced(self) -> (i128, u8) {
        if self.coefficient == 0 {
            return (0, 0);
        }
        let (mut c, mut s) = (self.coefficient, self.scale);
        while s > 0 && c % 10 == 0 {
            c /= 10;
            s -= 1;
        }
        (c, s)
    }
}

impl std::ops::Neg for Decimal {
    type Output = Decimal;
    /// −self at the same scale (always in range: the range is symmetric).
    fn neg(self) -> Decimal {
        Decimal {
            coefficient: -self.coefficient,
            scale: self.scale,
        }
    }
}

impl PartialEq for Decimal {
    fn eq(&self, o: &Decimal) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}

impl Eq for Decimal {}

impl Ord for Decimal {
    /// Numeric order: the coefficients compared at the larger scale.
    fn cmp(&self, o: &Decimal) -> Ordering {
        let s = self.scale.max(o.scale);
        self.aligned(s).cmp(&o.aligned(s))
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, o: &Decimal) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Hash for Decimal {
    /// Hashes the normalized form, so numerically equal values hash alike.
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.reduced().hash(state);
    }
}

impl fmt::Display for Decimal {
    /// The canonical text: exactly `scale` fraction digits, `-` only for a negative non-zero value.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = usize::from(self.scale);
        let digits = format!("{:0width$}", self.coefficient.unsigned_abs(), width = s + 1);
        let (int, frac) = digits.split_at(digits.len() - s);
        if self.coefficient < 0 {
            f.write_str("-")?;
        }
        f.write_str(int)?;
        if s > 0 {
            f.write_str(".")?;
            f.write_str(frac)?;
        }
        Ok(())
    }
}
