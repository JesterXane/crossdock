//! xxHash64 (`xxh64/1`), XXH3-64 (`xxh3-64/1`) and XXH3-128 (`xxh3-128/1`), as specified in the xxHash
//! specification v0.2.0 (`doc/xxhash_spec.md` in github.com/Cyan4973/xxHash). The wiki page CrossDB-Storage-Format
//! defines the formats; the shared vector file `crossdb/vectors/hashes-v1.txt`, written by .NET's
//! `System.IO.Hashing`, proves every line matches.
//!
//! Each hash has a one-shot function and a streaming hasher; both give the same value for every split of the
//! input. All arithmetic wraps, as the specification requires.

const PRIME32_1: u64 = 0x9E37_79B1;
const PRIME32_2: u64 = 0x85EB_CA77;
const PRIME32_3: u64 = 0xC2B2_AE3D;
const PRIME64_1: u64 = 0x9E37_79B1_85EB_CA87;
const PRIME64_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const PRIME64_3: u64 = 0x1656_67B1_9E37_79F9;
const PRIME64_4: u64 = 0x85EB_CA77_C2B2_AE63;
const PRIME64_5: u64 = 0x27D4_EB2F_1656_67C5;
const PRIME_MX1: u64 = 0x1656_6791_9E37_79F9;
const PRIME_MX2: u64 = 0x9FB2_1C65_1E98_DF25;

#[inline(always)]
fn read64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

#[inline(always)]
fn read32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

#[inline(always)]
fn mul128_fold64(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    (product as u64) ^ ((product >> 64) as u64)
}

// ---------------------------------------------------------------------------------------------------------------
// XXH64
// ---------------------------------------------------------------------------------------------------------------

#[inline(always)]
fn xxh64_round(acc: u64, lane: u64) -> u64 {
    acc.wrapping_add(lane.wrapping_mul(PRIME64_2))
        .rotate_left(31)
        .wrapping_mul(PRIME64_1)
}

#[inline(always)]
fn xxh64_merge(acc: u64, lane_acc: u64) -> u64 {
    (acc ^ xxh64_round(0, lane_acc))
        .wrapping_mul(PRIME64_1)
        .wrapping_add(PRIME64_4)
}

fn xxh64_avalanche(mut acc: u64) -> u64 {
    acc ^= acc >> 33;
    acc = acc.wrapping_mul(PRIME64_2);
    acc ^= acc >> 29;
    acc = acc.wrapping_mul(PRIME64_3);
    acc ^ (acc >> 32)
}

fn xxh64_init(seed: u64) -> [u64; 4] {
    [
        seed.wrapping_add(PRIME64_1).wrapping_add(PRIME64_2),
        seed.wrapping_add(PRIME64_2),
        seed,
        seed.wrapping_sub(PRIME64_1),
    ]
}

/// Keeps `x` in a general-purpose register across this point, so LLVM cannot pack the four XXH64 lanes into one
/// vector register. With AVX2 enabled it otherwise does, and the 64-bit multiplies become three `vpmuludq` plus
/// shifts and adds each, about twice as slow as four scalar `imul` chains (measured in this ticket's rival
/// harness: 0.54x of the xxHash library before the guard). The xxHash library does the same (`XXH_COMPILER_GUARD`).
#[inline(always)]
fn scalar_guard(x: &mut u64) {
    #[cfg(all(any(target_arch = "x86_64", target_arch = "aarch64"), not(miri)))]
    // SAFETY: the assembly is empty: it reads and writes `x` in place without changing it, touches no memory,
    // stack or flags.
    unsafe {
        std::arch::asm!(
            "/* {0} */",
            inout(reg) * x,
            options(pure, nomem, nostack, preserves_flags)
        );
    }
    #[cfg(not(all(any(target_arch = "x86_64", target_arch = "aarch64"), not(miri))))]
    let _ = x;
}

/// The four lanes over every whole 32-byte stripe. The accumulators live in locals, not behind `acc`, so each
/// lane's dependency chain is the round itself (two multiplies, an add and a rotate) and not also a store and a
/// reload per stripe; [`scalar_guard`] keeps them scalar.
#[inline]
fn xxh64_stripes(acc: &mut [u64; 4], stripes: &[u8]) {
    let [mut a0, mut a1, mut a2, mut a3] = *acc;
    for stripe in stripes.as_chunks::<32>().0 {
        let w = stripe.as_chunks::<8>().0;
        a0 = xxh64_round(a0, u64::from_le_bytes(w[0]));
        a1 = xxh64_round(a1, u64::from_le_bytes(w[1]));
        a2 = xxh64_round(a2, u64::from_le_bytes(w[2]));
        a3 = xxh64_round(a3, u64::from_le_bytes(w[3]));
        scalar_guard(&mut a0);
        scalar_guard(&mut a1);
        scalar_guard(&mut a2);
        scalar_guard(&mut a3);
    }
    *acc = [a0, a1, a2, a3];
}

/// Steps 3 to 6 of the specification: converge (when stripes were consumed), add the length, consume the
/// remaining `tail` (< 32 bytes) and avalanche.
fn xxh64_finish(acc: Option<&[u64; 4]>, seed: u64, total: u64, tail: &[u8]) -> u64 {
    let mut h = match acc {
        Some(a) => {
            let mut h = a[0]
                .rotate_left(1)
                .wrapping_add(a[1].rotate_left(7))
                .wrapping_add(a[2].rotate_left(12))
                .wrapping_add(a[3].rotate_left(18));
            for &lane in a {
                h = xxh64_merge(h, lane);
            }
            h
        }
        None => seed.wrapping_add(PRIME64_5),
    };
    h = h.wrapping_add(total);
    let mut rest = tail;
    while rest.len() >= 8 {
        h ^= xxh64_round(0, read64(rest, 0));
        h = h
            .rotate_left(27)
            .wrapping_mul(PRIME64_1)
            .wrapping_add(PRIME64_4);
        rest = &rest[8..];
    }
    if rest.len() >= 4 {
        h ^= u64::from(read32(rest, 0)).wrapping_mul(PRIME64_1);
        h = h
            .rotate_left(23)
            .wrapping_mul(PRIME64_2)
            .wrapping_add(PRIME64_3);
        rest = &rest[4..];
    }
    for &byte in rest {
        h ^= u64::from(byte).wrapping_mul(PRIME64_5);
        h = h.rotate_left(11).wrapping_mul(PRIME64_1);
    }
    xxh64_avalanche(h)
}

/// The XXH64 hash of `data` with `seed` (`xxh64/1`).
pub fn xxh64(data: &[u8], seed: u64) -> u64 {
    if data.len() < 32 {
        return xxh64_finish(None, seed, data.len() as u64, data);
    }
    let mut acc = xxh64_init(seed);
    let full = data.len() / 32 * 32;
    xxh64_stripes(&mut acc, &data[..full]);
    xxh64_finish(Some(&acc), seed, data.len() as u64, &data[full..])
}

/// Streaming XXH64: `update` any number of times, then `digest` (which does not consume the state).
#[derive(Clone, Debug)]
pub struct Xxh64 {
    seed: u64,
    acc: [u64; 4],
    buffer: [u8; 32],
    buffered: usize,
    total: u64,
}

impl Xxh64 {
    pub fn new(seed: u64) -> Xxh64 {
        Xxh64 {
            seed,
            acc: xxh64_init(seed),
            buffer: [0; 32],
            buffered: 0,
            total: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buffered > 0 {
            let take = (32 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered < 32 {
                return;
            }
            let stripe = self.buffer;
            xxh64_stripes(&mut self.acc, &stripe);
            self.buffered = 0;
        }
        let full = data.len() / 32 * 32;
        xxh64_stripes(&mut self.acc, &data[..full]);
        let rest = &data[full..];
        self.buffer[..rest.len()].copy_from_slice(rest);
        self.buffered = rest.len();
    }

    pub fn digest(&self) -> u64 {
        let acc = (self.total >= 32).then_some(&self.acc);
        xxh64_finish(acc, self.seed, self.total, &self.buffer[..self.buffered])
    }
}

// ---------------------------------------------------------------------------------------------------------------
// XXH3
// ---------------------------------------------------------------------------------------------------------------

/// The specification's 192-byte default secret.
pub const DEFAULT_SECRET: [u8; 192] = [
    0xb8, 0xfe, 0x6c, 0x39, 0x23, 0xa4, 0x4b, 0xbe, 0x7c, 0x01, 0x81, 0x2c, 0xf7, 0x21, 0xad,
    0x1c, //
    0xde, 0xd4, 0x6d, 0xe9, 0x83, 0x90, 0x97, 0xdb, 0x72, 0x40, 0xa4, 0xa4, 0xb7, 0xb3, 0x67,
    0x1f, //
    0xcb, 0x79, 0xe6, 0x4e, 0xcc, 0xc0, 0xe5, 0x78, 0x82, 0x5a, 0xd0, 0x7d, 0xcc, 0xff, 0x72,
    0x21, //
    0xb8, 0x08, 0x46, 0x74, 0xf7, 0x43, 0x24, 0x8e, 0xe0, 0x35, 0x90, 0xe6, 0x81, 0x3a, 0x26,
    0x4c, //
    0x3c, 0x28, 0x52, 0xbb, 0x91, 0xc3, 0x00, 0xcb, 0x88, 0xd0, 0x65, 0x8b, 0x1b, 0x53, 0x2e,
    0xa3, //
    0x71, 0x64, 0x48, 0x97, 0xa2, 0x0d, 0xf9, 0x4e, 0x38, 0x19, 0xef, 0x46, 0xa9, 0xde, 0xac,
    0xd8, //
    0xa8, 0xfa, 0x76, 0x3f, 0xe3, 0x9c, 0x34, 0x3f, 0xf9, 0xdc, 0xbb, 0xc7, 0xc7, 0x0b, 0x4f,
    0x1d, //
    0x8a, 0x51, 0xe0, 0x4b, 0xcd, 0xb4, 0x59, 0x31, 0xc8, 0x9f, 0x7e, 0xc9, 0xd9, 0x78, 0x73,
    0x64, //
    0xea, 0xc5, 0xac, 0x83, 0x34, 0xd3, 0xeb, 0xc3, 0xc5, 0x81, 0xa0, 0xff, 0xfa, 0x13, 0x63,
    0xeb, //
    0x17, 0x0d, 0xdd, 0x51, 0xb7, 0xf0, 0xda, 0x49, 0xd3, 0x16, 0x55, 0x26, 0x29, 0xd4, 0x68,
    0x9e, //
    0x2b, 0x16, 0xbe, 0x58, 0x7d, 0x47, 0xa1, 0xfc, 0x8f, 0xf8, 0xb8, 0xd1, 0x7a, 0xd0, 0x31,
    0xce, //
    0x45, 0xcb, 0x3a, 0x8f, 0x95, 0x16, 0x04, 0x28, 0xaf, 0xd7, 0xfb, 0xca, 0xbb, 0x4b, 0x40,
    0x7e, //
];

const SECRET_LEN: usize = 192;
const STRIPE: usize = 64;
const STRIPES_PER_BLOCK: usize = (SECRET_LEN - STRIPE) / 8;
const BLOCK: usize = STRIPE * STRIPES_PER_BLOCK;
const MIDSIZE_MAX: usize = 240;

fn avalanche(mut x: u64) -> u64 {
    x ^= x >> 37;
    x = x.wrapping_mul(PRIME_MX1);
    x ^ (x >> 32)
}

/// The specification's `deriveSecret(seed)`, used for inputs above 240 bytes.
fn derive_secret(seed: u64) -> [u8; SECRET_LEN] {
    let mut out = DEFAULT_SECRET;
    if seed == 0 {
        return out;
    }
    for i in 0..12 {
        let even = read64(&DEFAULT_SECRET, i * 16).wrapping_add(seed);
        let odd = read64(&DEFAULT_SECRET, i * 16 + 8).wrapping_sub(seed);
        out[i * 16..i * 16 + 8].copy_from_slice(&even.to_le_bytes());
        out[i * 16 + 8..i * 16 + 16].copy_from_slice(&odd.to_le_bytes());
    }
    out
}

#[inline(always)]
fn mix_step(data: &[u8], at: usize, secret_at: usize, seed: u64) -> u64 {
    let s = &DEFAULT_SECRET;
    mul128_fold64(
        read64(data, at) ^ read64(s, secret_at).wrapping_add(seed),
        read64(data, at + 8) ^ read64(s, secret_at + 8).wrapping_sub(seed),
    )
}

/// The specification's `mixTwoChunks`, for XXH3-128.
#[inline(always)]
fn mix_two(acc: &mut [u64; 2], data: &[u8], at1: usize, at2: usize, secret_at: usize, seed: u64) {
    acc[0] = acc[0].wrapping_add(mix_step(data, at1, secret_at, seed));
    acc[1] = acc[1].wrapping_add(mix_step(data, at2, secret_at + 16, seed));
    acc[0] ^= read64(data, at2).wrapping_add(read64(data, at2 + 8));
    acc[1] ^= read64(data, at1).wrapping_add(read64(data, at1 + 8));
}

fn xxh3_64_small(d: &[u8], seed: u64) -> u64 {
    let s = &DEFAULT_SECRET;
    let n = d.len();
    match n {
        0 => xxh64_avalanche(seed ^ read64(s, 56) ^ read64(s, 64)),
        1..=3 => {
            let combined = u32::from(d[n - 1])
                | ((n as u32) << 8)
                | (u32::from(d[0]) << 16)
                | (u32::from(d[n >> 1]) << 24);
            let value =
                u64::from(read32(s, 0) ^ read32(s, 4)).wrapping_add(seed) ^ u64::from(combined);
            xxh64_avalanche(value)
        }
        4..=8 => {
            let first = read32(d, 0);
            let last = read32(d, n - 4);
            let modified = seed ^ (u64::from((seed as u32).swap_bytes()) << 32);
            let combined = u64::from(last) | (u64::from(first) << 32);
            let mut v = (read64(s, 8) ^ read64(s, 16)).wrapping_sub(modified) ^ combined;
            v ^= v.rotate_left(49) ^ v.rotate_left(24);
            v = v.wrapping_mul(PRIME_MX2);
            v ^= (v >> 35).wrapping_add(n as u64);
            v = v.wrapping_mul(PRIME_MX2);
            v ^ (v >> 28)
        }
        _ => {
            let low = (read64(s, 24) ^ read64(s, 32)).wrapping_add(seed) ^ read64(d, 0);
            let high = (read64(s, 40) ^ read64(s, 48)).wrapping_sub(seed) ^ read64(d, n - 8);
            let value = (n as u64)
                .wrapping_add(low.swap_bytes())
                .wrapping_add(high)
                .wrapping_add(mul128_fold64(low, high));
            avalanche(value)
        }
    }
}

fn xxh3_64_mid(d: &[u8], seed: u64) -> u64 {
    let n = d.len();
    let mut acc = (n as u64).wrapping_mul(PRIME64_1);
    if n <= 128 {
        let rounds = ((n - 1) >> 5) + 1;
        for i in (0..rounds).rev() {
            acc = acc.wrapping_add(mix_step(d, i * 16, i * 32, seed));
            acc = acc.wrapping_add(mix_step(d, n - i * 16 - 16, i * 32 + 16, seed));
        }
    } else {
        let chunks = n >> 4;
        for i in 0..8 {
            acc = acc.wrapping_add(mix_step(d, i * 16, i * 16, seed));
        }
        acc = avalanche(acc);
        for i in 8..chunks {
            acc = acc.wrapping_add(mix_step(d, i * 16, (i - 8) * 16 + 3, seed));
        }
        acc = acc.wrapping_add(mix_step(d, n - 16, 119, seed));
    }
    avalanche(acc)
}

fn xxh3_128_small(d: &[u8], seed: u64) -> u128 {
    let s = &DEFAULT_SECRET;
    let n = d.len();
    let (low, high) = match n {
        0 => (
            xxh64_avalanche(seed ^ read64(s, 64) ^ read64(s, 72)),
            xxh64_avalanche(seed ^ read64(s, 80) ^ read64(s, 88)),
        ),
        1..=3 => {
            let combined = u32::from(d[n - 1])
                | ((n as u32) << 8)
                | (u32::from(d[0]) << 16)
                | (u32::from(d[n >> 1]) << 24);
            let low =
                u64::from(read32(s, 0) ^ read32(s, 4)).wrapping_add(seed) ^ u64::from(combined);
            let high = u64::from(read32(s, 8) ^ read32(s, 12)).wrapping_sub(seed)
                ^ u64::from(combined.swap_bytes().rotate_left(13));
            (xxh64_avalanche(low), xxh64_avalanche(high))
        }
        4..=8 => {
            let first = read32(d, 0);
            let last = read32(d, n - 4);
            let modified = seed ^ (u64::from((seed as u32).swap_bytes()) << 32);
            let combined = u64::from(first) | (u64::from(last) << 32);
            let value = (read64(s, 16) ^ read64(s, 24)).wrapping_add(modified) ^ combined;
            let product = u128::from(value) * u128::from(PRIME64_1.wrapping_add((n as u64) << 2));
            let mut high = (product >> 64) as u64;
            let mut low = product as u64;
            high = high.wrapping_add(low << 1);
            low ^= high >> 3;
            low ^= low >> 35;
            low = low.wrapping_mul(PRIME_MX2);
            low ^= low >> 28;
            (low, avalanche(high))
        }
        _ => {
            let first = read64(d, 0);
            let last = read64(d, n - 8);
            let val1 = (read64(s, 32) ^ read64(s, 40)).wrapping_sub(seed) ^ first ^ last;
            let val2 = (read64(s, 48) ^ read64(s, 56)).wrapping_add(seed) ^ last;
            let product = u128::from(val1) * u128::from(PRIME64_1);
            let mut low = (product as u64).wrapping_add(((n as u64) - 1) << 54);
            let mut high = ((product >> 64) as u64)
                .wrapping_add((val2 >> 32) << 32)
                .wrapping_add((val2 & 0xFFFF_FFFF).wrapping_mul(PRIME32_2));
            low ^= high.swap_bytes();
            let product2 = u128::from(low) * u128::from(PRIME64_2);
            low = product2 as u64;
            high = ((product2 >> 64) as u64).wrapping_add(high.wrapping_mul(PRIME64_2));
            (avalanche(low), avalanche(high))
        }
    };
    (u128::from(high) << 64) | u128::from(low)
}

fn xxh3_128_mid(d: &[u8], seed: u64) -> u128 {
    let n = d.len();
    let mut acc = [(n as u64).wrapping_mul(PRIME64_1), 0];
    if n <= 128 {
        let rounds = ((n - 1) >> 5) + 1;
        for i in (0..rounds).rev() {
            mix_two(&mut acc, d, i * 16, n - i * 16 - 16, i * 32, seed);
        }
    } else {
        let chunks = n >> 5;
        for i in 0..4 {
            mix_two(&mut acc, d, i * 32, i * 32 + 16, i * 32, seed);
        }
        acc[0] = avalanche(acc[0]);
        acc[1] = avalanche(acc[1]);
        for i in 4..chunks {
            mix_two(&mut acc, d, i * 32, i * 32 + 16, (i - 4) * 32 + 3, seed);
        }
        mix_two(&mut acc, d, n - 16, n - 32, 103, 0u64.wrapping_sub(seed));
    }
    let low = acc[0].wrapping_add(acc[1]);
    let high = acc[0]
        .wrapping_mul(PRIME64_1)
        .wrapping_add(acc[1].wrapping_mul(PRIME64_4))
        .wrapping_add((n as u64).wrapping_sub(seed).wrapping_mul(PRIME64_2));
    let high = 0u64.wrapping_sub(avalanche(high));
    (u128::from(high) << 64) | u128::from(avalanche(low))
}

/// The specification's accumulate step over consecutive stripes, one 64-bit lane at a time.
#[cfg_attr(all(target_arch = "x86_64", not(test)), allow(dead_code))]
fn accumulate_scalar(
    acc: &mut [u64; 8],
    stripes: &[u8],
    secret: &[u8; SECRET_LEN],
    secret_at: usize,
) {
    for (k, stripe) in stripes.as_chunks::<STRIPE>().0.iter().enumerate() {
        for i in 0..8 {
            let lane = read64(stripe, i * 8);
            let value = lane ^ read64(secret, secret_at + 8 * k + i * 8);
            acc[i ^ 1] = acc[i ^ 1].wrapping_add(lane);
            acc[i] = acc[i].wrapping_add((value & 0xFFFF_FFFF).wrapping_mul(value >> 32));
        }
    }
}

/// The specification's scramble step.
#[cfg_attr(all(target_arch = "x86_64", not(test)), allow(dead_code))]
fn scramble_scalar(acc: &mut [u64; 8], secret: &[u8; SECRET_LEN]) {
    for (i, a) in acc.iter_mut().enumerate() {
        let mut x = *a;
        x ^= x >> 47;
        x ^= read64(secret, SECRET_LEN - 64 + i * 8);
        *a = x.wrapping_mul(PRIME32_1);
    }
}

/// The accumulate and scramble steps on 128-bit (SSE2, part of the x86-64 baseline) and 256-bit (AVX2) vectors:
/// each vector holds 2 or 4 accumulators; `_mm*_mul_epu32` multiplies the low 32 bits of each 64-bit lane, which is
/// exactly the specification's `(value & 0xFFFFFFFF) * (value >> 32)` once the high half is shifted down, and a
/// shuffle that swaps neighbouring 64-bit lanes adds each input lane to its neighbour's accumulator.
#[cfg(target_arch = "x86_64")]
mod vector {
    use super::{BLOCK, PRIME32_1, SECRET_LEN, STRIPE, STRIPES_PER_BLOCK};
    use core::arch::x86_64::*;

    /// Loads 16 bytes; `b` is at least 16 bytes long.
    #[inline]
    #[target_feature(enable = "sse2")]
    fn load128(b: &[u8]) -> __m128i {
        let b: &[u8; 16] = b[..16].try_into().unwrap();
        // SAFETY: `b` is 16 readable bytes; `loadu` has no alignment requirement.
        unsafe { _mm_loadu_si128(b.as_ptr().cast()) }
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn step128(acc: __m128i, data: __m128i, key: __m128i) -> __m128i {
        let dk = _mm_xor_si128(data, key);
        let product = _mm_mul_epu32(dk, _mm_srli_epi64::<32>(dk));
        let swapped = _mm_shuffle_epi32::<0b01_00_11_10>(data);
        _mm_add_epi64(product, _mm_add_epi64(acc, swapped))
    }

    #[target_feature(enable = "sse2")]
    pub fn accumulate_sse2(
        acc: &mut [u64; 8],
        stripes: &[u8],
        secret: &[u8; SECRET_LEN],
        secret_at: usize,
    ) {
        let mut a = [0; 4].map(|_| _mm_setzero_si128());
        for (i, v) in a.iter_mut().enumerate() {
            // SAFETY: `acc` has 8 lanes, so lanes 2i and 2i+1 are 16 readable bytes.
            *v = unsafe { _mm_loadu_si128(acc.as_ptr().add(2 * i).cast()) };
        }
        for (k, stripe) in stripes.as_chunks::<STRIPE>().0.iter().enumerate() {
            let key = &secret[secret_at + 8 * k..secret_at + 8 * k + STRIPE];
            for (i, v) in a.iter_mut().enumerate() {
                *v = step128(*v, load128(&stripe[16 * i..]), load128(&key[16 * i..]));
            }
        }
        for (i, v) in a.iter().enumerate() {
            // SAFETY: as for the load.
            unsafe { _mm_storeu_si128(acc.as_mut_ptr().add(2 * i).cast(), *v) };
        }
    }

    #[target_feature(enable = "sse2")]
    pub fn scramble_sse2(acc: &mut [u64; 8], secret: &[u8; SECRET_LEN]) {
        let prime = _mm_set1_epi32(PRIME32_1 as i32);
        for i in 0..4 {
            // SAFETY: as in `accumulate_sse2`.
            let mut x = unsafe { _mm_loadu_si128(acc.as_ptr().add(2 * i).cast()) };
            x = _mm_xor_si128(x, _mm_srli_epi64::<47>(x));
            x = _mm_xor_si128(x, load128(&secret[SECRET_LEN - 64 + 16 * i..]));
            // x * PRIME32_1 (a 32-bit prime) = lo32(x) * p + (hi32(x) * p) << 32, modulo 2^64.
            let lo = _mm_mul_epu32(x, prime);
            let hi = _mm_mul_epu32(_mm_srli_epi64::<32>(x), prime);
            x = _mm_add_epi64(lo, _mm_slli_epi64::<32>(hi));
            // SAFETY: as above.
            unsafe { _mm_storeu_si128(acc.as_mut_ptr().add(2 * i).cast(), x) };
        }
    }

    /// Loads 32 bytes; `b` is at least 32 bytes long.
    #[inline]
    #[target_feature(enable = "avx2")]
    fn load256(b: &[u8]) -> __m256i {
        let b: &[u8; 32] = b[..32].try_into().unwrap();
        // SAFETY: `b` is 32 readable bytes; `loadu` has no alignment requirement.
        unsafe { _mm256_loadu_si256(b.as_ptr().cast()) }
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    fn step256(acc: __m256i, data: __m256i, key: __m256i) -> __m256i {
        let dk = _mm256_xor_si256(data, key);
        let product = _mm256_mul_epu32(dk, _mm256_srli_epi64::<32>(dk));
        let swapped = _mm256_shuffle_epi32::<0b01_00_11_10>(data);
        _mm256_add_epi64(product, _mm256_add_epi64(acc, swapped))
    }

    #[target_feature(enable = "avx2")]
    pub fn accumulate_avx2(
        acc: &mut [u64; 8],
        stripes: &[u8],
        secret: &[u8; SECRET_LEN],
        secret_at: usize,
    ) {
        // SAFETY: `acc` has 8 lanes: lanes 0..4 and 4..8 are 32 readable bytes each.
        let (mut a0, mut a1) = unsafe {
            (
                _mm256_loadu_si256(acc.as_ptr().cast()),
                _mm256_loadu_si256(acc.as_ptr().add(4).cast()),
            )
        };
        for (k, stripe) in stripes.as_chunks::<STRIPE>().0.iter().enumerate() {
            let key = &secret[secret_at + 8 * k..secret_at + 8 * k + STRIPE];
            a0 = step256(a0, load256(&stripe[..]), load256(key));
            a1 = step256(a1, load256(&stripe[32..]), load256(&key[32..]));
        }
        // SAFETY: as for the loads.
        unsafe {
            _mm256_storeu_si256(acc.as_mut_ptr().cast(), a0);
            _mm256_storeu_si256(acc.as_mut_ptr().add(4).cast(), a1);
        }
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    fn scramble256(x: __m256i, key: __m256i, prime: __m256i) -> __m256i {
        let x = _mm256_xor_si256(x, _mm256_srli_epi64::<47>(x));
        let x = _mm256_xor_si256(x, key);
        let lo = _mm256_mul_epu32(x, prime);
        let hi = _mm256_mul_epu32(_mm256_srli_epi64::<32>(x), prime);
        _mm256_add_epi64(lo, _mm256_slli_epi64::<32>(hi))
    }

    /// The whole large-input loop of a one-shot hash (more than 240 bytes) on AVX2: the eight accumulators stay in
    /// two registers from the first stripe to the last, with no feature check or store between blocks.
    #[target_feature(enable = "avx2")]
    pub fn long_avx2(d: &[u8], secret: &[u8; SECRET_LEN]) -> [u64; 8] {
        let init = &super::INIT_ACC;
        // SAFETY: `INIT_ACC` has 8 lanes: lanes 0..4 and 4..8 are 32 readable bytes each.
        let (mut a0, mut a1) = unsafe {
            (
                _mm256_loadu_si256(init.as_ptr().cast()),
                _mm256_loadu_si256(init.as_ptr().add(4).cast()),
            )
        };
        let prime = _mm256_set1_epi32(PRIME32_1 as i32);
        let (s0, s1) = (
            load256(&secret[SECRET_LEN - 64..]),
            load256(&secret[SECRET_LEN - 32..]),
        );
        let run = |a0: &mut __m256i, a1: &mut __m256i, stripes: &[u8]| {
            for (k, stripe) in stripes.as_chunks::<STRIPE>().0.iter().enumerate() {
                let key = &secret[8 * k..8 * k + STRIPE];
                // Closures inherit the enclosing function's target features.
                *a0 = step256(*a0, load256(&stripe[..]), load256(key));
                *a1 = step256(*a1, load256(&stripe[32..]), load256(&key[32..]));
            }
        };
        let normal = (d.len() - 1) / STRIPE;
        let blocks = normal / STRIPES_PER_BLOCK;
        for block in d[..blocks * BLOCK].as_chunks::<BLOCK>().0 {
            run(&mut a0, &mut a1, block);
            a0 = scramble256(a0, s0, prime);
            a1 = scramble256(a1, s1, prime);
        }
        let at = blocks * BLOCK;
        run(
            &mut a0,
            &mut a1,
            &d[at..at + (normal % STRIPES_PER_BLOCK) * STRIPE],
        );
        let last = &d[d.len() - STRIPE..];
        let key = &secret[SECRET_LEN - 71..SECRET_LEN - 71 + STRIPE];
        a0 = step256(a0, load256(last), load256(key));
        a1 = step256(a1, load256(&last[32..]), load256(&key[32..]));
        let mut out = [0u64; 8];
        // SAFETY: `out` has 8 lanes: lanes 0..4 and 4..8 are 32 writable bytes each.
        unsafe {
            _mm256_storeu_si256(out.as_mut_ptr().cast(), a0);
            _mm256_storeu_si256(out.as_mut_ptr().add(4).cast(), a1);
        }
        out
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn scramble128(x: __m128i, key: __m128i, prime: __m128i) -> __m128i {
        let x = _mm_xor_si128(x, _mm_srli_epi64::<47>(x));
        let x = _mm_xor_si128(x, key);
        let lo = _mm_mul_epu32(x, prime);
        let hi = _mm_mul_epu32(_mm_srli_epi64::<32>(x), prime);
        _mm_add_epi64(lo, _mm_slli_epi64::<32>(hi))
    }

    /// [`long_avx2`] on SSE2 (the x86-64 baseline): four registers of two accumulators.
    #[target_feature(enable = "sse2")]
    pub fn long_sse2(d: &[u8], secret: &[u8; SECRET_LEN]) -> [u64; 8] {
        let init = &super::INIT_ACC;
        let mut a: [__m128i; 4] = std::array::from_fn(|i| {
            // SAFETY: `INIT_ACC` has 8 lanes, so lanes 2i and 2i+1 are 16 readable bytes.
            unsafe { _mm_loadu_si128(init.as_ptr().add(2 * i).cast()) }
        });
        let prime = _mm_set1_epi32(PRIME32_1 as i32);
        let scr: [__m128i; 4] =
            std::array::from_fn(|i| load128(&secret[SECRET_LEN - 64 + 16 * i..]));
        let run = |a: &mut [__m128i; 4], stripes: &[u8]| {
            for (k, stripe) in stripes.as_chunks::<STRIPE>().0.iter().enumerate() {
                let key = &secret[8 * k..8 * k + STRIPE];
                for (i, v) in a.iter_mut().enumerate() {
                    // Closures inherit the enclosing function's target features.
                    *v = step128(*v, load128(&stripe[16 * i..]), load128(&key[16 * i..]));
                }
            }
        };
        let normal = (d.len() - 1) / STRIPE;
        let blocks = normal / STRIPES_PER_BLOCK;
        for block in d[..blocks * BLOCK].as_chunks::<BLOCK>().0 {
            run(&mut a, block);
            for (v, k) in a.iter_mut().zip(scr) {
                *v = scramble128(*v, k, prime);
            }
        }
        let at = blocks * BLOCK;
        run(&mut a, &d[at..at + (normal % STRIPES_PER_BLOCK) * STRIPE]);
        let last = &d[d.len() - STRIPE..];
        let key = &secret[SECRET_LEN - 71..SECRET_LEN - 71 + STRIPE];
        for (i, v) in a.iter_mut().enumerate() {
            *v = step128(*v, load128(&last[16 * i..]), load128(&key[16 * i..]));
        }
        let mut out = [0u64; 8];
        for (i, v) in a.iter().enumerate() {
            // SAFETY: `out` has 8 lanes, so lanes 2i and 2i+1 are 16 writable bytes.
            unsafe { _mm_storeu_si128(out.as_mut_ptr().add(2 * i).cast(), *v) };
        }
        out
    }
}

/// The vector width XXH3's long-input loop (inputs over 240 bytes) uses on this CPU: `avx2`, `sse2` (the x86-64
/// baseline) or `scalar`.
pub fn long_input_path() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            "avx2"
        } else {
            "sse2"
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        "scalar"
    }
}

/// The specification's final merge of the eight accumulators.
fn final_merge(acc: &[u64; 8], secret: &[u8; SECRET_LEN], init: u64, secret_at: usize) -> u64 {
    let mut result = init;
    for i in 0..4 {
        result = result.wrapping_add(mul128_fold64(
            acc[i * 2] ^ read64(secret, secret_at + i * 16),
            acc[i * 2 + 1] ^ read64(secret, secret_at + i * 16 + 8),
        ));
    }
    avalanche(result)
}

const INIT_ACC: [u64; 8] = [
    PRIME32_3, PRIME64_1, PRIME64_2, PRIME64_3, PRIME64_4, PRIME32_2, PRIME64_5, PRIME32_1,
];

/// The large-input state: eight accumulators and the secret they use.
#[derive(Clone)]
struct Long {
    acc: [u64; 8],
    secret: [u8; SECRET_LEN],
}

impl Long {
    fn new(seed: u64) -> Long {
        Long {
            acc: INIT_ACC,
            secret: derive_secret(seed),
        }
    }

    /// Accumulates one stripe with the secret at `secret_at`.
    #[inline(always)]
    fn accumulate(&mut self, stripe: &[u8], secret_at: usize) {
        self.accumulate_run(&stripe[..STRIPE], secret_at);
    }

    /// Accumulates consecutive stripes; stripe `k` uses the secret at `secret_at + 8k`.
    fn accumulate_run(&mut self, stripes: &[u8], secret_at: usize) {
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: AVX2 was just detected.
                unsafe { vector::accumulate_avx2(&mut self.acc, stripes, &self.secret, secret_at) };
            } else {
                // SAFETY: SSE2 is part of the x86-64 baseline, so every x86-64 CPU has it.
                unsafe { vector::accumulate_sse2(&mut self.acc, stripes, &self.secret, secret_at) };
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        accumulate_scalar(&mut self.acc, stripes, &self.secret, secret_at);
    }

    fn scramble(&mut self) {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: SSE2 is part of the x86-64 baseline, so every x86-64 CPU has it.
        unsafe {
            vector::scramble_sse2(&mut self.acc, &self.secret)
        };
        #[cfg(not(target_arch = "x86_64"))]
        scramble_scalar(&mut self.acc, &self.secret);
    }

    /// Accumulates stripe number `index` of the input (counted from 0), scrambling after the last stripe of each
    /// block. Only called for stripes that are known not to be the input's final stripe.
    fn stripe(&mut self, stripe: &[u8], index: u64) {
        let n = (index % STRIPES_PER_BLOCK as u64) as usize;
        self.accumulate(stripe, n * 8);
        if n == STRIPES_PER_BLOCK - 1 {
            self.scramble();
        }
    }

    fn final_merge(&self, init: u64, secret_at: usize) -> u64 {
        final_merge(&self.acc, &self.secret, init, secret_at)
    }

    fn finish64(&self, total: u64) -> u64 {
        self.final_merge(total.wrapping_mul(PRIME64_1), 11)
    }

    fn finish128(&self, total: u64) -> u128 {
        let low = self.final_merge(total.wrapping_mul(PRIME64_1), 11);
        let high = self.final_merge(!total.wrapping_mul(PRIME64_2), SECRET_LEN - 75);
        (u128::from(high) << 64) | u128::from(low)
    }
}

/// The accumulators after the large-input loop over `d` (more than 240 bytes), for the one-shot hashes: the
/// default secret is read in place when `seed` is 0 (no copy), and the whole loop runs in one kernel on the
/// widest vectors the CPU has.
fn long_acc(d: &[u8], seed: u64) -> ([u64; 8], Secret) {
    let secret = Secret::new(seed);
    let s = secret.bytes();
    #[cfg(target_arch = "x86_64")]
    let acc = if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 was just detected.
        unsafe { vector::long_avx2(d, s) }
    } else {
        // SAFETY: SSE2 is part of the x86-64 baseline, so every x86-64 CPU has it.
        unsafe { vector::long_sse2(d, s) }
    };
    #[cfg(not(target_arch = "x86_64"))]
    let acc = long_scalar(d, s);
    (acc, secret)
}

/// The large-input loop one 64-bit lane at a time: the reference the vector kernels are tested against, and the
/// kernel on CPUs other than x86_64.
#[cfg_attr(all(target_arch = "x86_64", not(test)), allow(dead_code))]
fn long_scalar(d: &[u8], s: &[u8; SECRET_LEN]) -> [u64; 8] {
    let mut acc = INIT_ACC;
    let normal = (d.len() - 1) / STRIPE;
    let blocks = normal / STRIPES_PER_BLOCK;
    for block in d[..blocks * BLOCK].as_chunks::<BLOCK>().0 {
        accumulate_scalar(&mut acc, block, s, 0);
        scramble_scalar(&mut acc, s);
    }
    let at = blocks * BLOCK;
    accumulate_scalar(
        &mut acc,
        &d[at..at + (normal % STRIPES_PER_BLOCK) * STRIPE],
        s,
        0,
    );
    accumulate_scalar(&mut acc, &d[d.len() - STRIPE..], s, SECRET_LEN - 71);
    acc
}

/// The secret of a one-shot hash: the default one, borrowed, for seed 0, or one derived from the seed.
enum Secret {
    Default,
    Derived([u8; SECRET_LEN]),
}

impl Secret {
    fn new(seed: u64) -> Secret {
        if seed == 0 {
            Secret::Default
        } else {
            Secret::Derived(derive_secret(seed))
        }
    }

    fn bytes(&self) -> &[u8; SECRET_LEN] {
        match self {
            Secret::Default => &DEFAULT_SECRET,
            Secret::Derived(s) => s,
        }
    }
}

/// The XXH3-64 hash of `data` with `seed` (`xxh3-64/1`).
pub fn xxh3_64(data: &[u8], seed: u64) -> u64 {
    match data.len() {
        0..=16 => xxh3_64_small(data, seed),
        17..=MIDSIZE_MAX => xxh3_64_mid(data, seed),
        n => {
            let (acc, secret) = long_acc(data, seed);
            final_merge(&acc, secret.bytes(), (n as u64).wrapping_mul(PRIME64_1), 11)
        }
    }
}

/// The XXH3-128 hash of `data` with `seed` (`xxh3-128/1`): `high64 << 64 | low64`, the value .NET's
/// `XxHash128.HashToUInt128` returns.
pub fn xxh3_128(data: &[u8], seed: u64) -> u128 {
    match data.len() {
        0..=16 => xxh3_128_small(data, seed),
        17..=MIDSIZE_MAX => xxh3_128_mid(data, seed),
        n => {
            let (acc, secret) = long_acc(data, seed);
            let (s, total) = (secret.bytes(), n as u64);
            let low = final_merge(&acc, s, total.wrapping_mul(PRIME64_1), 11);
            let high = final_merge(&acc, s, !total.wrapping_mul(PRIME64_2), SECRET_LEN - 75);
            (u128::from(high) << 64) | u128::from(low)
        }
    }
}

/// Size of the streaming buffer: four stripes, more than [`MIDSIZE_MAX`], so an input of 240 bytes or fewer is
/// always still whole in the buffer when the digest is taken.
const BUFFER: usize = 4 * STRIPE;

/// Streaming XXH3 (64- and 128-bit from the same state): `update` any number of times, then `digest64` or
/// `digest128`. Neither digest consumes the state.
#[derive(Clone)]
pub struct Xxh3 {
    seed: u64,
    long: Long,
    buffer: [u8; BUFFER],
    buffered: usize,
    /// The last stripe of input that has left the buffer, needed when the final stripe overlaps it.
    previous: [u8; STRIPE],
    stripes: u64,
    total: u64,
}

impl Xxh3 {
    pub fn new(seed: u64) -> Xxh3 {
        Xxh3 {
            seed,
            long: Long::new(seed),
            buffer: [0; BUFFER],
            buffered: 0,
            previous: [0; STRIPE],
            stripes: 0,
            total: 0,
        }
    }

    /// Adds `data`. Buffered stripes are processed only once more input has arrived after them, so the final
    /// stripe of the whole input (the one holding the last byte) is never processed as a normal stripe: that is
    /// how the specification's last-block rule treats it.
    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        while !data.is_empty() {
            if self.buffered == BUFFER {
                for k in 0..BUFFER / STRIPE {
                    let stripe: [u8; STRIPE] = self.buffer[k * STRIPE..(k + 1) * STRIPE]
                        .try_into()
                        .unwrap();
                    self.long.stripe(&stripe, self.stripes);
                    self.stripes += 1;
                }
                self.previous
                    .copy_from_slice(&self.buffer[BUFFER - STRIPE..]);
                self.buffered = 0;
            }
            let take = (BUFFER - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
        }
    }

    /// The final 64 bytes of the input and the number of complete normal stripes still in the buffer.
    fn finish_long(&self) -> Long {
        let mut long = self.long.clone();
        let normal = (self.buffered - 1) / STRIPE;
        for (k, index) in (0..normal).zip(self.stripes..) {
            long.stripe(&self.buffer[k * STRIPE..(k + 1) * STRIPE], index);
        }
        let mut last = [0u8; STRIPE];
        if self.buffered >= STRIPE {
            last.copy_from_slice(&self.buffer[self.buffered - STRIPE..self.buffered]);
        } else {
            let from_previous = STRIPE - self.buffered;
            last[..from_previous].copy_from_slice(&self.previous[self.buffered..]);
            last[from_previous..].copy_from_slice(&self.buffer[..self.buffered]);
        }
        long.accumulate(&last, SECRET_LEN - 71);
        long
    }

    pub fn digest64(&self) -> u64 {
        if self.total <= MIDSIZE_MAX as u64 {
            return xxh3_64(&self.buffer[..self.buffered], self.seed);
        }
        self.finish_long().finish64(self.total)
    }

    pub fn digest128(&self) -> u128 {
        if self.total <= MIDSIZE_MAX as u64 {
            return xxh3_128(&self.buffer[..self.buffered], self.seed);
        }
        self.finish_long().finish128(self.total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vectors::{Vector, shared_vectors};

    /// The one-shot long-input kernels (AVX2 when present, SSE2, scalar) agree at every length class: one block or
    /// less, block boundaries, and several blocks, with the default and a derived secret.
    #[test]
    fn the_long_input_kernels_agree() {
        crate::simd::compare::tests::check_kernel("xxhash: the long-input kernels agree", 4, |c| {
            let data = c.bytes(5000);
            let lens: Vec<usize> = if cfg!(miri) {
                vec![241, 1100]
            } else {
                (241..1100)
                    .chain([1024, 1025, 2047, 2048, 2049, 4999, 5000])
                    .collect()
            };
            for seed in [0u64, 0x9E37_79B9_7F4A_7C15] {
                let secret = derive_secret(seed);
                for &n in &lens {
                    let want = long_scalar(&data[..n], &secret);
                    #[cfg(all(target_arch = "x86_64", not(miri)))]
                    {
                        // SAFETY: SSE2 is part of the x86-64 baseline.
                        let sse2 = unsafe { vector::long_sse2(&data[..n], &secret) };
                        assert_eq!(sse2, want, "sse2 n={n}");
                        if std::arch::is_x86_feature_detected!("avx2") {
                            // SAFETY: AVX2 was just detected.
                            let avx2 = unsafe { vector::long_avx2(&data[..n], &secret) };
                            assert_eq!(avx2, want, "avx2 n={n}");
                        }
                    }
                    assert_eq!(long_acc(&data[..n], seed).0, want, "dispatched n={n}");
                }
            }
            Ok(())
        });
    }

    /// The SSE2 and AVX2 accumulate and scramble steps equal the scalar ones (the vector-file tests only reach the
    /// widest path this CPU has).
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn vector_steps_match_the_scalar_steps() {
        let mut x = 0x0123_4567_89AB_CDEFu64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..if cfg!(miri) { 3 } else { 200 } {
            let secret: [u8; SECRET_LEN] = std::array::from_fn(|_| next() as u8);
            let acc: [u64; 8] = std::array::from_fn(|_| next());
            let stripes = (next() % STRIPES_PER_BLOCK as u64 + 1) as usize;
            let data: Vec<u8> = (0..stripes * STRIPE).map(|_| next() as u8).collect();
            let at = (next() % (SECRET_LEN - STRIPE - 8 * (stripes - 1) + 1) as u64) as usize;
            let mut want = acc;
            accumulate_scalar(&mut want, &data, &secret, at);
            let mut sse = acc;
            // SAFETY: SSE2 is part of the x86-64 baseline.
            unsafe { vector::accumulate_sse2(&mut sse, &data, &secret, at) };
            assert_eq!(sse, want);
            if std::arch::is_x86_feature_detected!("avx2") {
                let mut avx = acc;
                // SAFETY: AVX2 was just detected.
                unsafe { vector::accumulate_avx2(&mut avx, &data, &secret, at) };
                assert_eq!(avx, want);
            }
            scramble_scalar(&mut want, &secret);
            // SAFETY: SSE2 is part of the x86-64 baseline.
            unsafe { vector::scramble_sse2(&mut sse, &secret) };
            assert_eq!(sse, want);
        }
    }

    #[test]
    fn every_line_of_the_shared_vector_file_matches() {
        let mut checked = [0usize; 3];
        for v in shared_vectors() {
            let Vector {
                algorithm,
                seed,
                input,
                output,
                ..
            } = &v;
            let ours = match algorithm.as_str() {
                "xxh64" => {
                    checked[0] += 1;
                    format!("{:016x}", xxh64(input, *seed))
                }
                "xxh3-64" => {
                    checked[1] += 1;
                    format!("{:016x}", xxh3_64(input, *seed))
                }
                "xxh3-128" => {
                    checked[2] += 1;
                    format!("{:032x}", xxh3_128(input, *seed))
                }
                _ => continue,
            };
            assert_eq!(&ours, output, "{}", v.line);
        }
        assert_eq!(checked, [268 * 4; 3]);
    }

    /// Every split point of every vector input, and byte-at-a-time feeding, give the one-shot value.
    #[test]
    fn streaming_matches_one_shot_for_every_split() {
        for v in shared_vectors() {
            if !v.algorithm.starts_with("xxh") || v.input.len() > 1100 {
                continue;
            }
            let d = &v.input;
            let step = if cfg!(miri) { 97 } else { 1 };
            for split in (0..=d.len()).step_by(step) {
                let (a, b) = d.split_at(split);
                match v.algorithm.as_str() {
                    "xxh64" => {
                        let mut h = Xxh64::new(v.seed);
                        h.update(a);
                        h.update(b);
                        assert_eq!(h.digest(), xxh64(d, v.seed), "{} split {split}", v.line);
                    }
                    "xxh3-64" | "xxh3-128" => {
                        let mut h = Xxh3::new(v.seed);
                        h.update(a);
                        h.update(b);
                        assert_eq!(h.digest64(), xxh3_64(d, v.seed), "{} split {split}", v.line);
                        assert_eq!(
                            h.digest128(),
                            xxh3_128(d, v.seed),
                            "{} split {split}",
                            v.line
                        );
                    }
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn byte_at_a_time_streaming_over_several_blocks() {
        crate::simd::compare::tests::check_kernel(
            "xxhash: byte-at-a-time streaming == one-shot",
            4,
            |c| {
                let data = c.bytes(5000);
                let lengths: &[usize] = if cfg!(miri) {
                    &[0, 241, 1100]
                } else {
                    &[0, 1, 240, 241, 256, 257, 1024, 1025, 4999, 5000]
                };
                for &n in lengths {
                    let mut a = Xxh3::new(7);
                    let mut b = Xxh64::new(7);
                    for byte in &data[..n] {
                        a.update(std::slice::from_ref(byte));
                        b.update(std::slice::from_ref(byte));
                    }
                    assert_eq!(a.digest64(), xxh3_64(&data[..n], 7), "{n}");
                    assert_eq!(a.digest128(), xxh3_128(&data[..n], 7), "{n}");
                    assert_eq!(b.digest(), xxh64(&data[..n], 7), "{n}");
                }
                Ok(())
            },
        );
    }
}
