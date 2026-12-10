//! `ord-int`: CrossDB's order-preserving code for a signed 64-bit integer (CrossDB-Storage-Format, "Hierarchy
//! values"). Comparing two codes byte by byte gives the integers' order; no code starts with `0x00`; each value has
//! exactly one code. Used by `HIERARCHY` components and by `DECIMAL` key exponents.

use crate::error::DecodeError;

/// Appends `v`'s code to `out`.
pub fn encode(v: i64, out: &mut Vec<u8>) {
    if v >= 0 {
        let u = v as u64;
        let n = bytes_needed(u);
        out.push(0x80 + n as u8);
        out.extend_from_slice(&u.to_be_bytes()[8 - n..]);
    } else {
        let u = !(v as u64); // −v − 1
        let n = bytes_needed(u);
        out.push(0x7F - n as u8);
        out.extend_from_slice(&(v as u64).to_be_bytes()[8 - n..]);
    }
}

/// The fewest bytes that hold `u` (0 for 0).
fn bytes_needed(u: u64) -> usize {
    (64 - u.leading_zeros() as usize).div_ceil(8)
}

/// Decodes one code at the start of `input`. `base` is `input`'s offset in the caller's buffer, for errors.
/// Returns the value and the number of bytes read. Rejects a tag outside `0x77..=0x88`, a short input and a code
/// that is not the shortest for its value.
pub fn decode(input: &[u8], base: usize, field: &'static str) -> Result<(i64, usize), DecodeError> {
    let Some(&tag) = input.first() else {
        return Err(DecodeError::new(
            base,
            field,
            "the input ends before the ord-int tag",
        ));
    };
    let (negative, n) = match tag {
        0x80..=0x88 => (false, (tag - 0x80) as usize),
        0x77..=0x7F => (true, (0x7F - tag) as usize),
        _ => {
            return Err(DecodeError::new(
                base,
                field,
                format!("ord-int tag {tag:#04x} is not valid"),
            ));
        }
    };
    if input.len() < 1 + n {
        return Err(DecodeError::new(
            base + input.len(),
            field,
            "the input ends inside an ord-int",
        ));
    }
    let payload = &input[1..1 + n];
    let mut word = if negative { [0xFFu8; 8] } else { [0u8; 8] };
    word[8 - n..].copy_from_slice(payload);
    let bits = u64::from_be_bytes(word);
    let v = bits as i64;
    // Canonical: n must be the fewest bytes for this value.
    let magnitude = if negative { !bits } else { bits };
    if negative != (v < 0) || bytes_needed(magnitude) != n {
        return Err(DecodeError::new(
            base,
            field,
            "ord-int is not the shortest code for its value",
        ));
    }
    Ok((v, 1 + n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(v: i64) -> Vec<u8> {
        let mut out = Vec::new();
        encode(v, &mut out);
        out
    }

    #[test]
    fn the_spec_examples() {
        assert_eq!(code(0), [0x80]);
        assert_eq!(code(1), [0x81, 0x01]);
        assert_eq!(code(256), [0x82, 0x01, 0x00]);
        assert_eq!(code(-1), [0x7F]);
        assert_eq!(code(-2), [0x7E, 0xFE]);
        assert_eq!(code(-256), [0x7E, 0x00]);
        assert_eq!(code(-257), [0x7D, 0xFE, 0xFF]);
        assert_eq!(code(i64::MAX)[0], 0x88);
        assert_eq!(code(i64::MIN)[0], 0x77);
    }

    #[test]
    fn codes_sort_in_value_order_and_round_trip() {
        let mut values = vec![
            i64::MIN,
            i64::MIN + 1,
            -65_537,
            -65_536,
            -257,
            -256,
            -255,
            -2,
            -1,
            0,
            1,
            255,
            256,
        ];
        values.extend([65_535, 65_536, i64::MAX - 1, i64::MAX]);
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..2000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            values.push((x as i64) >> (x % 60));
        }
        values.sort();
        values.dedup();
        for w in values.windows(2) {
            assert!(code(w[0]) < code(w[1]), "{} vs {}", w[0], w[1]);
        }
        for &v in &values {
            let c = code(v);
            assert_ne!(c[0], 0);
            assert_eq!(decode(&c, 0, "x").unwrap(), (v, c.len()));
        }
    }

    #[test]
    fn non_canonical_and_short_codes_are_rejected() {
        assert!(decode(&[0x81, 0x00], 0, "x").is_err()); // 0 in one byte
        assert!(decode(&[0x7E, 0xFF], 0, "x").is_err()); // −1 in one byte
        assert!(decode(&[0x82, 0x01], 0, "x").is_err()); // short
        assert!(decode(&[0x00], 0, "x").is_err());
        assert!(decode(&[0x89], 0, "x").is_err());
        assert!(decode(&[], 0, "x").is_err());
    }
}
