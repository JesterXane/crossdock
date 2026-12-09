//! `arch-fuzz`: fuzz targets for ARCH's parsers (rules 13 and 19), one module per target under `src/targets/`, named in
//! `[workspace.metadata.policy] fuzz-targets` and in `arch/formats.txt`.
//!
//! Until DB 6 (JAM-733) ships `crossdb-fuzz`'s reusable driver, each target is a [`Target`] of the same shape as
//! `crossdb_fuzz::Target`, and `tests/mutate.rs` drives it with a seeded, standard-library mutator over the golden
//! files. When DB 6 merges, this crate depends on `crossdb-fuzz` by path (`path-workspaces = ["../crossdb"]`) and
//! gains its coverage-guided binary.
#![forbid(unsafe_code)]

pub mod targets;

/// A fuzz target: `run` must never panic, hang or grow memory without bound on any input.
pub struct Target {
    pub name: &'static str,
    pub run: fn(&[u8]),
    /// Whether the format accepts the input, so a driver can report how many inputs reached the accepting path.
    pub accepts: fn(&[u8]) -> bool,
    /// Byte strings a mutator should splice in: the format's keywords and punctuation.
    pub dictionary: &'static [&'static [u8]],
    /// Well-formed values of the format's types, which a mutator may put in place of a value.
    pub values: &'static [&'static [u8]],
    /// Inputs longer than this are not generated.
    pub max_len: usize,
}
