//! `hashes`: CRC32C, xxHash (XXH64, XXH3 64 and 128) and SipHash (1-3 and 2-4) from `crossdb-prims` (DB 4, JAM-731).
//!
//! Hashes have no invalid input, so the target checks agreement instead of rejection:
//!
//! - CRC32C: the hardware path (when the CPU has one) equals the software path, and continuing a CRC over a split
//!   equals the CRC of the whole;
//! - every streaming hasher fed the input in three pieces equals its one-shot function.
//!
//! Input: an 8-byte seed (also SipHash's first key word), an 8-byte second key word, two split points (2 bytes each),
//! then the data. Missing header bytes read as zero.

use std::hash::Hasher;

use crossdb_fuzz::target::{Target, no_seeds};
use crossdb_prims::crc32c::{append, append_hardware, append_software, crc32c};
use crossdb_prims::siphash::{SipHasher13, SipHasher24};
use crossdb_prims::xxhash::{Xxh3, Xxh64, xxh3_64, xxh3_128, xxh64};

const HEADER: usize = 20;

/// The target.
pub const TARGET: Target = Target {
    name: "hashes",
    run,
    dictionary: &[],
    layout: None,
    seeds,
    max_len: 8192,
};

fn seeds() -> Vec<Vec<u8>> {
    let mut v = no_seeds();
    // XXH3 changes algorithm at 16, 128 and 240 bytes, and its long path works in 1024-byte stripes blocks.
    for len in [0usize, 3, 16, 17, 128, 129, 240, 241, 1024, 1100] {
        let mut s = vec![0u8; HEADER];
        s.extend((0..len).map(|i| i as u8));
        v.push(s);
    }
    v
}

fn word(d: &[u8], at: usize) -> u64 {
    let mut b = [0u8; 8];
    for (i, x) in b.iter_mut().enumerate() {
        *x = d.get(at + i).copied().unwrap_or(0);
    }
    u64::from_le_bytes(b)
}

fn run(d: &[u8]) {
    let seed = word(d, 0);
    let k1 = word(d, 8);
    let data = d.get(HEADER..).unwrap_or(&[]);
    let cut = |at: usize| (word(d, at) & 0xFFFF) as usize % (data.len() + 1);
    let (mut i, mut j) = (cut(16), cut(18));
    if i > j {
        std::mem::swap(&mut i, &mut j);
    }
    let pieces = [&data[..i], &data[i..j], &data[j..]];

    let crc = crc32c(data);
    assert_eq!(append_software(0, data), crc, "CRC32C: software path");
    if let Some(hw) = append_hardware(0, data) {
        assert_eq!(hw, crc, "CRC32C: hardware path");
    }
    let continued = pieces.iter().fold(0, |c, p| append(c, p));
    assert_eq!(continued, crc, "CRC32C: continued over a split");

    let mut x64 = Xxh64::new(seed);
    let mut x3 = Xxh3::new(seed);
    let mut s13 = SipHasher13::new_with_keys(seed, k1);
    let mut s24 = SipHasher24::new_with_keys(seed, k1);
    for p in pieces {
        x64.update(p);
        x3.update(p);
        s13.write(p);
        s24.write(p);
    }
    assert_eq!(x64.digest(), xxh64(data, seed), "XXH64: streaming");
    assert_eq!(x3.digest64(), xxh3_64(data, seed), "XXH3-64: streaming");
    assert_eq!(x3.digest128(), xxh3_128(data, seed), "XXH3-128: streaming");
    assert_eq!(
        s13.finish64(),
        SipHasher13::hash(seed, k1, data),
        "SipHash-1-3: streaming"
    );
    assert_eq!(
        s24.finish64(),
        SipHasher24::hash(seed, k1, data),
        "SipHash-2-4: streaming"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seeds_run() {
        // Under Miri, only the short seeds (the long ones take minutes interpreted); every path is still crossed by
        // the hashes' own Miri-tested unit tests in crossdb-prims.
        let limit = if cfg!(miri) { 200 } else { usize::MAX };
        for s in seeds().into_iter().filter(|s| s.len() <= limit) {
            run(&s);
        }
        run(&[]);
    }
}
