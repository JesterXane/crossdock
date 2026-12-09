//! CrossDB platform: std-only crypto primitives (DB 102, JAM-829).
//!
//! Layer: platform. The first slice, SHA-512 and Ed25519, was built for ARCH 59 (JAM-727), whose process runner signs
//! and checks artifacts with them. CLAUDE.md rule 19 applies to everything here: each primitive implements a published
//! standard, passes that standard's official vectors, and is fuzzed nightly against a reference implementation.
#![forbid(unsafe_code)]

pub mod ed25519;
mod field;
mod scalar;
pub mod sha512;
