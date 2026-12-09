//! Every CrossDB benchmark suite (DB 9, JAM-736; proof decision 22a). A suite lives here, in its own file, even
//! when it measures another crate's code; crossdb-bench depends on the crates it measures. Each file exports
//! `pub fn suite() -> Suite`; [`all`] lists the suites that run by default (and nightly), [`on_demand`] those that
//! run only when named.

use crate::harness::runner::Suite;

pub mod format;
pub mod harness;
pub mod mvcc;
pub mod prims;
pub mod randread;

/// A suite's constructor.
pub type SuiteFn = fn() -> Suite;

/// Every suite, by name.
pub fn all() -> Vec<(&'static str, SuiteFn)> {
    vec![
        ("harness", harness::suite),
        ("prims", prims::suite),
        ("format", format::suite),
        ("randread", randread::suite),
        ("mvcc-nightly", mvcc::nightly),
    ]
}

/// Suites that run only when named (`--suite <name>`), never by default or in the nightly: too long for it.
pub fn on_demand() -> Vec<(&'static str, SuiteFn)> {
    vec![("mvcc", mvcc::suite)]
}

/// The suites whose names are in `only`, or every suite when `only` is empty. Unknown names are returned as
/// errors.
pub fn select(only: &[String]) -> Result<Vec<Suite>, String> {
    if only.is_empty() {
        return Ok(all().into_iter().map(|(_, f)| f()).collect());
    }
    let all: Vec<_> = all().into_iter().chain(on_demand()).collect();
    only.iter()
        .map(|n| {
            all.iter()
                .find(|(name, _)| name == n)
                .map(|(_, f)| f())
                .ok_or_else(|| {
                    let names: Vec<_> = all.iter().map(|(n, _)| *n).collect();
                    format!("no suite named {n:?}; suites: {}", names.join(", "))
                })
        })
        .collect()
}
