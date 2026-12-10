//! `varint`: `leb128/1` varints from `crossdb-prims` (DB 4, JAM-731; wiki CrossDB-Storage-Format).
//!
//! - [`decode`] agrees with an independent byte-at-a-time reference decoder written here from the format's rules
//!   (value, length, and the exact error and offset);
//! - a decoded value re-encodes to exactly the bytes it was read from (the format is canonical);
//! - [`decode_batch`] (with its fast paths) agrees with repeated [`decode`], including errors and their offsets,
//!   and [`encode_batch`] re-encodes what it read.
//!
//! Input: one byte giving the batch size (0 to 63), then the varint bytes.

use crossdb_fuzz::target::{Target, no_seeds};
use crossdb_prims::varint::{
    MAX_LEN, VarintError, decode, decode_batch, encode_batch, encode_to_vec, encoded_len,
};

/// The target.
pub const TARGET: Target = Target {
    name: "varint",
    run,
    dictionary: &[&[0x80], &[0xFF], &[0x00], &[0x01], &[0x7F]],
    layout: None,
    seeds,
    max_len: 1024,
};

fn seeds() -> Vec<Vec<u8>> {
    let mut v = no_seeds();
    for values in [
        vec![0u64, 1, 127, 128, 300],
        vec![u64::MAX, 1 << 56, (1 << 56) - 1, 1 << 63],
        (0..40).map(|i| 1u64 << i).collect(),
    ] {
        let mut s = vec![values.len() as u8];
        encode_batch(&values, &mut s);
        v.push(s);
    }
    v
}

/// The format's decoding rules, a byte at a time: 7 bits per byte, least significant group first, continuation bit
/// 0x80; at most 10 bytes, the 10th holding only bit 63; no redundant trailing zero group.
pub fn reference(input: &[u8]) -> Result<(u64, usize), VarintError> {
    let mut value = 0u64;
    for i in 0..MAX_LEN {
        let Some(&b) = input.get(i) else {
            return Err(VarintError::Truncated {
                offset: input.len(),
            });
        };
        if i == MAX_LEN - 1 && b > 1 {
            return Err(VarintError::Overflow { offset: i });
        }
        value |= u64::from(b & 0x7F) << (7 * i);
        if b < 0x80 {
            if b == 0 && i > 0 {
                return Err(VarintError::NonCanonical { offset: i });
            }
            return Ok((value, i + 1));
        }
    }
    unreachable!("byte 10 ends the value or is rejected")
}

fn shift(e: VarintError, by: usize) -> VarintError {
    match e {
        VarintError::Truncated { offset } => VarintError::Truncated {
            offset: offset + by,
        },
        VarintError::Overflow { offset } => VarintError::Overflow {
            offset: offset + by,
        },
        VarintError::NonCanonical { offset } => VarintError::NonCanonical {
            offset: offset + by,
        },
    }
}

fn run(d: &[u8]) {
    let Some((&count, input)) = d.split_first() else {
        return;
    };
    let got = decode(input);
    assert_eq!(got, reference(input), "decode disagrees with the reference");
    if let Ok((v, n)) = got {
        assert_eq!(n, encoded_len(v));
        let mut again = Vec::new();
        encode_to_vec(v, &mut again);
        assert_eq!(again, input[..n], "re-encoding differs");
    }

    let count = usize::from(count % 64);
    let mut batch = vec![0u64; count];
    let got = decode_batch(input, &mut batch);
    let mut expected = Vec::with_capacity(count);
    let mut at = 0;
    let want = loop {
        if expected.len() == count {
            break Ok(at);
        }
        match decode(&input[at..]) {
            Ok((v, n)) => {
                expected.push(v);
                at += n;
            }
            Err(e) => break Err(shift(e, at)),
        }
    };
    assert_eq!(got, want, "decode_batch disagrees with repeated decode");
    if let Ok(n) = got {
        assert_eq!(batch, expected);
        let mut again = Vec::new();
        encode_batch(&batch, &mut again);
        assert_eq!(again, input[..n], "encode_batch differs");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seeds_run_and_the_reference_matches_known_cases() {
        for s in seeds() {
            run(&s);
        }
        assert_eq!(reference(&[0xAC, 0x02]), Ok((300, 2)));
        assert_eq!(
            reference(&[0x80, 0x00]),
            Err(VarintError::NonCanonical { offset: 1 })
        );
        assert_eq!(
            reference(&[0x80]),
            Err(VarintError::Truncated { offset: 1 })
        );
        let mut ten = vec![0xFF; 9];
        ten.push(0x02);
        assert_eq!(reference(&ten), Err(VarintError::Overflow { offset: 9 }));
    }
}
