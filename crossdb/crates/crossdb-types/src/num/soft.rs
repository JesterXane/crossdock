//! The software IEEE 754-2019 binary floating-point core: one implementation for every binary interchange format
//! of up to 256 bits, parameterized by the exponent field width w and the trailing significand width t = p − 1
//! (IEEE 754-2019, 3.3 and Table 3.5). The same code runs binary16, binary32, binary64, binary128 and binary256,
//! so the binary32 and binary64 instances can be checked against the hardware.
//!
//! Every operation computes the exact result (or, for division and square root, enough quotient bits plus a
//! sticky bit), then rounds once in [`round_pack`], as IEEE 754-2019, 4.3, defines rounding: the result is the
//! infinitely precise result with unbounded range, rounded. Correctness over speed (rule 20): the exact steps use
//! arbitrary-precision integers.
//!
//! NaN results: an operation with a NaN operand returns the first NaN operand, quieted, sign and payload kept (the
//! choice among input NaNs is CrossDB's; IEEE 754-2019, 6.2.3, covers NaN propagation); an invalid operation (7.2)
//! returns the default NaN, positive with only the quiet bit set. No exception flags are kept.

use crate::num::RoundingMode;
use crate::num::U256;
use crate::num::big::Big;
use std::cmp::Ordering;

/// A binary interchange format: `ebits` = w, `fbits` = t = p − 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Format {
    pub ebits: u32,
    pub fbits: u32,
}

/// A value split into its class: NaN, infinity, zero, or the finite non-zero value m × 2^e.
#[derive(Debug, Clone)]
pub(crate) enum Class {
    Nan,
    Inf,
    Zero,
    Finite(Big, i64),
}

impl Format {
    /// p, the precision in bits.
    pub fn p(self) -> i64 {
        i64::from(self.fbits) + 1
    }
    /// emax = bias = 2^(w−1) − 1.
    pub fn emax(self) -> i64 {
        (1i64 << (self.ebits - 1)) - 1
    }
    /// emin = 1 − emax.
    pub fn emin(self) -> i64 {
        1 - self.emax()
    }
    /// The exponent of the least significant bit of a subnormal: emin − t.
    pub fn qmin(self) -> i64 {
        self.emin() - i64::from(self.fbits)
    }
    fn exp_all_ones(self) -> u64 {
        (1u64 << self.ebits) - 1
    }
    fn sign_bit(self) -> U256 {
        U256::ONE << (self.ebits + self.fbits)
    }
    fn frac_mask(self) -> U256 {
        low_mask(self.fbits)
    }
    fn quiet_bit(self) -> U256 {
        U256::ONE << (self.fbits - 1)
    }
}

fn low_mask(n: u32) -> U256 {
    if n >= 256 {
        U256::MAX
    } else {
        (U256::ONE << n).wrapping_sub(U256::ONE)
    }
}

pub(crate) fn is_negative(f: Format, bits: U256) -> bool {
    !(bits & f.sign_bit()).is_zero()
}

fn exp_field(f: Format, bits: U256) -> u64 {
    ((bits >> f.fbits) & low_mask(f.ebits)).0[0]
}

pub(crate) fn is_nan(f: Format, bits: U256) -> bool {
    exp_field(f, bits) == f.exp_all_ones() && !(bits & f.frac_mask()).is_zero()
}

pub(crate) fn unpack(f: Format, bits: U256) -> (bool, Class) {
    let neg = is_negative(f, bits);
    let frac = bits & f.frac_mask();
    let ex = exp_field(f, bits);
    let class = if ex == f.exp_all_ones() {
        if frac.is_zero() {
            Class::Inf
        } else {
            Class::Nan
        }
    } else if ex == 0 {
        if frac.is_zero() {
            Class::Zero
        } else {
            Class::Finite(Big::from_u256(frac), f.qmin())
        }
    } else {
        let m = frac | (U256::ONE << f.fbits);
        Class::Finite(Big::from_u256(m), ex as i64 - f.emax() - i64::from(f.fbits))
    };
    (neg, class)
}

fn signed(f: Format, neg: bool, bits: U256) -> U256 {
    if neg { bits | f.sign_bit() } else { bits }
}

pub(crate) fn zero(f: Format, neg: bool) -> U256 {
    signed(f, neg, U256::ZERO)
}

pub(crate) fn inf(f: Format, neg: bool) -> U256 {
    signed(f, neg, U256::from_u64(f.exp_all_ones()) << f.fbits)
}

pub(crate) fn max_finite(f: Format, neg: bool) -> U256 {
    signed(
        f,
        neg,
        (U256::from_u64(f.exp_all_ones() - 1) << f.fbits) | f.frac_mask(),
    )
}

/// The default NaN: positive, quiet, payload only the quiet bit.
pub(crate) fn default_nan(f: Format) -> U256 {
    inf(f, false) | f.quiet_bit()
}

/// A NaN with its quiet bit set (sign and payload kept).
pub(crate) fn quiet(f: Format, bits: U256) -> U256 {
    bits | f.quiet_bit()
}

pub(crate) fn negate(f: Format, bits: U256) -> U256 {
    bits ^ f.sign_bit()
}

/// The result of an overflow (IEEE 754-2019, 7.4): infinity or the largest finite value, by the rounding direction.
fn overflow(f: Format, neg: bool, mode: RoundingMode) -> U256 {
    let to_inf = match mode {
        RoundingMode::ToEven | RoundingMode::AwayFromZero => true,
        RoundingMode::ToZero => false,
        RoundingMode::ToNegativeInfinity => neg,
        RoundingMode::ToPositiveInfinity => !neg,
    };
    if to_inf {
        inf(f, neg)
    } else {
        max_finite(f, neg)
    }
}

/// Rounds the value (−1)^neg × (m + δ) × 2^e to the format, where 0 ≤ δ < 1 and δ > 0 exactly when `sticky`.
/// When `sticky` is set, m must have at least p + 2 bits so that the rounding position lies inside m.
pub(crate) fn round_pack(
    f: Format,
    neg: bool,
    m: &Big,
    e: i64,
    sticky: bool,
    mode: RoundingMode,
) -> U256 {
    if m.is_zero() {
        debug_assert!(!sticky);
        return zero(f, neg);
    }
    let p = f.p();
    let lead = e + m.bit_len() as i64 - 1;
    if lead > f.emax() {
        return overflow(f, neg, mode);
    }
    let mut q = (lead - p + 1).max(f.qmin());
    let shift = q - e;
    let mut kept = if shift <= 0 {
        debug_assert!(!sticky);
        m.shl((-shift) as u64)
    } else {
        let s = shift as u64;
        let kept = m.shr(s);
        let half = m.bit(s - 1);
        let rest = sticky || m.any_below(s - 1);
        if mode.rounds_up(neg, kept.is_odd(), half, rest) {
            kept.add_u64(1)
        } else {
            kept
        }
    };
    if kept.bit_len() as i64 > p {
        kept = kept.shr(1);
        q += 1;
    }
    if kept.is_zero() {
        return zero(f, neg);
    }
    let kept = kept.to_u256().expect("at most p bits");
    let bits = if kept.bit_len() as i64 == p {
        let lead = q + p - 1;
        if lead > f.emax() {
            return overflow(f, neg, mode);
        }
        let biased = (lead + f.emax()) as u64;
        (U256::from_u64(biased) << f.fbits) | (kept & f.frac_mask())
    } else {
        debug_assert_eq!(q, f.qmin());
        kept
    };
    signed(f, neg, bits)
}

/// Rounds (−1)^neg × num / den × 2^e2 (num > 0, den > 0) to the format.
pub(crate) fn round_ratio(
    f: Format,
    neg: bool,
    num: &Big,
    den: &Big,
    e2: i64,
    mode: RoundingMode,
) -> U256 {
    let k = f.p() + 3 - (num.bit_len() as i64 - den.bit_len() as i64);
    let (q, r) = if k >= 0 {
        num.shl(k as u64).divmod(den)
    } else {
        num.divmod(&den.shl((-k) as u64))
    };
    round_pack(f, neg, &q, e2 - k, !r.is_zero(), mode)
}

/// The sign of an exact zero sum of operands with signs `a` and `b` (IEEE 754-2019, 6.3).
fn zero_sum_sign(a: bool, b: bool, mode: RoundingMode) -> bool {
    if a == b {
        a
    } else {
        mode == RoundingMode::ToNegativeInfinity
    }
}

/// A finite non-zero value (−1)^neg × m × 2^e.
struct Exact<'a> {
    neg: bool,
    m: &'a Big,
    e: i64,
}

/// The exact sum of two finite non-zero values, rounded.
fn add_finite(f: Format, x: Exact<'_>, y: Exact<'_>, mode: RoundingMode) -> U256 {
    let (sa, ma, ea, sb, mb, eb) = (x.neg, x.m, x.e, y.neg, y.m, y.e);
    let e = ea.min(eb);
    let a = ma.shl((ea - e) as u64);
    let b = mb.shl((eb - e) as u64);
    if sa == sb {
        return round_pack(f, sa, &a.add(&b), e, false, mode);
    }
    match a.cmp(&b) {
        Ordering::Greater => round_pack(f, sa, &a.sub(&b), e, false, mode),
        Ordering::Less => round_pack(f, sb, &b.sub(&a), e, false, mode),
        Ordering::Equal => zero(f, zero_sum_sign(sa, sb, mode)),
    }
}

pub(crate) fn add(f: Format, a: U256, b: U256, mode: RoundingMode) -> U256 {
    if is_nan(f, a) {
        return quiet(f, a);
    }
    if is_nan(f, b) {
        return quiet(f, b);
    }
    let (sa, ca) = unpack(f, a);
    let (sb, cb) = unpack(f, b);
    match (ca, cb) {
        (Class::Inf, Class::Inf) => {
            if sa == sb {
                a
            } else {
                default_nan(f)
            }
        }
        (Class::Inf, _) => a,
        (_, Class::Inf) => b,
        (Class::Zero, Class::Zero) => zero(f, zero_sum_sign(sa, sb, mode)),
        (Class::Zero, _) => b,
        (_, Class::Zero) => a,
        (Class::Finite(ma, ea), Class::Finite(mb, eb)) => add_finite(
            f,
            Exact {
                neg: sa,
                m: &ma,
                e: ea,
            },
            Exact {
                neg: sb,
                m: &mb,
                e: eb,
            },
            mode,
        ),
        _ => unreachable!("NaN handled above"),
    }
}

pub(crate) fn sub(f: Format, a: U256, b: U256, mode: RoundingMode) -> U256 {
    if is_nan(f, a) {
        return quiet(f, a);
    }
    if is_nan(f, b) {
        return quiet(f, b);
    }
    add(f, a, negate(f, b), mode)
}

pub(crate) fn mul(f: Format, a: U256, b: U256, mode: RoundingMode) -> U256 {
    if is_nan(f, a) {
        return quiet(f, a);
    }
    if is_nan(f, b) {
        return quiet(f, b);
    }
    let (sa, ca) = unpack(f, a);
    let (sb, cb) = unpack(f, b);
    let s = sa != sb;
    match (ca, cb) {
        (Class::Inf, Class::Zero) | (Class::Zero, Class::Inf) => default_nan(f),
        (Class::Inf, _) | (_, Class::Inf) => inf(f, s),
        (Class::Zero, _) | (_, Class::Zero) => zero(f, s),
        (Class::Finite(ma, ea), Class::Finite(mb, eb)) => {
            round_pack(f, s, &ma.mul(&mb), ea + eb, false, mode)
        }
        _ => unreachable!("NaN handled above"),
    }
}

pub(crate) fn div(f: Format, a: U256, b: U256, mode: RoundingMode) -> U256 {
    if is_nan(f, a) {
        return quiet(f, a);
    }
    if is_nan(f, b) {
        return quiet(f, b);
    }
    let (sa, ca) = unpack(f, a);
    let (sb, cb) = unpack(f, b);
    let s = sa != sb;
    match (ca, cb) {
        (Class::Inf, Class::Inf) | (Class::Zero, Class::Zero) => default_nan(f),
        (Class::Inf, _) => inf(f, s),
        (_, Class::Inf) => zero(f, s),
        (Class::Zero, _) => zero(f, s),
        // Division by zero (IEEE 754-2019, 7.3): a correctly signed infinity.
        (_, Class::Zero) => inf(f, s),
        (Class::Finite(ma, ea), Class::Finite(mb, eb)) => {
            round_ratio(f, s, &ma, &mb, ea - eb, mode)
        }
        _ => unreachable!("NaN handled above"),
    }
}

pub(crate) fn sqrt(f: Format, a: U256, mode: RoundingMode) -> U256 {
    if is_nan(f, a) {
        return quiet(f, a);
    }
    let (neg, class) = unpack(f, a);
    match class {
        // squareRoot(−0) is −0 (IEEE 754-2019, 6.3).
        Class::Zero => a,
        _ if neg => default_nan(f),
        Class::Inf => a,
        Class::Finite(m, e) => {
            let (mut m, mut e) = if e % 2 != 0 {
                (m.shl(1), e - 1)
            } else {
                (m, e)
            };
            let want = 2 * f.p() as u64 + 6;
            if m.bit_len() < want {
                let j = (want - m.bit_len()).div_ceil(2);
                m = m.shl(2 * j);
                e -= 2 * j as i64;
            }
            let s = m.isqrt();
            let sticky = s.mul(&s) != m;
            round_pack(f, false, &s, e / 2, sticky, mode)
        }
        Class::Nan => unreachable!("NaN handled above"),
    }
}

/// fusedMultiplyAdd: (a × b) + c with one rounding (IEEE 754-2019, 5.4.1).
pub(crate) fn fma(f: Format, a: U256, b: U256, c: U256, mode: RoundingMode) -> U256 {
    for x in [a, b, c] {
        if is_nan(f, x) {
            return quiet(f, x);
        }
    }
    let (sa, ca) = unpack(f, a);
    let (sb, cb) = unpack(f, b);
    let (sc, cc) = unpack(f, c);
    let sp = sa != sb;
    match (&ca, &cb) {
        (Class::Inf, Class::Zero) | (Class::Zero, Class::Inf) => return default_nan(f),
        (Class::Inf, _) | (_, Class::Inf) => {
            return if matches!(cc, Class::Inf) && sc != sp {
                default_nan(f)
            } else {
                inf(f, sp)
            };
        }
        _ => {}
    }
    if matches!(cc, Class::Inf) {
        return c;
    }
    match (ca, cb, cc) {
        (Class::Zero, _, Class::Zero) | (_, Class::Zero, Class::Zero) => {
            zero(f, zero_sum_sign(sp, sc, mode))
        }
        (Class::Zero, _, _) | (_, Class::Zero, _) => c,
        (Class::Finite(ma, ea), Class::Finite(mb, eb), Class::Zero) => {
            round_pack(f, sp, &ma.mul(&mb), ea + eb, false, mode)
        }
        (Class::Finite(ma, ea), Class::Finite(mb, eb), Class::Finite(mc, ec)) => {
            let p = ma.mul(&mb);
            add_finite(
                f,
                Exact {
                    neg: sp,
                    m: &p,
                    e: ea + eb,
                },
                Exact {
                    neg: sc,
                    m: &mc,
                    e: ec,
                },
                mode,
            )
        }
        _ => unreachable!("NaN and infinity handled above"),
    }
}

/// The IEEE 754 comparison: `None` when either is NaN; −0 equals +0.
pub(crate) fn compare(f: Format, a: U256, b: U256) -> Option<Ordering> {
    if is_nan(f, a) || is_nan(f, b) {
        return None;
    }
    let mag = !f.sign_bit();
    let (ma, mb) = (a & mag, b & mag);
    if ma.is_zero() && mb.is_zero() {
        return Some(Ordering::Equal);
    }
    let (na, nb) = (is_negative(f, a), is_negative(f, b));
    Some(match (na, nb) {
        (false, true) => Ordering::Greater,
        (true, false) => Ordering::Less,
        (false, false) => ma.cmp(&mb),
        (true, true) => mb.cmp(&ma),
    })
}

/// convertFormat (IEEE 754-2019, 5.4.2) from format `from` to format `to`. A NaN keeps its sign and the top bits
/// of its payload (shifted left when widening, truncated when narrowing) and is quieted; if narrowing leaves no
/// payload bit, the quiet bit alone carries it.
pub(crate) fn convert(from: Format, to: Format, bits: U256, mode: RoundingMode) -> U256 {
    let (neg, class) = unpack(from, bits);
    match class {
        Class::Nan => {
            let payload = bits & from.frac_mask();
            let payload = if to.fbits >= from.fbits {
                payload << (to.fbits - from.fbits)
            } else {
                payload >> (from.fbits - to.fbits)
            };
            signed(
                to,
                neg,
                inf(to, false) | (payload & to.frac_mask()) | to.quiet_bit(),
            )
        }
        Class::Inf => inf(to, neg),
        Class::Zero => zero(to, neg),
        Class::Finite(m, e) => round_pack(to, neg, &m, e, false, mode),
    }
}

/// The integer (−1)^neg × mag, rounded; zero is +0.
pub(crate) fn from_int(f: Format, neg: bool, mag: &Big, mode: RoundingMode) -> U256 {
    if mag.is_zero() {
        zero(f, false)
    } else {
        round_pack(f, neg, mag, 0, false, mode)
    }
}

/// The value truncated toward zero as (negative, magnitude); `None` for NaN, an infinity, or a magnitude of 2^bits
/// or more. The sign is false when the truncated magnitude is zero.
pub(crate) fn to_int(f: Format, bits: U256, max_bits: u64) -> Option<(bool, Big)> {
    let (neg, class) = unpack(f, bits);
    match class {
        Class::Nan | Class::Inf => None,
        Class::Zero => Some((false, Big::zero())),
        Class::Finite(m, e) => {
            if e + m.bit_len() as i64 > max_bits as i64 {
                return None;
            }
            let mag = if e >= 0 {
                m.shl(e as u64)
            } else {
                m.shr((-e) as u64)
            };
            Some((neg && !mag.is_zero(), mag))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const B16: Format = Format {
        ebits: 5,
        fbits: 10,
    };

    #[test]
    fn format_parameters_match_ieee_table_3_5() {
        // IEEE 754-2019 Table 3.5: binary16 p = 11, emax = 15; binary128 p = 113, emax = 16383;
        // binary256 p = 237, emax = 262143.
        assert_eq!((B16.p(), B16.emax(), B16.emin()), (11, 15, -14));
        let b128 = Format {
            ebits: 15,
            fbits: 112,
        };
        assert_eq!((b128.p(), b128.emax()), (113, 16383));
        let b256 = Format {
            ebits: 19,
            fbits: 236,
        };
        assert_eq!((b256.p(), b256.emax()), (237, 262143));
    }

    #[test]
    fn round_pack_handles_carry_into_the_next_binade() {
        // 2047.5 rounds to 2048 at p = 11 (ties to even), crossing into the next binade.
        let r = round_pack(
            B16,
            false,
            &Big::from_u64(4095),
            -1,
            false,
            RoundingMode::ToEven,
        );
        assert_eq!(r, U256::from_u64(0x6800));
    }
}
