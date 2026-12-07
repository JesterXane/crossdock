//! CrossDB platform: primitives, hashing, SIMD, varints and memory reclamation.
//!
//! Layer: platform. Built so far: [`crc32c`] (DB 2, JAM-729). Varints, SIMD helpers and memory reclamation are
//! planned for DB 4.

pub mod crc32c;
