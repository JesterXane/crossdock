//! What a fuzz target is (DB 6, JAM-733).
//!
//! A target is plain data with function pointers, so the engine stays free of generics: engine code is compiled once,
//! in this library, which the fuzz build leaves uninstrumented. Only the target functions (in the `crossdb-fuzz`
//! binary, `src/targets/`) and the code they call are instrumented, so the engine's own branches never show up as
//! coverage.

use crate::mutate::Layout;

/// One fuzz target.
#[derive(Clone, Copy)]
pub struct Target {
    /// The name used on the command line, in `formats.txt` and for `corpus/<name>/` and `regressions/<name>/`.
    pub name: &'static str,
    /// Runs one input. It panics (or aborts) on a bug, and returns normally for every input the code handles,
    /// including the ones it rightly rejects.
    pub run: fn(&[u8]),
    /// Byte strings worth inserting (magic numbers, keywords).
    pub dictionary: &'static [&'static [u8]],
    /// The format's layout, for spec-driven mutation.
    pub layout: Option<Layout>,
    /// Starting inputs (for example the format's golden files), used besides the committed corpus.
    pub seeds: fn() -> Vec<Vec<u8>>,
    /// The longest input the mutator makes.
    pub max_len: usize,
}

/// No starting inputs.
pub fn no_seeds() -> Vec<Vec<u8>> {
    Vec::new()
}
