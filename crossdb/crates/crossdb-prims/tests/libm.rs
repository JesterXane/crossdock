//! `crossdb_prims::libm` (DB 18, JAM-745 decisions 104, 108 and 109) against three references:
//!
//! - every special case C11 Annex F (ISO/IEC 9899:2011, F.10) gives for the 11 functions, checked bit for bit (sign
//!   of zero included; any NaN for a NaN);
//! - every round-to-nearest vector of libc-test's `sanity`, `special` and `ucb` sets, pinned in
//!   `crossdb/data/libc-test/63e36e9/`, within 1 ulp of the exact value (libc-test's own bar is 1.5 ulps);
//! - the platform's own functions (`f64::sin` and its kin) on 1,000,000 seeded inputs per function
//!   (`CROSSDB_LIBM_INPUTS` changes the count), within 1 ulp: two results that are each within 1 ulp of the exact
//!   value are neighbours or equal. glibc's own `log10` is up to about 1.5 ulps off, so where `log10` disagrees by
//!   more, the test computes log10 exactly with 256-bit fixed point and requires ours within 1 ulp of it
//!   (decision 110).
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_prims::libm;
use crossdb_prims::rng::Xoshiro256StarStar;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/libc-test/63e36e9")
}

/// Parses a C99 hexadecimal float (`-0x1.02239f3c6a8f1p+3`), `inf`, `-inf` or `nan`, exactly.
fn parse_hex(s: &str) -> f64 {
    let s = s.trim();
    let (negative, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let v = match body {
        "inf" => f64::INFINITY,
        "nan" => f64::NAN,
        _ => {
            let body = body
                .strip_prefix("0x")
                .unwrap_or_else(|| panic!("not a hex float: {s}"));
            let (mantissa, exponent) = body
                .split_once('p')
                .unwrap_or_else(|| panic!("no exponent: {s}"));
            let mut exponent: i32 = exponent.parse().unwrap();
            let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
            let mut m: u64 = 0;
            for c in int.chars().chain(frac.chars()) {
                m = (m << 4) | c.to_digit(16).unwrap() as u64;
            }
            exponent -= 4 * frac.len() as i32;
            assert!(m < 1 << 57, "mantissa too wide: {s}");
            // m * 2^exponent is a double by construction; build it in steps that are each exact.
            let mut v = m as f64;
            while exponent > 0 {
                let step = exponent.min(600);
                v *= 2f64.powi(step);
                exponent -= step;
            }
            while exponent < 0 {
                let step = exponent.max(-600);
                v *= 2f64.powi(step);
                exponent -= step;
            }
            v
        }
    };
    if negative { -v } else { v }
}

/// libc-test's `eulp`: the exponent of one ulp of `x`.
fn eulp(x: f64) -> i32 {
    let e = ((x.to_bits() >> 52) & 0x7ff) as i32;
    e.max(1) - 0x3ff - 52
}

/// libc-test's `ulperr`: how many ulps `got` is from the exact value, given the rounded expected value `want` and
/// the expected value's own error `dwant`.
fn ulperr(got: f64, mut want: f64, dwant: f64) -> f64 {
    if got.is_nan() && want.is_nan() {
        return 0.0;
    }
    if got == want {
        if got.is_sign_negative() == want.is_sign_negative() {
            return dwant;
        }
        return f64::INFINITY; // a wrong sign of zero
    }
    let mut got = got;
    if got.is_infinite() {
        got = 2f64.powi(1023).copysign(got);
        want *= 0.5;
    }
    scale(got - want, -eulp(want)) + dwant
}

/// `d * 2^n` without intermediate overflow.
fn scale(d: f64, mut n: i32) -> f64 {
    let mut v = d;
    while n > 0 {
        let step = n.min(600);
        v *= 2f64.powi(step);
        n -= step;
    }
    while n < 0 {
        let step = n.max(-600);
        v *= 2f64.powi(step);
        n -= step;
    }
    v
}

struct Vector {
    file: String,
    line: usize,
    args: Vec<f64>,
    want: f64,
    dwant: f64,
}

/// The round-to-nearest vectors of a function with `arity` arguments, from the three pinned sets.
fn vectors(name: &str, arity: usize) -> Vec<Vector> {
    let mut out = Vec::new();
    for set in ["sanity", "special", "ucb"] {
        let path = data().join(set).join(format!("{name}.h"));
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        for (n, line) in text.lines().enumerate() {
            let Some(body) = line.trim().strip_prefix("T(") else {
                continue;
            };
            let body = body
                .trim_end()
                .strip_suffix(')')
                .unwrap_or_else(|| panic!("{set}/{name}.h:{}", n + 1));
            let fields: Vec<&str> = body.split(',').map(str::trim).collect();
            assert_eq!(fields.len(), arity + 4, "{set}/{name}.h:{}: {line}", n + 1);
            if fields[0] != "RN" {
                continue;
            }
            out.push(Vector {
                file: format!("{set}/{name}.h"),
                line: n + 1,
                args: fields[1..=arity].iter().map(|f| parse_hex(f)).collect(),
                want: parse_hex(fields[arity + 1]),
                dwant: parse_hex(fields[arity + 2]),
            });
        }
    }
    out
}

fn check_vectors(name: &str, f: &dyn Fn(&[f64]) -> f64, arity: usize, expected_count: usize) {
    let vs = vectors(name, arity);
    assert_eq!(vs.len(), expected_count, "{name}: vector count");
    let mut failures = Vec::new();
    for v in &vs {
        let got = f(&v.args);
        let e = ulperr(got, v.want, v.dwant);
        if e.is_nan() || e.abs() >= 1.0 {
            failures.push(format!(
                "{}:{}: {name}({:?}) want {:e} ({:#x}) got {:e} ({:#x}), {e:.3} ulp",
                v.file,
                v.line,
                v.args,
                v.want,
                v.want.to_bits(),
                got,
                got.to_bits()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} vectors failed:\n{}",
        failures.len(),
        vs.len(),
        failures.join("\n")
    );
}

#[test]
fn the_libc_test_vectors_are_within_one_ulp() {
    check_vectors("sin", &|a| libm::sin(a[0]), 1, count("sin"));
    check_vectors("cos", &|a| libm::cos(a[0]), 1, count("cos"));
    check_vectors("tan", &|a| libm::tan(a[0]), 1, count("tan"));
    check_vectors("asin", &|a| libm::asin(a[0]), 1, count("asin"));
    check_vectors("acos", &|a| libm::acos(a[0]), 1, count("acos"));
    check_vectors("atan", &|a| libm::atan(a[0]), 1, count("atan"));
    check_vectors("atan2", &|a| libm::atan2(a[0], a[1]), 2, count("atan2"));
    check_vectors("exp", &|a| libm::exp(a[0]), 1, count("exp"));
    check_vectors("log", &|a| libm::ln(a[0]), 1, count("log"));
    check_vectors("log10", &|a| libm::log10(a[0]), 1, count("log10"));
    check_vectors("pow", &|a| libm::pow(a[0], a[1]), 2, count("pow"));
}

/// The number of round-to-nearest vectors pinned for each function, so a lost file or line fails the test.
fn count(name: &str) -> usize {
    match name {
        "sin" => 55,
        "cos" => 130,
        "tan" => 57,
        "asin" => 82,
        "acos" => 64,
        "atan" => 70,
        "atan2" => 130,
        "exp" => 106,
        "log" => 91,
        "log10" => 97,
        "pow" => 1376,
        _ => unreachable!("no vectors for {name}"),
    }
}

/// The same bits, or both NaN.
fn same(got: f64, want: f64) -> bool {
    (got.is_nan() && want.is_nan()) || got.to_bits() == want.to_bits()
}

const PI: f64 = std::f64::consts::PI;
const PI_2: f64 = std::f64::consts::FRAC_PI_2;
const PI_4: f64 = std::f64::consts::FRAC_PI_4;
const INF: f64 = f64::INFINITY;
const NAN: f64 = f64::NAN;

#[test]
fn every_annex_f_special_case_holds() {
    let mut bad = Vec::new();
    let mut one = |what: String, got: f64, want: f64| {
        if !same(got, want) {
            bad.push(format!(
                "{what}: got {got:?} ({:#x}), want {want:?}",
                got.to_bits()
            ));
        }
    };
    type Unary = (&'static str, fn(f64) -> f64);
    let unary: [Unary; 9] = [
        ("sin", libm::sin),
        ("cos", libm::cos),
        ("tan", libm::tan),
        ("asin", libm::asin),
        ("acos", libm::acos),
        ("atan", libm::atan),
        ("exp", libm::exp),
        ("ln", libm::ln),
        ("log10", libm::log10),
    ];
    // F.10: a NaN argument gives a NaN.
    for (name, f) in unary {
        one(format!("{name}(NaN)"), f(NAN), NAN);
    }
    // F.10.1.1 to F.10.1.7.
    one("acos(1)".into(), libm::acos(1.0), 0.0);
    for x in [1.0 + f64::EPSILON, -1.0 - f64::EPSILON, 2.0, INF, -INF] {
        one(format!("acos({x})"), libm::acos(x), NAN);
        one(format!("asin({x})"), libm::asin(x), NAN);
    }
    for z in [0.0, -0.0] {
        one(format!("asin({z:?})"), libm::asin(z), z);
        one(format!("atan({z:?})"), libm::atan(z), z);
        one(format!("cos({z:?})"), libm::cos(z), 1.0);
        one(format!("sin({z:?})"), libm::sin(z), z);
        one(format!("tan({z:?})"), libm::tan(z), z);
        one(format!("exp({z:?})"), libm::exp(z), 1.0);
        one(format!("ln({z:?})"), libm::ln(z), -INF);
        one(format!("log10({z:?})"), libm::log10(z), -INF);
    }
    one("atan(inf)".into(), libm::atan(INF), PI_2);
    one("atan(-inf)".into(), libm::atan(-INF), -PI_2);
    for x in [INF, -INF] {
        one(format!("cos({x})"), libm::cos(x), NAN);
        one(format!("sin({x})"), libm::sin(x), NAN);
        one(format!("tan({x})"), libm::tan(x), NAN);
    }
    // atan2, F.10.1.4.
    let atan2 = |y: f64, x: f64| libm::atan2(y, x);
    for (s, sign) in [(1.0, "+"), (-1.0, "-")] {
        let z = 0.0f64.copysign(s);
        one(format!("atan2({sign}0, -0)"), atan2(z, -0.0), s * PI);
        one(format!("atan2({sign}0, +0)"), atan2(z, 0.0), z);
        for x in [-1.0, -1e-300, -INF] {
            one(format!("atan2({sign}0, {x})"), atan2(z, x), s * PI);
        }
        for x in [1.0, 1e-300, INF] {
            one(format!("atan2({sign}0, {x})"), atan2(z, x), z);
        }
        for y in [1.0, 1e300] {
            one(
                format!("atan2({sign}{y}, -inf)"),
                atan2(s * y, -INF),
                s * PI,
            );
            one(format!("atan2({sign}{y}, +inf)"), atan2(s * y, INF), z);
        }
        for x in [-2.0, 0.0, -0.0, 3.0] {
            one(
                format!("atan2({sign}inf, {x})"),
                atan2(s * INF, x),
                s * PI_2,
            );
        }
        one(
            format!("atan2({sign}inf, -inf)"),
            atan2(s * INF, -INF),
            s * 3.0 * PI_4,
        );
        one(
            format!("atan2({sign}inf, +inf)"),
            atan2(s * INF, INF),
            s * PI_4,
        );
    }
    for x in [0.0, -0.0] {
        one(format!("atan2(-1, {x:?})"), atan2(-1.0, x), -PI_2);
        one(format!("atan2(1, {x:?})"), atan2(1.0, x), PI_2);
    }
    one("atan2(NaN, 1)".into(), atan2(NAN, 1.0), NAN);
    one("atan2(1, NaN)".into(), atan2(1.0, NAN), NAN);
    // exp, F.10.3.1.
    one("exp(-inf)".into(), libm::exp(-INF), 0.0);
    one("exp(inf)".into(), libm::exp(INF), INF);
    // log and log10, F.10.3.7 and F.10.3.8.
    for (name, f) in [("ln", libm::ln as fn(f64) -> f64), ("log10", libm::log10)] {
        one(format!("{name}(1)"), f(1.0), 0.0);
        one(format!("{name}(inf)"), f(INF), INF);
        for x in [-1.0, -f64::MIN_POSITIVE, -5e-324, -INF] {
            one(format!("{name}({x})"), f(x), NAN);
        }
    }
    // pow, F.10.4.4.
    let pow = |x: f64, y: f64| libm::pow(x, y);
    for (s, sign) in [(1.0, "+"), (-1.0, "-")] {
        let z = 0.0f64.copysign(s);
        for y in [-1.0, -3.0, -1e15 - 1.0] {
            one(format!("pow({sign}0, {y})"), pow(z, y), s * INF);
        }
        for y in [-2.0, -0.5, -1e300, -INF] {
            one(format!("pow({sign}0, {y})"), pow(z, y), INF);
        }
        for y in [1.0, 3.0, 1e15 + 1.0] {
            one(format!("pow({sign}0, {y})"), pow(z, y), z);
        }
        for y in [2.0, 0.5, 1e300, INF] {
            one(format!("pow({sign}0, {y})"), pow(z, y), 0.0);
        }
    }
    one("pow(-1, inf)".into(), pow(-1.0, INF), 1.0);
    one("pow(-1, -inf)".into(), pow(-1.0, -INF), 1.0);
    for y in [0.0, -0.0, 2.5, -INF, INF, NAN] {
        one(format!("pow(1, {y})"), pow(1.0, y), 1.0);
    }
    for x in [0.0, -0.0, -2.5, INF, -INF, NAN] {
        one(format!("pow({x}, 0)"), pow(x, 0.0), 1.0);
        one(format!("pow({x}, -0)"), pow(x, -0.0), 1.0);
    }
    for (x, y) in [(-2.0, 0.5), (-0.5, 1.5), (-1e300, 1e-300), (-1.0, 0.25)] {
        one(format!("pow({x}, {y})"), pow(x, y), NAN);
    }
    for x in [0.5, -0.5, 1e-300, -0.999] {
        one(format!("pow({x}, -inf)"), pow(x, -INF), INF);
        one(format!("pow({x}, inf)"), pow(x, INF), 0.0);
    }
    for x in [1.5, -1.5, 1e300, -2.0] {
        one(format!("pow({x}, -inf)"), pow(x, -INF), 0.0);
        one(format!("pow({x}, inf)"), pow(x, INF), INF);
    }
    for y in [-1.0, -3.0] {
        one(format!("pow(-inf, {y})"), pow(-INF, y), -0.0);
    }
    for y in [-2.0, -0.5, -1e300] {
        one(format!("pow(-inf, {y})"), pow(-INF, y), 0.0);
    }
    for y in [1.0, 3.0] {
        one(format!("pow(-inf, {y})"), pow(-INF, y), -INF);
    }
    for y in [2.0, 0.5, 1e300] {
        one(format!("pow(-inf, {y})"), pow(-INF, y), INF);
    }
    for y in [-1.0, -0.5, -INF] {
        one(format!("pow(inf, {y})"), pow(INF, y), 0.0);
    }
    for y in [1.0, 0.5, INF] {
        one(format!("pow(inf, {y})"), pow(INF, y), INF);
    }
    one("pow(NaN, 1)".into(), pow(NAN, 1.0), NAN);
    one("pow(2, NaN)".into(), pow(2.0, NAN), NAN);
    assert!(
        bad.is_empty(),
        "{} Annex F cases failed:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

fn inputs() -> u64 {
    std::env::var("CROSSDB_LIBM_INPUTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000_000)
}

/// How many representable doubles lie between `a` and `b` (0 when equal, both NaN, or zeros of either sign).
fn ulps_apart(a: f64, b: f64) -> u64 {
    if (a.is_nan() && b.is_nan()) || a == b {
        return 0;
    }
    if a.is_nan() || b.is_nan() {
        return u64::MAX;
    }
    // Map to a monotonic integer line: negatives below positives.
    let key = |x: f64| -> i128 {
        let bits = x.to_bits() as i128;
        if x.is_sign_negative() {
            -(bits & 0x7fff_ffff_ffff_ffff)
        } else {
            bits
        }
    };
    (key(a) - key(b)).unsigned_abs() as u64
}

/// A uniform double in [lo, hi], or one drawn from every exponent when `lo` is NaN.
fn draw(rng: &mut Xoshiro256StarStar, lo: f64, hi: f64) -> f64 {
    if lo.is_nan() {
        loop {
            let x = f64::from_bits(rng.next_u64());
            if x.is_finite() {
                return x;
            }
        }
    }
    let unit = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
    lo + (hi - lo) * unit
}

/// Compares `ours` with `platform` on seeded inputs. A disagreement over 1 ulp fails, unless `exact` is given: then
/// `exact(x, ours(x))` must show ours within 1 ulp of the exact value (decision 110), and the disagreement is the
/// platform's error.
fn compare_unary(
    name: &str,
    ours: fn(f64) -> f64,
    platform: fn(f64) -> f64,
    exact: Option<fn(f64, f64) -> bool>,
    ranges: &[(f64, f64)],
    seed: u64,
) {
    let mut rng = Xoshiro256StarStar::seed_from_u64(seed);
    let n = inputs();
    let mut judged = 0u64;
    for i in 0..n {
        let (lo, hi) = ranges[(i % ranges.len() as u64) as usize];
        let x = draw(&mut rng, lo, hi);
        let (o, p) = (ours(x), platform(x));
        let d = ulps_apart(o, p);
        if d <= 1 {
            continue;
        }
        let Some(exact) = exact else {
            panic!(
                "{name}: {d} ulps from the platform at x = {x:e} ({:#x}): ours {o:e}, platform {p:e} (seed {seed}, \
                 {n} inputs)",
                x.to_bits()
            );
        };
        assert!(
            exact(x, o),
            "{name}: ours {o:e} ({:#x}) is not within 1 ulp of the exact value at x = {x:e} ({:#x}); the platform \
             gave {p:e}",
            o.to_bits(),
            x.to_bits()
        );
        judged += 1;
    }
    println!(
        "libm: {name}: {n} inputs, {judged} disagreements over 1 ulp judged exactly, ours within 1 ulp in each"
    );
}

const EVERY: (f64, f64) = (f64::NAN, f64::NAN);

#[test]
fn sin_cos_tan_agree_with_the_platform_within_one_ulp() {
    let ranges = [
        (-7.0, 7.0),
        (-1e6, 1e6),
        (-1e300, 1e300),
        (-1e-5, 1e-5),
        EVERY,
    ];
    compare_unary("sin", libm::sin, f64::sin, None, &ranges, 1);
    compare_unary("cos", libm::cos, f64::cos, None, &ranges, 2);
    compare_unary("tan", libm::tan, f64::tan, None, &ranges, 3);
}

#[test]
fn asin_acos_atan_agree_with_the_platform_within_one_ulp() {
    let unit = [
        (-1.0, 1.0),
        (-1e-9, 1e-9),
        (0.9, 1.0),
        (-1.0, -0.9),
        (0.45, 0.55),
    ];
    compare_unary("asin", libm::asin, f64::asin, None, &unit, 4);
    compare_unary("acos", libm::acos, f64::acos, None, &unit, 5);
    compare_unary(
        "atan",
        libm::atan,
        f64::atan,
        None,
        &[(-3.0, 3.0), (-1e20, 1e20), (-1e-9, 1e-9), EVERY],
        6,
    );
}

#[test]
fn atan2_agrees_with_the_platform_within_one_ulp() {
    let mut rng = Xoshiro256StarStar::seed_from_u64(7);
    let n = inputs();
    for i in 0..n {
        let (y, x) = if i % 2 == 0 {
            (draw(&mut rng, -10.0, 10.0), draw(&mut rng, -10.0, 10.0))
        } else {
            (draw(&mut rng, f64::NAN, 0.0), draw(&mut rng, f64::NAN, 0.0))
        };
        let (ours, platform) = (libm::atan2(y, x), y.atan2(x));
        assert!(
            ulps_apart(ours, platform) <= 1,
            "atan2({y:e}, {x:e}): ours {ours:e}, platform {platform:e}"
        );
    }
}

#[test]
fn exp_ln_log10_agree_with_the_platform_within_one_ulp() {
    compare_unary(
        "exp",
        libm::exp,
        f64::exp,
        None,
        &[
            (-745.2, 709.8),
            (-1.0, 1.0),
            (-1e-9, 1e-9),
            (-745.2, -700.0),
        ],
        8,
    );
    let positive = [
        (0.0, 10.0),
        (0.5, 2.0),
        (0.0, 1e300),
        (0.0, 1e-300),
        (0.999_999, 1.000_001),
    ];
    compare_unary("ln", libm::ln, f64::ln, None, &positive, 9);
    compare_unary(
        "log10",
        libm::log10,
        f64::log10,
        Some(exact::log10_within_one_ulp),
        &positive,
        10,
    );
}

#[test]
fn pow_agrees_with_the_platform_within_one_ulp() {
    let mut rng = Xoshiro256StarStar::seed_from_u64(11);
    let n = inputs();
    for i in 0..n {
        let (x, y) = match i % 4 {
            0 => (draw(&mut rng, 0.0, 10.0), draw(&mut rng, -30.0, 30.0)),
            1 => (draw(&mut rng, 0.99, 1.01), draw(&mut rng, -1e5, 1e5)),
            2 => (draw(&mut rng, -50.0, 50.0), (rng.below(41) as f64) - 20.0),
            _ => (draw(&mut rng, 0.0, 1e10), draw(&mut rng, -40.0, 40.0)),
        };
        let (ours, platform) = (libm::pow(x, y), x.powf(y));
        assert!(
            ulps_apart(ours, platform) <= 1,
            "pow({x:e}, {y:e}): ours {ours:e} ({:#x}), platform {platform:e} ({:#x})",
            ours.to_bits(),
            platform.to_bits()
        );
    }
}

/// An exact reference for disagreements with the platform (decision 110): fixed-point numbers with 256 fraction
/// bits on 64-bit limbs, enough to place log10 of any double far closer than its ulp.
mod exact {
    const FRAC: usize = 256;
    const LIMBS: usize = 6; // 384 bits: 128 integer bits, 256 fraction bits

    /// An unsigned fixed-point magnitude, least significant limb first.
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Big([u64; LIMBS]);

    impl Big {
        const ZERO: Big = Big([0; LIMBS]);

        fn bit(n: usize) -> Big {
            let mut b = Big::ZERO;
            b.0[n / 64] = 1 << (n % 64);
            b
        }

        fn from_u64_shifted(v: u64, shift: usize) -> Big {
            let mut b = Big::ZERO;
            let (limb, off) = (shift / 64, shift % 64);
            b.0[limb] = v << off;
            if off != 0 && limb + 1 < LIMBS {
                b.0[limb + 1] = v >> (64 - off);
            }
            b
        }

        fn is_zero(&self) -> bool {
            self.0.iter().all(|&l| l == 0)
        }

        fn cmp(&self, o: &Big) -> std::cmp::Ordering {
            self.0.iter().rev().cmp(o.0.iter().rev())
        }

        fn add(&self, o: &Big) -> Big {
            let mut out = Big::ZERO;
            let mut carry = 0u128;
            for i in 0..LIMBS {
                let v = self.0[i] as u128 + o.0[i] as u128 + carry;
                out.0[i] = v as u64;
                carry = v >> 64;
            }
            assert_eq!(carry, 0, "fixed-point overflow");
            out
        }

        /// self - o, with self >= o.
        fn sub(&self, o: &Big) -> Big {
            let mut out = Big::ZERO;
            let mut borrow = 0i128;
            for i in 0..LIMBS {
                let v = self.0[i] as i128 - o.0[i] as i128 - borrow;
                out.0[i] = v.rem_euclid(1 << 64) as u64;
                borrow = if v < 0 { 1 } else { 0 };
            }
            assert_eq!(borrow, 0, "fixed-point underflow");
            out
        }

        fn mul(&self, o: &Big) -> Big {
            let mut wide = [0u128; 2 * LIMBS + 1];
            for i in 0..LIMBS {
                for j in 0..LIMBS {
                    let p = self.0[i] as u128 * o.0[j] as u128;
                    wide[i + j] += p & u64::MAX as u128;
                    wide[i + j + 1] += p >> 64;
                }
            }
            for i in 0..2 * LIMBS {
                wide[i + 1] += wide[i] >> 64;
                wide[i] &= u64::MAX as u128;
            }
            let mut out = Big::ZERO;
            for i in 0..LIMBS {
                out.0[i] = wide[i + FRAC / 64] as u64;
            }
            for &w in &wide[LIMBS + FRAC / 64..] {
                assert_eq!(w, 0, "fixed-point overflow");
            }
            out
        }

        fn div_small(&self, d: u64) -> Big {
            let mut out = Big::ZERO;
            let mut rem = 0u128;
            for i in (0..LIMBS).rev() {
                let cur = (rem << 64) | self.0[i] as u128;
                out.0[i] = (cur / d as u128) as u64;
                rem = cur % d as u128;
            }
            out
        }

        fn mul_small(&self, m: u64) -> Big {
            let mut out = Big::ZERO;
            let mut carry = 0u128;
            for i in 0..LIMBS {
                let v = self.0[i] as u128 * m as u128 + carry;
                out.0[i] = v as u64;
                carry = v >> 64;
            }
            assert_eq!(carry, 0, "fixed-point overflow");
            out
        }

        fn shl1(&self) -> Big {
            let mut out = Big::ZERO;
            for i in (0..LIMBS).rev() {
                out.0[i] = self.0[i] << 1 | if i > 0 { self.0[i - 1] >> 63 } else { 0 };
            }
            out
        }

        /// self / o by restoring long division, bit by bit, over self * 2^FRAC.
        fn div(&self, o: &Big) -> Big {
            assert!(!o.is_zero());
            let mut q = Big::ZERO;
            let mut r = Big::ZERO;
            for n in (0..LIMBS * 64 + FRAC).rev() {
                let bit = if n >= FRAC {
                    (self.0[(n - FRAC) / 64] >> ((n - FRAC) % 64)) & 1
                } else {
                    0
                };
                r = r.shl1();
                r.0[0] |= bit;
                if r.cmp(o) != std::cmp::Ordering::Less {
                    r = r.sub(o);
                    assert!(n < LIMBS * 64, "quotient overflow");
                    q.0[n / 64] |= 1 << (n % 64);
                }
            }
            q
        }
    }

    /// A signed fixed-point number.
    #[derive(Clone, Copy)]
    struct Fx {
        negative: bool,
        m: Big,
    }

    impl Fx {
        fn add(self, o: Fx) -> Fx {
            if self.negative == o.negative {
                return Fx {
                    negative: self.negative,
                    m: self.m.add(&o.m),
                };
            }
            match self.m.cmp(&o.m) {
                std::cmp::Ordering::Less => Fx {
                    negative: o.negative,
                    m: o.m.sub(&self.m),
                },
                _ => Fx {
                    negative: self.negative,
                    m: self.m.sub(&o.m),
                },
            }
        }

        fn neg(self) -> Fx {
            Fx {
                negative: !self.negative,
                m: self.m,
            }
        }

        /// A finite double, exactly.
        fn from_f64(v: f64) -> Fx {
            let (mant, e) = decompose(v.abs());
            let shift = e + FRAC as i32;
            assert!(shift >= 0, "{v:e} has bits below 2^-{FRAC}");
            Fx {
                negative: v < 0.0,
                m: Big::from_u64_shifted(mant, shift as usize),
            }
        }
    }

    /// x = mant * 2^e with mant < 2^53, for a finite x >= 0.
    fn decompose(x: f64) -> (u64, i32) {
        let bits = x.to_bits();
        let field = ((bits >> 52) & 0x7ff) as i32;
        let frac = bits & ((1 << 52) - 1);
        if field == 0 {
            (frac, -1074)
        } else {
            (frac | 1 << 52, field - 1075)
        }
    }

    /// 2 atanh(t) = ln((1 + t)/(1 - t)) for 0 <= t < 1, by its series.
    fn two_atanh(t: Big) -> Big {
        let t2 = t.mul(&t);
        let mut power = t;
        let mut sum = t;
        let mut k = 1;
        loop {
            power = power.mul(&t2);
            let term = power.div_small(2 * k + 1);
            if term.is_zero() {
                break;
            }
            sum = sum.add(&term);
            k += 1;
        }
        sum.mul_small(2)
    }

    /// ln(x) for a finite x > 0.
    fn ln(x: f64) -> Fx {
        let one = Big::bit(FRAC);
        let ln2 = two_atanh(one.div_small(3)); // ln 2 = 2 atanh(1/3)
        let (mant, e) = decompose(x);
        assert!(mant != 0);
        // x = m * 2^k with m in [1, 2).
        let top = 63 - mant.leading_zeros() as i32;
        let k = e + top;
        let m = Big::from_u64_shifted(mant, (FRAC as i32 - top) as usize);
        // ln m = 2 atanh((m - 1)/(m + 1)).
        let t = m.sub(&one).div(&m.add(&one));
        let ln_m = Fx {
            negative: false,
            m: two_atanh(t),
        };
        let k_ln2 = Fx {
            negative: k < 0,
            m: ln2.mul_small(k.unsigned_abs() as u64),
        };
        ln_m.add(k_ln2)
    }

    /// Whether `v` is within 1 ulp of log10(x) (strictly), for a finite x > 0.
    pub fn log10_within_one_ulp(x: f64, v: f64) -> bool {
        let one = Big::bit(FRAC);
        let ln2 = two_atanh(one.div_small(3));
        // ln 10 = ln(10/8) + 3 ln 2 = 2 atanh(1/9) + 3 ln 2.
        let ln10 = two_atanh(one.div_small(9)).add(&ln2.mul_small(3));
        let l = ln(x);
        let exact = Fx {
            negative: l.negative,
            m: l.m.div(&ln10),
        };
        if v == 0.0 {
            return exact.m.is_zero();
        }
        let diff = Fx::from_f64(v).add(exact.neg());
        // One ulp of v: 2^(field - 1075), with the subnormals' field taken as 1.
        let field = (((v.to_bits() >> 52) & 0x7ff) as i32).max(1);
        let ulp_shift = field - 1075 + FRAC as i32;
        assert!(ulp_shift >= 0, "the ulp of {v:e} is below 2^-{FRAC}");
        diff.m.cmp(&Big::bit(ulp_shift as usize)) == std::cmp::Ordering::Less
    }

    #[test]
    fn the_reference_knows_its_constants() {
        // ln 2 and ln 10 to 18 digits (their double roundings).
        let one = Big::bit(FRAC);
        let to_f64 = |b: Big| -> f64 {
            let mut v = 0.0;
            for i in (0..LIMBS).rev() {
                v = v * 2f64.powi(64) + b.0[i] as f64;
            }
            v * 2f64.powi(-(FRAC as i32))
        };
        let ln2 = two_atanh(one.div_small(3));
        assert_eq!(to_f64(ln2), std::f64::consts::LN_2);
        let ln10 = two_atanh(one.div_small(9)).add(&ln2.mul_small(3));
        assert_eq!(to_f64(ln10), std::f64::consts::LN_10);
        assert!(log10_within_one_ulp(1000.0, 3.0));
        assert!(!log10_within_one_ulp(
            1000.0,
            3.0 + 2.0 * f64::EPSILON * 2.0
        ));
        assert!(log10_within_one_ulp(0.001, -3.0));
        assert!(log10_within_one_ulp(1.0, 0.0));
        // The 60-digit decimal value of log10(0x3feffffef6de635c) is -2.1447443857173358861...e-7: ours is
        // 0.44 ulp from it, glibc's 1.56 ulps.
        let x = f64::from_bits(0x3feffffef6de635c);
        assert!(log10_within_one_ulp(x, f64::from_bits(0xbe8cc9491cd0ea7b)));
        assert!(!log10_within_one_ulp(x, f64::from_bits(0xbe8cc9491cd0ea79)));
    }
}
