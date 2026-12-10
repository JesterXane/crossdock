//! The DB 4 primitives (`crate::prims`): every hot path on each SIMD tier and size, and the hardware limits that
//! bound them (memory read bandwidth by buffer size, the `crc32` instruction's throughput). The cross-core
//! ping-pong limit runs its own two threads, so `crossdb-bench prims` measures it after the suite, outside the
//! harness.

use crate::harness::runner::Suite;
use crate::prims::{self, Case};

/// The suite at every size in [`prims::SIZES`].
pub fn suite() -> Suite {
    suite_with(&prims::SIZES, None)
}

/// The suite at `sizes`, keeping only the cases of `group` when given.
pub fn suite_with(sizes: &[(&'static str, usize)], group: Option<&str>) -> Suite {
    let cases: Vec<Case> = [
        prims::limit_cases(),
        prims::kernel_cases(sizes),
        prims::hash_cases(),
        prims::structure_cases(),
    ]
    .into_iter()
    .flatten()
    .filter(|c| group.is_none_or(|g| c.group == g))
    .collect();
    Suite {
        name: "prims",
        benchmarks: cases.into_iter().map(Case::into_benchmark).collect(),
    }
}
