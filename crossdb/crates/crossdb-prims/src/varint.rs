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

/// The continuation bit of every byte of a word.
const HIGH: u64 = 0x8080_8080_8080_8080;

/// Spreads the low 56 bits of `value` into 8 bytes of 7 bits each (byte `k` holds bits `7k..7k+7`), with no
/// continuation bits: three shift-and-mask steps instead of a loop over bytes.
#[inline(always)]
const fn spread7(value: u64) -> u64 {
    let mut x = (value & 0x0FFF_FFFF) | ((value & 0x00FF_FFFF_F000_0000) << 4);
    x = (x & 0x0000_3FFF_0000_3FFF) | ((x & 0x0FFF_C000_0FFF_C000) << 2);
    (x & 0x007F_007F_007F_007F) | ((x & 0x3F80_3F80_3F80_3F80) << 1)
}

/// The inverse of [`spread7`]: joins the 7-bit groups of 8 bytes (continuation bits already cleared) into 56 bits.
#[inline(always)]
const fn compact7(x: u64) -> u64 {
    let x = (x & 0x007F_007F_007F_007F) | ((x & 0x7F00_7F00_7F00_7F00) >> 1);
    let x = (x & 0x0000_3FFF_0000_3FFF) | ((x & 0x3FFF_0000_3FFF_0000) >> 2);
    (x & 0x0FFF_FFFF) | ((x & 0x0FFF_FFFF_0000_0000) >> 4)
}

/// Writes `value` into `out` and returns how many bytes it took (1 to 10). Values below 2^56 (up to 8 bytes) are
/// encoded branch-free: [`spread7`] plus the continuation bits of all but the last byte, stored as one word.
#[inline]
pub fn encode(value: u64, out: &mut [u8; MAX_LEN]) -> usize {
    if value < 1 << 56 {
        let len = encoded_len(value);
        // Continuation bits on bytes 0..len-1: the high bits below byte len-1.
        let cont = HIGH & ((1u64 << (8 * (len - 1))) - 1);
        out[..8].copy_from_slice(&(spread7(value) | cont).to_le_bytes());
        return len;
    }
    let mut value = value;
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
#[inline]
pub fn encode_to_vec(value: u64, out: &mut Vec<u8>) {
    let mut buf = [0u8; MAX_LEN];
    let n = encode(value, &mut buf);
    // A fixed-size copy and a truncate are cheaper than a copy of variable length.
    let len = out.len();
    out.extend_from_slice(&buf);
    out.truncate(len + n);
}

/// Appends the encodings of `values` to `out`, in order. Writes into the spare capacity directly: 16 values
/// below 128 are narrowed to 16 bytes at once, every other value below 2^56 is one unaligned 8-byte store of
/// [`spread7`] plus its continuation bits, and longer values go through [`encode`].
///
/// On x86-64 CPUs with AVX2 it runs a copy compiled with AVX2, BMI1, BMI2 and LZCNT; the baseline x86-64 build
/// otherwise has none of them (see [`decode_batch`]).
pub fn encode_batch(values: &[u64], out: &mut Vec<u8>) {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    if fast_batch() {
        // SAFETY: `fast_batch` has just confirmed the features `encode_batch_fast` is compiled with.
        return unsafe { encode_batch_fast(values, out) };
    }
    encode_batch_in(values, out);
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "avx2,bmi1,bmi2,lzcnt,popcnt")]
fn encode_batch_fast(values: &[u64], out: &mut Vec<u8>) {
    encode_batch_in(values, out);
}

/// One value that is not part of a 16-byte block of one-byte values, written at `dst + *at`.
///
/// # Safety
///
/// At least 10 bytes are writable at `dst + *at`, and 8 bytes past them when `v < 2^56`.
#[inline(always)]
unsafe fn encode_one(dst: *mut u8, v: u64, at: &mut usize) {
    if v < 1 << 56 {
        let len = encoded_len(v);
        let word = spread7(v) | (HIGH & ((1u64 << (8 * (len - 1))) - 1));
        // SAFETY: the caller guarantees 8 writable bytes at `dst + *at`.
        unsafe { dst.add(*at).cast::<u64>().write_unaligned(word.to_le()) };
        *at += len;
    } else {
        let mut buf = [0u8; MAX_LEN];
        let n = encode(v, &mut buf);
        // SAFETY: the caller guarantees 10 writable bytes at `dst + *at`.
        unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), dst.add(*at), MAX_LEN) };
        *at += n;
    }
}

/// [`encode_batch`] for the features of its caller: inlined into the plain and the AVX2 copies.
#[inline(always)]
fn encode_batch_in(values: &[u64], out: &mut Vec<u8>) {
    // Room for every value at its longest (10 bytes) plus 8, so every whole-word store below fits.
    out.reserve(values.len() * MAX_LEN + 8);
    let start = out.len();
    let dst = out.spare_capacity_mut().as_mut_ptr().cast::<u8>();
    let mut at = 0;
    let (blocks, tail) = values.as_chunks::<16>();
    for block in blocks {
        if block.iter().fold(0, |a, &v| a | v) < 0x80 {
            let mut bytes = [0u8; 16];
            for (d, &v) in bytes.iter_mut().zip(block) {
                *d = v as u8;
            }
            // SAFETY: 16 one-byte values take 16 bytes of their 160-byte share of the reserve.
            unsafe { dst.add(at).cast::<[u8; 16]>().write_unaligned(bytes) };
            at += 16;
        } else {
            for &v in block {
                // SAFETY: `at` is at most 10 times the values written so far, and the reserve above leaves 8
                // bytes past 10 bytes per value, so this value's stores stay inside the spare capacity.
                unsafe { encode_one(dst, v, &mut at) };
            }
        }
    }
    for &v in tail {
        // SAFETY: as above.
        unsafe { encode_one(dst, v, &mut at) };
    }
    // SAFETY: bytes `start..start + at` were all written above: each value wrote at least the bytes it advanced
    // `at` by, in order, inside the reserved spare capacity.
    unsafe { out.set_len(start + at) };
}

/// Decodes one value from the start of `input` and returns it with the number of bytes read.
#[inline]
pub fn decode(input: &[u8]) -> Result<(u64, usize), VarintError> {
    if let Some(word) = input.first_chunk::<8>() {
        let w = u64::from_le_bytes(*word);
        let term = !w & HIGH;
        if term != 0 {
            // The high bit of the first byte with a clear continuation bit is bit `end` = 8 len - 1.
            let end = term.trailing_zeros();
            let len = (end / 8 + 1) as usize;
            if len > 1 && (w >> (end - 7)) & 0xFF == 0 {
                return Err(VarintError::NonCanonical { offset: len - 1 });
            }
            let mine = w & !HIGH & (u64::MAX >> (63 - end));
            return Ok((compact7(mine), len));
        }
    }
    decode_slow(input)
}

/// [`decode`] a byte at a time: inputs shorter than 8 bytes, and values longer than 8 bytes.
fn decode_slow(input: &[u8]) -> Result<(u64, usize), VarintError> {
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

/// Decodes `out.len()` consecutive values from the start of `input` into `out` and returns the number of bytes
/// read. The same values and errors as calling [`decode`] repeatedly; error offsets are indexes into `input`.
///
/// Two fast paths, no `unsafe`:
///
/// - 16 bytes with no continuation bit are 16 one-byte values, widened at once (the compiler vectorizes the
///   fixed-size loop).
/// - Otherwise one 8-byte load yields every value that ends inside it: each terminator byte (continuation bit
///   clear) ends a value, whose bytes are masked out of the word and joined by [`compact7`]. The loop-carried work
///   between values is a trailing-zero count and a clear-lowest-bit on the terminator mask, not a load.
///
/// On x86-64 CPUs with AVX2 it runs a copy compiled with AVX2, BMI1, BMI2 and LZCNT. The baseline x86-64 build has
/// only SSE2, which widens the 16 one-byte values in several unpack steps where AVX2 takes one `vpmovzxbq` per four;
/// measured in the rival harness, decoding 4,096 one-byte values took 557 ns with the baseline code and 288 ns
/// with the crate built for the native CPU.
pub fn decode_batch(input: &[u8], out: &mut [u64]) -> Result<usize, VarintError> {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    if fast_batch() {
        // SAFETY: `fast_batch` has just confirmed the features `decode_batch_fast` is compiled with.
        return unsafe { decode_batch_fast(input, out) };
    }
    decode_batch_in(input, out)
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "avx2,bmi1,bmi2,lzcnt,popcnt")]
fn decode_batch_fast(input: &[u8], out: &mut [u64]) -> Result<usize, VarintError> {
    decode_batch_in(input, out)
}

/// Whether the CPU has the features of the fast batch copies; the standard library caches the detection.
#[cfg(all(target_arch = "x86_64", not(miri)))]
#[inline]
fn fast_batch() -> bool {
    std::arch::is_x86_feature_detected!("avx2")
        && std::arch::is_x86_feature_detected!("bmi1")
        && std::arch::is_x86_feature_detected!("bmi2")
        && std::arch::is_x86_feature_detected!("lzcnt")
        && std::arch::is_x86_feature_detected!("popcnt")
}

/// [`decode_batch`] for the features of its caller: inlined into the plain and the AVX2 copies.
#[inline(always)]
fn decode_batch_in(input: &[u8], out: &mut [u64]) -> Result<usize, VarintError> {
    let n = out.len();
    let mut at = 0;
    let mut i = 0;
    while i < n {
        let Some(block) = input.get(at..).and_then(|r| r.first_chunk::<16>()) else {
            break;
        };
        let lo = u64::from_le_bytes(block[..8].try_into().expect("8 bytes"));
        let hi = u64::from_le_bytes(block[8..].try_into().expect("8 bytes"));
        if (lo | hi) & HIGH == 0
            && let Some(dst) = out.get_mut(i..).and_then(|o| o.first_chunk_mut::<16>())
        {
            for (d, &b) in dst.iter_mut().zip(block) {
                *d = u64::from(b);
            }
            i += 16;
            at += 16;
            continue;
        }
        let mut term = !lo & HIGH;
        if term == 0 {
            // A value longer than 8 bytes.
            let (v, len) = decode_slow(&input[at..]).map_err(|e| shift(e, at))?;
            out[i] = v;
            i += 1;
            at += len;
            continue;
        }
        // `start` = the first bit of the next value in `lo`.
        let mut start = 0u32;
        while term != 0 && i < n {
            let end = term.trailing_zeros();
            if end - 7 != start && (lo >> (end - 7)) & 0xFF == 0 {
                return Err(VarintError::NonCanonical {
                    offset: at + (end / 8) as usize,
                });
            }
            // Bits start..=end of the word, continuation bits cleared, shifted down to bit 0.
            let mine = (lo & !HIGH & (u64::MAX >> (63 - end))) >> start;
            out[i] = compact7(mine);
            i += 1;
            start = end + 1;
            term &= term - 1;
        }
        at += (start / 8) as usize;
    }
    // The last values, with fewer than 16 bytes left.
    while i < n {
        let (v, len) = decode(&input[at..]).map_err(|e| shift(e, at))?;
        out[i] = v;
        i += 1;
        at += len;
    }
    Ok(at)
}

/// `e` with its offset moved by `by` (from a sub-slice to the whole input).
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
    use crossdb_fuzz::Choices;
    use crossdb_fuzz::prop;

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

    /// A value of any length: `raw` shifted right by 0 to 63 bits, so every encoded length 1 to 10 is common.
    fn any_length(c: &mut Choices) -> u64 {
        let raw = c.u64();
        raw >> c.int_in(0, 63)
    }

    #[test]
    fn random_values_round_trip() {
        prop::check_cases(
            "varint: random values round-trip",
            if cfg!(miri) { 200 } else { 100_000 },
            |c| {
                let value = any_length(c);
                c.note(|| format!("value={value:#x}"));
                let mut out = Vec::new();
                encode_to_vec(value, &mut out);
                assert_eq!(decode(&out), Ok((value, out.len())));
                let signed = value as i64;
                let mut out = Vec::new();
                encode_signed_to_vec(signed, &mut out);
                assert_eq!(decode_signed(&out), Ok((signed, out.len())));
                Ok(())
            },
        );
    }

    /// The word-at-a-time decoder against the byte-at-a-time one, on random bytes biased towards short values,
    /// zero bytes and long runs of continuation bits, so every error and every length 1 to 10 occurs.
    #[test]
    fn the_word_decoder_matches_the_byte_decoder() {
        prop::check_cases(
            "varint: word decoder == byte decoder",
            if cfg!(miri) { 300 } else { 300_000 },
            |c| {
                let len = c.int_in(0, 12) as usize;
                let bytes: Vec<u8> = (0..len)
                    .map(|_| match c.int_in(0, 3) {
                        0 => 0,
                        1 => 0x80 | c.int_in(0, 255) as u8,
                        2 => 0xFF,
                        _ => c.int_in(0, 255) as u8,
                    })
                    .collect();
                c.note(|| format!("bytes={bytes:02x?}"));
                assert_eq!(decode(&bytes), decode_slow(&bytes));
                Ok(())
            },
        );
    }

    #[test]
    fn the_branch_free_encoder_matches_the_byte_loop() {
        fn check(value: u64) {
            let mut fast = [0u8; MAX_LEN];
            let n = encode(value, &mut fast);
            let mut want = Vec::new();
            let mut v = value;
            while v > 0x7F {
                want.push((v as u8) | 0x80);
                v >>= 7;
            }
            want.push(v as u8);
            assert_eq!(&fast[..n], &want[..], "{value:#x}");
        }
        for k in 0..64 {
            check(1u64 << k);
        }
        prop::check_cases(
            "varint: branch-free encoder == byte loop",
            if cfg!(miri) { 300 } else { 300_000 },
            |c| {
                check(any_length(c));
                Ok(())
            },
        );
    }

    type BatchDecoder = fn(&[u8], &mut [u64]) -> Result<usize, VarintError>;

    /// `decode_batch` returns what repeated `decode` calls return: the same values, bytes read and errors.
    #[test]
    fn batch_decoding_matches_one_at_a_time() {
        prop::check_cases(
            "varint: batch decoding == one at a time",
            if cfg!(miri) { 20 } else { 3_000 },
            |c| {
                // Runs of one-byte values (the 16-at-once path), mixed lengths, and long values.
                let n = c.int_in(0, 199) as usize;
                let values: Vec<u64> = (0..n)
                    .map(|_| match c.int_in(0, 2) {
                        0 => c.int_in(0, 127),
                        1 => any_length(c),
                        _ => c.u64(),
                    })
                    .collect();
                let mut bytes = vec![0xAA];
                encode_batch(&values, &mut bytes);
                let mut one_by_one = vec![0xAA];
                for &v in &values {
                    encode_to_vec(v, &mut one_by_one);
                }
                assert_eq!(bytes, one_by_one, "encode_batch");
                let mut plain = vec![0xAA];
                encode_batch_in(&values, &mut plain);
                assert_eq!(plain, one_by_one, "encode_batch_in");
                bytes.remove(0);
                // Sometimes corrupt one byte or cut the input short, so the errors are compared too.
                match c.int_in(0, 3) {
                    0 if !bytes.is_empty() => {
                        let at = c.index(bytes.len());
                        bytes[at] = *c.pick(&[0x00, 0x80, 0xFF]);
                    }
                    1 => {
                        let keep = c.int_in(0, bytes.len() as u64) as usize;
                        bytes.truncate(keep);
                    }
                    _ => {}
                }
                c.note(|| format!("values={values:#x?} bytes={bytes:02x?}"));
                let mut want = Vec::new();
                let mut at = 0;
                let mut want_err = None;
                for _ in 0..n {
                    match decode(&bytes[at..]) {
                        Ok((v, len)) => {
                            want.push(v);
                            at += len;
                        }
                        Err(e) => {
                            want_err = Some(shift(e, at));
                            break;
                        }
                    }
                }
                // The dispatched copy (AVX2 where the CPU has it) and the plain copy.
                let decoders: [BatchDecoder; 2] = [decode_batch, decode_batch_in];
                for (d, decoder) in decoders.into_iter().enumerate() {
                    let mut out = vec![0u64; n];
                    match (decoder(&bytes, &mut out), want_err) {
                        (Ok(read), None) => {
                            assert_eq!(read, at);
                            assert_eq!(out, want);
                        }
                        (got, want_err) => assert_eq!(got.err(), want_err, "decoder {d}"),
                    }
                }
                Ok(())
            },
        );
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
