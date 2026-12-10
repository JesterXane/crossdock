//! Text for the binary floats (wiki CrossDB-Storage-Format, "Canonical text"): the shortest decimal that reads
//! back to the same value, the exact hexadecimal-significand form (IEEE 754-2019, 5.12.3), and parsing of both,
//! correctly rounded (IEEE 754-2019, 5.12.2). Exact arithmetic throughout; correctness over speed (rule 20).

use crate::num::RoundingMode;
use crate::num::U256;
use crate::num::big::Big;
use crate::num::soft::{self, Class, Format};
use std::cmp::Ordering;

/// ⌊a × log10(2)⌋, possibly one too small or too large (|a| is at most a few million here); callers keep a
/// margin.
fn approx_log10_pow2(a: i64) -> i64 {
    // log10(2) = 0.30102999566398119521…; 15 digits.
    (i128::from(a) * 301_029_995_663_981).div_euclid(1_000_000_000_000_000) as i64
}

fn pow2(n: u64) -> Big {
    Big::one().shl(n)
}

/// The decimal digits (no leading or trailing zero) and the exponent x of their first digit (value = d.ddd ×
/// 10^x) of the shortest decimal that rounds to the finite non-zero m × 2^e under roundTiesToEven, the one
/// closest to the value when several have that length, and of two equally close the one with the even last digit.
/// The method is the exact one of Steele and White ("How to print floating-point numbers accurately", PLDI 1990):
/// the rounding interval and the candidates are compared as exact integers.
fn shortest(f: Format, m: &Big, e: i64) -> (String, i64) {
    // The rounding interval: halfway to each neighbour. The gap below is half the gap above when m is the
    // smallest significand of a binade above the lowest. In units of 2^(e−2): v = 4m, hi = 4m + 2,
    // lo = 4m − 2 (or 4m − 1). Both ends belong to the interval when m is even (ties go to even).
    let lower_half_gap =
        m.bit_len() as i64 == f.p() && !m.any_below(f.p() as u64 - 1) && e > f.qmin();
    let v = m.shl(2);
    let hi = v.add_u64(2);
    let lo = v.sub(&Big::from_u64(if lower_half_gap { 1 } else { 2 }));
    let inclusive = !m.is_odd();

    // Scale to units of 10^t0, fine enough that the answer's last digit is at or above it: t0 is below
    // log10(2^(e−2)) − 1, while the interval is at least 3 × 2^(e−2) wide.
    let a = e - 2;
    let t0 = approx_log10_pow2(a) - 2;
    let mut n = Big::one();
    let mut d = Big::one();
    if a >= 0 {
        n = n.shl(a as u64);
    } else {
        d = d.shl((-a) as u64);
    }
    if t0 >= 0 {
        d = d.mul(&Big::pow10(t0 as u64));
    } else {
        n = n.mul(&Big::pow10((-t0) as u64));
    }
    let (hq, hr) = hi.mul(&n).divmod(&d);
    let (lq, lr) = lo.mul(&n).divmod(&d);
    let (vq, vr) = v.mul(&n).divmod(&d);
    // Integer bounds, in units of 10^t0, of the multiples that lie in the interval.
    let hi_i = if inclusive || !hr.is_zero() {
        hq
    } else {
        hq.sub(&Big::one())
    };
    let lo_i = if inclusive && lr.is_zero() {
        lq
    } else {
        lq.add_u64(1)
    };

    // The largest j with a multiple of 10^j in [lo_i, hi_i].
    let mut j = hi_i.to_decimal().len() as u64;
    let unit = loop {
        let unit = Big::pow10(j);
        let (c, _) = hi_i.divmod(&unit);
        if !c.is_zero() && c.mul(&unit) >= lo_i {
            break unit;
        }
        j -= 1;
    };
    // The candidates around v at that level: c_lo × 10^j ≤ v < (c_lo + 1) × 10^j.
    let (c_lo, _) = vq.divmod(&unit);
    let c_hi = c_lo.add_u64(1);
    let lo_ok = c_lo.mul(&unit) >= lo_i && !c_lo.is_zero();
    let hi_ok = c_hi.mul(&unit) <= hi_i;
    let c = match (lo_ok, hi_ok) {
        (true, false) => c_lo,
        (false, true) => c_hi,
        (true, true) => {
            // Compare v with the midpoint (2 c_lo + 1) × 10^j / 2, exactly: v = vq + vr / d.
            let mid2 = c_lo.shl(1).add_u64(1).mul(&unit);
            let v2 = vq.shl(1);
            let side = if mid2 < v2 {
                Ordering::Greater
            } else if mid2 == v2 {
                if vr.is_zero() {
                    Ordering::Equal
                } else {
                    Ordering::Greater
                }
            } else {
                // mid2 − v2 = w > 0: v is above the midpoint when 2 vr > w × d, on it when equal.
                let w = mid2.sub(&v2);
                vr.shl(1).cmp(&w.mul(&d))
            };
            match side {
                Ordering::Greater => c_hi,
                Ordering::Less => c_lo,
                // v is exactly halfway between the two: the one whose last digit is even, as ECMA-262's
                // Number::toString chooses (https://tc39.es/ecma262/#sec-numeric-types-number-tostring).
                Ordering::Equal => {
                    if c_lo.is_odd() {
                        c_hi
                    } else {
                        c_lo
                    }
                }
            }
        }
        (false, false) => unreachable!("the interval holds a multiple of 10^j"),
    };
    let mut digits = c.to_decimal();
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }
    let x = c.to_decimal().len() as i64 - 1 + j as i64 + t0;
    (digits, x)
}

/// The canonical decimal layout: scientific `d.ddde±x` when x < −5 or x > 20, else plain.
fn layout(neg: bool, digits: &str, x: i64) -> String {
    let mut s = String::new();
    if neg {
        s.push('-');
    }
    let len = digits.len() as i64;
    if !(-5..=20).contains(&x) {
        s.push_str(&digits[..1]);
        if len > 1 {
            s.push('.');
            s.push_str(&digits[1..]);
        }
        s.push('e');
        s.push(if x < 0 { '-' } else { '+' });
        s.push_str(&x.unsigned_abs().to_string());
    } else if x >= 0 {
        if len <= x + 1 {
            s.push_str(digits);
            s.push_str(&"0".repeat((x + 1 - len) as usize));
        } else {
            s.push_str(&digits[..(x + 1) as usize]);
            s.push('.');
            s.push_str(&digits[(x + 1) as usize..]);
        }
    } else {
        s.push_str("0.");
        s.push_str(&"0".repeat((-x - 1) as usize));
        s.push_str(digits);
    }
    s
}

/// The canonical text.
pub(crate) fn to_text(f: Format, bits: U256) -> String {
    let (neg, class) = soft::unpack(f, bits);
    match class {
        Class::Nan => "NaN".to_string(),
        Class::Inf => if neg { "-Infinity" } else { "Infinity" }.to_string(),
        Class::Zero => if neg { "-0" } else { "0" }.to_string(),
        Class::Finite(m, e) => {
            let (digits, x) = shortest(f, &m, e);
            layout(neg, &digits, x)
        }
    }
}

/// A non-zero value in lowercase hexadecimal, no leading zeros.
fn hex_digits(v: U256) -> String {
    let mut s = String::new();
    for limb in v.0.iter().rev() {
        if s.is_empty() {
            if *limb != 0 {
                s = format!("{limb:x}");
            }
        } else {
            s.push_str(&format!("{limb:016x}"));
        }
    }
    if s.is_empty() { "0".to_string() } else { s }
}

/// The exact text of a NaN: `NaN` for the default NaN (positive, quiet, payload 0), `[-]NaN(0x<payload>)` for
/// any other quiet NaN (so `-NaN(0x0)`) and `[-]sNaN(0x<payload>)` for a signaling NaN. The payload is the trailing significand without the quiet bit
/// (IEEE 754-2019, 6.2.1: the quiet bit is the first bit of the trailing significand field), in lowercase
/// hexadecimal with no leading zeros.
fn nan_text(f: Format, neg: bool, bits: U256) -> String {
    let quiet_bit = U256::ONE << (f.fbits - 1);
    let payload = bits & quiet_bit.wrapping_sub(U256::ONE);
    let sign = if neg { "-" } else { "" };
    let quiet = !(bits & quiet_bit).is_zero();
    if quiet && !neg && payload.is_zero() {
        "NaN".to_string()
    } else if quiet {
        format!("{sign}NaN(0x{})", hex_digits(payload))
    } else {
        format!("{sign}sNaN(0x{})", hex_digits(payload))
    }
}

/// Parses the exact NaN text written by [`nan_text`] (`s` without its sign), exactly: the payload is lowercase
/// hexadecimal with no leading zeros (`0x0` for zero) that fits below the quiet bit. `NaN` alone is the default
/// NaN and `-NaN` its negation; `NaN(0x0)` (written `NaN`) and `sNaN(0x0)` (an infinity's bits) are rejected.
fn parse_nan(f: Format, neg: bool, s: &str) -> Option<Result<U256, &'static str>> {
    let (quiet, rest) = if let Some(r) = s.strip_prefix("sNaN") {
        (false, r)
    } else {
        (true, s.strip_prefix("NaN")?)
    };
    let quiet_bit = U256::ONE << (f.fbits - 1);
    let base = soft::inf(f, neg) | if quiet { quiet_bit } else { U256::ZERO };
    if rest.is_empty() {
        return Some(if quiet {
            Ok(base)
        } else {
            Err("a signaling NaN needs a payload: sNaN(0x...)")
        });
    }
    let Some(hex) = rest.strip_prefix("(0x").and_then(|r| r.strip_suffix(')')) else {
        return Some(Err("a NaN payload is written (0x<lowercase hex digits>)"));
    };
    let ok = !hex.is_empty()
        && (hex == "0" || !hex.starts_with('0'))
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !ok {
        return Some(Err(
            "a NaN payload is lowercase hexadecimal with no leading zeros",
        ));
    }
    let payload = Big::from_hex_digits(hex.as_bytes());
    if payload.is_zero() && (!quiet || !neg) {
        return Some(Err(
            "NaN(0x0) is written NaN, and sNaN needs a non-zero payload",
        ));
    }
    if payload.bit_len() >= u64::from(f.fbits) {
        return Some(Err("the NaN payload does not fit the format"));
    }
    Some(Ok(base | payload.to_u256().expect("fits")))
}

/// The exact hexadecimal-significand text, normalized: `[-]0x1.hhhp±x` (trailing zero hex digits dropped,
/// `0x1p±x` when none is left), `0x0p+0` and `-0x0p+0` for the zeros, `Infinity`, `-Infinity`, and the exact NaN
/// forms of [`nan_text`].
pub(crate) fn to_hex(f: Format, bits: U256) -> String {
    let (neg, class) = soft::unpack(f, bits);
    let sign = if neg { "-" } else { "" };
    match class {
        Class::Nan => nan_text(f, neg, bits),
        Class::Inf => format!("{sign}Infinity"),
        Class::Zero => format!("{sign}0x0p+0"),
        Class::Finite(m, e) => {
            let bl = m.bit_len();
            let x = e + bl as i64 - 1;
            let nfrac = bl - 1;
            let frac = m.sub(&pow2(nfrac));
            let width = nfrac.div_ceil(4) * 4;
            let frac = frac.shl(width - nfrac);
            let mut hex = String::new();
            for i in (0..width / 4).rev() {
                let digit = (0..4).fold(0u32, |acc, b| acc | (u32::from(frac.bit(i * 4 + b)) << b));
                hex.push(char::from_digit(digit, 16).expect("hex digit"));
            }
            while hex.ends_with('0') {
                hex.pop();
            }
            let point = if hex.is_empty() {
                String::new()
            } else {
                format!(".{hex}")
            };
            let esign = if x < 0 { '-' } else { '+' };
            format!("{sign}0x1{point}p{esign}{}", x.unsigned_abs())
        }
    }
}

/// Reads a run of ASCII digits accepted by `ok`; returns it and the rest.
fn take_digits(s: &str, ok: impl Fn(u8) -> bool) -> (&str, &str) {
    let n = s.bytes().take_while(|&b| ok(b)).count();
    s.split_at(n)
}

/// A decimal exponent `[+-]digits`, saturated to ±10^15 (far past any format's range).
fn parse_exponent(s: &str) -> Result<i64, &'static str> {
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("the exponent needs one or more digits");
    }
    let mut v: i64 = 0;
    for b in digits.bytes() {
        v = (v * 10 + i64::from(b - b'0')).min(1_000_000_000_000_000);
    }
    Ok(if neg { -v } else { v })
}

/// Parses the text, rounding with `mode`. Accepts `Infinity`, `-Infinity`; the NaN forms of [`nan_text`] (`NaN`,
/// `-NaN`, `[-]NaN(0x…)`, `[-]sNaN(0x…)`); a decimal in any spelling of CrossQL's numeric literals
/// (`EXACT_NUMBER` and `APPROXIMATE_NUMBER`, wiki CrossDB-CrossQL-Reference, "Grammar: Lexical structure":
/// `DIGITS ('.' DIGITS?)? | '.' DIGITS`, then optionally `[Ee] [+-]? DIGITS`) after an optional `+` or `-`; and a
/// hexadecimal significand `[+-]0x hexdigits[.hexdigits] (p|P)[+-]digits` (IEEE 754-2019, 5.12.3). Nothing else: no
/// whitespace, no other spellings.
pub(crate) fn parse(f: Format, text: &str, mode: RoundingMode) -> Result<U256, &'static str> {
    match text {
        "Infinity" => return Ok(soft::inf(f, false)),
        "-Infinity" => return Ok(soft::inf(f, true)),
        _ => {}
    }
    if let Some(r) = parse_nan(f, false, text) {
        return r;
    }
    if let Some(r) = text.strip_prefix('-').and_then(|t| parse_nan(f, true, t)) {
        return r;
    }
    let (neg, body) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        return parse_hex(f, neg, hex, mode);
    }
    let (int, rest) = take_digits(body, |b| b.is_ascii_digit());
    let (frac, rest) = match rest.strip_prefix('.') {
        Some(r) => take_digits(r, |b| b.is_ascii_digit()),
        None => ("", rest),
    };
    if int.is_empty() && frac.is_empty() {
        return Err(
            "a number needs a digit before or after the point (or is NaN, Infinity or -Infinity)",
        );
    }
    let exp = match rest.as_bytes().first() {
        None => 0,
        Some(b'e' | b'E') => parse_exponent(&rest[1..])?,
        Some(_) => return Err("unexpected character"),
    };
    let mut digits: Vec<u8> = int.bytes().chain(frac.bytes()).collect();
    let mut x = exp - frac.len() as i64; // value = digits × 10^x
    let lead = digits.iter().take_while(|&&d| d == b'0').count();
    digits.drain(..lead);
    while digits.last() == Some(&b'0') {
        digits.pop();
        x += 1;
    }
    if digits.is_empty() {
        return Ok(soft::zero(f, neg));
    }
    // 10^(top − 1) ≤ value < 10^top.
    let top = x + digits.len() as i64;
    if top - 1 > approx_log10_pow2(f.emax() + 1) + 2 {
        // At least 10 × 2^(emax+1): overflows in every rounding direction's way.
        return Ok(soft::round_pack(
            f,
            neg,
            &Big::one(),
            f.emax() + 1,
            false,
            mode,
        ));
    }
    if top < approx_log10_pow2(f.qmin() - 2) - 2 {
        // Below 2^(qmin−2): rounds as any value strictly between 0 and half the smallest subnormal does.
        return Ok(soft::round_pack(
            f,
            neg,
            &Big::one(),
            f.qmin() - 3,
            false,
            mode,
        ));
    }
    let dig = Big::from_ascii_digits(&digits);
    Ok(if x >= 0 {
        soft::round_pack(f, neg, &dig.mul(&Big::pow10(x as u64)), 0, false, mode)
    } else {
        soft::round_ratio(f, neg, &dig, &Big::pow10((-x) as u64), 0, mode)
    })
}

fn parse_hex(f: Format, neg: bool, s: &str, mode: RoundingMode) -> Result<U256, &'static str> {
    let (int, rest) = take_digits(s, |b| b.is_ascii_hexdigit());
    if int.is_empty() {
        return Err("no hexadecimal digits after 0x");
    }
    let (frac, rest) = match rest.strip_prefix('.') {
        Some(r) => {
            let (fr, rest) = take_digits(r, |b| b.is_ascii_hexdigit());
            if fr.is_empty() {
                return Err("no hexadecimal digits after the point");
            }
            (fr, rest)
        }
        None => ("", rest),
    };
    let exp = match rest.as_bytes().first() {
        Some(b'p' | b'P') => parse_exponent(&rest[1..])?,
        _ => return Err("a hexadecimal significand needs a binary exponent (p)"),
    };
    let digits: Vec<u8> = int.bytes().chain(frac.bytes()).collect();
    let m = Big::from_hex_digits(&digits);
    if m.is_zero() {
        return Ok(soft::zero(f, neg));
    }
    Ok(soft::round_pack(
        f,
        neg,
        &m,
        exp - 4 * frac.len() as i64,
        false,
        mode,
    ))
}
