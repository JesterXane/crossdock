//! The generic software float core at binary32 and binary64 (through `Ieee for f32` and `Ieee for f64`, which run
//! on the core) against the hardware, on seeded pseudo-random operands and special values. This is the main
//! evidence that the one core is right, so the same code is right at binary16, binary128 and binary256.
//!
//! References: Rust's `+ - * /`, `sqrt` and `mul_add` on `f32`/`f64` are IEEE 754 operations rounded to nearest,
//! ties to even; `as` casts between floats and from integers round to nearest, ties to even, and float-to-integer
//! `as` truncates toward zero (The Rust Reference, "Type cast expressions"); `str::parse::<f64>` is correctly
//! rounded and `{:e}` formats the shortest digits that round-trip.
//!
//! The directed rounding modes have no hardware reference in Rust, so they are checked against exact results
//! computed in a wider hardware format (binary32 operations whose exact result fits binary64), or by the defining
//! property of the mode (the result brackets the exact value, checked with exact binary64 products).
#![forbid(unsafe_code)]

use RoundingMode::{AwayFromZero, ToEven, ToNegativeInfinity, ToPositiveInfinity, ToZero};
use crossdb_types::num::{Ieee, RoundingMode};

const MODES: [RoundingMode; 5] = [
    ToEven,
    AwayFromZero,
    ToZero,
    ToNegativeInfinity,
    ToPositiveInfinity,
];

/// SplitMix64 (G. Steele, D. Lea, C. Flood, "Fast splittable pseudorandom number generators", OOPSLA 2014).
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
}

fn specials64() -> Vec<f64> {
    let mut v = vec![
        0.0,
        -0.0,
        1.0,
        -1.0,
        0.5,
        2.0,
        3.0,
        0.1,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        f64::from_bits(0x7ff0_0000_0000_0001), // signaling NaN
        f64::from_bits(0xfff8_0000_0000_dead), // negative quiet NaN with a payload
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        -f64::MIN_POSITIVE,
        f64::from_bits(1),
        f64::from_bits(0x8000_0000_0000_0001),
        f64::from_bits(0x000f_ffff_ffff_ffff),
        f64::from_bits(0x0010_0000_0000_0001),
        1.0 + f64::EPSILON,
        1.0 - f64::EPSILON / 2.0,
        f64::EPSILON,
        9007199254740992.0,
        9007199254740993.0,
    ];
    let more: Vec<f64> = v.iter().map(|x| -x).collect();
    v.extend(more);
    v
}

fn specials32() -> Vec<f32> {
    let mut v = vec![
        0.0,
        -0.0,
        1.0,
        0.5,
        3.0,
        0.1,
        f32::INFINITY,
        f32::NAN,
        f32::from_bits(0x7f80_0001),
        f32::MAX,
        f32::MIN_POSITIVE,
        f32::from_bits(1),
        f32::from_bits(0x007f_ffff),
        1.0 + f32::EPSILON,
        16777216.0,
    ];
    let more: Vec<f32> = v.iter().map(|x| -x).collect();
    v.extend(more);
    v
}

fn gen64(r: &mut Rng, specials: &[f64]) -> f64 {
    match r.below(10) {
        0 => specials[r.below(specials.len() as u64) as usize],
        1..=3 => f64::from_bits(r.next()),
        4..=6 => {
            // moderate exponents, so sums and products interact
            let exp = 1023 - 40 + r.below(80);
            f64::from_bits((r.next() & 0x800f_ffff_ffff_ffff) | (exp << 52))
        }
        7 => f64::from_bits((r.next() & 0x800f_ffff_ffff_ffff) | (r.below(4) << 52)), // subnormal or tiny
        8 => {
            // few significant bits: exact results, ties
            let m = r.below(1 << 12) as f64;
            let e = r.below(40) as i32 - 20;
            if r.next() & 1 == 1 {
                -m * 2f64.powi(e)
            } else {
                m * 2f64.powi(e)
            }
        }
        _ => {
            let exp = 2046 - r.below(4);
            f64::from_bits((r.next() & 0x800f_ffff_ffff_ffff) | (exp << 52)) // near overflow
        }
    }
}

fn gen32(r: &mut Rng, specials: &[f32]) -> f32 {
    match r.below(10) {
        0 => specials[r.below(specials.len() as u64) as usize],
        1..=3 => f32::from_bits(r.next() as u32),
        4..=6 => {
            let exp = 127 - 12 + r.below(24) as u32;
            f32::from_bits((r.next() as u32 & 0x807f_ffff) | (exp << 23))
        }
        7 => f32::from_bits((r.next() as u32 & 0x807f_ffff) | ((r.below(4) as u32) << 23)),
        8 => {
            let m = r.below(1 << 8) as f32;
            let e = r.below(20) as i32 - 10;
            if r.next() & 1 == 1 {
                -m * 2f32.powi(e)
            } else {
                m * 2f32.powi(e)
            }
        }
        _ => f32::from_bits((r.next() as u32 & 0x807f_ffff) | ((254 - r.below(3) as u32) << 23)),
    }
}

fn same64(a: f64, b: f64) -> bool {
    (a.is_nan() && b.is_nan()) || a.to_bits() == b.to_bits()
}

fn same32(a: f32, b: f32) -> bool {
    (a.is_nan() && b.is_nan()) || a.to_bits() == b.to_bits()
}

const N: usize = 60_000;

#[test]
fn binary64_arithmetic_matches_hardware() {
    let sp = specials64();
    let mut r = Rng(1);
    for i in 0..N {
        let (a, b, c) = (gen64(&mut r, &sp), gen64(&mut r, &sp), gen64(&mut r, &sp));
        let checks = [
            ("add", Ieee::add(a, b, ToEven), a + b),
            ("sub", Ieee::sub(a, b, ToEven), a - b),
            ("mul", Ieee::mul(a, b, ToEven), a * b),
            ("div", Ieee::div(a, b, ToEven), a / b),
            ("sqrt", Ieee::sqrt(a, ToEven), a.sqrt()),
            ("fma", Ieee::fma(a, b, c, ToEven), a.mul_add(b, c)),
        ];
        for (name, got, want) in checks {
            assert!(
                same64(got, want),
                "#{i} {name}({a:e}, {b:e}, {c:e}): soft {got:e} hardware {want:e}"
            );
        }
    }
}

#[test]
fn binary32_arithmetic_matches_hardware() {
    let sp = specials32();
    let mut r = Rng(2);
    for i in 0..N {
        let (a, b, c) = (gen32(&mut r, &sp), gen32(&mut r, &sp), gen32(&mut r, &sp));
        let checks = [
            ("add", Ieee::add(a, b, ToEven), a + b),
            ("sub", Ieee::sub(a, b, ToEven), a - b),
            ("mul", Ieee::mul(a, b, ToEven), a * b),
            ("div", Ieee::div(a, b, ToEven), a / b),
            ("sqrt", Ieee::sqrt(a, ToEven), a.sqrt()),
            ("fma", Ieee::fma(a, b, c, ToEven), a.mul_add(b, c)),
        ];
        for (name, got, want) in checks {
            assert!(
                same32(got, want),
                "#{i} {name}({a:e}, {b:e}, {c:e}): soft {got:e} hardware {want:e}"
            );
        }
    }
}

#[test]
fn special_value_rules() {
    let nan = f64::NAN;
    let inf = f64::INFINITY;
    // invalid operations give the default NaN: positive, quiet, payload only the quiet bit
    let default_nan = 0x7ff8_0000_0000_0000u64;
    for v in [
        Ieee::add(inf, -inf, ToEven),
        Ieee::sub(inf, inf, ToEven),
        Ieee::mul(0.0f64, inf, ToEven),
        Ieee::div(0.0f64, -0.0, ToEven),
        Ieee::div(inf, inf, ToEven),
        Ieee::sqrt(-1.0f64, ToEven),
        Ieee::sqrt(f64::NEG_INFINITY, ToEven),
        Ieee::fma(0.0f64, inf, 1.0, ToEven),
        Ieee::fma(2.0f64, inf, -inf, ToEven),
    ] {
        assert_eq!(v.to_bits(), default_nan);
    }
    // NaN propagation: the first NaN operand, quieted, sign and payload kept
    let snan = f64::from_bits(0xfff0_0000_0000_0042);
    let qnan = f64::from_bits(0x7ff8_0000_0000_0007);
    assert_eq!(
        Ieee::add(snan, qnan, ToEven).to_bits(),
        0xfff8_0000_0000_0042
    );
    assert_eq!(
        Ieee::add(1.0f64, qnan, ToEven).to_bits(),
        0x7ff8_0000_0000_0007
    );
    assert_eq!(
        Ieee::sub(1.0f64, snan, ToEven).to_bits(),
        0xfff8_0000_0000_0042
    );
    assert_eq!(
        Ieee::fma(0.0f64, inf, snan, ToEven).to_bits(),
        0xfff8_0000_0000_0042
    );
    assert_eq!(Ieee::sqrt(snan, ToEven).to_bits(), 0xfff8_0000_0000_0042);
    assert!(Ieee::mul(nan, 0.0, ToEven).is_nan());
    // signs of exact zeros (IEEE 754-2019, 6.3)
    for m in [ToEven, AwayFromZero, ToZero, ToPositiveInfinity] {
        assert_eq!(Ieee::add(1.5f64, -1.5, m).to_bits(), 0.0f64.to_bits());
        assert_eq!(Ieee::add(0.0f64, -0.0, m).to_bits(), 0.0f64.to_bits());
        assert_eq!(Ieee::fma(2.0f64, 3.0, -6.0, m).to_bits(), 0.0f64.to_bits());
    }
    assert_eq!(
        Ieee::add(1.5f64, -1.5, ToNegativeInfinity).to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(
        Ieee::add(0.0f64, -0.0, ToNegativeInfinity).to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(
        Ieee::sub(-0.0f64, 0.0, ToEven).to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(
        Ieee::add(-0.0f64, -0.0, ToPositiveInfinity).to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(Ieee::sqrt(-0.0f64, ToEven).to_bits(), (-0.0f64).to_bits());
    assert_eq!(
        Ieee::fma(-0.0f64, 2.0, -0.0, ToEven).to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(
        Ieee::fma(-0.0f64, 2.0, 0.0, ToEven).to_bits(),
        0.0f64.to_bits()
    );
    assert_eq!(
        Ieee::mul(-0.0f64, 5.0, ToEven).to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(Ieee::div(-1.0f64, 0.0, ToEven), f64::NEG_INFINITY);
    assert_eq!(
        Ieee::div(1.0f64, -inf, ToEven).to_bits(),
        (-0.0f64).to_bits()
    );
    // an inexact result that rounds to zero keeps its sign
    let tiny = f64::from_bits(1);
    assert_eq!(
        Ieee::mul(-tiny, 0.25, ToEven).to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(
        Ieee::mul(-tiny, 0.25, ToNegativeInfinity).to_bits(),
        (-tiny).to_bits()
    );
    assert_eq!(
        Ieee::mul(tiny, 0.25, ToPositiveInfinity).to_bits(),
        tiny.to_bits()
    );
    // overflow by rounding direction (IEEE 754-2019, 7.4)
    assert_eq!(Ieee::mul(f64::MAX, 2.0, ToEven), inf);
    assert_eq!(Ieee::mul(f64::MAX, 2.0, AwayFromZero), inf);
    assert_eq!(Ieee::mul(f64::MAX, 2.0, ToZero), f64::MAX);
    assert_eq!(Ieee::mul(f64::MAX, 2.0, ToNegativeInfinity), f64::MAX);
    assert_eq!(Ieee::mul(f64::MAX, -2.0, ToNegativeInfinity), -inf);
    assert_eq!(Ieee::mul(f64::MAX, -2.0, ToPositiveInfinity), f64::MIN);
}

#[test]
fn ties_away_and_directed_on_known_cases() {
    // 1 + 2^-53 is the midpoint between 1 and 1 + 2^-52.
    let half_ulp = f64::EPSILON / 2.0;
    assert_eq!(Ieee::add(1.0f64, half_ulp, ToEven), 1.0);
    assert_eq!(
        Ieee::add(1.0f64, half_ulp, AwayFromZero),
        1.0 + f64::EPSILON
    );
    assert_eq!(
        Ieee::add(-1.0f64, -half_ulp, AwayFromZero),
        -1.0 - f64::EPSILON
    );
    assert_eq!(Ieee::add(1.0f64, half_ulp, ToZero), 1.0);
    assert_eq!(
        Ieee::add(1.0f64, half_ulp, ToPositiveInfinity),
        1.0 + f64::EPSILON
    );
    assert_eq!(Ieee::add(1.0f64, half_ulp, ToNegativeInfinity), 1.0);
    assert_eq!(
        Ieee::add(-1.0f64, -half_ulp, ToNegativeInfinity),
        -1.0 - f64::EPSILON
    );
    assert_eq!(Ieee::add(-1.0f64, -half_ulp, ToPositiveInfinity), -1.0);
    // 1/3 in every direction
    let third_dn = Ieee::div(1.0f64, 3.0, ToNegativeInfinity);
    let third_up = Ieee::div(1.0f64, 3.0, ToPositiveInfinity);
    assert_eq!(third_up.to_bits(), third_dn.to_bits() + 1);
    assert_eq!(Ieee::div(1.0f64, 3.0, ToZero), third_dn);
    assert_eq!(Ieee::div(1.0f64, 3.0, ToEven), 1.0 / 3.0);
    assert_eq!(Ieee::sqrt(2.0f64, ToEven), std::f64::consts::SQRT_2);
}

fn next_up32(x: f32) -> f32 {
    if x.is_nan() || x == f32::INFINITY {
        return x;
    }
    if x == 0.0 {
        return f32::from_bits(1);
    }
    let b = x.to_bits();
    f32::from_bits(if x > 0.0 { b + 1 } else { b - 1 })
}

fn next_down32(x: f32) -> f32 {
    -next_up32(-x)
}

/// The binary32 value of the binary64 value `x`, rounded with `mode`, computed from the hardware's
/// round-to-nearest-even cast and the exact comparisons binary64 allows.
fn round_to_f32(x: f64, mode: RoundingMode) -> f32 {
    let r = x as f32;
    if x.is_nan() || f64::from(r) == x {
        return r;
    }
    let (lo, hi) = if f64::from(r) < x {
        (r, next_up32(r))
    } else {
        (next_down32(r), r)
    };
    match mode {
        ToEven => r,
        ToZero => {
            if x > 0.0 {
                lo
            } else {
                hi
            }
        }
        ToNegativeInfinity => lo,
        ToPositiveInfinity => hi,
        AwayFromZero => {
            if r.is_infinite() {
                return r;
            }
            let mid = (f64::from(lo) + f64::from(hi)) / 2.0;
            if x == mid {
                if x > 0.0 { hi } else { lo }
            } else {
                r
            }
        }
    }
}

/// The exact sum `s` of x and y (already computed, exact), with the sign IEEE 754-2019 6.3 gives an exact zero
/// sum under `mode`: the operands' sign if they share it, else −0 under roundTowardNegative and +0 otherwise. (The
/// hardware sum is rounded to nearest, so its zero has the round-to-nearest sign.)
fn exact_sum(x: f64, y: f64, s: f64, mode: RoundingMode) -> f64 {
    if s != 0.0 {
        return s;
    }
    let neg = if x.is_sign_negative() == y.is_sign_negative() {
        x.is_sign_negative()
    } else {
        mode == ToNegativeInfinity
    };
    if neg { -0.0 } else { 0.0 }
}

/// Knuth's TwoSum: the rounding error of a + b, exact when no overflow occurs (Knuth, TAOCP vol. 2, 4.2.2).
fn two_sum_error(a: f64, b: f64) -> f64 {
    let s = a + b;
    let bb = s - a;
    (a - (s - bb)) + (b - bb)
}

#[test]
fn binary32_directed_rounding_against_exact_binary64() {
    let sp = specials32();
    let mut r = Rng(3);
    let mut exact_sums = 0;
    for i in 0..N {
        let (a, b, c) = (gen32(&mut r, &sp), gen32(&mut r, &sp), gen32(&mut r, &sp));
        let (da, db, dc) = (f64::from(a), f64::from(b), f64::from(c));
        // a × b is exact in binary64 (24 + 24 ≤ 53 bits, and the exponent range is wide enough).
        let prod = da * db;
        let sum = da + db;
        let sum_exact = sum.is_finite() && two_sum_error(da, db) == 0.0;
        let fma = prod + dc;
        let fma_exact = fma.is_finite() && two_sum_error(prod, dc) == 0.0;
        exact_sums += usize::from(sum_exact);
        for m in MODES {
            let got = Ieee::mul(a, b, m);
            assert!(
                same32(got, round_to_f32(prod, m)),
                "#{i} mul {a:e} {b:e} {m:?}: {got:e}"
            );
            if sum_exact {
                let got = Ieee::add(a, b, m);
                let want = round_to_f32(exact_sum(da, db, sum, m), m);
                assert!(same32(got, want), "#{i} add {a:e} {b:e} {m:?}: {got:e}");
            }
            if fma_exact {
                let got = Ieee::fma(a, b, c, m);
                let want = round_to_f32(exact_sum(prod, dc, fma, m), m);
                assert!(
                    same32(got, want),
                    "#{i} fma {a:e} {b:e} {c:e} {m:?}: {got:e}"
                );
            }
            if a.is_finite() && b.is_finite() && b != 0.0 {
                check_div32(a, b, m);
            }
            if a.is_finite() && a > 0.0 {
                check_sqrt32(a, m);
            }
        }
    }
    assert!(
        exact_sums > N / 4,
        "too few exact sums ({exact_sums}) to test add"
    );
}

/// Checks the directed quotient by its definition: exact comparisons q × b against a, in binary64.
fn check_div32(a: f32, b: f32, m: RoundingMode) {
    let q = Ieee::div(a, b, m);
    let near = Ieee::div(a, b, ToEven);
    assert!(!q.is_nan());
    if q.is_infinite() || q == 0.0 || near.is_infinite() || near == 0.0 || !q.is_normal() {
        return; // overflow, underflow and the subnormal range are covered by the round-to-nearest tests
    }
    // exact q compared with a / b: sign(q × b − a) × sign(b)
    let cmp = |x: f32| -> std::cmp::Ordering {
        let d = f64::from(x) * f64::from(b) - f64::from(a); // exact: both products fit binary64
        let o = d.partial_cmp(&0.0).unwrap();
        if b < 0.0 { o.reverse() } else { o }
    };
    let up = |x: f32| cmp(x) != std::cmp::Ordering::Less; // x ≥ a / b
    let down = |x: f32| cmp(x) != std::cmp::Ordering::Greater; // x ≤ a / b
    match m {
        ToPositiveInfinity => assert!(up(q) && !up(next_down32(q)), "{a:e}/{b:e} up {q:e}"),
        ToNegativeInfinity => assert!(down(q) && !down(next_up32(q)), "{a:e}/{b:e} down {q:e}"),
        ToZero => {
            if q > 0.0 {
                assert!(down(q) && !down(next_up32(q)));
            } else {
                assert!(up(q) && !up(next_down32(q)));
            }
        }
        AwayFromZero | ToEven => {
            assert!(
                q == Ieee::div(a, b, ToNegativeInfinity)
                    || q == Ieee::div(a, b, ToPositiveInfinity)
            );
            if m == ToEven {
                assert_eq!(q, a / b);
            }
        }
    }
}

fn check_sqrt32(a: f32, m: RoundingMode) {
    let s = Ieee::sqrt(a, m);
    let sq = |x: f32| f64::from(x) * f64::from(x); // exact
    let up = |x: f32| sq(x) >= f64::from(a);
    let down = |x: f32| sq(x) <= f64::from(a);
    match m {
        ToPositiveInfinity => assert!(up(s) && !up(next_down32(s)), "sqrt {a:e} up {s:e}"),
        ToNegativeInfinity | ToZero => {
            assert!(down(s) && !down(next_up32(s)), "sqrt {a:e} down {s:e}")
        }
        AwayFromZero | ToEven => assert_eq!(s, a.sqrt()), // a square root is never a midpoint
    }
}

#[test]
fn conversions_match_hardware() {
    let sp = specials64();
    let mut r = Rng(4);
    for i in 0..N {
        let x = gen64(&mut r, &sp);
        let narrowed: f32 = x.convert(ToEven);
        assert!(
            same32(narrowed, x as f32),
            "#{i} {x:e} to f32: {narrowed:e}"
        );
        let x32 = gen32(&mut r, &specials32());
        let widened: f64 = x32.convert(ToEven);
        assert!(same64(widened, f64::from(x32)));
        assert!(same64(Ieee::to_f64(x32), f64::from(x32)));
        assert!(same32(<f32 as Ieee>::from_f64(x), x as f32));
        let n = (r.next() as i128) << r.below(64) | r.next() as i128;
        assert_eq!(<f64 as Ieee>::from_i128(n), n as f64, "{n}");
        assert_eq!(<f32 as Ieee>::from_i128(n), n as f32, "{n}");
        assert_eq!(<f64 as Ieee>::from_i256(n.into()), n as f64);
        if x.is_finite() && x.abs() < 1.7e38 {
            let t = Ieee::to_i256(x).unwrap();
            assert_eq!(i128::try_from(t).unwrap(), x as i128, "{x:e}");
        }
        for m in MODES {
            let c: f32 = x.convert(m);
            assert!(
                same32(c, round_to_f32(x, m)),
                "#{i} {x:e} to f32 {m:?}: {c:e}"
            );
        }
    }
    assert!(Ieee::to_i256(f64::NAN).is_err());
    assert!(Ieee::to_i256(f64::INFINITY).is_err());
    assert!(Ieee::to_i256(2f64.powi(255)).is_err());
    assert!(Ieee::to_i256(-(2f64.powi(255))).is_ok());
    assert!(Ieee::to_u256(2f64.powi(255)).is_ok());
    assert!(Ieee::to_u256(2f64.powi(256)).is_err());
    assert!(Ieee::to_u256(-1.0).is_err());
    assert!(Ieee::to_u256(-0.75).unwrap().is_zero());
    // NaN payloads: widening shifts the payload left, narrowing keeps its top bits, both quiet it
    let snan32 = f32::from_bits(0xff80_0123);
    let wide: f64 = snan32.convert(ToEven);
    assert_eq!(wide.to_bits(), 0xfff8_0000_0000_0000 | (0x0123u64 << 29));
    let back: f32 = wide.convert(ToEven);
    assert_eq!(back.to_bits(), 0xffc0_0123);
}

/// The CrossDB layout of a decimal with digits `digits` (first digit at 10^x10): scientific `d.ddde±x` when
/// x10 < −5 or x10 > 20, else plain.
fn layout(neg: bool, digits: &str, x10: i64) -> String {
    let mut s = String::from(if neg { "-" } else { "" });
    let len = digits.len() as i64;
    if !(-5..=20).contains(&x10) {
        s.push_str(&digits[..1]);
        if len > 1 {
            s.push('.');
            s.push_str(&digits[1..]);
        }
        s.push_str(&format!(
            "e{}{}",
            if x10 < 0 { '-' } else { '+' },
            x10.abs()
        ));
    } else if x10 >= 0 {
        if len <= x10 + 1 {
            s.push_str(digits);
            s.push_str(&"0".repeat((x10 + 1 - len) as usize));
        } else {
            s.push_str(&format!(
                "{}.{}",
                &digits[..(x10 + 1) as usize],
                &digits[(x10 + 1) as usize..]
            ));
        }
    } else {
        s.push_str(&format!("0.{}{}", "0".repeat((-x10 - 1) as usize), digits));
    }
    s
}

/// The significant digits (no leading or trailing zero) and the power of ten of the first one, of a decimal text
/// in plain or scientific notation.
fn decompose(text: &str) -> (String, i64) {
    let t = text.trim_start_matches('-');
    if let Some((m, e)) = t.split_once('e') {
        let d: String = m.chars().filter(|c| *c != '.').collect();
        return (d.trim_end_matches('0').to_string(), e.parse().unwrap());
    }
    let (int, frac) = t.split_once('.').unwrap_or((t, ""));
    let all = format!("{int}{frac}");
    let lead = all.len() - all.trim_start_matches('0').len();
    (
        all.trim_start_matches('0')
            .trim_end_matches('0')
            .to_string(),
        int.len() as i64 - 1 - lead as i64,
    )
}

/// Our shortest digits against Rust's (`rust`, from `{:e}`). They must be equal, except where the value is
/// exactly halfway between the two shortest candidates (`exact` is the value's full expansion): Rust's Dragon
/// rounds such a tie up (`format_shortest` in library/core/src/num/imp/flt2dec/strategy/dragon.rs, read in the
/// rust-src of nightly-2026-12-06: "both conditions were triggered and tie breaking prefers rounding up"), while
/// CrossDB takes the candidate whose last digit is even (ECMA-262, Number::toString).
fn check_digits(ours: &str, rust: &str, exact: &str) -> Result<(), String> {
    let (od, oe) = decompose(ours);
    let (rd, re) = decompose(rust);
    if (od.as_str(), oe) == (rd.as_str(), re) {
        return Ok(());
    }
    let (xd, _) = decompose(exact);
    let n = od.len();
    let last = |s: &str| s.as_bytes()[s.len() - 1] - b'0';
    let tie = oe == re
        && rd.len() == n
        && od[..n - 1] == rd[..n - 1]
        && last(&od) + 1 == last(&rd)
        && last(&od) % 2 == 0
        && xd == format!("{od}5");
    if tie {
        Ok(())
    } else {
        Err(format!("ours {od}e{oe}, Rust {rd}e{re}, exact {xd}"))
    }
}

#[test]
fn binary64_text_matches_rust_shortest_digits() {
    let sp = specials64();
    let mut r = Rng(5);
    let mut ties = 0;
    for i in 0..N {
        let x = gen64(&mut r, &sp);
        let text = Ieee::to_text(x);
        if x.is_nan() {
            assert_eq!(text, "NaN");
            continue;
        }
        if x.is_infinite() {
            assert_eq!(text, if x > 0.0 { "Infinity" } else { "-Infinity" });
            continue;
        }
        if x == 0.0 {
            assert_eq!(text, if x.is_sign_negative() { "-0" } else { "0" });
            continue;
        }
        let rust = format!("{x:e}");
        if let Err(e) = check_digits(&text, &rust, &format!("{x:.1100e}")) {
            panic!("#{i} bits {:#x}: {e}", x.to_bits());
        }
        ties += usize::from(decompose(&text) != decompose(&rust));
        let (d, x10) = decompose(&text);
        assert_eq!(text, layout(x < 0.0, &d, x10));
        assert_eq!(<f64 as Ieee>::parse(&text).unwrap().to_bits(), x.to_bits());
        let hex = Ieee::to_hex_text(x);
        assert_eq!(
            <f64 as Ieee>::parse(&hex).unwrap().to_bits(),
            x.to_bits(),
            "{hex}"
        );
    }
    assert!(ties > 0, "the operands should include exact ties");
    for (x, t) in [
        (0.1, "0.1"),
        (123.25, "123.25"),
        (1e20, "100000000000000000000"),
        (1e21, "1e+21"),
        (1.5e-7, "1.5e-7"),
        (0.00001, "0.00001"),
        (0.000001, "1e-6"),
        (5e-324, "5e-324"),
        (f64::MAX, "1.7976931348623157e+308"),
        (-2.5, "-2.5"),
        // 0.0026845932006835937 5 exactly: a tie at 20 digits, broken to the even digit
        (
            f64::from_bits(0x3f65_fe00_0000_0000),
            "0.0026845932006835938",
        ),
    ] {
        assert_eq!(Ieee::to_text(x), t);
    }
}

#[test]
fn binary32_text_matches_rust_shortest_digits() {
    let sp = specials32();
    let mut r = Rng(6);
    for i in 0..N {
        let x = gen32(&mut r, &sp);
        if !x.is_finite() || x == 0.0 {
            continue;
        }
        let text = Ieee::to_text(x);
        // Rust's `{:e}` on f32 gives the shortest digits that round-trip at binary32.
        if let Err(e) = check_digits(&text, &format!("{x:e}"), &format!("{x:.200e}")) {
            panic!("#{i} {x:e} gave {text}: {e}");
        }
        assert_eq!(
            <f32 as Ieee>::parse(&text).unwrap().to_bits(),
            x.to_bits(),
            "{text}"
        );
    }
    // 0.388671875 exactly: 8-digit candidates 0.38867187 and 0.38867188 are equally close; the even one wins.
    let x = f32::from_bits(0x3ec7_0000); // 0.388671875 = 199 / 512
    assert_eq!(Ieee::to_text(x), "0.38867188");
    assert_eq!(Ieee::to_text(-x), "-0.38867188");
}
#[test]
fn parse_matches_rust_on_random_decimal_strings() {
    let mut r = Rng(7);
    for i in 0..20_000 {
        let nd = 1 + r.below(40) as usize;
        let mut digits: String = (0..nd)
            .map(|_| char::from(b'0' + r.below(10) as u8))
            .collect();
        if r.below(3) == 0 {
            // long runs of 9s and 0s sit next to rounding boundaries
            let fill = if r.next() & 1 == 1 { '9' } else { '0' };
            digits.push_str(&fill.to_string().repeat(20));
            digits.push(char::from(b'0' + r.below(10) as u8));
        }
        let point = r.below(digits.len() as u64) as usize;
        let exp = r.below(700) as i64 - 360;
        let sign = if r.next() & 1 == 1 { "-" } else { "" };
        let text = if point == 0 {
            format!("{sign}{digits}e{exp}")
        } else {
            format!("{sign}{}.{}e{exp}", &digits[..point], &digits[point..])
        };
        let want: f64 = text.parse().unwrap();
        let got = <f64 as Ieee>::parse(&text).unwrap();
        assert_eq!(got.to_bits(), want.to_bits(), "#{i} {text}");
        let want32: f32 = text.parse().unwrap();
        let got32 = <f32 as Ieee>::parse(&text).unwrap();
        assert_eq!(got32.to_bits(), want32.to_bits(), "#{i} {text} as f32");
    }
}

#[test]
fn parse_binary32_halfway_cases_exactly() {
    // The midpoint of two adjacent binary32 values is exactly a binary64 value, and `{:.Ne}` prints its exact
    // decimal expansion; the strings one binary64 step either side are just off the midpoint.
    let mut r = Rng(8);
    for i in 0..3_000 {
        let a = f32::from_bits(r.below(0x7f7f_ffff) as u32);
        let b = next_up32(a);
        let mid = (f64::from(a) + f64::from(b)) / 2.0;
        for x in [
            mid,
            f64::from_bits(mid.to_bits() + 1),
            f64::from_bits(mid.to_bits() - 1),
        ] {
            let text = format!("{x:.200e}");
            let want: f32 = text.parse().unwrap();
            let got = <f32 as Ieee>::parse(&text).unwrap();
            assert_eq!(got.to_bits(), want.to_bits(), "#{i} {text}");
        }
    }
}

#[test]
fn parse_rejects_and_accepts() {
    for bad in [
        "",
        " 1",
        "1 ",
        "1e",
        "1e+",
        ".",
        "-.",
        ".e5",
        "+",
        "1..2",
        "0x",
        "0x1",
        "0x1.p0",
        "0xp1",
        "inf",
        "nan",
        "+NaN",
        "+Infinity",
        "+-Infinity",
        "infinity",
        "1_000",
        "1,5",
        "--1",
        "++1",
        "+-1",
        "-+1",
        "e5",
        "0x1.8q1",
        "١",
        "NaN()",
        "NaN(0x)",
        "NaN(0x0)",
        "NaN(0x01)",
        "NaN(0xA)",
        "NaN(2a)",
        "sNaN",
        "sNaN(0x0)",
        "-sNaN",
        "+NaN(0x1)",
        "NaN(0x8000000000000)",
        "NaN (0x1)",
        "+-0x1p0",
        "++0x1p0",
    ] {
        assert!(
            <f64 as Ieee>::parse(bad).is_err(),
            "{bad:?} should be rejected"
        );
    }
    for (good, v) in [
        ("1", 1.0),
        ("+1.5", 1.5),
        (".5", 0.5),
        ("+.5", 0.5),
        ("-.5", -0.5),
        ("5.", 5.0),
        ("5.e3", 5000.0),
        (".5E-1", 0.05),
        ("00.250", 0.25),
        ("0x1.8p+1", 3.0),
        ("+0x1p0", 1.0),
        ("-0", -0.0),
        ("007", 7.0),
        ("1E3", 1000.0),
        ("1e-3", 0.001),
        ("0x1.8p+1", 3.0),
        ("0X1.8P1", 3.0),
        ("-0x0.8p-14", -(2f64.powi(-15))),
        ("0x1p-1074", 5e-324),
        ("0x1.00000000000008p+0", 1.0), // halfway: ties to even
        ("0x1.00000000000018p+0", 1.0 + 2.0 * f64::EPSILON), // halfway: ties to even, upward
        ("1e400", f64::INFINITY),
        ("-1e400", f64::NEG_INFINITY),
        ("1e-400", 0.0),
        ("Infinity", f64::INFINITY),
        ("-Infinity", f64::NEG_INFINITY),
    ] {
        let got = <f64 as Ieee>::parse(good).unwrap();
        assert_eq!(got.to_bits(), v.to_bits(), "{good}");
    }
    assert_eq!(
        <f64 as Ieee>::parse("NaN").unwrap().to_bits(),
        0x7ff8_0000_0000_0000
    );
    assert_eq!(Ieee::to_hex_text(1.0f64), "0x1p+0");
    assert_eq!(Ieee::to_hex_text(3.0f64), "0x1.8p+1");
    assert_eq!(Ieee::to_hex_text(0.1f64), "0x1.999999999999ap-4");
    assert_eq!(Ieee::to_hex_text(-5e-324f64), "-0x1p-1074");
    assert_eq!(Ieee::to_hex_text(-0.0f64), "-0x0p+0");
    // directed parsing
    let up = <f64 as Ieee>::parse_rounded("0.1", ToPositiveInfinity).unwrap();
    let dn = <f64 as Ieee>::parse_rounded("0.1", ToNegativeInfinity).unwrap();
    assert_eq!(up, 0.1);
    assert_eq!(dn.to_bits(), 0.1f64.to_bits() - 1);
    assert_eq!(
        <f64 as Ieee>::parse_rounded("1e400", ToZero).unwrap(),
        f64::MAX
    );
    assert_eq!(
        <f64 as Ieee>::parse_rounded("1e-400", ToPositiveInfinity).unwrap(),
        5e-324
    );
}

#[test]
fn canonical_cmp_and_bytes() {
    assert_eq!(Ieee::canonical(-0.0f64).to_bits(), 0);
    assert_eq!(
        Ieee::canonical(f64::from_bits(0xfff0_0000_0000_0001)).to_bits(),
        0x7ff8_0000_0000_0000
    );
    assert_eq!(Ieee::canonical(1.5f64), 1.5);
    assert_eq!(
        Ieee::ieee_cmp(0.0f64, -0.0),
        Some(std::cmp::Ordering::Equal)
    );
    assert_eq!(Ieee::ieee_cmp(f64::NAN, 1.0), None);
    assert_eq!(
        Ieee::ieee_cmp(-1.0f64, -2.0),
        Some(std::cmp::Ordering::Greater)
    );
    assert_eq!(
        Ieee::ieee_cmp(f64::NEG_INFINITY, f64::MIN),
        Some(std::cmp::Ordering::Less)
    );
    let x = -1234.5678f64;
    assert_eq!(Ieee::to_le_bytes(x), x.to_le_bytes().to_vec());
    assert_eq!(<f64 as Ieee>::from_le_bytes(&x.to_le_bytes()), x);
    let sp = specials64();
    let mut r = Rng(9);
    for _ in 0..N {
        let (a, b) = (gen64(&mut r, &sp), gen64(&mut r, &sp));
        assert_eq!(Ieee::ieee_cmp(a, b), a.partial_cmp(&b), "{a:e} {b:e}");
    }
}
