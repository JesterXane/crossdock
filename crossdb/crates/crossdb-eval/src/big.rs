//! A small unsigned big integer for rounding floats to decimal places (`ROUND(x, n)`), where the exact value of a
//! `FLOAT256` times a power of ten can need hundreds of thousands of bits.

/// An unsigned integer: little-endian 32-bit limbs, no high zero limbs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Big(Vec<u32>);

impl Big {
    pub fn from_u256(v: crossdb_types::num::U256) -> Big {
        let mut limbs = Vec::with_capacity(8);
        for w in v.0 {
            limbs.push(w as u32);
            limbs.push((w >> 32) as u32);
        }
        let mut b = Big(limbs);
        b.trim();
        b
    }

    fn trim(&mut self) {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
    }

    pub fn is_zero(&self) -> bool {
        self.0.is_empty()
    }

    pub fn is_odd(&self) -> bool {
        self.0.first().is_some_and(|l| l & 1 == 1)
    }

    fn bit_len(&self) -> u64 {
        match self.0.last() {
            None => 0,
            Some(top) => (self.0.len() as u64 - 1) * 32 + u64::from(32 - top.leading_zeros()),
        }
    }

    fn bit(&self, i: u64) -> bool {
        let limb = (i / 32) as usize;
        limb < self.0.len() && (self.0[limb] >> (i % 32)) & 1 == 1
    }

    fn mul_small(&mut self, m: u32) {
        let mut carry = 0u64;
        for l in &mut self.0 {
            let p = u64::from(*l) * u64::from(m) + carry;
            *l = p as u32;
            carry = p >> 32;
        }
        if carry != 0 {
            self.0.push(carry as u32);
        }
    }

    /// self × 10^n.
    pub fn mul_pow10(&mut self, mut n: u64) {
        while n >= 9 {
            self.mul_small(1_000_000_000);
            n -= 9;
        }
        self.mul_small(10u32.pow(n as u32));
    }

    pub fn add_one(mut self) -> Big {
        for l in &mut self.0 {
            let (v, carry) = l.overflowing_add(1);
            *l = v;
            if !carry {
                return self;
            }
        }
        self.0.push(1);
        self
    }

    /// self × 2^n.
    pub fn shl(&mut self, n: u64) {
        if self.is_zero() {
            return;
        }
        let limbs = (n / 32) as usize;
        let bits = (n % 32) as u32;
        let mut out = vec![0u32; limbs];
        let mut carry = 0u32;
        for &l in &self.0 {
            if bits == 0 {
                out.push(l);
            } else {
                out.push((l << bits) | carry);
                carry = l >> (32 - bits);
            }
        }
        if carry != 0 {
            out.push(carry);
        }
        self.0 = out;
    }

    /// ⌊self / 2^k⌋, whether the dropped part is at least half, more than half, and non-zero.
    pub fn shr_round(&self, k: u64) -> (Big, bool, bool, bool) {
        if k == 0 {
            return (self.clone(), false, false, false);
        }
        let half = self.bit(k - 1);
        let below = (0..(k - 1).min(self.bit_len())).any(|i| self.bit(i));
        let limbs = (k / 32) as usize;
        let bits = (k % 32) as u32;
        let mut q: Vec<u32> = self.0.iter().skip(limbs).copied().collect();
        if bits != 0 {
            for i in 0..q.len() {
                let hi = q.get(i + 1).copied().unwrap_or(0);
                q[i] = (q[i] >> bits) | (hi << (32 - bits));
            }
        }
        let mut q = Big(q);
        q.trim();
        (q, half, half && below, half || below)
    }

    /// self ÷ d in place; the remainder.
    pub fn div_small(&mut self, d: u32) -> u32 {
        let mut rem = 0u64;
        for l in self.0.iter_mut().rev() {
            let cur = (rem << 32) | u64::from(*l);
            *l = (cur / u64::from(d)) as u32;
            rem = cur % u64::from(d);
        }
        self.trim();
        rem as u32
    }

    /// self ÷ 10^n in place (truncated); whether the remainder is non-zero.
    pub fn div_pow10(&mut self, mut n: u64) -> bool {
        let mut sticky = false;
        // A value below 2^bits has at most bits × log10(2) + 1 < bits / 3 + 1 digits.
        if n > self.bit_len() / 3 + 1 {
            sticky = !self.is_zero();
            self.0.clear();
            return sticky;
        }
        while n >= 9 {
            sticky |= self.div_small(1_000_000_000) != 0;
            n -= 9;
        }
        if n > 0 {
            sticky |= self.div_small(10u32.pow(n as u32)) != 0;
        }
        sticky
    }

    pub fn to_decimal(&self) -> String {
        if self.is_zero() {
            return "0".into();
        }
        let mut v = self.clone();
        let mut chunks = Vec::new();
        while !v.is_zero() {
            chunks.push(v.div_small(1_000_000_000));
        }
        let mut s = chunks.pop().map(|c| c.to_string()).unwrap_or_default();
        for c in chunks.iter().rev() {
            s.push_str(&format!("{c:09}"));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_types::num::U256;

    #[test]
    fn arithmetic_round_trips_through_decimal_text() {
        let mut b = Big::from_u256(U256::from(12345u128));
        b.mul_pow10(30);
        assert_eq!(b.to_decimal(), format!("12345{}", "0".repeat(30)));
        assert!(!b.div_pow10(29));
        assert_eq!(b.to_decimal(), "123450");
        assert!(b.div_pow10(2));
        assert_eq!(b.to_decimal(), "1234");
        b.shl(70);
        let (q, half, beyond, nonzero) = b.shr_round(70);
        assert_eq!(
            (q.to_decimal().as_str(), half, beyond, nonzero),
            ("1234", false, false, false)
        );
        let (q, half, beyond, _) = Big::from_u256(U256::from(0b1011u128)).shr_round(2);
        assert_eq!((q.to_decimal().as_str(), half, beyond), ("2", true, true));
        let (q, half, beyond, _) = Big::from_u256(U256::from(0b1010u128)).shr_round(2);
        assert_eq!((q.to_decimal().as_str(), half, beyond), ("2", true, false));
        assert_eq!(
            Big::from_u256(U256::from(u32::MAX as u128))
                .add_one()
                .to_decimal(),
            "4294967296"
        );
    }
}
