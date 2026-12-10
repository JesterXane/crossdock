//! binary16 (`F16`) exhaustively: all 65,536 bit patterns through `f64` and back, through the canonical text and
//! back (checking that the text is the shortest and closest decimal with exact integer arithmetic), rounding at
//! every midpoint between neighbours, and the arithmetic against exact binary64 results.
//!
//! binary16 values and their sums and products are exact in binary64 (11-bit significands, exponents −24 to 15), so
//! "exact result in binary64, then convert to binary16 with the mode" is a correct reference for add, sub and mul in
//! every rounding direction. For div and sqrt, binary64 rounds first; rounding to nearest twice is innocuous when
//! the first precision is at least 2p + 2 (S. A. Figueroa, "When is double rounding innocuous?", ACM SIGNUM
//! Newsletter 30(3), 1995): 53 ≥ 2 × 11 + 2. The directed modes of div and sqrt are checked by their definition.
#![forbid(unsafe_code)]

use RoundingMode::{AwayFromZero, ToEven, ToNegativeInfinity, ToPositiveInfinity, ToZero};
use crossdb_types::num::{F16, F128, F256, Ieee, RoundingMode};
use std::cmp::Ordering;

const MODES: [RoundingMode; 5] = [
    ToEven,
    AwayFromZero,
    ToZero,
    ToNegativeInfinity,
    ToPositiveInfinity,
];

/// The value of a binary16 bit pattern, decoded independently of the crate (IEEE 754-2019, 3.4).
fn reference(bits: u16) -> f64 {
    let s = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = i32::from((bits >> 10) & 0x1f);
    let f = f64::from(bits & 0x3ff);
    match e {
        0 => s * f * 2f64.powi(-24),
        31 => {
            if f == 0.0 {
                s * f64::INFINITY
            } else {
                f64::NAN
            }
        }
        _ => s * (1024.0 + f) * 2f64.powi(e - 25),
    }
}

fn is_nan16(bits: u16) -> bool {
    bits & 0x7c00 == 0x7c00 && bits & 0x3ff != 0
}

#[test]
fn every_bit_pattern_through_f64_and_back() {
    for bits in 0..=u16::MAX {
        let v = F16(bits);
        let d = v.to_f64();
        if is_nan16(bits) {
            assert!(d.is_nan());
            // the payload moves to the top of binary64's fraction and is quieted; back, it comes home quieted
            let payload = u64::from(bits & 0x3ff) << 42;
            let sign = u64::from(bits >> 15) << 63;
            assert_eq!(
                d.to_bits(),
                sign | 0x7ff8_0000_0000_0000 | payload,
                "{bits:#06x}"
            );
            assert_eq!(F16::from_f64(d).0, bits | 0x0200);
            assert!(v.is_nan());
            assert_eq!(v.canonical().0, 0x7e00);
            continue;
        }
        assert_eq!(d.to_bits(), reference(bits).to_bits(), "{bits:#06x}");
        assert_eq!(F16::from_f64(d).0, bits);
        assert_eq!(v.is_sign_negative(), bits & 0x8000 != 0);
        let wide: F128 = v.convert(ToEven);
        assert_eq!(wide.convert::<F16>(ToEven).0, bits);
        let wider: F256 = v.convert(ToEven);
        assert_eq!(wider.convert::<F16>(ToEven).0, bits);
        assert_eq!(wider.to_f64().to_bits(), d.to_bits());
        assert_eq!(F16::from_le_bytes(&v.to_le_bytes()).0, bits);
    }
}

#[test]
fn rounding_at_every_midpoint() {
    // Every pair of adjacent non-negative binary16 values (0 to 65504) and the overflow boundary (65504 to
    // 65536 = 2^16, which rounds to infinity).
    for bits in 0u16..0x7c00 {
        let a = reference(bits);
        let b = if bits == 0x7bff {
            65536.0
        } else {
            reference(bits + 1)
        };
        let upper = if bits == 0x7bff { 0x7c00 } else { bits + 1 };
        let mid = (a + b) / 2.0;
        let even = if bits % 2 == 0 { bits } else { upper };
        let above = f64::from_bits(mid.to_bits() + 1);
        let below = f64::from_bits(mid.to_bits() - 1);
        for (sign, s) in [(0u16, 1.0), (0x8000, -1.0)] {
            assert_eq!(F16::from_f64(s * mid).0, even | sign, "mid of {bits:#06x}");
            assert_eq!(F16::from_f64(s * above).0, upper | sign);
            assert_eq!(F16::from_f64(s * below).0, bits | sign);
            assert_eq!((s * mid).convert::<F16>(AwayFromZero).0, upper | sign);
            assert_eq!((s * below).convert::<F16>(AwayFromZero).0, bits | sign);
            assert_eq!((s * above).convert::<F16>(ToZero).0, bits | sign);
        }
        // directed conversions of a value strictly between a and b
        let x = above;
        assert_eq!(x.convert::<F16>(ToPositiveInfinity).0, upper);
        assert_eq!(x.convert::<F16>(ToNegativeInfinity).0, bits);
        assert_eq!((-x).convert::<F16>(ToPositiveInfinity).0, bits | 0x8000);
        assert_eq!((-x).convert::<F16>(ToNegativeInfinity).0, upper | 0x8000);
    }
    // directed overflow: ToZero keeps the largest finite value
    assert_eq!(1e10f64.convert::<F16>(ToZero).0, 0x7bff);
    assert_eq!(1e10f64.convert::<F16>(ToEven).0, 0x7c00);
    assert_eq!((-1e10f64).convert::<F16>(ToPositiveInfinity).0, 0xfbff);
}

/// The shortest-decimal check for one positive finite binary16 value, in exact integers: the value is
/// v = m × 2^e; everything is scaled by 2^27 so that the rounding interval's ends are integers.
struct Interval {
    v: u128,
    lo: u128,
    hi: u128,
    inclusive: bool,
}

impl Interval {
    fn new(bits: u16) -> Interval {
        let ef = i32::from(bits >> 10);
        let f = u128::from(bits & 0x3ff);
        let (m, e) = if ef == 0 {
            (f, -24)
        } else {
            (f + 1024, ef - 25)
        };
        let unit = |k: i32| 1u128 << (k + 27);
        let v = m * unit(e);
        let gap_lo = if f == 0 && ef > 1 {
            unit(e - 2)
        } else {
            unit(e - 1)
        };
        Interval {
            v,
            lo: v - gap_lo,
            hi: v + unit(e - 1),
            inclusive: m % 2 == 0,
        }
    }

    /// (d × 10^t, x) in common units, where x is a value already scaled by 2^27.
    fn scaled(d: u128, t: i32, x: u128) -> (u128, u128) {
        let p = 10u128.pow(t.max(0) as u32);
        let l = 10u128.pow((-t).max(0) as u32);
        ((d * p) << 27, x * l)
    }

    fn contains(&self, d: u128, t: i32) -> bool {
        let (c, lo) = Interval::scaled(d, t, self.lo);
        let (_, hi) = Interval::scaled(d, t, self.hi);
        let ok =
            |o: Ordering, want: Ordering| o == want || (o == Ordering::Equal && self.inclusive);
        ok(c.cmp(&lo), Ordering::Greater) && ok(c.cmp(&hi), Ordering::Less)
    }

    /// |d × 10^t − v| in common units.
    fn distance(&self, d: u128, t: i32) -> u128 {
        let (c, v) = Interval::scaled(d, t, self.v);
        c.abs_diff(v)
    }

    /// ⌊v / 10^t⌋.
    fn floor(&self, t: i32) -> u128 {
        let (one, v) = Interval::scaled(1, t, self.v);
        v / one
    }
}

/// Digits and the power of ten of the last digit.
fn digits_of(text: &str) -> (u128, i32) {
    let (mant, exp) = match text.split_once('e') {
        Some((m, e)) => (m, e.parse::<i32>().unwrap()),
        None => (text, 0),
    };
    let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
    let mut digits: u128 = format!("{int}{frac}").parse().unwrap();
    let mut t = exp - frac.len() as i32;
    while digits.is_multiple_of(10) {
        digits /= 10;
        t += 1;
    }
    (digits, t)
}

#[test]
fn every_bit_pattern_through_text_and_back() {
    for bits in 0..=u16::MAX {
        let v = F16(bits);
        let text = v.to_text();
        assert_eq!(text, format!("{v}"));
        let back = F16::parse(&text).unwrap();
        if is_nan16(bits) {
            assert_eq!(text, "NaN");
            assert_eq!(back.0, 0x7e00);
            continue;
        }
        assert_eq!(back.0, bits, "{bits:#06x} {text}");
        let hex = v.to_hex_text();
        assert_eq!(F16::parse(&hex).unwrap().0, bits, "{hex}");
        let mag = bits & 0x7fff;
        if mag == 0 || mag >= 0x7c00 {
            continue;
        }
        if bits & 0x8000 != 0 {
            assert_eq!(text, format!("-{}", F16(mag).to_text()));
            continue;
        }
        let iv = Interval::new(bits);
        let (d, t) = digits_of(&text);
        assert!(
            iv.contains(d, t),
            "{text} is outside {bits:#06x}'s rounding interval"
        );
        // shortest: no multiple of 10^(t+1) lies in the interval
        let c = iv.floor(t + 1);
        assert!(
            !(c > 0 && iv.contains(c, t + 1)) && !iv.contains(c + 1, t + 1),
            "{text} is not the shortest"
        );
        // closest: neither neighbour at the same length is nearer (ties go to the even digit)
        for n in [d - 1, d + 1] {
            if n > 0 && iv.contains(n, t) {
                let (dn, dd) = (iv.distance(n, t), iv.distance(d, t));
                assert!(
                    dn > dd || (dn == dd && d % 2 == 0),
                    "{text}: {n}e{t} is at least as close"
                );
            }
        }
    }
    for (bits, text) in [
        (0x3c00u16, "1"),
        (0x3555, "0.3333"),
        (0x7bff, "65500"),
        (0x0001, "6e-8"),
        (0x0400, "0.00006104"),
        (0x8000, "-0"),
        (0x7c00, "Infinity"),
        (0xfc00, "-Infinity"),
        (0x2e66, "0.1"),
    ] {
        assert_eq!(F16(bits).to_text(), text, "{bits:#06x}");
    }
    assert_eq!(F16::parse("0x0.8p-14").unwrap().0, 0x0200);
    assert_eq!(F16::parse("0x1p-24").unwrap().0, 0x0001);
    assert_eq!(F16::parse("65520").unwrap().0, 0x7c00); // the overflow midpoint rounds to infinity
    assert_eq!(F16::parse("65519.99").unwrap().0, 0x7bff);
    assert_eq!(F16(0x3e00).to_hex_text(), "0x1.8p+0");
    assert_eq!(F16(0x0001).to_hex_text(), "0x1p-24");
}

fn next_up(bits: u16) -> u16 {
    match bits {
        0x8000 | 0x0000 => 0x0001,
        b if b & 0x8000 != 0 => b - 1,
        b => b + 1,
    }
}

fn next_down(bits: u16) -> u16 {
    next_up(bits ^ 0x8000) ^ 0x8000
}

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
}

fn same(a: F16, b: F16) -> bool {
    (is_nan16(a.0) && is_nan16(b.0)) || a.0 == b.0
}

/// The sign IEEE 754-2019 6.3 gives an exact zero sum of x and y under `mode`.
fn zero_sum(x: f64, y: f64, mode: RoundingMode) -> f64 {
    let neg = if x.is_sign_negative() == y.is_sign_negative() {
        x.is_sign_negative()
    } else {
        mode == ToNegativeInfinity
    };
    if neg { -0.0 } else { 0.0 }
}

fn exact_sum(x: f64, y: f64, mode: RoundingMode) -> f64 {
    let s = x + y;
    if s == 0.0 { zero_sum(x, y, mode) } else { s }
}

#[test]
fn arithmetic_against_exact_binary64() {
    let mut r = Rng(16);
    for i in 0..60_000 {
        let (a, b, c) = (
            F16(r.next() as u16),
            F16(r.next() as u16),
            F16(r.next() as u16),
        );
        let (da, db, dc) = (a.to_f64(), b.to_f64(), c.to_f64());
        let prod = da * db; // exact
        // a × b + c is exact in binary64 when the TwoSum error is zero
        let fma = prod + dc;
        let bb = fma - prod;
        let fma_exact = fma.is_nan() || (prod - (fma - bb)) + (dc - bb) == 0.0;
        for m in MODES {
            let checks = [
                ("add", a.add(b, m), exact_sum(da, db, m)),
                ("sub", a.sub(b, m), exact_sum(da, -db, m)),
                ("mul", a.mul(b, m), prod),
            ];
            for (name, got, exact) in checks {
                let want: F16 = exact.convert(m);
                assert!(
                    same(got, want),
                    "#{i} {name} {:#06x} {:#06x} {m:?}: {:#06x}",
                    a.0,
                    b.0,
                    got.0
                );
            }
            if fma_exact {
                let got = a.fma(b, c, m);
                let want: F16 = exact_sum(prod, dc, m).convert(m);
                assert!(
                    same(got, want),
                    "#{i} fma {:#06x} {:#06x} {:#06x} {m:?}",
                    a.0,
                    b.0,
                    c.0
                );
            }
        }
        assert!(
            same(a.div(b, ToEven), (da / db).convert(ToEven)),
            "#{i} div {:#06x} {:#06x}",
            a.0,
            b.0
        );
        check_div_directed(a, b);
    }
}

/// Directed quotients by definition: q × b compared with a, exactly in binary64.
fn check_div_directed(a: F16, b: F16) {
    let (da, db) = (a.to_f64(), b.to_f64());
    if !(da / db).is_finite() || da == 0.0 || db.is_infinite() {
        return;
    }
    let cmp = |q: u16| -> Ordering {
        let o = (F16(q).to_f64() * db).partial_cmp(&da).unwrap();
        if db < 0.0 { o.reverse() } else { o }
    };
    let up = a.div(b, ToPositiveInfinity).0;
    let dn = a.div(b, ToNegativeInfinity).0;
    if (up & 0x7fff) < 0x7c00 && (dn & 0x7fff) < 0x7c00 {
        assert!(
            cmp(up) != Ordering::Less && cmp(next_down(up)) == Ordering::Less,
            "{:#06x}/{:#06x}",
            a.0,
            b.0
        );
        assert!(
            cmp(dn) != Ordering::Greater && cmp(next_up(dn)) == Ordering::Greater,
            "{:#06x}/{:#06x}",
            a.0,
            b.0
        );
        let z = a.div(b, ToZero).0;
        assert_eq!(z, if (da / db) > 0.0 { dn } else { up });
        let away = a.div(b, AwayFromZero).0;
        assert!(away == up || away == dn);
    }
}

#[test]
fn sqrt_of_every_bit_pattern() {
    for bits in 0..=u16::MAX {
        let a = F16(bits);
        let d = a.to_f64();
        let want: F16 = d.sqrt().convert(ToEven);
        assert!(same(a.sqrt(ToEven), want), "sqrt {bits:#06x}");
        if d > 0.0 && d.is_finite() {
            let sq = |q: u16| F16(q).to_f64() * F16(q).to_f64(); // exact
            let up = a.sqrt(ToPositiveInfinity).0;
            let dn = a.sqrt(ToNegativeInfinity).0;
            assert!(sq(up) >= d && sq(next_down(up)) < d, "sqrt up {bits:#06x}");
            assert!(sq(dn) <= d && sq(next_up(dn)) > d, "sqrt down {bits:#06x}");
            assert_eq!(a.sqrt(ToZero).0, dn);
            assert_eq!(a.sqrt(AwayFromZero).0, want.0); // a square root is never a midpoint
        }
    }
    assert_eq!(F16(0x8000).sqrt(ToEven).0, 0x8000);
    assert_eq!(F16(0xbc00).sqrt(ToEven).0, 0x7e00);
}
