//! Variable-length integers: unsigned LEB128 (`leb128/1`) and the zigzag mapping for signed values (`zigzag/1`),
//! as defined on the wiki page CrossDB-Storage-Format. The encoder writes the bytes .NET's
//! `BinaryWriter.Write7BitEncodedInt64` writes (checked against the shared vector file); the decoder accepts only
//! canonical encodings, so one value has exactly one encoding.

/// The most bytes a `leb128/1` value takes.
pub const MAX_LEN: usize = 10;

/// Why a `leb128/1` decode failed. `offset` is the index, in the input given to the decoder, of the byte that was
/// rejected (or the input length, when the input ended too early).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarintError {
    /// The input ended before a byte with the high bit clear.
    Truncated { offset: usize },
    /// The 10th byte has bits beyond 64, or it has the continuation bit set.
    Overflow { offset: usize },
    /// The last byte is a redundant zero group: the value has a shorter encoding.
    NonCanonical { offset: usize },
}

impl std::fmt::Display for VarintError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VarintError::Truncated { offset } => write!(f, "varint truncated at byte {offset}"),
            VarintError::Overflow { offset } => {
                write!(f, "varint overflows 64 bits at byte {offset}")
            }
            VarintError::NonCanonical { offset } => {
                write!(f, "varint not in canonical form at byte {offset}")
            }
        }
    }
}

impl std::error::Error for VarintError {}

/// The number of bytes `encode(value)` writes.
pub const fn encoded_len(value: u64) -> usize {
    let bits = 64 - (value | 1).leading_zeros() as usize;
    bits.div_ceil(7)
}

/// Writes `value` into `out` and returns how many bytes it took (1 to 10).
pub fn encode(mut value: u64, out: &mut [u8; MAX_LEN]) -> usize {
    let mut i = 0;
    while value > 0x7F {
        out[i] = (value as u8) | 0x80;
        value >>= 7;
        i += 1;
    }
    out[i] = value as u8;
    i + 1
}

/// Appends the encoding of `value` to `out`.
pub fn encode_to_vec(value: u64, out: &mut Vec<u8>) {
    let mut buf = [0u8; MAX_LEN];
    let n = encode(value, &mut buf);
    out.extend_from_slice(&buf[..n]);
}

/// Decodes one value from the start of `input` and returns it with the number of bytes read.
pub fn decode(input: &[u8]) -> Result<(u64, usize), VarintError> {
    let mut value = 0u64;
    for i in 0..MAX_LEN {
        let Some(&byte) = input.get(i) else {
            return Err(VarintError::Truncated {
                offset: input.len(),
            });
        };
        if i == MAX_LEN - 1 && byte > 0x01 {
            return Err(VarintError::Overflow { offset: i });
        }
        value |= u64::from(byte & 0x7F) << (7 * i);
        if byte & 0x80 == 0 {
            if byte == 0 && i > 0 {
                return Err(VarintError::NonCanonical { offset: i });
            }
            return Ok((value, i + 1));
        }
    }
    unreachable!("the 10th byte either ends the value or is rejected above")
}

/// `zigzag/1` encode: 0, -1, 1, -2, 2 ... become 0, 1, 2, 3, 4 ...
pub const fn zigzag_encode(n: i64) -> u64 {
    ((n << 1) ^ (n >> 63)) as u64
}

/// `zigzag/1` decode.
pub const fn zigzag_decode(u: u64) -> i64 {
    ((u >> 1) ^ 0u64.wrapping_sub(u & 1)) as i64
}

/// Appends a signed value as `leb128/1` of `zigzag/1`.
pub fn encode_signed_to_vec(n: i64, out: &mut Vec<u8>) {
    encode_to_vec(zigzag_encode(n), out);
}

/// Decodes a signed value written by [`encode_signed_to_vec`].
pub fn decode_signed(input: &[u8]) -> Result<(i64, usize), VarintError> {
    decode(input).map(|(u, n)| (zigzag_decode(u), n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vectors::{hex, shared_vectors};

    #[test]
    fn every_leb128_line_of_the_shared_vector_file_matches_dotnet() {
        let mut checked = 0;
        for v in shared_vectors() {
            if v.algorithm != "leb128" {
                continue;
            }
            let mut out = Vec::new();
            encode_to_vec(v.value, &mut out);
            assert_eq!(hex(&out), v.output, "{}", v.line);
            assert_eq!(decode(&out), Ok((v.value, out.len())), "{}", v.line);
            assert_eq!(encoded_len(v.value), out.len());
            checked += 1;
        }
        assert_eq!(checked, 24);
    }

    #[test]
    fn the_wiki_examples() {
        let cases: [(u64, &str); 5] = [
            (0, "00"),
            (127, "7f"),
            (128, "8001"),
            (300, "ac02"),
            (u64::MAX, "ffffffffffffffffff01"),
        ];
        for (value, bytes) in cases {
            let mut out = Vec::new();
            encode_to_vec(value, &mut out);
            assert_eq!(hex(&out), bytes);
        }
    }

    #[test]
    fn the_decoder_rejects_what_the_format_forbids() {
        assert_eq!(decode(&[]), Err(VarintError::Truncated { offset: 0 }));
        assert_eq!(
            decode(&[0x80, 0x80]),
            Err(VarintError::Truncated { offset: 2 })
        );
        assert_eq!(
            decode(&[0x80, 0x00]),
            Err(VarintError::NonCanonical { offset: 1 })
        );
        assert_eq!(
            decode(&[0xFF, 0x80, 0x00]),
            Err(VarintError::NonCanonical { offset: 2 })
        );
        let mut eleven = [0xFFu8; 11];
        eleven[10] = 0;
        assert_eq!(decode(&eleven), Err(VarintError::Overflow { offset: 9 }));
        let mut ten = [0xFFu8; 10];
        ten[9] = 0x02;
        assert_eq!(decode(&ten), Err(VarintError::Overflow { offset: 9 }));
        ten[9] = 0x01;
        assert_eq!(decode(&ten), Ok((u64::MAX, 10)));
        // A single zero byte is the canonical encoding of 0; trailing input is not read.
        assert_eq!(decode(&[0x00, 0xFF]), Ok((0, 1)));
    }

    /// Every encoding the decoder accepts is the encoder's output: one value, one encoding.
    #[test]
    fn decoding_and_reencoding_round_trips_for_every_short_input() {
        let limit: u32 = if cfg!(miri) { 300 } else { 1 << 16 };
        for word in 0..limit {
            let bytes = word.to_le_bytes();
            for len in 1..=3 {
                if let Ok((value, used)) = decode(&bytes[..len]) {
                    let mut out = Vec::new();
                    encode_to_vec(value, &mut out);
                    assert_eq!(out, bytes[..used]);
                }
            }
        }
    }

    #[test]
    fn random_values_round_trip() {
        let mut rng = crate::rng::SplitMix64::new(4);
        let count = if cfg!(miri) { 200 } else { 100_000 };
        for _ in 0..count {
            let raw = rng.next_u64();
            let value = raw >> (raw % 64);
            let mut out = Vec::new();
            encode_to_vec(value, &mut out);
            assert_eq!(decode(&out), Ok((value, out.len())));
            let signed = value as i64;
            let mut out = Vec::new();
            encode_signed_to_vec(signed, &mut out);
            assert_eq!(decode_signed(&out), Ok((signed, out.len())));
        }
    }

    #[test]
    fn zigzag_maps_small_magnitudes_to_small_values() {
        let pairs = [
            (0i64, 0u64),
            (-1, 1),
            (1, 2),
            (-2, 3),
            (2, 4),
            (i64::MAX, u64::MAX - 1),
            (i64::MIN, u64::MAX),
        ];
        for (n, u) in pairs {
            assert_eq!(zigzag_encode(n), u);
            assert_eq!(zigzag_decode(u), n);
        }
    }
}
