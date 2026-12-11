//! The engine's work and the seeded workload.
//!
//! Every statement carries a payload of 0 to [`MAX_PAYLOAD`] bytes. The engine "executes" a statement by computing
//! [`checksum`] (`xxh3-64/1`, seed 0) of its payload and returning it as the result. A caller can check every result
//! against its own checksum (.NET's `System.IO.Hashing.XxHash3` computes the same value), so a completion matched to
//! the wrong tag or carrying the wrong statement's result is caught.
//!
//! Payload lengths and bytes come from [`Workload`], seeded through `crossdb_prims::rng`, so a run is reproducible
//! from its seed (rule 18: the seed and generator are recorded in the report).

use crossdb_prims::rng::Xoshiro256StarStar;
use crossdb_prims::xxhash::xxh3_64;

/// The most payload bytes one statement carries.
pub const MAX_PAYLOAD: usize = 256;

/// The most statements in one statement-batch entry.
pub const MAX_BATCH: usize = 64;

/// The result the engine returns for a statement with this payload.
pub fn checksum(payload: &[u8]) -> u64 {
    xxh3_64(payload, 0)
}

/// Seeded payloads for the callers in the tests and the demo.
pub struct Workload {
    rng: Xoshiro256StarStar,
    max_len: usize,
}

impl Workload {
    /// `max_len` is clamped to [`MAX_PAYLOAD`].
    pub fn new(seed: u64, max_len: usize) -> Workload {
        Workload {
            rng: Xoshiro256StarStar::seed_from_u64(seed),
            max_len: max_len.min(MAX_PAYLOAD),
        }
    }

    /// Fills `buf` with the next payload and returns its length.
    pub fn next_payload(&mut self, buf: &mut [u8; MAX_PAYLOAD]) -> usize {
        let len = self.rng.below(self.max_len as u64 + 1) as usize;
        let mut i = 0;
        while i < len {
            let word = self.rng.next_u64().to_le_bytes();
            let n = (len - i).min(8);
            buf[i..i + n].copy_from_slice(&word[..n]);
            i += n;
        }
        len
    }

    /// A value in `0..bound`.
    pub fn below(&mut self, bound: u64) -> u64 {
        self.rng.below(bound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_seed_gives_the_same_payloads() {
        let (mut a, mut b) = (Workload::new(7, 64), Workload::new(7, 64));
        let (mut pa, mut pb) = ([0u8; MAX_PAYLOAD], [0u8; MAX_PAYLOAD]);
        for _ in 0..100 {
            let (la, lb) = (a.next_payload(&mut pa), b.next_payload(&mut pb));
            assert_eq!(la, lb);
            assert!(la <= 64);
            assert_eq!(pa[..la], pb[..lb]);
        }
    }
}
