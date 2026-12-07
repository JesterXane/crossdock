//! Seeded pseudo-random numbers that are bit-identical on every platform (DB 3, JAM-730).
//!
//! - [`SplitMix64`]: Steele, Lea and Flood's SplitMix in the fixed-increment form of Blackman and Vigna's
//!   `splitmix64.c`. Used to expand one 64-bit seed into a larger state.
//! - [`Xoshiro256StarStar`]: Blackman and Vigna's xoshiro256** 1.0 (`xoshiro256starstar.c`), seeded from a
//!   [`SplitMix64`] as its authors recommend ("If you have a 64-bit seed, we suggest to seed a SplitMix generator and
//!   use its output to fill s").
//!
//! Both use only wrapping integer arithmetic, shifts and rotations, so the same seed gives the same numbers on every
//! CPU and OS. That is what the deterministic simulation mode of `crossdb-rt` needs. Neither generator is
//! cryptographic; use `crossdb_sys::random_bytes` for secrets.
//!
//! The tests compare both against the authors' reference C code (`testdata/rng/`).

/// SplitMix64. Any 64-bit state is valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> SplitMix64 {
        SplitMix64 { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// xoshiro256** 1.0: 256 bits of state, period 2^256 - 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Xoshiro256StarStar {
    s: [u64; 4],
}

impl Xoshiro256StarStar {
    /// Fills the state with the first four outputs of a [`SplitMix64`] seeded with `seed`. SplitMix64 never repeats
    /// a value within its period, so the state is never all zeros.
    pub fn seed_from_u64(seed: u64) -> Xoshiro256StarStar {
        let mut sm = SplitMix64::new(seed);
        Xoshiro256StarStar {
            s: [sm.next_u64(), sm.next_u64(), sm.next_u64(), sm.next_u64()],
        }
    }

    /// Uses `state` as is. Returns `None` for the all-zero state, which the generator never leaves.
    pub fn from_state(state: [u64; 4]) -> Option<Xoshiro256StarStar> {
        if state == [0; 4] {
            None
        } else {
            Some(Xoshiro256StarStar { s: state })
        }
    }

    pub fn state(&self) -> [u64; 4] {
        self.s
    }

    pub fn next_u64(&mut self) -> u64 {
        let result = self.s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    /// Equivalent to 2^128 calls to [`Xoshiro256StarStar::next_u64`]: gives a stream that does not overlap this one
    /// for 2^128 values. The constants are the authors' `JUMP` polynomial.
    pub fn jump(&mut self) {
        const JUMP: [u64; 4] = [
            0x180E_C6D3_3CFD_0ABA,
            0xD5A6_1266_F0C9_392C,
            0xA958_2618_E03F_C9AA,
            0x39AB_DC45_29B1_661C,
        ];
        let mut acc = [0u64; 4];
        for word in JUMP {
            for bit in 0..64 {
                if word & (1u64 << bit) != 0 {
                    for (a, s) in acc.iter_mut().zip(self.s) {
                        *a ^= s;
                    }
                }
                self.next_u64();
            }
        }
        self.s = acc;
    }

    /// A value uniformly distributed in `0..bound`, without modulo bias (Lemire's multiply-and-reject method,
    /// "Fast Random Integer Generation in an Interval", ACM TOMACS 29(1), 2019). Panics if `bound` is 0.
    pub fn below(&mut self, bound: u64) -> u64 {
        assert!(bound > 0, "Xoshiro256StarStar::below(0)");
        let mut m = u128::from(self.next_u64()) * u128::from(bound);
        let mut low = m as u64;
        if low < bound {
            let threshold = bound.wrapping_neg() % bound;
            while low < threshold {
                m = u128::from(self.next_u64()) * u128::from(bound);
                low = m as u64;
            }
        }
        (m >> 64) as u64
    }

    /// A value uniformly distributed in `low..=high`. Panics if `low > high`.
    pub fn in_range(&mut self, low: u64, high: u64) -> u64 {
        assert!(low <= high, "Xoshiro256StarStar::in_range({low}, {high})");
        match (high - low).checked_add(1) {
            Some(span) => low + self.below(span),
            None => self.next_u64(),
        }
    }

    /// Fills `buf` with generator output, eight bytes (little-endian) per value.
    pub fn fill_bytes(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let bytes = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Reference {
        seed: u64,
        splitmix: Vec<u64>,
        state: Vec<u64>,
        xoshiro: Vec<u64>,
        after_jump: Vec<u64>,
    }

    fn hex_list(line: &str, label: &str) -> Vec<u64> {
        let rest = line
            .strip_prefix(label)
            .unwrap_or_else(|| panic!("expected `{label}` in {line:?}"));
        rest.split_whitespace()
            .map(|v| u64::from_str_radix(v, 16).expect("hex value"))
            .collect()
    }

    /// Parses `testdata/rng/reference.txt` (see the README there for how it was made).
    fn reference() -> Vec<Reference> {
        let text = include_str!("../testdata/rng/reference.txt");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len() % 5, 0, "five lines per seed");
        lines
            .chunks(5)
            .map(|block| Reference {
                seed: hex_list(block[0], "seed")[0],
                splitmix: hex_list(block[1], "splitmix64"),
                state: hex_list(block[2], "state"),
                xoshiro: hex_list(block[3], "xoshiro256starstar"),
                after_jump: hex_list(block[4], "after_jump"),
            })
            .collect()
    }

    #[test]
    fn splitmix64_matches_the_reference_code() {
        let all = reference();
        assert_eq!(all.len(), 4);
        for r in all {
            let mut sm = SplitMix64::new(r.seed);
            let ours: Vec<u64> = (0..r.splitmix.len()).map(|_| sm.next_u64()).collect();
            assert_eq!(ours, r.splitmix, "seed {:#x}", r.seed);
        }
    }

    #[test]
    fn xoshiro256starstar_matches_the_reference_code() {
        for r in reference() {
            let mut x = Xoshiro256StarStar::seed_from_u64(r.seed);
            assert_eq!(x.state().to_vec(), r.state, "seed {:#x}", r.seed);
            let ours: Vec<u64> = (0..r.xoshiro.len()).map(|_| x.next_u64()).collect();
            assert_eq!(ours, r.xoshiro, "seed {:#x}", r.seed);
            x.jump();
            let ours: Vec<u64> = (0..r.after_jump.len()).map(|_| x.next_u64()).collect();
            assert_eq!(ours, r.after_jump, "jump, seed {:#x}", r.seed);
        }
    }

    #[test]
    fn the_all_zero_state_is_refused() {
        assert!(Xoshiro256StarStar::from_state([0; 4]).is_none());
        let x = Xoshiro256StarStar::from_state([1, 0, 0, 0]).unwrap();
        assert_eq!(x.state(), [1, 0, 0, 0]);
    }

    #[test]
    fn bounded_values_stay_in_range_and_cover_it() {
        let mut x = Xoshiro256StarStar::seed_from_u64(7);
        let mut seen = [0u32; 6];
        for _ in 0..6000 {
            let v = x.below(6);
            seen[v as usize] += 1;
        }
        assert!(seen.iter().all(|&n| n > 800), "{seen:?}");
        for _ in 0..1000 {
            let v = x.in_range(10, 20);
            assert!((10..=20).contains(&v));
        }
        assert_eq!(x.in_range(5, 5), 5);
        // The full range takes the shortcut and never overflows.
        let _ = x.in_range(0, u64::MAX);
        // A bound just above a power of two exercises the rejection path.
        for _ in 0..1000 {
            assert!(x.below((1 << 63) + 1) <= 1 << 63);
        }
    }

    #[test]
    fn fill_bytes_uses_little_endian_output() {
        let mut a = Xoshiro256StarStar::seed_from_u64(3);
        let mut b = a.clone();
        let mut buf = [0u8; 11];
        a.fill_bytes(&mut buf);
        let first = b.next_u64().to_le_bytes();
        let second = b.next_u64().to_le_bytes();
        assert_eq!(&buf[..8], &first);
        assert_eq!(&buf[8..], &second[..3]);
    }
}
