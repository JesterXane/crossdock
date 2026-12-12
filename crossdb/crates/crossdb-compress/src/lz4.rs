//! The LZ4 block format, `lz4-block/1` (wiki: CrossDB-Storage-Format, "LZ4 blocks"; DB 18 decisions 41, 62 and 130
//! to 133), implemented from its author's specification, lz4/lz4 `doc/lz4_Block_format.md`.
//!
//! A block is a run of sequences: a token (the literal count in its high 4 bits, the match length minus 4 in its low
//! 4 bits, 15 meaning "more follows"), length extension bytes, the literals, a 2-byte little-endian offset and more
//! extension bytes. The last sequence holds literals only. A block has no header: its reader knows the decoded size.
//!
//! [`compress`] is the greedy design of the reference `LZ4_compress_default`: one hash-table probe per position
//! (decision 131). [`decompress`] is strict (decision 133): it refuses any block that breaks the specification's
//! end-of-block conditions, as the specification allows, as well as damaged blocks.

use std::fmt;

/// The shortest match.
const MIN_MATCH: usize = 4;
/// The last bytes of a block are always literals.
const LAST_LITERALS: usize = 5;
/// The last match starts at least this many bytes before the end of the block.
const MF_LIMIT: usize = 12;
/// The farthest back a match may start.
const MAX_OFFSET: usize = 65_535;
/// The hash table holds 2^12 positions.
const HASH_LOG: u32 = 12;
/// After 2^6 failed probes in a row, the encoder steps one byte further each time.
const SKIP_TRIGGER: u32 = 6;

/// The largest block [`compress`] writes for `len` input bytes: the reference's `LZ4_COMPRESSBOUND`,
/// `len + len / 255 + 16`.
pub fn max_compressed_len(len: usize) -> usize {
    len + len / 255 + 16
}

fn read32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

/// Knuth's multiplicative hash of 4 bytes (2654435761 is the 32-bit golden-ratio prime the reference uses), keeping
/// the top [`HASH_LOG`] bits.
fn hash(v: u32) -> usize {
    (v.wrapping_mul(2_654_435_761) >> (32 - HASH_LOG)) as usize
}

/// Writes a length extension: bytes of 255 while at least 255 remains, then the rest.
fn put_len(out: &mut Vec<u8>, mut v: usize) {
    while v >= 255 {
        out.push(255);
        v -= 255;
    }
    out.push(v as u8);
}

/// Writes one sequence: `literals`, then a match of `len` bytes at `offset`.
fn put_sequence(out: &mut Vec<u8>, literals: &[u8], offset: usize, len: usize) {
    let lit = literals.len();
    let m = len - MIN_MATCH;
    out.push(((lit.min(15) as u8) << 4) | m.min(15) as u8);
    if lit >= 15 {
        put_len(out, lit - 15);
    }
    out.extend_from_slice(literals);
    out.extend_from_slice(&(offset as u16).to_le_bytes());
    if m >= 15 {
        put_len(out, m - 15);
    }
}

/// Writes the last sequence: literals only, the token's low 4 bits zero.
fn put_last(out: &mut Vec<u8>, literals: &[u8]) {
    let lit = literals.len();
    out.push((lit.min(15) as u8) << 4);
    if lit >= 15 {
        put_len(out, lit - 15);
    }
    out.extend_from_slice(literals);
}

/// Compresses `src` into one block. Deterministic: the same input always gives the same block.
pub fn compress(src: &[u8]) -> Vec<u8> {
    let n = src.len();
    let mut out = Vec::with_capacity(max_compressed_len(n));
    let mut anchor = 0;
    // An input under 13 bytes is all literals: no match can start 12 bytes before its end.
    if n > MF_LIMIT {
        // Each slot holds a position plus one; 0 is empty.
        let mut table = vec![0u32; 1 << HASH_LOG];
        let match_end = n - LAST_LITERALS;
        let last_start = n - MF_LIMIT;
        let mut ip = 0;
        let mut misses = 0u32;
        while ip <= last_start {
            let h = hash(read32(src, ip));
            let cand = table[h];
            table[h] = (ip + 1) as u32;
            if cand != 0 {
                let c = cand as usize - 1;
                if ip - c <= MAX_OFFSET && read32(src, c) == read32(src, ip) {
                    // Extend backward over the pending literals, then forward up to the end rule.
                    let (mut s, mut cs) = (ip, c);
                    while s > anchor && cs > 0 && src[s - 1] == src[cs - 1] {
                        s -= 1;
                        cs -= 1;
                    }
                    let mut len = MIN_MATCH;
                    while ip + len < match_end && src[c + len] == src[ip + len] {
                        len += 1;
                    }
                    put_sequence(&mut out, &src[anchor..s], ip - c, len + (ip - s));
                    ip += len;
                    anchor = ip;
                    misses = 0;
                    // Remember the position two bytes back, as the reference does, for the next match.
                    if ip - 2 <= last_start {
                        table[hash(read32(src, ip - 2))] = (ip - 1) as u32;
                    }
                    continue;
                }
            }
            misses += 1;
            ip += 1 + (misses >> SKIP_TRIGGER) as usize;
        }
    }
    put_last(&mut out, &src[anchor..]);
    out
}

/// Why a block was refused: the byte offset in the block and what is wrong there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lz4Error {
    pub offset: usize,
    pub what: String,
}

impl fmt::Display for Lz4Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "lz4-block/1 at byte {}: {}", self.offset, self.what)
    }
}

impl std::error::Error for Lz4Error {}

fn err<T>(offset: usize, what: impl Into<String>) -> Result<T, Lz4Error> {
    Err(Lz4Error {
        offset,
        what: what.into(),
    })
}

/// Reads a length extension at `*i`, adding to `base`.
fn read_len(src: &[u8], i: &mut usize, base: usize) -> Result<usize, Lz4Error> {
    let mut total = base;
    loop {
        let Some(&b) = src.get(*i) else {
            return err(*i, "the block ends inside a length");
        };
        *i += 1;
        total = match total.checked_add(usize::from(b)) {
            Some(t) => t,
            None => return err(*i - 1, "a length overflows"),
        };
        if b != 255 {
            return Ok(total);
        }
    }
}

/// Decodes a block that must give exactly `expected` bytes; refuses it otherwise (decision 133). Its memory is the
/// output alone.
pub fn decompress(src: &[u8], expected: usize) -> Result<Vec<u8>, Lz4Error> {
    let mut out: Vec<u8> = Vec::with_capacity(expected);
    let mut i = 0;
    let mut last_match: Option<usize> = None;
    loop {
        let Some(&token) = src.get(i) else {
            return err(i, "the block ends before a sequence's token");
        };
        i += 1;
        let mut lit = usize::from(token >> 4);
        if lit == 15 {
            lit = read_len(src, &mut i, 15)?;
        }
        if lit > expected - out.len() {
            return err(
                i,
                format!("{lit} literals pass the expected size of {expected} bytes"),
            );
        }
        if src.len() - i < lit {
            return err(i, "the block ends inside a run of literals");
        }
        out.extend_from_slice(&src[i..i + lit]);
        i += lit;
        if i == src.len() {
            if out.len() != expected {
                return err(
                    i,
                    format!(
                        "the block decodes to {} bytes, not the expected {expected}",
                        out.len()
                    ),
                );
            }
            if let Some(start) = last_match {
                if lit < LAST_LITERALS {
                    return err(
                        i,
                        format!("the last sequence has {lit} literals; it needs at least 5"),
                    );
                }
                if start + MF_LIMIT > expected {
                    return err(
                        i,
                        "the last match starts fewer than 12 bytes before the end of the block",
                    );
                }
            }
            return Ok(out);
        }
        if out.len() == expected {
            return err(i, "bytes follow once the block's output is complete");
        }
        if src.len() - i < 2 {
            return err(i, "the block ends inside an offset");
        }
        let offset = usize::from(u16::from_le_bytes([src[i], src[i + 1]]));
        if offset == 0 {
            return err(i, "an offset of 0");
        }
        if offset > out.len() {
            return err(
                i,
                format!(
                    "an offset of {offset} reaches before the start of the output, {} bytes back",
                    out.len()
                ),
            );
        }
        i += 2;
        let mut len = usize::from(token & 15);
        if len == 15 {
            len = read_len(src, &mut i, 15)?;
        }
        len += MIN_MATCH;
        if len > expected - out.len() {
            return err(
                i,
                format!("a match of {len} bytes passes the expected size of {expected} bytes"),
            );
        }
        let start = out.len();
        last_match = Some(start);
        for k in 0..len {
            let b = out[start - offset + k];
            out.push(b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spec_examples_of_length_extensions() {
        let mut v = Vec::new();
        put_len(&mut v, 48 - 15);
        assert_eq!(v, [33]);
        v.clear();
        put_len(&mut v, 280 - 15);
        assert_eq!(v, [255, 10]);
        v.clear();
        put_len(&mut v, 0);
        assert_eq!(v, [0]);
    }

    #[test]
    fn empty_input_is_one_zero_byte() {
        assert_eq!(compress(&[]), [0]);
        assert_eq!(decompress(&[0], 0).unwrap(), Vec::<u8>::new());
        assert!(decompress(&[], 0).is_err());
    }
}
