//! Spike JAM-942 (CLAUDE.md rule 18): how `crossdb-unicode` stores per-code-point properties.
//!
//! - [`props`]: the property values every design stores, built from the pinned Unicode 18.0.0 data.
//! - [`designs`]: the proven design (our CodePointTrie, ICU's layout), the candidates, and the flat-array limit,
//!   behind one interface ([`designs::Table`], [`designs::Design`]).
//! - [`corpus`]: the seeded benchmark corpora from CLDR 49's exemplar characters.
//!
//! The benchmark itself, with the ICU4C and ICU4X rivals, is `benchmarks/crossdb-unicode-rivals`. The differential
//! tests (`tests/differential.rs`) check every design against the flat values for every code point.
#![forbid(unsafe_code)]

pub mod corpus;
pub mod designs;
pub mod props;
