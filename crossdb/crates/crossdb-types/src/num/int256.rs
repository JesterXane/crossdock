//! `INT256` and `UINT256`: 256-bit unsigned and two's-complement integers, with checked arithmetic and their
//! canonical text (decimal, `-` for negatives, no leading zeros; wiki CrossDB-Storage-Format, "Canonical text").

use crate::error::ValueError;
use std::cmp::Ordering;
use std::fmt;
use std::ops::{BitAnd, BitOr, BitXor, Not, Shl, Shr};

const U_TY: &str = "UINT256";
const I_TY: &str = "INT256";

/// An unsigned 256-bit integer: limbs little-endian (`0` is the least significant 64 bits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct U256(pub [u64; 4]);

/// A signed 256-bit two's-complement integer, limbs as [`U256`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct I256(pub [u64; 4]);

fn limbs_from_le(b: &[u8; 32]) -> [u64; 4] {
    let mut l = [0u64; 4];
    for (i, limb) in l.iter_mut().enumerate() {
        let mut w = [0u8; 8];
        w.copy_from_slice(&b[i * 8..i * 8 + 8]);
        *limb = u64::from_le_bytes(w);
    }
    l
}

fn limbs_to_le(l: &[u64; 4]) -> [u8; 32] {
    let mut b = [0u8; 32];
    for (i, limb) in l.iter().enumerate() {
        b[i * 8..i * 8 + 8].copy_from_slice(&limb.to_le_bytes());
    }
    b
}

/// Parses the digits of a non-negative canonical integer: one or more ASCII digits, no leading zero unless the
/// number is `0`. `Ok(None)` means the value does not fit in 256 bits.
fn parse_magnitude(digits: &str) -> Result<Option<U256>, &'static str> {
    let bytes = digits.as_bytes();
    if bytes.is_empty() {
        return Err("no digits");
    }
    if bytes.iter().any(|b| !b.is_ascii_digit()) {
        return Err("only the digits 0 to 9 are allowed, after an optional '-' for signed types");
    }
    if bytes.len() > 1 && bytes[0] == b'0' {
        return Err("leading zero");
    }
    let mut v = U256::ZERO;
    for &b in bytes {
        let (m, hi) = v.widening_mul(U256::from_u64(10));
        if !hi.is_zero() {
            return Ok(None);
        }
        let (s, carry) = m.overflowing_add(U256::from_u64(u64::from(b - b'0')));
        if carry {
            return Ok(None);
        }
        v = s;
    }
    Ok(Some(v))
}

impl U256 {
    pub const ZERO: U256 = U256([0; 4]);
    pub const ONE: U256 = U256([1, 0, 0, 0]);
    pub const MAX: U256 = U256([u64::MAX; 4]);

    pub const fn from_u64(v: u64) -> U256 {
        U256([v, 0, 0, 0])
    }

    pub fn from_le_bytes(b: [u8; 32]) -> U256 {
        U256(limbs_from_le(&b))
    }

    pub fn to_le_bytes(self) -> [u8; 32] {
        limbs_to_le(&self.0)
    }

    pub fn from_be_bytes(mut b: [u8; 32]) -> U256 {
        b.reverse();
        U256::from_le_bytes(b)
    }

    pub fn to_be_bytes(self) -> [u8; 32] {
        let mut b = self.to_le_bytes();
        b.reverse();
        b
    }

    /// Parses the canonical text: ASCII digits, no sign, no leading zeros (except `0` itself), no whitespace.
    pub fn parse(text: &str) -> Result<U256, ValueError> {
        match parse_magnitude(text) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => Err(ValueError::OutOfRange {
                ty: U_TY,
                reason: "above 2^256 - 1",
            }),
            Err(reason) => Err(ValueError::Parse {
                ty: U_TY,
                text: text.to_string(),
                reason,
            }),
        }
    }

    pub fn is_zero(self) -> bool {
        self.0 == [0; 4]
    }

    pub fn leading_zeros(self) -> u32 {
        for i in (0..4).rev() {
            if self.0[i] != 0 {
                return (3 - i as u32) * 64 + self.0[i].leading_zeros();
            }
        }
        256
    }

    /// The number of bits needed to write the value (0 for zero).
    pub fn bit_len(self) -> u32 {
        256 - self.leading_zeros()
    }

    /// Bit `i` (0 is the least significant); false for `i` ≥ 256.
    pub fn bit(self, i: u32) -> bool {
        i < 256 && (self.0[(i / 64) as usize] >> (i % 64)) & 1 == 1
    }

    pub fn overflowing_add(self, o: U256) -> (U256, bool) {
        let mut r = [0u64; 4];
        let mut carry = false;
        for (i, limb) in r.iter_mut().enumerate() {
            let (s1, c1) = self.0[i].overflowing_add(o.0[i]);
            let (s2, c2) = s1.overflowing_add(u64::from(carry));
            *limb = s2;
            carry = c1 || c2;
        }
        (U256(r), carry)
    }

    pub fn overflowing_sub(self, o: U256) -> (U256, bool) {
        let mut r = [0u64; 4];
        let mut borrow = false;
        for (i, limb) in r.iter_mut().enumerate() {
            let (d1, b1) = self.0[i].overflowing_sub(o.0[i]);
            let (d2, b2) = d1.overflowing_sub(u64::from(borrow));
            *limb = d2;
            borrow = b1 || b2;
        }
        (U256(r), borrow)
    }

    pub fn wrapping_add(self, o: U256) -> U256 {
        self.overflowing_add(o).0
    }

    pub fn wrapping_sub(self, o: U256) -> U256 {
        self.overflowing_sub(o).0
    }

    /// The full 512-bit product as (low 256 bits, high 256 bits).
    pub fn widening_mul(self, o: U256) -> (U256, U256) {
        let mut r = [0u64; 8];
        for i in 0..4 {
            let mut carry: u128 = 0;
            for j in 0..4 {
                let t = u128::from(self.0[i]) * u128::from(o.0[j]) + u128::from(r[i + j]) + carry;
                r[i + j] = t as u64;
                carry = t >> 64;
            }
            r[i + 4] = carry as u64;
        }
        (
            U256([r[0], r[1], r[2], r[3]]),
            U256([r[4], r[5], r[6], r[7]]),
        )
    }

    pub fn wrapping_mul(self, o: U256) -> U256 {
        self.widening_mul(o).0
    }

    /// Quotient and remainder; `None` when `d` is zero.
    pub fn div_rem(self, d: U256) -> Option<(U256, U256)> {
        if d.is_zero() {
            return None;
        }
        if self < d {
            return Some((U256::ZERO, self));
        }
        let mut q = U256::ZERO;
        let mut r = U256::ZERO;
        for i in (0..self.bit_len()).rev() {
            let carry = r.bit(255);
            r = r << 1;
            if self.bit(i) {
                r.0[0] |= 1;
            }
            // The true remainder is r + carry * 2^256 < 2d, so one (wrapping) subtraction brings it below d.
            if carry || r >= d {
                r = r.wrapping_sub(d);
                q.0[(i / 64) as usize] |= 1 << (i % 64);
            }
        }
        Some((q, r))
    }

    /// Quotient and remainder by a non-zero `u64`.
    pub(crate) fn div_rem_u64(self, d: u64) -> (U256, u64) {
        debug_assert!(d != 0);
        let mut q = [0u64; 4];
        let mut r: u128 = 0;
        for i in (0..4).rev() {
            let cur = (r << 64) | u128::from(self.0[i]);
            q[i] = (cur / u128::from(d)) as u64;
            r = cur % u128::from(d);
        }
        (U256(q), r as u64)
    }

    pub fn checked_add(self, o: U256) -> Result<U256, ValueError> {
        match self.overflowing_add(o) {
            (v, false) => Ok(v),
            _ => Err(ValueError::Overflow { ty: U_TY }),
        }
    }

    pub fn checked_sub(self, o: U256) -> Result<U256, ValueError> {
        match self.overflowing_sub(o) {
            (v, false) => Ok(v),
            _ => Err(ValueError::Overflow { ty: U_TY }),
        }
    }

    pub fn checked_mul(self, o: U256) -> Result<U256, ValueError> {
        let (lo, hi) = self.widening_mul(o);
        if hi.is_zero() {
            Ok(lo)
        } else {
            Err(ValueError::Overflow { ty: U_TY })
        }
    }

    pub fn checked_div(self, o: U256) -> Result<U256, ValueError> {
        self.div_rem(o)
            .map(|(q, _)| q)
            .ok_or(ValueError::DivisionByZero)
    }

    pub fn checked_rem(self, o: U256) -> Result<U256, ValueError> {
        self.div_rem(o)
            .map(|(_, r)| r)
            .ok_or(ValueError::DivisionByZero)
    }

    /// Negation: only zero has an unsigned negation; anything else is `Overflow`.
    pub fn checked_neg(self) -> Result<U256, ValueError> {
        if self.is_zero() {
            Ok(self)
        } else {
            Err(ValueError::Overflow { ty: U_TY })
        }
    }
}

impl Ord for U256 {
    fn cmp(&self, o: &U256) -> Ordering {
        for i in (0..4).rev() {
            match self.0[i].cmp(&o.0[i]) {
                Ordering::Equal => {}
                ord => return ord,
            }
        }
        Ordering::Equal
    }
}

impl PartialOrd for U256 {
    fn partial_cmp(&self, o: &U256) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Shl<u32> for U256 {
    type Output = U256;
    /// Shifts left, dropping bits past 256; a shift of 256 or more gives zero.
    fn shl(self, n: u32) -> U256 {
        if n >= 256 {
            return U256::ZERO;
        }
        let (w, b) = ((n / 64) as usize, n % 64);
        let mut r = [0u64; 4];
        for i in (w..4).rev() {
            let mut v = self.0[i - w] << b;
            if b > 0 && i > w {
                v |= self.0[i - w - 1] >> (64 - b);
            }
            r[i] = v;
        }
        U256(r)
    }
}

impl Shr<u32> for U256 {
    type Output = U256;
    /// Logical shift right; a shift of 256 or more gives zero.
    fn shr(self, n: u32) -> U256 {
        if n >= 256 {
            return U256::ZERO;
        }
        let (w, b) = ((n / 64) as usize, n % 64);
        let mut r = [0u64; 4];
        for (i, limb) in r.iter_mut().enumerate().take(4 - w) {
            let mut v = self.0[i + w] >> b;
            if b > 0 && i + w + 1 < 4 {
                v |= self.0[i + w + 1] << (64 - b);
            }
            *limb = v;
        }
        U256(r)
    }
}

macro_rules! bitwise {
    ($tr:ident, $f:ident, $op:tt) => {
        impl $tr for U256 {
            type Output = U256;
            fn $f(self, o: U256) -> U256 {
                U256([self.0[0] $op o.0[0], self.0[1] $op o.0[1], self.0[2] $op o.0[2], self.0[3] $op o.0[3]])
            }
        }
    };
}
bitwise!(BitAnd, bitand, &);
bitwise!(BitOr, bitor, |);
bitwise!(BitXor, bitxor, ^);

impl Not for U256 {
    type Output = U256;
    fn not(self) -> U256 {
        U256([!self.0[0], !self.0[1], !self.0[2], !self.0[3]])
    }
}

impl fmt::Display for U256 {
    /// The canonical text: decimal, no leading zeros.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const CHUNK: u64 = 10_000_000_000_000_000_000; // 10^19
        if self.is_zero() {
            return f.write_str("0");
        }
        let mut chunks = Vec::new();
        let mut v = *self;
        while !v.is_zero() {
            let (q, r) = v.div_rem_u64(CHUNK);
            chunks.push(r);
            v = q;
        }
        let mut s = chunks.pop().map(|c| c.to_string()).unwrap_or_default();
        while let Some(c) = chunks.pop() {
            s.push_str(&format!("{c:019}"));
        }
        f.write_str(&s)
    }
}

impl From<u64> for U256 {
    fn from(v: u64) -> U256 {
        U256::from_u64(v)
    }
}

impl From<u128> for U256 {
    fn from(v: u128) -> U256 {
        U256([v as u64, (v >> 64) as u64, 0, 0])
    }
}

impl TryFrom<U256> for u128 {
    type Error = ValueError;
    fn try_from(v: U256) -> Result<u128, ValueError> {
        if v.0[2] == 0 && v.0[3] == 0 {
            Ok(u128::from(v.0[0]) | (u128::from(v.0[1]) << 64))
        } else {
            Err(ValueError::OutOfRange {
                ty: "UINT128",
                reason: "above 2^128 - 1",
            })
        }
    }
}

impl TryFrom<U256> for I256 {
    type Error = ValueError;
    fn try_from(v: U256) -> Result<I256, ValueError> {
        if v.bit(255) {
            Err(ValueError::OutOfRange {
                ty: I_TY,
                reason: "above 2^255 - 1",
            })
        } else {
            Ok(I256(v.0))
        }
    }
}

impl TryFrom<I256> for U256 {
    type Error = ValueError;
    fn try_from(v: I256) -> Result<U256, ValueError> {
        if v.is_negative() {
            Err(ValueError::OutOfRange {
                ty: U_TY,
                reason: "negative",
            })
        } else {
            Ok(U256(v.0))
        }
    }
}

impl I256 {
    pub const ZERO: I256 = I256([0; 4]);
    pub const ONE: I256 = I256([1, 0, 0, 0]);
    pub const MINUS_ONE: I256 = I256([u64::MAX; 4]);
    pub const MIN: I256 = I256([0, 0, 0, 1 << 63]);
    pub const MAX: I256 = I256([u64::MAX, u64::MAX, u64::MAX, u64::MAX >> 1]);

    pub fn from_le_bytes(b: [u8; 32]) -> I256 {
        I256(limbs_from_le(&b))
    }

    pub fn to_le_bytes(self) -> [u8; 32] {
        limbs_to_le(&self.0)
    }

    pub fn from_be_bytes(mut b: [u8; 32]) -> I256 {
        b.reverse();
        I256::from_le_bytes(b)
    }

    pub fn to_be_bytes(self) -> [u8; 32] {
        let mut b = self.to_le_bytes();
        b.reverse();
        b
    }

    /// Parses the canonical text: an optional `-`, then ASCII digits with no leading zeros (except `0` itself);
    /// no `+`, no whitespace. `-0` is zero.
    pub fn parse(text: &str) -> Result<I256, ValueError> {
        let (neg, digits) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        match parse_magnitude(digits) {
            Ok(Some(mag)) => I256::from_sign_magnitude(neg, mag),
            Ok(None) => Err(ValueError::OutOfRange {
                ty: I_TY,
                reason: "outside -2^255 to 2^255 - 1",
            }),
            Err(reason) => Err(ValueError::Parse {
                ty: I_TY,
                text: text.to_string(),
                reason,
            }),
        }
    }

    /// The two's-complement bits as an unsigned value.
    pub fn to_bits(self) -> U256 {
        U256(self.0)
    }

    pub fn from_bits(bits: U256) -> I256 {
        I256(bits.0)
    }

    pub fn is_negative(self) -> bool {
        self.0[3] >> 63 == 1
    }

    pub fn is_zero(self) -> bool {
        self.0 == [0; 4]
    }

    /// |self| as an unsigned value (2^255 for `MIN`).
    pub fn unsigned_abs(self) -> U256 {
        if self.is_negative() {
            U256::ZERO.wrapping_sub(U256(self.0))
        } else {
            U256(self.0)
        }
    }

    /// −mag if `negative`, else mag; `OutOfRange` when that is outside the type.
    pub fn from_sign_magnitude(negative: bool, mag: U256) -> Result<I256, ValueError> {
        if negative {
            if mag > U256(I256::MIN.0) {
                return Err(ValueError::OutOfRange {
                    ty: I_TY,
                    reason: "below -2^255",
                });
            }
            Ok(I256(U256::ZERO.wrapping_sub(mag).0))
        } else if mag.bit(255) {
            Err(ValueError::OutOfRange {
                ty: I_TY,
                reason: "above 2^255 - 1",
            })
        } else {
            Ok(I256(mag.0))
        }
    }

    fn overflow() -> ValueError {
        ValueError::Overflow { ty: I_TY }
    }

    pub fn checked_add(self, o: I256) -> Result<I256, ValueError> {
        let r = I256(U256(self.0).wrapping_add(U256(o.0)).0);
        if self.is_negative() == o.is_negative() && r.is_negative() != self.is_negative() {
            Err(I256::overflow())
        } else {
            Ok(r)
        }
    }

    pub fn checked_sub(self, o: I256) -> Result<I256, ValueError> {
        let r = I256(U256(self.0).wrapping_sub(U256(o.0)).0);
        if self.is_negative() != o.is_negative() && r.is_negative() != self.is_negative() {
            Err(I256::overflow())
        } else {
            Ok(r)
        }
    }

    pub fn checked_mul(self, o: I256) -> Result<I256, ValueError> {
        let (lo, hi) = self.unsigned_abs().widening_mul(o.unsigned_abs());
        if !hi.is_zero() {
            return Err(I256::overflow());
        }
        let neg = self.is_negative() != o.is_negative() && !lo.is_zero();
        I256::from_sign_magnitude(neg, lo).map_err(|_| I256::overflow())
    }

    /// Division truncated toward zero. `MIN / -1` is `Overflow`.
    pub fn checked_div(self, o: I256) -> Result<I256, ValueError> {
        let (q, _) = self
            .unsigned_abs()
            .div_rem(o.unsigned_abs())
            .ok_or(ValueError::DivisionByZero)?;
        let neg = self.is_negative() != o.is_negative() && !q.is_zero();
        I256::from_sign_magnitude(neg, q).map_err(|_| I256::overflow())
    }

    /// The remainder of the truncated division; its sign is the dividend's. `MIN % -1` is 0.
    pub fn checked_rem(self, o: I256) -> Result<I256, ValueError> {
        let (_, r) = self
            .unsigned_abs()
            .div_rem(o.unsigned_abs())
            .ok_or(ValueError::DivisionByZero)?;
        let neg = self.is_negative() && !r.is_zero();
        I256::from_sign_magnitude(neg, r).map_err(|_| I256::overflow())
    }

    pub fn checked_neg(self) -> Result<I256, ValueError> {
        if self == I256::MIN {
            Err(I256::overflow())
        } else {
            Ok(I256(U256::ZERO.wrapping_sub(U256(self.0)).0))
        }
    }
}

impl Ord for I256 {
    fn cmp(&self, o: &I256) -> Ordering {
        let flip = U256([0, 0, 0, 1 << 63]);
        (U256(self.0) ^ flip).cmp(&(U256(o.0) ^ flip))
    }
}

impl PartialOrd for I256 {
    fn partial_cmp(&self, o: &I256) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl fmt::Display for I256 {
    /// The canonical text: decimal, `-` for negatives, no leading zeros.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_negative() {
            f.write_str("-")?;
        }
        fmt::Display::fmt(&self.unsigned_abs(), f)
    }
}

impl From<i64> for I256 {
    fn from(v: i64) -> I256 {
        I256::from(i128::from(v))
    }
}

impl From<i128> for I256 {
    fn from(v: i128) -> I256 {
        let ext = if v < 0 { u64::MAX } else { 0 };
        I256([v as u64, ((v as u128) >> 64) as u64, ext, ext])
    }
}

impl From<u128> for I256 {
    fn from(v: u128) -> I256 {
        I256(U256::from(v).0)
    }
}

impl TryFrom<I256> for i128 {
    type Error = ValueError;
    fn try_from(v: I256) -> Result<i128, ValueError> {
        let ext = if v.is_negative() { u64::MAX } else { 0 };
        let lo = (u128::from(v.0[0]) | (u128::from(v.0[1]) << 64)) as i128;
        if v.0[2] == ext && v.0[3] == ext && (lo < 0) == v.is_negative() {
            Ok(lo)
        } else {
            Err(ValueError::OutOfRange {
                ty: "INT128",
                reason: "outside -2^127 to 2^127 - 1",
            })
        }
    }
}
