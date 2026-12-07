//! CrossDB platform: primitives, hashing, SIMD, varints and memory reclamation.
//!
//! Layer: platform. Built so far: [`crc32c`] (DB 2, JAM-729); [`rng`], the seeded generators of the deterministic
//! runtime, and [`spsc`], the cross-core message ring (DB 3, JAM-730). Varints, SIMD helpers and memory reclamation
//! are planned for DB 4.

pub mod crc32c;
pub mod rng;
pub mod spsc;
