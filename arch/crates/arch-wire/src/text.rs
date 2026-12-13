//! The text forms of the scalars that JSON has no type for: wiki ARCH-RPC-Format, "JSON mapping". The value
//! notation of the golden files uses the same forms ("Value notation").
//!
//! Every reader here returns `None` for text that is not in its form; the caller reports `bad-format` (or
//! `out-of-range` where the form is right and the value is not).

use crossdb_types::time::Date;

/// Ticks (100 ns) per second.
pub const TICKS_PER_SECOND: i64 = 10_000_000;
/// Ticks per day.
pub const TICKS_PER_DAY: i64 = 86_400 * TICKS_PER_SECOND;
/// The last tick of 9999-12-31, in ticks since 0001-01-01T00:00:00Z.
pub const MAX_INSTANT_TICKS: i64 = 3_155_378_975_999_999_999;

// ---------------------------------------------------------------------------------------------------------------
// Numbers

/// The shortest decimal that reads back to `v`, with no exponent (`1.5`, `-0`, `100`). Only for finite values.
pub fn f64_text(v: f64) -> String {
    // Rust's `Display` for floats writes the shortest digits that round-trip and never uses an exponent
    // (https://doc.rust-lang.org/std/fmt/index.html#precision: with no precision, enough digits to round-trip).
    format!("{v}")
}

/// As [`f64_text`], for `float32`: the shortest digits that read back to the same `f32`.
pub fn f32_text(v: f32) -> String {
    format!("{v}")
}

/// `-?(0|[1-9][0-9]*)` as an `i64`; `None` if the text is not of that form or out of range.
pub fn parse_i64(s: &str) -> Option<i64> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    if !plain_integer(digits) || s == "-0" {
        return None;
    }
    s.parse().ok()
}

/// `0|[1-9][0-9]*` as a `u64`.
pub fn parse_u64(s: &str) -> Option<u64> {
    if !plain_integer(s) {
        return None;
    }
    s.parse().ok()
}

fn plain_integer(d: &str) -> bool {
    !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()) && (d == "0" || !d.starts_with('0'))
}

/// A decimal's unscaled value at `scale`, in plain notation with exactly `scale` fraction digits: `150` at 2 is
/// `1.50`, `-5` at 2 is `-0.05`, `7` at 0 is `7`.
pub fn decimal_text(unscaled: i128, scale: u8) -> String {
    let digits = unscaled.unsigned_abs().to_string();
    let sign = if unscaled < 0 { "-" } else { "" };
    let s = usize::from(scale);
    if s == 0 {
        return format!("{sign}{digits}");
    }
    let padded = if digits.len() <= s {
        format!("{}{digits}", "0".repeat(s + 1 - digits.len()))
    } else {
        digits
    };
    let (int, frac) = padded.split_at(padded.len() - s);
    format!("{sign}{int}.{frac}")
}

/// Why a decimal's text was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecimalTextError {
    /// Not `-?(0|[1-9][0-9]*)(\.[0-9]+)?`.
    Form,
    /// More fraction digits than the scale, or 10^precision or more in absolute value.
    Range,
}

/// Reads `-?(0|[1-9][0-9]*)(\.[0-9]+)?` with at most `scale` fraction digits, as the unscaled value at `scale`,
/// below 10^precision in absolute value. `-0` and `-0.00` read as 0.
pub fn parse_decimal(s: &str, precision: u8, scale: u8) -> Result<i128, DecimalTextError> {
    let (neg, body) = match s.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, s),
    };
    let (int, frac) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    if !plain_integer(int) {
        return Err(DecimalTextError::Form);
    }
    let frac = match frac {
        Some(f) if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) => {
            return Err(DecimalTextError::Form);
        }
        Some(f) => f,
        None => "",
    };
    if frac.len() > usize::from(scale) {
        return Err(DecimalTextError::Range);
    }
    // At most 38 + 38 digits: accumulate with overflow checks; anything that overflows is out of range anyway.
    let mut v: i128 = 0;
    for b in int
        .bytes()
        .chain(frac.bytes())
        .chain(std::iter::repeat_n(b'0', usize::from(scale) - frac.len()))
    {
        v = v
            .checked_mul(10)
            .and_then(|v| v.checked_add(i128::from(b - b'0')))
            .ok_or(DecimalTextError::Range)?;
    }
    if v >= pow10(precision) {
        return Err(DecimalTextError::Range);
    }
    Ok(if neg { -v } else { v })
}

/// 10^n, for n up to 38.
pub fn pow10(n: u8) -> i128 {
    10i128.pow(u32::from(n))
}

// ---------------------------------------------------------------------------------------------------------------
// Binary and UUIDs

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding (RFC 4648 §4).
pub fn base64(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for chunk in b.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Reads standard base64 with padding. Refused: a length that is not a multiple of 4, characters outside the
/// alphabet, padding anywhere but the end, and non-zero bits in the last character before the padding, which
/// RFC 4648 §3.5 lets a decoder refuse, so each byte string has exactly one text.
pub fn parse_base64(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 4 * 3);
    for (ci, chunk) in b.chunks(4).enumerate() {
        let last = ci == b.len() / 4 - 1;
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut n: u32 = 0;
        for &c in &chunk[..4 - pad] {
            let v = B64.iter().position(|&x| x == c)? as u32;
            n = (n << 6) | v;
        }
        n <<= 6 * pad as u32;
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        let keep = 3 - pad;
        // The bits below the kept bytes must be zero.
        if pad > 0 && bytes[keep..].iter().any(|&x| x != 0) {
            return None;
        }
        out.extend_from_slice(&bytes[..keep]);
    }
    Some(out)
}

/// Lowercase hex, two digits per byte.
pub fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push(H[usize::from(x >> 4)] as char);
        s.push(H[usize::from(x & 15)] as char);
    }
    s
}

/// Reads hex, two digits per byte; `lower_only` refuses uppercase.
pub fn parse_hex(s: &str, lower_only: bool) -> Option<Vec<u8>> {
    fn digit(c: u8, lower_only: bool) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' if !lower_only => Some(c - b'A' + 10),
            _ => None,
        }
    }
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) {
        return None;
    }
    b.chunks(2)
        .map(|p| Some((digit(p[0], lower_only)? << 4) | digit(p[1], lower_only)?))
        .collect()
}

/// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, lowercase.
pub fn uuid_text(u: &[u8; 16]) -> String {
    let h = hex(u);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// Reads the hyphenated form, in either case.
pub fn parse_uuid(s: &str) -> Option<[u8; 16]> {
    let b = s.as_bytes();
    if b.len() != 36 || [8, 13, 18, 23].iter().any(|&i| b[i] != b'-') {
        return None;
    }
    let joined: String = s.split('-').collect();
    let v = parse_hex(&joined, false)?;
    v.try_into().ok()
}

// ---------------------------------------------------------------------------------------------------------------
// Dates and times

/// Exactly `n` ASCII digits as a number.
fn digits(s: &[u8], n: usize) -> Option<u32> {
    if s.len() != n || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(s.iter().fold(0, |v, &d| v * 10 + u32::from(d - b'0')))
}

/// `YYYY-MM-DD` of a day number (days since 0001-01-01).
pub fn date_text(day: i32) -> Option<String> {
    let (y, m, d) = Date::new(day).ok()?.ymd();
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// Reads `YYYY-MM-DD`, 0001-01-01 to 9999-12-31, a real calendar day, as a day number.
pub fn parse_date(s: &str) -> Option<i32> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y = digits(&b[0..4], 4)?;
    let m = digits(&b[5..7], 2)?;
    let d = digits(&b[8..10], 2)?;
    Date::from_ymd(y as i32, m, d).ok().map(Date::day)
}

/// `hh:mm:ss`, then `.` and 1 to 7 fraction digits with no trailing zeros when the ticks are not whole seconds.
pub fn time_text(ticks: i64) -> String {
    let secs = ticks / TICKS_PER_SECOND;
    let frac = ticks % TICKS_PER_SECOND;
    let mut s = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
    push_fraction(&mut s, frac);
    s
}

/// Appends `.fffffff` without trailing zeros, or nothing for 0.
fn push_fraction(s: &mut String, frac: i64) {
    if frac != 0 {
        let f = format!("{frac:07}");
        s.push('.');
        s.push_str(f.trim_end_matches('0'));
    }
}

/// Reads 1 to 7 fraction digits as ticks.
fn fraction(b: &[u8]) -> Option<i64> {
    if b.is_empty() || b.len() > 7 || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let v = b.iter().fold(0i64, |v, &d| v * 10 + i64::from(d - b'0'));
    Some(v * 10i64.pow(7 - b.len() as u32))
}

/// Reads `hh:mm:ss[.f{1,7}]`, 00:00:00 to 23:59:59.9999999, as ticks since midnight.
pub fn parse_time(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 8 || b[2] != b':' || b[5] != b':' {
        return None;
    }
    let h = digits(&b[0..2], 2)?;
    let m = digits(&b[3..5], 2)?;
    let sec = digits(&b[6..8], 2)?;
    if h > 23 || m > 59 || sec > 59 {
        return None;
    }
    let frac = match b.get(8) {
        None => 0,
        Some(b'.') => fraction(&b[9..])?,
        Some(_) => return None,
    };
    Some(i64::from(h * 3600 + m * 60 + sec) * TICKS_PER_SECOND + frac)
}

/// RFC 3339 in UTC with `Z`: `YYYY-MM-DDThh:mm:ss[.f{1,7}]Z`.
pub fn instant_text(ticks: i64) -> Option<String> {
    if !(0..=MAX_INSTANT_TICKS).contains(&ticks) {
        return None;
    }
    let day = (ticks / TICKS_PER_DAY) as i32;
    Some(format!(
        "{}T{}Z",
        date_text(day)?,
        time_text(ticks % TICKS_PER_DAY)
    ))
}

/// Why an instant's text was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstantTextError {
    Form,
    /// In form, but outside 0001-01-01T00:00:00Z to 9999-12-31T23:59:59.9999999Z once converted to UTC.
    Range,
}

/// Reads RFC 3339 `date-time` (RFC 3339 §5.6) with 1 to 7 fraction digits and `Z` or `±hh:mm`, converted to UTC
/// ticks since 0001-01-01T00:00:00Z. `T` and `Z` may be lowercase, as RFC 3339 §5.6 allows. Leap seconds
/// (`:60`) are refused: ticks have no place for them.
pub fn parse_instant(s: &str) -> Result<i64, InstantTextError> {
    use InstantTextError::{Form, Range};
    let b = s.as_bytes();
    if b.len() < 20 || !matches!(b[10], b'T' | b't') {
        return Err(Form);
    }
    let day = parse_date(&s[0..10]).ok_or(Form)?;
    let rest = &b[11..];
    // The time runs to the zone designator: `Z`, `z`, `+` or `-`.
    let zone_at = rest
        .iter()
        .position(|&c| matches!(c, b'Z' | b'z' | b'+' | b'-'))
        .ok_or(Form)?;
    let time = parse_time(std::str::from_utf8(&rest[..zone_at]).map_err(|_| Form)?).ok_or(Form)?;
    let zone = &rest[zone_at..];
    let offset_minutes = match zone {
        [b'Z' | b'z'] => 0i64,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let h = digits(&[*h1, *h2], 2).ok_or(Form)?;
            let m = digits(&[*m1, *m2], 2).ok_or(Form)?;
            if h > 23 || m > 59 {
                return Err(Form);
            }
            let v = i64::from(h * 60 + m);
            if *sign == b'-' { -v } else { v }
        }
        _ => return Err(Form),
    };
    let local = i64::from(day) * TICKS_PER_DAY + time;
    let utc = local - offset_minutes * 60 * TICKS_PER_SECOND;
    if !(0..=MAX_INSTANT_TICKS).contains(&utc) {
        return Err(Range);
    }
    Ok(utc)
}

/// Seconds with an `s` suffix, no trailing zeros, at most 7 fraction digits: `1.5s`, `-0.0000001s`, `60s`, `0s`.
pub fn duration_text(ticks: i64) -> String {
    let sign = if ticks < 0 { "-" } else { "" };
    let a = ticks.unsigned_abs();
    let per = TICKS_PER_SECOND as u64;
    let mut s = format!("{sign}{}", a / per);
    push_fraction(&mut s, (a % per) as i64);
    s.push('s');
    s
}

/// Why a duration's text was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurationTextError {
    Form,
    /// In form, but more ticks than an `i64` holds.
    Range,
}

/// Reads `-?(0|[1-9][0-9]*)(\.[0-9]{1,7})?s` as ticks. `-0s` reads as 0.
pub fn parse_duration(s: &str) -> Result<i64, DurationTextError> {
    use DurationTextError::{Form, Range};
    let body = s.strip_suffix('s').ok_or(Form)?;
    let (neg, body) = match body.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, body),
    };
    let (int, frac) = match body.split_once('.') {
        Some((i, f)) => (i, fraction(f.as_bytes()).ok_or(Form)?),
        None => (body, 0),
    };
    if !plain_integer(int) {
        return Err(Form);
    }
    let secs: i128 = int.parse().map_err(|_| Range)?;
    let total = secs * i128::from(TICKS_PER_SECOND) + i128::from(frac);
    let v = if neg { -total } else { total };
    i64::try_from(v).map_err(|_| Range)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_are_shortest_without_exponent() {
        assert_eq!(f64_text(1.5), "1.5");
        assert_eq!(f64_text(-0.0), "-0");
        assert_eq!(f64_text(100.0), "100");
        assert_eq!(f64_text(0.1), "0.1");
        assert_eq!(f64_text(1e-7), "0.0000001");
        assert_eq!(f32_text(0.1f32), "0.1");
        assert_eq!(f64_text(f64::from(0.1f32)), "0.10000000149011612");
    }

    #[test]
    fn integers_are_plain() {
        assert_eq!(parse_i64("-12"), Some(-12));
        assert_eq!(parse_i64("9223372036854775807"), Some(i64::MAX));
        assert_eq!(parse_i64("-9223372036854775808"), Some(i64::MIN));
        for bad in [
            "",
            "-",
            "-0",
            "01",
            "+1",
            "1.0",
            "1e3",
            "9223372036854775808",
            " 1",
        ] {
            assert_eq!(parse_i64(bad), None, "{bad:?}");
        }
        assert_eq!(parse_u64("18446744073709551615"), Some(u64::MAX));
        assert_eq!(parse_u64("-1"), None);
    }

    #[test]
    fn decimals_have_exactly_their_scale() {
        assert_eq!(decimal_text(150, 2), "1.50");
        assert_eq!(decimal_text(-5, 2), "-0.05");
        assert_eq!(decimal_text(0, 2), "0.00");
        assert_eq!(decimal_text(7, 0), "7");
        assert_eq!(parse_decimal("1.5", 9, 2), Ok(150));
        assert_eq!(parse_decimal("-0.05", 9, 2), Ok(-5));
        assert_eq!(parse_decimal("-0", 9, 2), Ok(0));
        assert_eq!(parse_decimal("9999999.99", 9, 2), Ok(999_999_999));
        assert_eq!(
            parse_decimal("10000000", 9, 2),
            Err(DecimalTextError::Range)
        );
        assert_eq!(parse_decimal("1.555", 9, 2), Err(DecimalTextError::Range));
        for bad in ["", ".5", "1.", "01.5", "1e2", "+1", "1,5", "- 1"] {
            assert_eq!(
                parse_decimal(bad, 9, 2),
                Err(DecimalTextError::Form),
                "{bad:?}"
            );
        }
        let max = "9".repeat(38);
        assert_eq!(parse_decimal(&max, 38, 0), Ok(pow10(38) - 1));
        assert_eq!(
            parse_decimal(&format!("{max}9"), 38, 0),
            Err(DecimalTextError::Range)
        );
    }

    #[test]
    fn base64_is_rfc_4648_section_4() {
        // RFC 4648 §10's test vectors.
        for (raw, enc) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(raw.as_bytes()), enc);
            assert_eq!(parse_base64(enc).as_deref(), Some(raw.as_bytes()));
        }
        for bad in [
            "Zg", "Zg=", "Zh==", "Zm9=", "Z===", "Zg==Zg==", "Zm9v!A==", "Zm 9v",
        ] {
            assert_eq!(parse_base64(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn uuids_are_lowercase_hyphenated() {
        let u = [
            0x01, 0x92, 0xf8, 0xa0, 0x7b, 0x1c, 0x7c, 0xc3, 0x9a, 0x4e, 0x2f, 0x1d, 0x3c, 0x5b,
            0x6a, 0x70,
        ];
        assert_eq!(uuid_text(&u), "0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a70");
        assert_eq!(parse_uuid("0192F8A0-7B1C-7CC3-9A4E-2F1D3C5B6A70"), Some(u));
        assert_eq!(parse_uuid("0192f8a07b1c7cc39a4e2f1d3c5b6a70"), None);
        assert_eq!(parse_uuid("0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a7g"), None);
    }

    #[test]
    fn dates_times_and_instants() {
        assert_eq!(date_text(0).as_deref(), Some("0001-01-01"));
        assert_eq!(parse_date("0001-01-01"), Some(0));
        assert_eq!(parse_date("9999-12-31"), Some(3_652_058));
        for bad in [
            "0000-12-31",
            "2026-02-29",
            "2026-13-01",
            "26-01-01",
            "2026-1-01",
            "2026/01/01",
        ] {
            assert_eq!(parse_date(bad), None, "{bad:?}");
        }
        assert_eq!(
            parse_date("2024-02-29").and_then(date_text).as_deref(),
            Some("2024-02-29")
        );
        assert_eq!(time_text(0), "00:00:00");
        assert_eq!(time_text(5_000_000), "00:00:00.5");
        assert_eq!(time_text(TICKS_PER_DAY - 1), "23:59:59.9999999");
        assert_eq!(parse_time("23:59:59.9999999"), Some(TICKS_PER_DAY - 1));
        assert_eq!(parse_time("10:00:00.50"), Some(360_005_000_000));
        for bad in [
            "24:00:00",
            "10:60:00",
            "10:00:60",
            "10:00",
            "10:00:00.",
            "10:00:00.12345678",
            "10:00:00Z",
        ] {
            assert_eq!(parse_time(bad), None, "{bad:?}");
        }
        assert_eq!(instant_text(0).as_deref(), Some("0001-01-01T00:00:00Z"));
        assert_eq!(
            instant_text(MAX_INSTANT_TICKS).as_deref(),
            Some("9999-12-31T23:59:59.9999999Z")
        );
        assert_eq!(instant_text(MAX_INSTANT_TICKS + 1), None);
        let t = parse_instant("2026-12-13T10:00:00Z").unwrap();
        assert_eq!(parse_instant("2026-12-13T12:30:00+02:30"), Ok(t));
        assert_eq!(parse_instant("2026-12-13t10:00:00z"), Ok(t));
        assert_eq!(instant_text(t).as_deref(), Some("2026-12-13T10:00:00Z"));
        assert_eq!(
            parse_instant("0001-01-01T00:00:00+00:01"),
            Err(InstantTextError::Range)
        );
        assert_eq!(
            parse_instant("9999-12-31T23:59:59-00:01"),
            Err(InstantTextError::Range)
        );
        for bad in [
            "2026-12-13T10:00:00",
            "2026-12-13 10:00:00Z",
            "2026-12-13T10:00:00+0200",
            "2026-12-13T23:59:60Z",
        ] {
            assert_eq!(parse_instant(bad), Err(InstantTextError::Form), "{bad:?}");
        }
    }

    #[test]
    fn durations_are_seconds_in_ticks() {
        assert_eq!(duration_text(15_000_000), "1.5s");
        assert_eq!(duration_text(-1), "-0.0000001s");
        assert_eq!(duration_text(600_000_000), "60s");
        assert_eq!(duration_text(0), "0s");
        assert_eq!(duration_text(i64::MIN), "-922337203685.4775808s");
        assert_eq!(parse_duration("-922337203685.4775808s"), Ok(i64::MIN));
        assert_eq!(
            parse_duration("922337203685.4775808s"),
            Err(DurationTextError::Range)
        );
        assert_eq!(parse_duration("1.50s"), Ok(15_000_000));
        assert_eq!(parse_duration("-0s"), Ok(0));
        for bad in ["1.5", "s", "1.s", "01s", "1.12345678s", "+1s", "1e3s"] {
            assert_eq!(parse_duration(bad), Err(DurationTextError::Form), "{bad:?}");
        }
    }
}
