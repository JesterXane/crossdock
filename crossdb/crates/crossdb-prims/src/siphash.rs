//! SipHash-c-d (`siphash-c-d/1`): Aumasson and Bernstein, "SipHash: a fast short-input PRF" (INDOCRYPT 2012), §2,
//! with the 128-bit output of the authors' reference code (github.com/veorq/SipHash, CC0). See the wiki page
//! CrossDB-Storage-Format.
//!
//! CrossDB keys hash tables over user data with SipHash-1-3 ([`SipHasher13`]) so that an attacker who does not
//! know the key cannot make many keys collide. [`RandomSipState`] builds hashers with a key from the OS random
//! source; the simulator uses [`SipState::with_keys`] with fixed keys so runs replay.
//!
//! The 128-bit output changes the state before the first word is compressed (`v1 ^= 0xee`), so it is a separate
//! hasher type, [`SipHasher128`], chosen when hashing starts.
//!
//! Tests: SipHash-2-4 against the authors' published vectors, SipHash-1-3 against the authors' reference code built
//! with one compression and three finalization rounds (`testdata/siphash/`).

use std::hash::{BuildHasher, Hasher};

#[inline(always)]
fn sip_round(v: &mut [u64; 4]) {
    v[0] = v[0].wrapping_add(v[1]);
    v[1] = v[1].rotate_left(13);
    v[1] ^= v[0];
    v[0] = v[0].rotate_left(32);
    v[2] = v[2].wrapping_add(v[3]);
    v[3] = v[3].rotate_left(16);
    v[3] ^= v[2];
    v[0] = v[0].wrapping_add(v[3]);
    v[3] = v[3].rotate_left(21);
    v[3] ^= v[0];
    v[2] = v[2].wrapping_add(v[1]);
    v[1] = v[1].rotate_left(17);
    v[1] ^= v[2];
    v[2] = v[2].rotate_left(32);
}

/// The state shared by the 64- and 128-bit hashers: compression of the message, word by word.
#[derive(Clone, Debug)]
struct Core<const C: usize> {
    v: [u64; 4],
    /// Bytes not yet forming a whole 8-byte word, little-endian.
    tail: u64,
    tail_len: usize,
    /// Total input length; only its low byte enters the hash.
    length: u64,
}

impl<const C: usize> Core<C> {
    const fn new(k0: u64, k1: u64) -> Self {
        Core {
            v: [
                k0 ^ 0x736f_6d65_7073_6575,
                k1 ^ 0x646f_7261_6e64_6f6d,
                k0 ^ 0x6c79_6765_6e65_7261,
                k1 ^ 0x7465_6462_7974_6573,
            ],
            tail: 0,
            tail_len: 0,
            length: 0,
        }
    }

    #[inline(always)]
    fn compress(&mut self, m: u64) {
        self.v[3] ^= m;
        for _ in 0..C {
            sip_round(&mut self.v);
        }
        self.v[0] ^= m;
    }

    fn write(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        if self.tail_len > 0 {
            while self.tail_len < 8 && !data.is_empty() {
                self.tail |= u64::from(data[0]) << (8 * self.tail_len);
                self.tail_len += 1;
                data = &data[1..];
            }
            if self.tail_len < 8 {
                return;
            }
            let m = self.tail;
            self.compress(m);
            self.tail = 0;
            self.tail_len = 0;
        }
        let (words, rest) = data.as_chunks::<8>();
        for &word in words {
            self.compress(u64::from_le_bytes(word));
        }
        for (i, &byte) in rest.iter().enumerate() {
            self.tail |= u64::from(byte) << (8 * i);
        }
        self.tail_len = rest.len();
    }

    /// Compresses the last word: the remaining bytes and the length mod 256 in the top byte (paper, §2).
    fn end(mut self) -> [u64; 4] {
        let b = self.tail | ((self.length & 0xFF) << 56);
        self.compress(b);
        self.v
    }
}

fn keys(key: &[u8; 16]) -> (u64, u64) {
    (
        u64::from_le_bytes(key[..8].try_into().unwrap()),
        u64::from_le_bytes(key[8..].try_into().unwrap()),
    )
}

/// SipHash-c-d with 64-bit output; `C` compression rounds, `D` finalization rounds.
#[derive(Clone, Debug)]
pub struct SipHasher<const C: usize, const D: usize> {
    core: Core<C>,
}

/// SipHash-1-3, 64-bit output: CrossDB's hash-table hasher.
pub type SipHasher13 = SipHasher<1, 3>;
/// SipHash-2-4, 64-bit output: the paper's default.
pub type SipHasher24 = SipHasher<2, 4>;

impl<const C: usize, const D: usize> SipHasher<C, D> {
    /// Keyed with the little-endian key words `k0` (key bytes 0 to 7) and `k1` (bytes 8 to 15).
    pub const fn new_with_keys(k0: u64, k1: u64) -> Self {
        SipHasher {
            core: Core::new(k0, k1),
        }
    }

    /// Keyed with 16 key bytes.
    pub fn new_with_key(key: &[u8; 16]) -> Self {
        let (k0, k1) = keys(key);
        Self::new_with_keys(k0, k1)
    }

    /// The 64-bit output (paper, §2). Does not consume the hasher.
    pub fn finish64(&self) -> u64 {
        let mut v = self.core.clone().end();
        v[2] ^= 0xff;
        for _ in 0..D {
            sip_round(&mut v);
        }
        v[0] ^ v[1] ^ v[2] ^ v[3]
    }

    /// One-shot hash of `data`.
    pub fn hash(k0: u64, k1: u64, data: &[u8]) -> u64 {
        let mut h = Self::new_with_keys(k0, k1);
        h.core.write(data);
        h.finish64()
    }
}

impl<const C: usize, const D: usize> Hasher for SipHasher<C, D> {
    fn write(&mut self, bytes: &[u8]) {
        self.core.write(bytes);
    }

    fn finish(&self) -> u64 {
        self.finish64()
    }
}

/// SipHash-c-d with 128-bit output, as in the authors' reference code.
#[derive(Clone, Debug)]
pub struct SipHasher128<const C: usize, const D: usize> {
    core: Core<C>,
}

impl<const C: usize, const D: usize> SipHasher128<C, D> {
    pub const fn new_with_keys(k0: u64, k1: u64) -> Self {
        let mut core = Core::new(k0, k1);
        core.v[1] ^= 0xee;
        SipHasher128 { core }
    }

    pub fn new_with_key(key: &[u8; 16]) -> Self {
        let (k0, k1) = keys(key);
        Self::new_with_keys(k0, k1)
    }

    pub fn write(&mut self, bytes: &[u8]) {
        self.core.write(bytes);
    }

    /// The two output words, first then second; as bytes, each is written little-endian.
    pub fn finish128(&self) -> [u64; 2] {
        let mut v = self.core.clone().end();
        v[2] ^= 0xee;
        for _ in 0..D {
            sip_round(&mut v);
        }
        let first = v[0] ^ v[1] ^ v[2] ^ v[3];
        v[1] ^= 0xdd;
        for _ in 0..D {
            sip_round(&mut v);
        }
        [first, v[0] ^ v[1] ^ v[2] ^ v[3]]
    }

    /// The 16 output bytes, in the order the reference code writes them.
    pub fn finish128_bytes(&self) -> [u8; 16] {
        let [a, b] = self.finish128();
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&a.to_le_bytes());
        out[8..].copy_from_slice(&b.to_le_bytes());
        out
    }
}

/// A [`BuildHasher`] with a fixed key: every hasher it builds is SipHash-1-3 with that key. The simulator and tests
/// use it so hash-table iteration order replays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SipState {
    k0: u64,
    k1: u64,
}

impl SipState {
    pub const fn with_keys(k0: u64, k1: u64) -> SipState {
        SipState { k0, k1 }
    }

    pub fn keys(&self) -> (u64, u64) {
        (self.k0, self.k1)
    }
}

impl BuildHasher for SipState {
    type Hasher = SipHasher13;

    fn build_hasher(&self) -> SipHasher13 {
        SipHasher13::new_with_keys(self.k0, self.k1)
    }
}

/// A [`BuildHasher`] whose key comes from the operating system's random source (`crossdb_sys::random_bytes`), so
/// an attacker cannot predict which keys collide. Each `RandomSipState::new()` draws a new key.
#[derive(Clone, Copy, Debug)]
pub struct RandomSipState(SipState);

impl RandomSipState {
    /// Draws a 16-byte key from the OS. Fails only if the OS random source fails.
    pub fn new() -> std::io::Result<RandomSipState> {
        let mut key = [0u8; 16];
        crossdb_sys::random_bytes(&mut key)?;
        let (k0, k1) = keys(&key);
        Ok(RandomSipState(SipState::with_keys(k0, k1)))
    }

    /// The fixed-key state this one wraps.
    pub fn state(&self) -> SipState {
        self.0
    }
}

impl BuildHasher for RandomSipState {
    type Hasher = SipHasher13;

    fn build_hasher(&self) -> SipHasher13 {
        self.0.build_hasher()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vectors::hex;

    const KEY: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

    /// `(kind, length, hex)` lines of a reference file; its header names the variant.
    fn reference(text: &str, header: &str) -> Vec<(String, usize, String)> {
        let mut lines = text.lines().map(|l| l.trim_end_matches('\r'));
        assert_eq!(lines.next(), Some(header));
        lines
            .map(|l| {
                let p: Vec<&str> = l.split(' ').collect();
                (p[0].to_string(), p[1].parse().unwrap(), p[2].to_string())
            })
            .collect()
    }

    fn message(n: usize) -> Vec<u8> {
        (0..n).map(|i| i as u8).collect()
    }

    fn check<const C: usize, const D: usize>(text: &str, header: &str) {
        let lines = reference(text, header);
        assert_eq!(lines.len(), 130);
        for (kind, n, expected) in lines {
            if cfg!(miri) && n > 70 {
                continue;
            }
            let m = message(n);
            let ours = match kind.as_str() {
                "out64" => {
                    let mut h = SipHasher::<C, D>::new_with_key(&KEY);
                    h.write(&m);
                    hex(&h.finish64().to_le_bytes())
                }
                "out128" => {
                    let mut h = SipHasher128::<C, D>::new_with_key(&KEY);
                    h.write(&m);
                    hex(&h.finish128_bytes())
                }
                other => panic!("unknown kind {other}"),
            };
            assert_eq!(ours, expected, "{header} {kind} length {n}");
        }
    }

    #[test]
    fn siphash_2_4_matches_the_authors_vectors() {
        check::<2, 4>(
            include_str!("../testdata/siphash/siphash-2-4.txt"),
            "siphash-2-4",
        );
    }

    #[test]
    fn siphash_1_3_matches_the_authors_reference_code() {
        check::<1, 3>(
            include_str!("../testdata/siphash/siphash-1-3.txt"),
            "siphash-1-3",
        );
    }

    /// The first rows of the authors' `vectors.h`, typed here from the file, so this test does not depend on the
    /// driver at all.
    #[test]
    fn the_first_published_rows() {
        let mut h = SipHasher24::new_with_key(&KEY);
        h.write(&[]);
        assert_eq!(hex(&h.finish64().to_le_bytes()), "310e0edd47db6f72");
        let mut h = SipHasher128::<2, 4>::new_with_key(&KEY);
        h.write(&[0]);
        assert_eq!(
            hex(&h.finish128_bytes()),
            "da87c1d86b99af44347659119b22fc45"
        );
    }

    #[test]
    fn feeding_in_pieces_matches_one_shot() {
        let m = message(100);
        let whole = SipHasher13::hash(3, 4, &m);
        for split in 0..=m.len() {
            let mut h = SipHasher13::new_with_keys(3, 4);
            h.write(&m[..split]);
            h.write(&m[split..]);
            assert_eq!(h.finish(), whole, "split {split}");
        }
        let mut h = SipHasher13::new_with_keys(3, 4);
        for b in &m {
            h.write(std::slice::from_ref(b));
        }
        assert_eq!(h.finish(), whole);
    }

    #[test]
    fn fixed_keys_replay_and_random_keys_differ() {
        let a = SipState::with_keys(1, 2);
        assert_eq!(
            a.hash_one("order-17"),
            SipState::with_keys(1, 2).hash_one("order-17")
        );
        assert_ne!(
            a.hash_one("order-17"),
            SipState::with_keys(1, 3).hash_one("order-17")
        );
        if cfg!(miri) {
            return; // Miri isolates the OS random source.
        }
        let r1 = RandomSipState::new().unwrap();
        let r2 = RandomSipState::new().unwrap();
        assert_ne!(r1.state(), r2.state(), "two 128-bit OS keys collided");
        let mut map = std::collections::HashMap::with_hasher(r1);
        map.insert("a", 1);
        assert_eq!(map.get("a"), Some(&1));
    }
}
