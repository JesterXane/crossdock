//! A HyperLogLog sketch: an estimate of how many distinct 64-bit hashes have been added, in fixed memory
//! (DB 35 telemetry, decisions 19 to 21). It counts distinct statement fingerprints (`crossql.parse.fingerprints.distinct`).
//!
//! The registers follow Ertl, "New cardinality estimation algorithms for HyperLogLog sketches" (arXiv 1702.01284 v2,
//! 2017), section 2.1, Algorithm 1: of a hash's 64 bits, the first `P` select one of `m = 2^P` registers, and the
//! register keeps the largest `k` seen, where `k` is the 1-based position of the first 1 among the other `Q = 64 - P`
//! bits, or `Q + 1` if they are all 0. The estimate is the paper's improved raw estimator (equation 32, Algorithm 6),
//! which needs no empirical bias correction.
//!
//! Adding is one relaxed atomic `fetch_max` on one byte, so threads can add concurrently without a lock. An estimate
//! taken while others add sees some of their additions and not others, which is fine for a metric.

use std::sync::atomic::{AtomicU8, Ordering};

/// Index bits: `m = 2^P = 4096` registers, 4 KiB (decision 19).
pub(crate) const P: u32 = 12;
/// The remaining hash bits.
const Q: u32 = 64 - P;
const M: usize = 1 << P;

/// A HyperLogLog sketch of 64-bit hashes.
pub(crate) struct Hll {
    registers: Box<[AtomicU8]>,
}

impl Hll {
    pub(crate) fn new() -> Hll {
        Hll {
            registers: (0..M).map(|_| AtomicU8::new(0)).collect(),
        }
    }

    /// Adds one hash. The hash must be uniformly distributed (XXH3-64 of the fingerprint text is).
    pub(crate) fn add(&self, hash: u64) {
        let index = (hash >> Q) as usize;
        let rest = hash << P;
        // The first 1 among the Q bits after the index; Q + 1 if there is none.
        let k = if rest == 0 {
            Q + 1
        } else {
            rest.leading_zeros() + 1
        };
        self.registers[index].fetch_max(k as u8, Ordering::Relaxed);
    }

    /// The estimated number of distinct hashes added (Ertl, equation 32 and Algorithm 6).
    pub(crate) fn estimate(&self) -> f64 {
        let mut c = [0u32; Q as usize + 2];
        for r in self.registers.iter() {
            c[r.load(Ordering::Relaxed) as usize] += 1;
        }
        estimate(&c)
    }
}

/// The improved raw estimator from the register-value counts `c[0..=Q+1]` (Ertl, Algorithm 6).
fn estimate(c: &[u32; Q as usize + 2]) -> f64 {
    let m = M as f64;
    if c[0] as usize == M {
        // sigma(1) diverges: every register is empty, so nothing was added (Ertl, section 3.4).
        return 0.0;
    }
    let mut z = m * tau(1.0 - f64::from(c[Q as usize + 1]) / m);
    for k in (1..=Q as usize).rev() {
        z = 0.5 * (z + f64::from(c[k]));
    }
    z += m * sigma(f64::from(c[0]) / m);
    let alpha_inf = 1.0 / (2.0 * std::f64::consts::LN_2);
    alpha_inf * m * m / z
}

/// `sigma(x) = x + sum_{k>=1} x^(2^k) 2^(k-1)` (Ertl, equation 33), summed until it stops changing (Algorithm 6).
/// The caller handles `x = 1`, where the series diverges.
fn sigma(mut x: f64) -> f64 {
    debug_assert!((0.0..1.0).contains(&x));
    let mut y = 1.0;
    let mut z = x;
    loop {
        x *= x;
        let before = z;
        z += x * y;
        y += y;
        if z == before {
            return z;
        }
    }
}

/// `tau(x) = (1/3)(1 - x - sum_{k>=1} (1 - x^(2^-k))^2 2^-k)` (Ertl, equation 37), summed until it stops changing
/// (Algorithm 6). `tau(0) = tau(1) = 0`.
fn tau(mut x: f64) -> f64 {
    if x == 0.0 || x == 1.0 {
        return 0.0;
    }
    let mut y = 1.0;
    let mut z = 1.0 - x;
    loop {
        x = x.sqrt();
        let before = z;
        y *= 0.5;
        z -= (1.0 - x) * (1.0 - x) * y;
        if z == before {
            return z / 3.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_prims::xxhash::xxh3_64;

    fn hash(i: u64) -> u64 {
        xxh3_64(&i.to_le_bytes(), 0)
    }

    #[test]
    fn empty_is_zero() {
        assert_eq!(Hll::new().estimate(), 0.0);
    }

    #[test]
    fn duplicates_do_not_count() {
        let h = Hll::new();
        for _ in 0..1000 {
            h.add(hash(7));
        }
        assert!((h.estimate() - 1.0).abs() < 0.01, "{}", h.estimate());
    }

    /// The estimate stays within 5% of the exact count from 1 to 10^6 distinct hashes. The standard error at
    /// m = 4096 is about 1.04/sqrt(m) = 1.6% (Ertl, section 3.6, reports the improved estimator at least as
    /// precise), so 5% is about three standard errors. The hashes are fixed, so the test is deterministic.
    #[test]
    fn estimates_are_close_to_exact_counts() {
        let h = Hll::new();
        let mut added = 0u64;
        for target in [1u64, 2, 10, 100, 1_000, 4_096, 10_000, 100_000, 1_000_000] {
            while added < target {
                h.add(hash(added));
                added += 1;
            }
            let e = h.estimate();
            let err = (e - target as f64).abs() / target as f64;
            assert!(err < 0.05, "{target} distinct: estimate {e}, error {err}");
        }
    }

    #[test]
    fn register_values_follow_the_first_one_bit() {
        let h = Hll::new();
        // Index 0, then a 1 in the first of the Q bits: k = 1.
        h.add(1 << (Q - 1));
        // Index 1, Q zero bits: k = Q + 1.
        h.add(1 << Q);
        // Index 2, first 1 at position 3: k = 3.
        h.add((2 << Q) | (1 << (Q - 3)));
        let r: Vec<u8> = h.registers[..3]
            .iter()
            .map(|r| r.load(Ordering::Relaxed))
            .collect();
        assert_eq!(r, [1, Q as u8 + 1, 3]);
    }

    #[test]
    fn sigma_and_tau_edges() {
        assert_eq!(sigma(0.0), 0.0);
        assert_eq!(tau(0.0), 0.0);
        assert_eq!(tau(1.0), 0.0);
        // sigma(x) >= x and tau(x) is positive inside (0, 1).
        assert!(sigma(0.5) > 0.5);
        assert!(tau(0.5) > 0.0);
    }
}
