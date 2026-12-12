//! Unbounded exact decimals for SQL/JSON path arithmetic (DB 41, decisions 43, 45 and 46).
//!
//! A value is ±digits × 10^exp with decimal digits, so every DOCUMENT number (an exact decimal of any size,
//! [`JsonNumber`]) is represented without loss. The arithmetic is schoolbook on decimal digits: written for
//! correctness, not speed (rule 20).

use std::cmp::Ordering;

use crossdb_types::document::JsonNumber;

use crate::error::{ExecError, Result};

/// The largest scale a quotient gets (PostgreSQL's `NUMERIC_MAX_DISPLAY_SCALE`, 1000).
pub const MAX_DIV_SCALE: i64 = 1000;
/// The significant digits a quotient gets at least (PostgreSQL's `NUMERIC_MIN_SIG_DIGITS`, 16).
pub const MIN_SIG_DIGITS: i64 = 16;
/// The most digits a number may have, against runaway results such as `1e100000 * 1e100000`.
pub const MAX_DIGITS: usize = 1 << 20;

/// An exact decimal: zero has no digits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BigDec {
    neg: bool,
    /// Most significant first, no leading or trailing zeros.
    digits: Vec<u8>,
    exp: i64,
}

impl BigDec {
    pub fn zero() -> BigDec {
        BigDec {
            neg: false,
            digits: Vec::new(),
            exp: 0,
        }
    }

    pub fn from_i64(v: i64) -> BigDec {
        let digits: Vec<u8> = v
            .unsigned_abs()
            .to_string()
            .bytes()
            .map(|b| b - b'0')
            .collect();
        BigDec::make(v < 0, digits, 0)
    }

    /// Normalizes: strips leading and trailing zeros; zero is never negative.
    fn make(neg: bool, mut digits: Vec<u8>, mut exp: i64) -> BigDec {
        let lead = digits.iter().take_while(|&&d| d == 0).count();
        digits.drain(..lead);
        while digits.last() == Some(&0) {
            digits.pop();
            exp += 1;
        }
        if digits.is_empty() {
            return BigDec::zero();
        }
        BigDec { neg, digits, exp }
    }

    pub fn from_json(n: &JsonNumber) -> BigDec {
        match n {
            JsonNumber::Zero => BigDec::zero(),
            JsonNumber::NonZero {
                negative,
                digits,
                exponent,
            } => {
                // 0.d1…dn × 10^e = d1…dn × 10^(e − n)
                let d: Vec<u8> = digits.bytes().map(|b| b - b'0').collect();
                let n = d.len() as i64;
                BigDec::make(*negative, d, exponent - n)
            }
        }
    }

    pub fn to_json(&self) -> JsonNumber {
        if self.digits.is_empty() {
            return JsonNumber::Zero;
        }
        JsonNumber::NonZero {
            negative: self.neg,
            digits: self.digits.iter().map(|d| (b'0' + d) as char).collect(),
            exponent: self.exp + self.digits.len() as i64,
        }
    }

    /// Parses decimal text: an optional sign, digits with an optional point, an optional exponent.
    pub fn parse(text: &str) -> Option<BigDec> {
        let t = text.trim();
        let (neg, t) = match t.as_bytes().first() {
            Some(b'-') => (true, &t[1..]),
            Some(b'+') => (false, &t[1..]),
            _ => (false, t),
        };
        let (mant, exp) = match t.find(['e', 'E']) {
            Some(i) => (&t[..i], t[i + 1..].parse::<i64>().ok()?),
            None => (t, 0),
        };
        let (int, frac) = match mant.find('.') {
            Some(i) => (&mant[..i], &mant[i + 1..]),
            None => (mant, ""),
        };
        if int.is_empty() && frac.is_empty() {
            return None;
        }
        if !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
            return None;
        }
        let digits: Vec<u8> = int.bytes().chain(frac.bytes()).map(|b| b - b'0').collect();
        if digits.len() > MAX_DIGITS {
            return None;
        }
        Some(BigDec::make(
            neg,
            digits,
            exp.checked_sub(frac.len() as i64)?,
        ))
    }

    pub fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    pub fn is_negative(&self) -> bool {
        self.neg
    }

    /// Whether the value has no fractional part.
    pub fn is_integer(&self) -> bool {
        self.exp >= 0
    }

    /// The number of digits after the point (0 for an integer).
    pub fn scale(&self) -> i64 {
        (-self.exp).max(0)
    }

    pub fn neg(&self) -> BigDec {
        let mut r = self.clone();
        if !r.is_zero() {
            r.neg = !r.neg;
        }
        r
    }

    pub fn abs(&self) -> BigDec {
        let mut r = self.clone();
        r.neg = false;
        r
    }

    /// The digits of |self| scaled to exponent `exp` (which must be ≤ self.exp).
    fn at_exp(&self, exp: i64) -> Vec<u8> {
        let mut d = self.digits.clone();
        d.extend(std::iter::repeat_n(0, (self.exp - exp) as usize));
        d
    }

    fn check(r: BigDec) -> Result<BigDec> {
        if r.digits.len() > MAX_DIGITS {
            return Err(ExecError::out_of_range(
                "an SQL/JSON path number has too many digits",
            ));
        }
        Ok(r)
    }

    pub fn add(&self, o: &BigDec) -> Result<BigDec> {
        if self.is_zero() {
            return Ok(o.clone());
        }
        if o.is_zero() {
            return Ok(self.clone());
        }
        let exp = self.exp.min(o.exp);
        if (self.exp - exp).max(o.exp - exp) as usize > MAX_DIGITS {
            return Err(ExecError::out_of_range(
                "an SQL/JSON path number has too many digits",
            ));
        }
        let (a, b) = (self.at_exp(exp), o.at_exp(exp));
        if self.neg == o.neg {
            return BigDec::check(BigDec::make(self.neg, mag_add(&a, &b), exp));
        }
        Ok(match mag_cmp(&a, &b) {
            Ordering::Equal => BigDec::zero(),
            Ordering::Greater => BigDec::make(self.neg, mag_sub(&a, &b), exp),
            Ordering::Less => BigDec::make(o.neg, mag_sub(&b, &a), exp),
        })
    }

    pub fn sub(&self, o: &BigDec) -> Result<BigDec> {
        self.add(&o.neg())
    }

    pub fn mul(&self, o: &BigDec) -> Result<BigDec> {
        if self.is_zero() || o.is_zero() {
            return Ok(BigDec::zero());
        }
        if self.digits.len() + o.digits.len() > MAX_DIGITS {
            return Err(ExecError::out_of_range(
                "an SQL/JSON path number has too many digits",
            ));
        }
        BigDec::check(BigDec::make(
            self.neg != o.neg,
            mag_mul(&self.digits, &o.digits),
            self.exp + o.exp,
        ))
    }

    /// PostgreSQL's base-10000 weight and first base-10000 digit of a non-zero value (`select_div_scale`).
    fn weight(&self) -> (i64, u32) {
        if self.is_zero() {
            return (0, 0);
        }
        let msd = self.exp + self.digits.len() as i64 - 1;
        let w = msd.div_euclid(4);
        let mut first = 0u32;
        for i in (0..4).rev() {
            first = first * 10 + u32::from(self.digit_at(4 * w + i));
        }
        (w, first)
    }

    /// The decimal digit of |self| at the position worth 10^p.
    fn digit_at(&self, p: i64) -> u8 {
        let n = self.digits.len() as i64;
        let k = n - 1 - (p - self.exp);
        if (0..n).contains(&k) {
            self.digits[k as usize]
        } else {
            0
        }
    }

    /// self ÷ o with PostgreSQL's `select_div_scale` (decision 46), rounded half away from zero.
    pub fn div(&self, o: &BigDec) -> Result<BigDec> {
        if o.is_zero() {
            return Err(ExecError::division_by_zero("division by zero"));
        }
        let (w1, f1) = self.weight();
        let (w2, f2) = o.weight();
        let mut q = w1 - w2;
        if f1 <= f2 {
            q -= 1;
        }
        let scale = (MIN_SIG_DIGITS - 4 * q)
            .max(self.scale())
            .max(o.scale())
            .clamp(0, MAX_DIV_SCALE);
        self.div_scaled(o, scale)
    }

    /// self ÷ o rounded half away from zero to `scale` digits after the point.
    pub fn div_scaled(&self, o: &BigDec, scale: i64) -> Result<BigDec> {
        if o.is_zero() {
            return Err(ExecError::division_by_zero("division by zero"));
        }
        if self.is_zero() {
            return Ok(BigDec::zero());
        }
        // q = round(a / b × 10^scale): a × 10^(ea + scale − eb) / b over the digit strings.
        let k = self.exp + scale - o.exp;
        let (num, den) = if k >= 0 {
            if k as usize > MAX_DIGITS {
                return Err(ExecError::out_of_range(
                    "an SQL/JSON path quotient has too many digits",
                ));
            }
            (self.at_exp(self.exp - k), o.digits.clone())
        } else {
            if (-k) as usize > MAX_DIGITS {
                return Ok(BigDec::zero());
            }
            (self.digits.clone(), o.at_exp(o.exp + k))
        };
        let (mut quot, rem) = mag_divmod(&num, &den);
        // Half away from zero: round up when 2 × rem ≥ den.
        if mag_cmp(&mag_add(&rem, &rem), &trim(&den)) != Ordering::Less {
            quot = mag_add(&quot, &[1]);
        }
        BigDec::check(BigDec::make(self.neg != o.neg, quot, -scale))
    }

    /// The remainder of truncating division; it takes the dividend's sign (PostgreSQL's `numeric` `%`).
    pub fn rem(&self, o: &BigDec) -> Result<BigDec> {
        if o.is_zero() {
            return Err(ExecError::division_by_zero("division by zero"));
        }
        if self.is_zero() {
            return Ok(BigDec::zero());
        }
        let exp = self.exp.min(o.exp);
        let (a, b) = (self.at_exp(exp), o.at_exp(exp));
        let (_, r) = mag_divmod(&a, &b);
        Ok(BigDec::make(self.neg, r, exp))
    }

    /// The integer part (rounding toward zero).
    pub fn trunc(&self) -> BigDec {
        if self.exp >= 0 {
            return self.clone();
        }
        let keep = (self.digits.len() as i64 + self.exp).max(0) as usize;
        BigDec::make(self.neg, self.digits[..keep].to_vec(), 0)
    }

    pub fn floor(&self) -> Result<BigDec> {
        let t = self.trunc();
        if self.neg && t != *self {
            t.sub(&BigDec::from_i64(1))
        } else {
            Ok(t)
        }
    }

    pub fn ceil(&self) -> Result<BigDec> {
        let t = self.trunc();
        if !self.neg && t != *self {
            t.add(&BigDec::from_i64(1))
        } else {
            Ok(t)
        }
    }

    /// Rounded half away from zero to `scale` digits after the point.
    pub fn round(&self, scale: i64) -> Result<BigDec> {
        self.div_scaled(&BigDec::from_i64(1), scale)
    }

    /// The number of significant digits before the point plus `scale` (for precision checks).
    pub fn integer_digits(&self) -> i64 {
        (self.digits.len() as i64 + self.exp).max(0)
    }

    /// Canonical decimal text (no exponent).
    pub fn to_plain(&self) -> String {
        if self.is_zero() {
            return "0".to_owned();
        }
        let mut s = String::new();
        if self.neg {
            s.push('-');
        }
        let d: String = self.digits.iter().map(|d| (b'0' + d) as char).collect();
        if self.exp >= 0 {
            s.push_str(&d);
            s.extend(std::iter::repeat_n('0', self.exp as usize));
        } else {
            let point = d.len() as i64 + self.exp;
            if point > 0 {
                s.push_str(&d[..point as usize]);
                s.push('.');
                s.push_str(&d[point as usize..]);
            } else {
                s.push_str("0.");
                s.extend(std::iter::repeat_n('0', (-point) as usize));
                s.push_str(&d);
            }
        }
        s
    }

    pub fn to_f64(&self) -> f64 {
        self.to_json().to_text().parse().unwrap_or(f64::NAN)
    }

    /// The exact value of a finite float's shortest round-trip text.
    pub fn from_f64(f: f64) -> Option<BigDec> {
        f.is_finite()
            .then(|| BigDec::parse(&format!("{f:e}")))
            .flatten()
    }

    pub fn to_i64(&self) -> Option<i64> {
        if !self.is_integer() {
            return None;
        }
        self.to_plain().parse().ok()
    }
}

impl Ord for BigDec {
    fn cmp(&self, o: &BigDec) -> Ordering {
        match (self.is_zero(), o.is_zero()) {
            (true, true) => return Ordering::Equal,
            (true, false) => {
                return if o.neg {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
            }
            (false, true) => {
                return if self.neg {
                    Ordering::Less
                } else {
                    Ordering::Greater
                };
            }
            _ => {}
        }
        if self.neg != o.neg {
            return if self.neg {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let msd = |x: &BigDec| x.exp + x.digits.len() as i64;
        let mag = msd(self).cmp(&msd(o)).then_with(|| {
            // Same magnitude order: compare digit by digit, then length.
            for (a, b) in self.digits.iter().zip(&o.digits) {
                match a.cmp(b) {
                    Ordering::Equal => {}
                    c => return c,
                }
            }
            self.digits.len().cmp(&o.digits.len())
        });
        if self.neg { mag.reverse() } else { mag }
    }
}

impl PartialOrd for BigDec {
    fn partial_cmp(&self, o: &BigDec) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

fn trim(d: &[u8]) -> Vec<u8> {
    let lead = d.iter().take_while(|&&x| x == 0).count();
    d[lead..].to_vec()
}

fn mag_cmp(a: &[u8], b: &[u8]) -> Ordering {
    let (a, b) = (trim(a), trim(b));
    a.len().cmp(&b.len()).then_with(|| a.cmp(&b))
}

fn mag_add(a: &[u8], b: &[u8]) -> Vec<u8> {
    let n = a.len().max(b.len());
    let mut out = vec![0u8; n + 1];
    let mut carry = 0u8;
    for i in 0..n {
        let x = if i < a.len() { a[a.len() - 1 - i] } else { 0 };
        let y = if i < b.len() { b[b.len() - 1 - i] } else { 0 };
        let s = x + y + carry;
        out[n - i] = s % 10;
        carry = s / 10;
    }
    out[0] = carry;
    trim(&out)
}

/// a − b for a ≥ b.
fn mag_sub(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut out = a.to_vec();
    let mut borrow = 0i8;
    for i in 0..out.len() {
        let k = out.len() - 1 - i;
        let y = if i < b.len() {
            b[b.len() - 1 - i] as i8
        } else {
            0
        };
        let mut d = out[k] as i8 - y - borrow;
        if d < 0 {
            d += 10;
            borrow = 1;
        } else {
            borrow = 0;
        }
        out[k] = d as u8;
    }
    trim(&out)
}

fn mag_mul(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut acc = vec![0u32; a.len() + b.len()];
    for (i, &x) in a.iter().rev().enumerate() {
        for (j, &y) in b.iter().rev().enumerate() {
            acc[i + j] += u32::from(x) * u32::from(y);
        }
        // Carry once per row so the u32 cells never overflow.
        let mut carry = 0u32;
        for cell in acc.iter_mut() {
            let v = *cell + carry;
            *cell = v % 10;
            carry = v / 10;
        }
    }
    let out: Vec<u8> = acc.iter().rev().map(|&d| d as u8).collect();
    trim(&out)
}

/// Long division of digit strings: (quotient, remainder).
fn mag_divmod(a: &[u8], b: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let b = trim(b);
    let mut quot = Vec::with_capacity(a.len());
    let mut rem: Vec<u8> = Vec::new();
    for &d in a {
        rem.push(d);
        rem = trim(&rem);
        let mut q = 0u8;
        while mag_cmp(&rem, &b) != Ordering::Less {
            rem = mag_sub(&rem, &b);
            q += 1;
        }
        quot.push(q);
    }
    (trim(&quot), rem)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> BigDec {
        BigDec::parse(s).unwrap()
    }

    #[test]
    fn arithmetic_is_exact() {
        assert_eq!(d("0.1").add(&d("0.2")).unwrap(), d("0.3"));
        assert_eq!(
            d("1e40").add(&d("1")).unwrap().to_plain(),
            format!("1{}1", "0".repeat(39))
        );
        assert_eq!(d("-5").sub(&d("7.25")).unwrap(), d("-12.25"));
        assert_eq!(
            d("123456789012345678901234567890")
                .mul(&d("-2"))
                .unwrap()
                .to_plain(),
            "-246913578024691357802469135780"
        );
        assert_eq!(d("7").rem(&d("3")).unwrap(), d("1"));
        assert_eq!(d("-7").rem(&d("3")).unwrap(), d("-1"));
        assert_eq!(d("5.5").rem(&d("2")).unwrap(), d("1.5"));
        assert!(d("1").div(&BigDec::zero()).is_err());
        assert!(d("1e400") > d("9e399") && d("-1") < d("0.5") && d("-2") < d("-1"));
        assert_eq!(d("2.50"), d("2.5"));
    }

    #[test]
    fn division_scale_follows_postgresql() {
        // PostgreSQL's documented example: 8.5 / 2 = 4.2500000000000000 (16 places); canonically 4.25.
        assert_eq!(d("8.5").div(&d("2")).unwrap(), d("4.25"));
        // 1 / 3: q = −1, so 20 places.
        assert_eq!(
            d("1").div(&d("3")).unwrap().to_plain(),
            format!("0.{}", "3".repeat(20))
        );
        // 2 / 3 rounds the last place up.
        assert_eq!(
            d("2").div(&d("3")).unwrap().to_plain(),
            format!("0.{}7", "6".repeat(19))
        );
        // 10000 / 3: weights 1 and 0, first digits 1 and 3, q = 0, so 16 places.
        assert_eq!(
            d("10000").div(&d("3")).unwrap().to_plain(),
            format!("3333.{}", "3".repeat(16))
        );
        assert_eq!(d("-1").div(&d("8")).unwrap(), d("-0.125"));
    }

    #[test]
    fn rounding_and_conversion() {
        assert_eq!(d("1.3").ceil().unwrap(), d("2"));
        assert_eq!(d("-1.3").ceil().unwrap(), d("-1"));
        assert_eq!(d("1.7").floor().unwrap(), d("1"));
        assert_eq!(d("-1.7").floor().unwrap(), d("-2"));
        assert_eq!(d("1234.5678").round(2).unwrap(), d("1234.57"));
        assert_eq!(d("-2.5").round(0).unwrap(), d("-3"));
        assert_eq!(d("12.5").to_i64(), None);
        assert_eq!(d("-42").to_i64(), Some(-42));
        assert_eq!(BigDec::from_f64(0.1).unwrap(), d("0.1"));
        assert_eq!(BigDec::from_json(&d("1.5e10").to_json()), d("15000000000"));
        assert!(BigDec::parse("1.2.3").is_none() && BigDec::parse("").is_none());
    }
}
