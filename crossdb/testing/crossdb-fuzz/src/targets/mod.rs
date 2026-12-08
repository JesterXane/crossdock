//! The fuzz targets: one module per format or parser under test. Every target is registered in [`ALL`].

pub mod planted;
pub mod selftest;

use crossdb_fuzz::Target;

/// Every target. `list` shows them in this order, except the self-test targets.
pub const ALL: &[Target] = &[
    planted::TARGET,
    selftest::HANG,
    selftest::OOM,
    selftest::ABORT,
];
