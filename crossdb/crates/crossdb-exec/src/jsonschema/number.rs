//! Exact arithmetic on JSON numbers for the validation keywords: comparison (`minimum` and the rest), integer tests
//! (`type: integer`) and `multipleOf` (JSON Schema 2020-12 Validation, sections 6.1.1 and 6.2). Numbers are
//! [`JsonNumber`]s, exact decimals, so no keyword rounds: `multipleOf: 0.01` holds for 19.99, and integers past
//! 2^53 compare exactly.

use std::cmp::Ordering;

use crossdb_types::document::JsonNumber;

/// The sign and magnitude parts of a number: `(negative, digits, exponent)` with value ±0.digits × 10^exponent, or
/// `None` for zero.
fn parts(n: &JsonNumber) -> Option<(bool, &[u8], i64)> {
    match n {
        JsonNumber::Zero => None,
        JsonNumber::NonZero {
            negative,
            digits,
            exponent,
        } => Some((*negative, digits.as_bytes(), *exponent)),
    }
}

fn cmp_magnitude(a: (&[u8], i64), b: (&[u8], i64)) -> Ordering {
    // ±0.d1… with d1 ≠ 0: a larger exponent is a larger magnitude; with equal exponents compare the digits, a
    // missing digit counting as 0.
    a.1.cmp(&b.1).then_with(|| {
        let n = a.0.len().max(b.0.len());
        (0..n)
            .map(|i| {
                (
                    a.0.get(i).copied().unwrap_or(b'0'),
                    b.0.get(i).copied().unwrap_or(b'0'),
                )
            })
            .map(|(x, y)| x.cmp(&y))
            .find(|o| o.is_ne())
            .unwrap_or(Ordering::Equal)
    })
}

/// Compares two numbers by value.
pub fn cmp(a: &JsonNumber, b: &JsonNumber) -> Ordering {
    match (parts(a), parts(b)) {
        (None, None) => Ordering::Equal,
        (None, Some((neg, _, _))) => {
            if neg {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        (Some((neg, _, _)), None) => {
            if neg {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (Some((na, da, ea)), Some((nb, db, eb))) => match (na, nb) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => cmp_magnitude((da, ea), (db, eb)),
            (true, true) => cmp_magnitude((db, eb), (da, ea)),
        },
    }
}

/// Whether the number has no fractional part (Validation, section 6.1.1: "integer" matches any number with a zero
/// fractional part).
pub fn is_integer(n: &JsonNumber) -> bool {
    match parts(n) {
        None => true,
        Some((_, d, e)) => e >= d.len() as i64,
    }
}

/// An unsigned integer in base 10^9, least significant limb first.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Big(Vec<u32>);

const LIMB: u64 = 1_000_000_000;

impl Big {
    fn from_digits(d: &[u8]) -> Big {
        let mut b = Big(Vec::new());
        for &c in d {
            b.mul_add(10, u32::from(c - b'0'));
        }
        b
    }

    fn is_zero(&self) -> bool {
        self.0.iter().all(|&l| l == 0)
    }

    fn trim(&mut self) {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
    }

    fn mul_add(&mut self, m: u32, a: u32) {
        let mut carry = u64::from(a);
        for l in &mut self.0 {
            let v = u64::from(*l) * u64::from(m) + carry;
            *l = (v % LIMB) as u32;
            carry = v / LIMB;
        }
        while carry > 0 {
            self.0.push((carry % LIMB) as u32);
            carry /= LIMB;
        }
    }

    /// Divides by a small divisor in place; the remainder.
    fn div_small(&mut self, d: u32) -> u32 {
        let mut rem = 0u64;
        for l in self.0.iter_mut().rev() {
            let v = rem * LIMB + u64::from(*l);
            *l = (v / u64::from(d)) as u32;
            rem = v % u64::from(d);
        }
        self.trim();
        rem as u32
    }

    fn cmp(&self, o: &Big) -> Ordering {
        let (a, b) = (self.0.len(), o.0.len());
        a.cmp(&b)
            .then_with(|| self.0.iter().rev().cmp(o.0.iter().rev()))
    }

    fn sub(&mut self, o: &Big) {
        let mut borrow = 0i64;
        for i in 0..self.0.len() {
            let v = i64::from(self.0[i]) - borrow - i64::from(o.0.get(i).copied().unwrap_or(0));
            if v < 0 {
                self.0[i] = (v + LIMB as i64) as u32;
                borrow = 1;
            } else {
                self.0[i] = v as u32;
                borrow = 0;
            }
        }
        self.trim();
    }

    /// Whether `digits` followed by `zeros` zeros, as an integer, is a multiple of `self` (non-zero).
    fn divides(&self, digits: &[u8], zeros: u64) -> bool {
        let mut r = Big(Vec::new());
        let step = |r: &mut Big, d: u32| {
            r.mul_add(10, d);
            r.trim();
            while r.cmp(self) != Ordering::Less {
                r.sub(self);
            }
        };
        for &c in digits {
            step(&mut r, u32::from(c - b'0'));
        }
        for _ in 0..zeros {
            step(&mut r, 0);
            if r.is_zero() {
                break;
            }
        }
        r.is_zero()
    }
}

/// Whether `x` divided by `m` is an integer (Validation, section 6.2.1); `m` is greater than 0.
pub fn is_multiple(x: &JsonNumber, m: &JsonNumber) -> bool {
    let (Some((_, dx, ex)), Some((_, dm, em))) = (parts(x), parts(m)) else {
        return true;
    };
    // x = X × 10^(ex - |X|) and m = M × 10^(em - |M|), with X and M digit strings without trailing zeros.
    let shift = (ex - dx.len() as i64) - (em - dm.len() as i64);
    if shift < 0 {
        // X / (M × 10^-shift): X ends in a non-zero digit, so it isn't a multiple of 10.
        return false;
    }
    let shift = shift as u64;
    // M = 2^a × 5^b × M' with M' coprime to 10. X × 10^shift is a multiple of 2^a × 5^b when shift ≥ max(a, b),
    // and of M' exactly when X is; otherwise shift is small and the product is tried directly.
    let mut rest = Big::from_digits(dm);
    let (mut a, mut b) = (0u64, 0u64);
    loop {
        let mut t = rest.clone();
        if t.div_small(2) != 0 {
            break;
        }
        rest = t;
        a += 1;
    }
    loop {
        let mut t = rest.clone();
        if t.div_small(5) != 0 {
            break;
        }
        rest = t;
        b += 1;
    }
    if shift >= a.max(b) {
        rest.divides(dx, 0)
    } else {
        Big::from_digits(dm).divides(dx, shift)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_types::document::Document;

    fn n(s: &str) -> JsonNumber {
        match Document::parse(s).unwrap() {
            Document::Number(n) => n,
            _ => panic!(),
        }
    }

    #[test]
    fn comparison_and_integers() {
        assert_eq!(cmp(&n("1"), &n("1.0")), Ordering::Equal);
        assert_eq!(cmp(&n("-2"), &n("1")), Ordering::Less);
        assert_eq!(cmp(&n("-2"), &n("-10")), Ordering::Greater);
        assert_eq!(cmp(&n("0.1"), &n("0.09")), Ordering::Greater);
        assert_eq!(
            cmp(&n("18446744073709551616"), &n("18446744073709551615")),
            Ordering::Greater
        );
        assert!(is_integer(&n("1.0")) && is_integer(&n("1e3")) && is_integer(&n("0")));
        assert!(!is_integer(&n("1.5")) && !is_integer(&n("1e-3")));
    }

    #[test]
    fn multiples() {
        assert!(is_multiple(&n("19.99"), &n("0.01")));
        assert!(!is_multiple(&n("0.075"), &n("0.01")));
        assert!(is_multiple(&n("10"), &n("2")));
        assert!(!is_multiple(&n("7"), &n("2")));
        assert!(is_multiple(&n("4.5"), &n("1.5")));
        assert!(!is_multiple(&n("35"), &n("1.5")));
        assert!(is_multiple(&n("1e308"), &n("0.5")));
        assert!(is_multiple(&n("1e400"), &n("3e-5")).eq(&false));
        assert!(is_multiple(&n("3e400"), &n("3e-5")));
        assert!(is_multiple(&n("12391239123"), &n("123456789e-8")).eq(&false));
    }
}
