//! CrossDB platform: primitives, hashing, SIMD, varints and memory reclamation.
//!
//! Layer: platform. Built so far:
//!
//! - DB 2 (JAM-729): [`crc32c`], first version;
//! - DB 3 (JAM-730): [`rng`], the seeded generators of the deterministic runtime, and [`spsc`], the cross-core
//!   message ring;
//! - DB 4 (JAM-731): [`crc32c`] fused with carry-less folding, [`xxhash`] (XXH64, XXH3-64, XXH3-128), [`siphash`]
//!   (SipHash-c-d), [`varint`] (LEB128 and zigzag), [`bitpack`] (the FastLanes and sequential layouts), [`simd`]
//!   (compare, BETWEEN, selection vectors, filters, gather, prefix sums, with measured per-kernel dispatch),
//!   [`bitset`] (with a rank9 rank/select index), [`arena`] (a bump arena) and [`epoch`] (epoch-based memory
//!   reclamation);
//! - DB 10 (JAM-737): [`format`], the format policy's shared framing (file and page prefixes, checksum slots,
//!   write epochs, version dispatch and per-format counters);
//! - DB 18 (JAM-745): [`libm`], the elementary functions on `f64` (fdlibm's algorithms), the same bits on every
//!   platform.
//!
//! The formats these define are on the wiki page CrossDB-Storage-Format (rule 14).

pub mod arena;
pub mod bitpack;
pub mod bitset;
pub mod crc32c;
pub mod diag;
pub mod epoch;
pub mod format;
pub mod libm;
pub mod rng;
pub mod simd;
pub mod siphash;
pub mod spsc;
pub mod varint;
#[cfg(test)]
mod vectors;
pub mod xxhash;
