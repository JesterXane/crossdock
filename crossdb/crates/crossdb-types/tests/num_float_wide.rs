//! binary128 (`F128`) and binary256 (`F256`): the IEEE 754-2019 Table 3.5 constants, text round trips on random
//! bit patterns, cross-checks against the hardware's binary64 through exact wide results, directed-rounding
//! identities, conversions and algebraic identities.
//!
//! Cross-checks: a binary64 product (106 bits) is exact in binary128 (p = 113) and binary256 (p = 237), and a
//! binary64 sum is exact when the exponents are close enough, so rounding the wide result to binary64 is a single
//! rounding of the exact value and must equal the hardware. For division and square root the wide result is
//! rounded first; rounding to nearest twice is innocuous when the first precision is at least 2 × 53 + 2 = 108
//! (S. A. Figueroa, "When is double rounding innocuous?", ACM SIGNUM Newsletter 30(3), 1995), true for p = 113 and
//! p = 237.
#![forbid(unsafe_code)]

use RoundingMode::{AwayFromZero, ToEven, ToNegativeInfinity, ToPositiveInfinity, ToZero};
use crossdb_types::num::{Decimal, F128, F256, I256, Ieee, RoundingMode, U256};
use std::cmp::Ordering;

const MODES: [RoundingMode; 5] = [
    ToEven,
    AwayFromZero,
    ToZero,
    ToNegativeInfinity,
    ToPositiveInfinity,
];

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn u128(&mut self) -> u128 {
        u128::from(self.next()) | (u128::from(self.next()) << 64)
    }
    fn u256(&mut self) -> U256 {
        U256([self.next(), self.next(), self.next(), self.next()])
    }
}

/// A binary128 value: any pattern, or one with a moderate exponent, or a tiny one.
fn gen128(r: &mut Rng) -> F128 {
    let bits = r.u128();
    match r.below(4) {
        0 => F128(bits),
        1 => F128(bits & !(0x7fffu128 << 112) | (u128::from(r.below(4)) << 112)),
        _ => F128(bits & !(0x7fffu128 << 112) | ((16383 - 60 + u128::from(r.below(120))) << 112)),
    }
}

fn gen256(r: &mut Rng) -> F256 {
    let bits = r.u256();
    let exp_mask = !(U256::from_u64(0x7ffff) << 236);
    match r.below(5) {
        0 => F256(bits),
        1 => F256(bits & exp_mask | (U256::from_u64(r.below(4)) << 236)),
        _ => F256(bits & exp_mask | (U256::from_u64(262_143 - 300 + r.below(600)) << 236)),
    }
}

fn hex_frac(nines: usize, last: char) -> String {
    format!("{}{last}", "9".repeat(nines))
}

#[test]
fn table_3_5_constants() {
    // binary128: w = 15, t = 112, emax = 16383 (IEEE 754-2019 Table 3.5).
    assert_eq!(F128::parse("1").unwrap().0, 0x3fffu128 << 112);
    assert_eq!(F128::parse("-2").unwrap().0, (0xc000u128) << 112);
    assert_eq!(
        F128::parse("0.1").unwrap().0,
        0x3ffb_9999_9999_9999_9999_9999_9999_999a
    );
    let max = F128((0x7ffeu128 << 112) | ((1u128 << 112) - 1));
    assert_eq!(
        F128::parse(&format!("0x1.{}p+16383", "f".repeat(28))).unwrap(),
        max
    );
    assert_eq!(F128::parse("0x1p-16494").unwrap(), F128(1)); // emin − t = −16382 − 112
    assert_eq!(F128::parse("0x1p-16382").unwrap(), F128(1u128 << 112));
    assert_eq!(F128::parse("0x1p+16384").unwrap(), F128(0x7fffu128 << 112));
    assert_eq!(F128(1).to_hex_text(), "0x1p-16494");
    assert_eq!(max.to_hex_text(), format!("0x1.{}p+16383", "f".repeat(28)));
    assert_eq!(F128::parse(&max.to_text()).unwrap(), max);
    assert_eq!(F128::parse(&F128(1).to_text()).unwrap(), F128(1));
    assert_eq!(F128::parse("1").unwrap().to_text(), "1");
    assert_eq!(F128::parse("0.1").unwrap().to_text(), "0.1");
    // binary256: w = 19, t = 236, emax = 262143.
    let one = F256::parse("1").unwrap();
    assert_eq!(one.0, U256::from_u64(0x3ffff) << 236);
    let tenth = F256::parse("0.1").unwrap();
    let mut frac = U256::ZERO;
    for _ in 0..58 {
        frac = (frac << 4) | U256::from_u64(9);
    }
    frac = (frac << 4) | U256::from_u64(0xa);
    assert_eq!(tenth.0, (U256::from_u64(0x3fffb) << 236) | frac);
    assert_eq!(
        tenth,
        F256::parse(&format!("0x1.{}p-4", hex_frac(58, 'a'))).unwrap()
    );
    assert_eq!(tenth.to_text(), "0.1");
    assert_eq!(F256::parse("0x1p-262378").unwrap(), F256(U256::ONE)); // emin − t = −262142 − 236
    let max = F256((U256::from_u64(0x7fffe) << 236) | ((U256::ONE << 236).wrapping_sub(U256::ONE)));
    assert_eq!(
        F256::parse(&format!("0x1.{}p+262143", "f".repeat(59))).unwrap(),
        max
    );
    assert_eq!(F256::parse(&max.to_text()).unwrap(), max);
    assert_eq!(
        F256::parse(&F256(U256::ONE).to_text()).unwrap(),
        F256(U256::ONE)
    );
    assert_eq!(
        F256::parse("1e80000").unwrap().0,
        U256::from_u64(0x7ffff) << 236
    );
    assert_eq!(
        F256::parse("NaN").unwrap().0,
        (U256::from_u64(0x7ffff) << 236) | (U256::ONE << 235)
    );
    assert_eq!(F128::parse("-Infinity").unwrap().0, 0xffffu128 << 112);
    assert_eq!(F128::BYTES, 16);
    assert_eq!(F256::BYTES, 32);
    assert_eq!(tenth.to_le_bytes(), tenth.0.to_le_bytes().to_vec());
    assert_eq!(F256::from_le_bytes(&tenth.to_le_bytes()), tenth);
}

#[test]
fn text_round_trips_on_random_bit_patterns() {
    let mut r = Rng(128);
    for i in 0..3_000 {
        let x = gen128(&mut r);
        let text = x.to_text();
        let back = F128::parse(&text).unwrap();
        if x.is_nan() {
            assert!(back.is_nan());
            continue;
        }
        assert_eq!(back, x, "#{i} {text}");
        assert_eq!(F128::parse(&x.to_hex_text()).unwrap(), x);
        let digits = text
            .trim_start_matches('-')
            .split('e')
            .next()
            .unwrap()
            .replace('.', "");
        let digits = digits.trim_start_matches('0').trim_end_matches('0');
        // ⌈113 log10 2⌉ + 1 = 36 digits always suffice (D. W. Matula, "In-and-out conversions", CACM 11(1), 1968)
        assert!(digits.len() <= 36, "{text}");
    }
    for i in 0..400 {
        let x = gen256(&mut r);
        if x.is_nan() {
            continue;
        }
        let text = x.to_text();
        assert_eq!(F256::parse(&text).unwrap(), x, "#{i} {text}");
        assert_eq!(F256::parse(&x.to_hex_text()).unwrap(), x);
        let digits = text
            .trim_start_matches('-')
            .split('e')
            .next()
            .unwrap()
            .replace('.', "");
        assert!(
            digits.trim_start_matches('0').trim_end_matches('0').len() <= 73,
            "{text}"
        ); // ⌈237 log10 2⌉ + 1
    }
}

fn gen64(r: &mut Rng) -> f64 {
    match r.below(6) {
        0 => f64::from_bits(r.next()),
        1 => f64::from_bits((r.next() & 0x800f_ffff_ffff_ffff) | (r.below(3) << 52)),
        _ => f64::from_bits((r.next() & 0x800f_ffff_ffff_ffff) | ((1023 - 30 + r.below(60)) << 52)),
    }
}

fn same64(a: f64, b: f64) -> bool {
    (a.is_nan() && b.is_nan()) || a.to_bits() == b.to_bits()
}

fn exponent(x: f64) -> i64 {
    ((x.to_bits() >> 52) & 0x7ff) as i64
}

#[test]
fn wide_results_round_to_the_hardware_binary64() {
    let mut r = Rng(64);
    for i in 0..20_000 {
        let (a, b, c) = (gen64(&mut r), gen64(&mut r), gen64(&mut r));
        let (qa, qb, qc) = (F128::from_f64(a), F128::from_f64(b), F128::from_f64(c));
        let (oa, ob, oc) = (F256::from_f64(a), F256::from_f64(b), F256::from_f64(c));
        assert!(same64(qa.to_f64(), a) && (a.is_nan() || qa.to_f64().to_bits() == a.to_bits()));
        assert!(
            same64(qa.mul(qb, ToEven).to_f64(), a * b),
            "#{i} F128 mul {a:e} {b:e}"
        );
        assert!(
            same64(oa.mul(ob, ToEven).to_f64(), a * b),
            "#{i} F256 mul {a:e} {b:e}"
        );
        assert!(
            same64(qa.div(qb, ToEven).to_f64(), a / b),
            "#{i} F128 div {a:e} {b:e}"
        );
        assert!(
            same64(oa.div(ob, ToEven).to_f64(), a / b),
            "#{i} F256 div {a:e} {b:e}"
        );
        assert!(
            same64(qa.sqrt(ToEven).to_f64(), a.sqrt()),
            "#{i} F128 sqrt {a:e}"
        );
        assert!(
            same64(oa.sqrt(ToEven).to_f64(), a.sqrt()),
            "#{i} F256 sqrt {a:e}"
        );
        let spread = (exponent(a) - exponent(b)).abs();
        if spread < 55 {
            assert!(
                same64(qa.add(qb, ToEven).to_f64(), a + b),
                "#{i} F128 add {a:e} {b:e}"
            );
            assert!(
                same64(qa.sub(qb, ToEven).to_f64(), a - b),
                "#{i} F128 sub {a:e} {b:e}"
            );
        }
        if spread < 180 {
            assert!(
                same64(oa.add(ob, ToEven).to_f64(), a + b),
                "#{i} F256 add {a:e} {b:e}"
            );
        }
        // when the wide fma is exact (its directed results agree), rounding it once to binary64 is the hardware's
        let up = oa.fma(ob, oc, ToPositiveInfinity);
        if up == oa.fma(ob, oc, ToNegativeInfinity) || up.is_nan() {
            assert!(
                same64(up.to_f64(), a.mul_add(b, c)),
                "#{i} F256 fma {a:e} {b:e} {c:e}"
            );
        }
        let up = qa.fma(qb, qc, ToPositiveInfinity);
        if up == qa.fma(qb, qc, ToNegativeInfinity) || up.is_nan() {
            assert!(
                same64(up.to_f64(), a.mul_add(b, c)),
                "#{i} F128 fma {a:e} {b:e} {c:e}"
            );
        }
    }
}

trait Steps: Ieee + PartialEq + std::fmt::Debug {
    fn next_up(self) -> Self;
}

impl Steps for F128 {
    fn next_up(self) -> F128 {
        let b = self.0;
        F128(match b {
            0 | 0x8000_0000_0000_0000_0000_0000_0000_0000 => 1,
            _ if b >> 127 == 1 => b - 1,
            _ => b + 1,
        })
    }
}

impl Steps for F256 {
    fn next_up(self) -> F256 {
        let b = self.0;
        let sign = U256::ONE << 255;
        F256(if b.is_zero() || b == sign {
            U256::ONE
        } else if b.bit(255) {
            b.wrapping_sub(U256::ONE)
        } else {
            b.wrapping_add(U256::ONE)
        })
    }
}

/// The five results of one operation agree with the rounding directions' definitions.
fn check_modes<T: Steps>(what: &str, op: impl Fn(RoundingMode) -> T) {
    let [ne, aw, z, dn, up] = MODES.map(&op);
    if ne.is_nan() {
        assert!([aw, z, dn, up].iter().all(|v| v.is_nan()), "{what}");
        return;
    }
    if dn.ieee_cmp(up) == Some(Ordering::Equal) {
        // exact: every direction gives the value (only the sign of an exact zero may differ)
        for v in [ne, aw, z] {
            assert_eq!(v.ieee_cmp(dn), Some(Ordering::Equal), "{what}");
        }
        return;
    }
    assert_eq!(dn.next_up(), up, "{what}: down {dn:?} up {up:?}");
    assert!(ne == dn || ne == up, "{what}");
    assert!(aw == dn || aw == up, "{what}");
    // inexact: dn < exact < up, and the exact value is positive exactly when dn is +0 or above
    assert_eq!(z, if dn.is_sign_negative() { up } else { dn }, "{what}");
}

#[test]
fn directed_rounding_identities() {
    let mut r = Rng(5);
    for i in 0..4_000 {
        let (a, b, c) = (gen128(&mut r), gen128(&mut r), gen128(&mut r));
        check_modes(&format!("#{i} F128 add"), |m| a.add(b, m));
        check_modes(&format!("#{i} F128 sub"), |m| a.sub(b, m));
        check_modes(&format!("#{i} F128 mul"), |m| a.mul(b, m));
        check_modes(&format!("#{i} F128 div"), |m| a.div(b, m));
        check_modes(&format!("#{i} F128 sqrt"), |m| a.sqrt(m));
        check_modes(&format!("#{i} F128 fma"), |m| a.fma(b, c, m));
        // binary128 products are exact in binary256, so rounding that exact product gives the binary128 result
        let exact = a.convert::<F256>(ToEven).mul(b.convert(ToEven), ToEven);
        for m in MODES {
            let got = a.mul(b, m);
            let want: F128 = exact.convert(m);
            assert!(
                got == want || (got.is_nan() && want.is_nan()),
                "#{i} mul {m:?}"
            );
        }
    }
    for i in 0..600 {
        let (a, b, c) = (gen256(&mut r), gen256(&mut r), gen256(&mut r));
        check_modes(&format!("#{i} F256 add"), |m| a.add(b, m));
        check_modes(&format!("#{i} F256 mul"), |m| a.mul(b, m));
        check_modes(&format!("#{i} F256 div"), |m| a.div(b, m));
        check_modes(&format!("#{i} F256 sqrt"), |m| a.sqrt(m));
        check_modes(&format!("#{i} F256 fma"), |m| a.fma(b, c, m));
    }
}

#[test]
fn conversions_between_widths_and_to_integers() {
    let mut r = Rng(7);
    for _ in 0..3_000 {
        let x = gen128(&mut r);
        let wide: F256 = x.convert(ToEven);
        let back: F128 = wide.convert(ToEven);
        if x.is_nan() {
            // the payload survives the round trip, quieted
            assert_eq!(back.0, x.0 | (1u128 << 111));
        } else {
            assert_eq!(back, x);
        }
    }
    let v = I256::MIN;
    assert_eq!(F256::from_i256(v).to_i256().unwrap(), v);
    assert!(F256::from_i256(I256::MAX).to_i256().is_err()); // rounds up to 2^255
    assert_eq!(
        F256::from_i256(I256::MAX).to_u256().unwrap(),
        U256::ONE << 255
    );
    for _ in 0..2_000 {
        // at most 237 significant bits: exact in binary256
        let mag = r.u256() >> (19 + r.below(200) as u32);
        let neg = r.next() & 1 == 1;
        let v = I256::from_sign_magnitude(neg, mag).unwrap();
        assert_eq!(F256::from_i256(v).to_i256().unwrap(), v);
        assert_eq!(F256::from_u256(mag).to_u256().unwrap(), mag);
        let n = (r.u128() >> (15 + r.below(100))) as i128; // at most 113 bits: exact in binary128
        assert_eq!(F128::from_i128(n).to_i256().unwrap(), I256::from(n));
    }
    assert_eq!(
        F128::parse("-2.75").unwrap().to_i256().unwrap(),
        I256::from(-2i128)
    );
    assert!(F128::parse("NaN").unwrap().to_i256().is_err());
    assert!(F128::parse("1e80").unwrap().to_i256().is_err());
    assert!(F128::parse("1e76").unwrap().to_i256().is_ok());
    // decimals
    let tenth = Decimal::parse("0.1").unwrap();
    assert_eq!(
        F128::from_decimal(tenth, ToEven),
        F128::parse("0.1").unwrap()
    );
    assert_eq!(
        F256::from_decimal(tenth, ToEven),
        F256::parse("0.1").unwrap()
    );
    assert_eq!(
        F128::parse("0.1")
            .unwrap()
            .to_decimal(3, ToEven)
            .unwrap()
            .to_string(),
        "0.100"
    );
    let two_and_half = F128::parse("-2.5").unwrap();
    let rounded: Vec<String> = MODES
        .iter()
        .map(|&m| two_and_half.to_decimal(0, m).unwrap().to_string())
        .collect();
    assert_eq!(rounded, ["-2", "-3", "-2", "-3", "-2"]);
    assert!(F128::parse("1e38").unwrap().to_decimal(0, ToEven).is_err());
    assert_eq!(
        F128::parse("-0")
            .unwrap()
            .to_decimal(2, ToEven)
            .unwrap()
            .to_string(),
        "0.00"
    );
}

#[test]
fn algebraic_identities() {
    let mut r = Rng(9);
    let one = F256::parse("1").unwrap();
    let two = F256::parse("2").unwrap();
    let zero = F256::parse("0").unwrap();
    let inf = F256::parse("Infinity").unwrap();
    let neg_inf = inf.negate();
    let big = F256::parse("1e70000").unwrap();
    let small = F256::parse("1e-70000").unwrap();
    for _ in 0..1_000 {
        let x = gen256(&mut r);
        if x.is_nan() || x == inf || x == neg_inf {
            continue;
        }
        assert_eq!(x.mul(one, ToEven), x);
        assert_eq!(x.add(zero.negate(), ToEven), x);
        assert_eq!(x.add(x.negate(), ToEven), zero);
        assert_eq!(x.add(x.negate(), ToNegativeInfinity), zero.negate());
        assert_eq!(x.mul(two, ToEven), x.add(x, ToEven));
        let doubled = x.mul(two, ToEven);
        if doubled.ieee_cmp(inf) == Some(Ordering::Less)
            && doubled.ieee_cmp(neg_inf) == Some(Ordering::Greater)
        {
            assert_eq!(doubled.div(two, ToEven), x);
        }
        if x.ieee_cmp(zero) != Some(Ordering::Equal) {
            assert_eq!(x.div(x, ToEven), one);
        }
        let sq = x.mul(x, ToEven);
        let ax = if x.is_sign_negative() { x.negate() } else { x };
        if sq.ieee_cmp(big) == Some(Ordering::Less) && sq.ieee_cmp(small) == Some(Ordering::Greater)
        {
            // away from underflow and overflow, sqrt(x × x) gives back |x| here
            assert_eq!(sq.sqrt(ToEven), ax);
        }
    }
    assert_eq!(
        F128::parse("4").unwrap().sqrt(ToEven),
        F128::parse("2").unwrap()
    );
    assert_eq!(
        F128::parse("-0").unwrap().sqrt(ToEven),
        F128::parse("-0").unwrap()
    );
    assert!(F128::parse("-4").unwrap().sqrt(ToEven).is_nan());
    let third = F128::parse("1")
        .unwrap()
        .div(F128::parse("3").unwrap(), ToEven);
    assert_eq!(F128::parse(&third.to_text()).unwrap(), third);
    assert!(
        third
            .to_text()
            .starts_with("0.33333333333333333333333333333333")
    );
    assert_eq!(
        F128::parse("-0").unwrap().canonical(),
        F128::parse("0").unwrap()
    );
}
