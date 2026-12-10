//! Arbitrary-precision unsigned integers for the exact steps of the float and decimal code (exact sums, products,
//! quotients with remainders, square roots, and decimal conversion). Private to `num`. Written for correctness,
//! not speed (rule 20): schoolbook multiplication and shift-and-subtract division.

use crate::num::U256;
use std::cmp::Ordering;

/// An unsigned integer: little-endian 64-bit limbs with no zero limb at the top (zero is the empty vector).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) struct Big(Vec<u64>);

impl Big {
    fn from_limbs(mut v: Vec<u64>) -> Big {
        while v.last() == Some(&0) {
            v.pop();
        }
        Big(v)
    }

    pub fn zero() -> Big {
        Big(Vec::new())
    }

    pub fn one() -> Big {
        Big(vec![1])
    }

    pub fn from_u64(v: u64) -> Big {
        Big::from_limbs(vec![v])
    }

    pub fn from_u128(v: u128) -> Big {
        Big::from_limbs(vec![v as u64, (v >> 64) as u64])
    }

    pub fn from_u256(v: U256) -> Big {
        Big::from_limbs(v.0.to_vec())
    }

    pub fn to_u256(&self) -> Option<U256> {
        if self.0.len() > 4 {
            return None;
        }
        let mut l = [0u64; 4];
        l[..self.0.len()].copy_from_slice(&self.0);
        Some(U256(l))
    }

    pub fn to_u128(&self) -> Option<u128> {
        match self.0.len() {
            0 => Some(0),
            1 => Some(u128::from(self.0[0])),
            2 => Some(u128::from(self.0[0]) | (u128::from(self.0[1]) << 64)),
            _ => None,
        }
    }

    pub fn is_zero(&self) -> bool {
        self.0.is_empty()
    }

    pub fn is_odd(&self) -> bool {
        self.0.first().is_some_and(|l| l & 1 == 1)
    }

    pub fn bit_len(&self) -> u64 {
        match self.0.last() {
            None => 0,
            Some(top) => (self.0.len() as u64 - 1) * 64 + u64::from(64 - top.leading_zeros()),
        }
    }

    /// Bit `i`; false past the top.
    pub fn bit(&self, i: u64) -> bool {
        let w = i / 64;
        w < self.0.len() as u64 && (self.0[w as usize] >> (i % 64)) & 1 == 1
    }

    /// Whether any bit below position `n` is set.
    pub fn any_below(&self, n: u64) -> bool {
        let w = (n / 64).min(self.0.len() as u64) as usize;
        if self.0[..w].iter().any(|&l| l != 0) {
            return true;
        }
        let b = n % 64;
        w < self.0.len() && b > 0 && self.0[w] & ((1u64 << b) - 1) != 0
    }

    pub fn shl(&self, n: u64) -> Big {
        if self.is_zero() {
            return Big::zero();
        }
        let (w, b) = ((n / 64) as usize, (n % 64) as u32);
        let mut r = vec![0u64; w + self.0.len() + 1];
        for (i, &l) in self.0.iter().enumerate() {
            r[w + i] |= l << b;
            if b > 0 {
                r[w + i + 1] |= l >> (64 - b);
            }
        }
        Big::from_limbs(r)
    }

    pub fn shr(&self, n: u64) -> Big {
        let w = n / 64;
        if w >= self.0.len() as u64 {
            return Big::zero();
        }
        let (w, b) = (w as usize, (n % 64) as u32);
        let mut r = vec![0u64; self.0.len() - w];
        for (i, out) in r.iter_mut().enumerate() {
            let mut v = self.0[i + w] >> b;
            if b > 0 && i + w + 1 < self.0.len() {
                v |= self.0[i + w + 1] << (64 - b);
            }
            *out = v;
        }
        Big::from_limbs(r)
    }

    fn shr1_assign(&mut self) {
        let n = self.0.len();
        for i in 0..n {
            let hi = if i + 1 < n { self.0[i + 1] << 63 } else { 0 };
            self.0[i] = (self.0[i] >> 1) | hi;
        }
        if self.0.last() == Some(&0) {
            self.0.pop();
        }
    }

    pub fn add(&self, o: &Big) -> Big {
        let (a, b) = if self.0.len() >= o.0.len() {
            (self, o)
        } else {
            (o, self)
        };
        let mut r = Vec::with_capacity(a.0.len() + 1);
        let mut carry = false;
        for (i, &limb) in a.0.iter().enumerate() {
            let (s1, c1) = limb.overflowing_add(*b.0.get(i).unwrap_or(&0));
            let (s2, c2) = s1.overflowing_add(u64::from(carry));
            r.push(s2);
            carry = c1 || c2;
        }
        if carry {
            r.push(1);
        }
        Big::from_limbs(r)
    }

    pub fn add_u64(&self, v: u64) -> Big {
        self.add(&Big::from_u64(v))
    }

    fn sub_assign(&mut self, o: &Big) {
        debug_assert!(*self >= *o);
        let mut borrow = false;
        for i in 0..self.0.len() {
            let (d1, b1) = self.0[i].overflowing_sub(*o.0.get(i).unwrap_or(&0));
            let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
            self.0[i] = d2;
            borrow = b1 || b2;
            if !borrow && i >= o.0.len() {
                break;
            }
        }
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
    }

    /// self − o; `self` must be at least `o`.
    pub fn sub(&self, o: &Big) -> Big {
        let mut r = self.clone();
        r.sub_assign(o);
        r
    }

    pub fn mul(&self, o: &Big) -> Big {
        if self.is_zero() || o.is_zero() {
            return Big::zero();
        }
        let mut r = vec![0u64; self.0.len() + o.0.len()];
        for (i, &a) in self.0.iter().enumerate() {
            let mut carry: u128 = 0;
            for (j, &b) in o.0.iter().enumerate() {
                let t = u128::from(a) * u128::from(b) + u128::from(r[i + j]) + carry;
                r[i + j] = t as u64;
                carry = t >> 64;
            }
            r[i + o.0.len()] = carry as u64;
        }
        Big::from_limbs(r)
    }

    pub fn mul_u64(&self, v: u64) -> Big {
        let mut r = Vec::with_capacity(self.0.len() + 1);
        let mut carry: u128 = 0;
        for &a in &self.0 {
            let t = u128::from(a) * u128::from(v) + carry;
            r.push(t as u64);
            carry = t >> 64;
        }
        r.push(carry as u64);
        Big::from_limbs(r)
    }

    /// Quotient and remainder by a non-zero `u64`.
    pub fn divmod_u64(&self, d: u64) -> (Big, u64) {
        assert!(d != 0, "division by zero");
        let mut q = vec![0u64; self.0.len()];
        let mut r: u128 = 0;
        for i in (0..self.0.len()).rev() {
            let cur = (r << 64) | u128::from(self.0[i]);
            q[i] = (cur / u128::from(d)) as u64;
            r = cur % u128::from(d);
        }
        (Big::from_limbs(q), r as u64)
    }

    /// Quotient and remainder by a non-zero divisor. Costs O(quotient bits × limbs).
    pub fn divmod(&self, d: &Big) -> (Big, Big) {
        assert!(!d.is_zero(), "division by zero");
        if self < d {
            return (Big::zero(), self.clone());
        }
        if d.0.len() == 1 {
            let (q, r) = self.divmod_u64(d.0[0]);
            return (q, Big::from_u64(r));
        }
        let k = self.bit_len() - d.bit_len();
        let mut r = self.clone();
        let mut ds = d.shl(k);
        let mut q = vec![0u64; (k / 64 + 1) as usize];
        for i in (0..=k).rev() {
            if r >= ds {
                r.sub_assign(&ds);
                q[(i / 64) as usize] |= 1 << (i % 64);
            }
            ds.shr1_assign();
        }
        (Big::from_limbs(q), r)
    }

    /// base^exp by repeated squaring.
    pub fn pow(base: u64, mut exp: u64) -> Big {
        let mut result = Big::one();
        let mut b = Big::from_u64(base);
        while exp > 0 {
            if exp & 1 == 1 {
                result = result.mul(&b);
            }
            exp >>= 1;
            if exp > 0 {
                b = b.mul(&b);
            }
        }
        result
    }

    /// 10^exp, as 5^exp shifted left by exp.
    pub fn pow10(exp: u64) -> Big {
        Big::pow(5, exp).shl(exp)
    }

    /// ⌊√self⌋ by Newton's iteration from above.
    pub fn isqrt(&self) -> Big {
        if self.is_zero() {
            return Big::zero();
        }
        let mut x = Big::one().shl(self.bit_len().div_ceil(2));
        loop {
            let (q, _) = self.divmod(&x);
            let y = x.add(&q).shr(1);
            if y >= x {
                return x;
            }
            x = y;
        }
    }

    /// The value of a string of ASCII decimal digits.
    pub fn from_ascii_digits(digits: &[u8]) -> Big {
        let mut r = Big::zero();
        for chunk in digits.chunks(19) {
            let mut v: u64 = 0;
            for &d in chunk {
                v = v * 10 + u64::from(d - b'0');
            }
            r = r.mul_u64(10u64.pow(chunk.len() as u32)).add_u64(v);
        }
        r
    }

    /// The value of a string of ASCII hexadecimal digits (either case).
    pub fn from_hex_digits(digits: &[u8]) -> Big {
        let mut r = Big::zero();
        for &d in digits {
            let v = (d as char).to_digit(16).expect("hex digit") as u64;
            r = r.shl(4).add_u64(v);
        }
        r
    }

    /// The decimal digits, no leading zeros (`"0"` for zero).
    pub fn to_decimal(&self) -> String {
        const CHUNK: u64 = 10_000_000_000_000_000_000;
        if self.is_zero() {
            return "0".to_string();
        }
        let mut chunks = Vec::new();
        let mut v = self.clone();
        while !v.is_zero() {
            let (q, r) = v.divmod_u64(CHUNK);
            chunks.push(r);
            v = q;
        }
        let mut s = chunks.pop().map(|c| c.to_string()).unwrap_or_default();
        while let Some(c) = chunks.pop() {
            s.push_str(&format!("{c:019}"));
        }
        s
    }
}

impl Ord for Big {
    fn cmp(&self, o: &Big) -> Ordering {
        if self.0.len() != o.0.len() {
            return self.0.len().cmp(&o.0.len());
        }
        for i in (0..self.0.len()).rev() {
            match self.0[i].cmp(&o.0[i]) {
                Ordering::Equal => {}
                ord => return ord,
            }
        }
        Ordering::Equal
    }
}

impl PartialOrd for Big {
    fn partial_cmp(&self, o: &Big) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

#[cfg(test)]
mod tests {
    use super::Big;

    fn b(v: u128) -> Big {
        Big::from_u128(v)
    }

    #[test]
    fn arithmetic_matches_u128() {
        let mut s: u64 = 0x1234_5678_9abc_def0;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        for _ in 0..20_000 {
            let x = u128::from(next()) | (u128::from(next() >> (next() % 64)) << 64);
            let y = u128::from(next() >> (next() % 64)) | 1;
            assert_eq!(
                b(x).add(&b(y >> 1)).to_u128(),
                Some(x.wrapping_add(y >> 1)).filter(|v| *v >= x)
            );
            if x >= y {
                assert_eq!(b(x).sub(&b(y)).to_u128(), Some(x - y));
            }
            let (q, r) = b(x).divmod(&b(y));
            assert_eq!((q.to_u128(), r.to_u128()), (Some(x / y), Some(x % y)));
            let sh = next() % 130;
            assert_eq!(
                b(x).shr(sh).to_u128(),
                Some(if sh >= 128 { 0 } else { x >> sh })
            );
            assert_eq!(
                b(x).any_below(sh),
                sh > 0 && (sh >= 128 || x & ((1u128 << sh) - 1) != 0)
            );
            let small = (y as u64) | 1;
            let (qs, rs) = b(x).divmod_u64(small);
            assert_eq!(
                (qs.to_u128(), rs),
                (Some(x / u128::from(small)), (x % u128::from(small)) as u64)
            );
            let (a, c) = (u128::from(next() >> 2), u128::from(next() >> 2));
            assert_eq!(b(a).mul(&b(c)).to_u128(), Some(a * c));
            assert_eq!(b(a).shl(sh % 60).to_u128(), Some(a << (sh % 60)));
            let rt = b(x).isqrt().to_u128().unwrap();
            assert!(rt * rt <= x && (rt + 1).checked_mul(rt + 1).is_none_or(|sq| sq > x));
        }
    }

    #[test]
    fn decimal_conversions() {
        assert_eq!(Big::pow10(40).to_decimal(), format!("1{}", "0".repeat(40)));
        let digits = "123456789012345678901234567890123456789012345678901234567890";
        assert_eq!(
            Big::from_ascii_digits(digits.as_bytes()).to_decimal(),
            digits
        );
        assert_eq!(Big::from_hex_digits(b"fF").to_u128(), Some(255));
        assert_eq!(Big::zero().to_decimal(), "0");
    }

    #[test]
    fn wide_division() {
        let a = Big::pow10(300).add_u64(12345);
        let d = Big::pow10(150).add_u64(7);
        let (q, r) = a.divmod(&d);
        assert!(r < d);
        assert_eq!(q.mul(&d).add(&r), a);
    }
}
