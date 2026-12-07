//! CrossDB platform: primitives, hashing, SIMD, varints and memory reclamation.
//!
//! Layer: platform. Built so far: [`crc32c`] (DB 2, JAM-729); [`rng`], the seeded generators of the deterministic
//! runtime, and [`spsc`], the cross-core message ring (DB 3, JAM-730); [`xxhash`] (DB 4, JAM-731).

pub mod arena;
pub mod bitpack;
pub mod bitset;
pub mod crc32c;
pub mod epoch;
pub mod rng;
pub mod simd;
pub mod siphash;
pub mod spsc;
pub mod varint;
#[cfg(test)]
mod vectors;
pub mod xxhash;
