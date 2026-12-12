//! The format's value types (wiki: ARCH-Service-Descriptor-Format, "Value types"). Every number is parsed as an
//! integer with its range checked as it is read, so nothing overflows and no floating point is involved.

use arch_catalog_model::{Millis, Percent, Percentile, PortProtocol, Tier, Versioned};
use decl_lex::Text;

/// `[A-Za-z][A-Za-z0-9_-]*`.
pub fn is_word(s: &str) -> bool {
    let b = s.as_bytes();
    b.first().is_some_and(u8::is_ascii_alphabetic)
        && b.iter()
            .all(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// A decimal integer with no sign and no leading zero, at most `max`.
fn integer(s: &str, max: u64) -> Option<u64> {
    let b = s.as_bytes();
    if b.is_empty()
        || b.len() > 20
        || !b.iter().all(u8::is_ascii_digit)
        || (b.len() > 1 && b[0] == b'0')
    {
        return None;
    }
    let mut n: u64 = 0;
    for &c in b {
        n = n.checked_mul(10)?.checked_add(u64::from(c - b'0'))?;
        if n > max {
            return None;
        }
    }
    Some(n)
}

/// A decimal integer with no leading zero, from `lo` to `hi` (format 3).
pub fn integer_in(s: &str, lo: u64, hi: u64) -> Option<u64> {
    integer(s, hi).filter(|&n| n >= lo)
}

/// An integer and a binary unit (IEC 80000-13): a byte count that is a whole number of 4096-byte pages and at most
/// 2^64 - 4096.
pub fn size(s: &str) -> Option<u64> {
    let (digits, shift) = [("KiB", 10), ("MiB", 20), ("GiB", 30), ("TiB", 40)]
        .into_iter()
        .find_map(|(unit, shift)| s.strip_suffix(unit).map(|d| (d, shift)))?;
    let n = integer(digits, u64::MAX >> shift)?;
    let bytes = n << shift;
    (bytes > 0 && bytes.is_multiple_of(4096)).then_some(bytes)
}

/// `tcp` or `udp`, one space, a port from 1 to 65535.
pub fn port(s: &str) -> Option<(PortProtocol, u16)> {
    let (proto, n) = s.split_once(' ')?;
    let proto = match proto {
        "tcp" => PortProtocol::Tcp,
        "udp" => PortProtocol::Udp,
        _ => return None,
    };
    Some((proto, u16::try_from(integer_in(n, 1, 65535)?).ok()?))
}

/// Printable ASCII (0x20 to 0x7E), `min` to `max` bytes.
pub fn argument(s: &str, min: usize, max: usize) -> Option<&str> {
    ((min..=max).contains(&s.len()) && s.bytes().all(|b| (0x20..=0x7e).contains(&b))).then_some(s)
}

/// `NAME=value`: a name of A-Z, 0-9 and _, 1 to 128 bytes, not starting with a digit; a value of 0 to 4096
/// printable ASCII bytes.
pub fn env_entry(s: &str) -> Option<(&str, &str)> {
    let (n, v) = s.split_once('=')?;
    let name_ok = (1..=128).contains(&n.len())
        && !n.as_bytes()[0].is_ascii_digit()
        && n.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    (name_ok && argument(v, 0, 4096).is_some()).then_some((n, v))
}

/// 1 to 253 bytes of a-z, 0-9, '.' and '-'.
pub fn is_identity(s: &str) -> bool {
    (1..=253).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
}

/// 1 to 64 bytes of a-z, 0-9 and _.
pub fn is_syscall(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The artifact path rules (wiki ARCH-Artifact-Format, "Files"): 1 to 4096 bytes of components joined by '/', each
/// 1 to 255 bytes of A-Z, a-z, 0-9, '.', '_', '-', '+' and '@', none '.' or '..'.
pub fn is_artifact_path(p: &str) -> bool {
    (1..=4096).contains(&p.len())
        && p.split('/').all(|c| {
            (1..=255).contains(&c.len())
                && c != "."
                && c != ".."
                && c.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'@')
                })
        })
}

/// The value of a typed (unquoted) entry: quoted text is never a word, number or name.
pub fn plain<'t>(t: &'t Text<'_>) -> Option<&'t str> {
    (!t.quoted).then_some(t.value.as_ref())
}

pub fn word(t: &Text<'_>) -> Option<String> {
    plain(t).filter(|s| is_word(s)).map(str::to_string)
}

pub fn tier(t: &Text<'_>) -> Option<Tier> {
    match plain(t)? {
        "1" => Some(Tier::One),
        "2" => Some(Tier::Two),
        "3" => Some(Tier::Three),
        _ => None,
    }
}

/// `v` and a decimal integer from 1 to 65535.
pub fn version(s: &str) -> Option<u16> {
    let n = integer(s.strip_prefix('v')?, u64::from(u16::MAX))?;
    u16::try_from(n).ok().filter(|&v| v >= 1)
}

/// A word, one space, a version.
pub fn versioned(s: &str) -> Option<Versioned> {
    let (name, v) = s.split_once(' ')?;
    if !is_word(name) {
        return None;
    }
    Some(Versioned {
        name: name.to_string(),
        version: version(v)?,
    })
}

/// A decimal integer from 1 to 3,600,000, then `ms` or `s`; at most one hour.
pub fn duration(s: &str) -> Option<Millis> {
    let (digits, scale) = match s.strip_suffix("ms") {
        Some(d) => (d, 1),
        None => (s.strip_suffix('s')?, 1000),
    };
    let n = integer(digits, u64::from(Millis::MAX.0))?;
    let ms = n.checked_mul(scale)?;
    if n == 0 || ms > u64::from(Millis::MAX.0) {
        return None;
    }
    Some(Millis(u32::try_from(ms).ok()?))
}

/// 1 to 3 integer digits, an optional `.` and 1 to 4 digits, then `%`; at most 100.
pub fn percent(s: &str) -> Option<Percent> {
    let body = s.strip_suffix('%')?;
    let (whole, frac) = match body.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (body, None),
    };
    let all_digits = |x: &str| x.bytes().all(|c| c.is_ascii_digit());
    if whole.is_empty() || whole.len() > 3 || !all_digits(whole) {
        return None;
    }
    let mut value: u32 =
        whole.bytes().fold(0, |n, c| n * 10 + u32::from(c - b'0')) * Percent::SCALE;
    if let Some(f) = frac {
        if f.is_empty() || f.len() > 4 || !all_digits(f) {
            return None;
        }
        let mut scaled = f.bytes().fold(0, |n, c| n * 10 + u32::from(c - b'0'));
        for _ in f.len()..4 {
            scaled *= 10;
        }
        value += scaled;
    }
    (value <= Percent::HUNDRED.0).then_some(Percent(value))
}

/// `p<P> <duration>`, where P is 50, 90, 95, 99 or 99.9.
pub fn latency(s: &str) -> Option<(Percentile, Millis)> {
    let (p, d) = s.split_once(' ')?;
    let percentile = Percentile::ALL.into_iter().find(|x| x.as_str() == p)?;
    Some((percentile, duration(d)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        for ok in ["pim", "crossdock-core", "A_b-1", "x"] {
            assert!(is_word(ok), "{ok}");
        }
        for bad in ["", "1a", "-a", "a b", "a.b", "caf\u{e9}"] {
            assert!(!is_word(bad), "{bad}");
        }
    }

    #[test]
    fn versions_and_versioned_names() {
        assert_eq!(version("v1"), Some(1));
        assert_eq!(version("v65535"), Some(65535));
        for bad in [
            "v0",
            "v01",
            "v65536",
            "1",
            "v",
            "v-1",
            "V1",
            "v99999999999999999999999",
        ] {
            assert_eq!(version(bad), None, "{bad}");
        }
        assert_eq!(versioned("ItemCreated v2").unwrap().version, 2);
        for bad in [
            "ItemCreated",
            "ItemCreated  v1",
            "Item.Created v1",
            "ItemCreated v1 x",
        ] {
            assert_eq!(versioned(bad), None, "{bad}");
        }
    }

    #[test]
    fn durations() {
        assert_eq!(duration("200ms"), Some(Millis(200)));
        assert_eq!(duration("3s"), Some(Millis(3000)));
        assert_eq!(duration("3600s"), Some(Millis(3_600_000)));
        assert_eq!(duration("3600000ms"), Some(Millis(3_600_000)));
        for bad in [
            "0ms",
            "0s",
            "3601s",
            "3600001ms",
            "1m",
            "ms",
            "05ms",
            "1.5s",
            " 1s",
            "99999999999999999999s",
        ] {
            assert_eq!(duration(bad), None, "{bad}");
        }
    }

    #[test]
    fn percents() {
        assert_eq!(percent("99.9%"), Some(Percent(999_000)));
        assert_eq!(percent("99.9999%"), Some(Percent(999_999)));
        assert_eq!(percent("100%"), Some(Percent::HUNDRED));
        assert_eq!(percent("100.0%"), Some(Percent::HUNDRED));
        assert_eq!(percent("0%"), Some(Percent(0)));
        for bad in [
            "100.0001%",
            "101%",
            "1000%",
            "99.%",
            ".9%",
            "99.99999%",
            "99.9",
            "-1%",
            "9 %",
        ] {
            assert_eq!(percent(bad), None, "{bad}");
        }
    }

    #[test]
    fn latencies() {
        assert_eq!(latency("p99 50ms"), Some((Percentile::P99, Millis(50))));
        assert_eq!(latency("p99.9 1s"), Some((Percentile::P999, Millis(1000))));
        for bad in ["p98 50ms", "p99", "p99  50ms", "50ms p99"] {
            assert_eq!(latency(bad), None, "{bad}");
        }
    }
}
