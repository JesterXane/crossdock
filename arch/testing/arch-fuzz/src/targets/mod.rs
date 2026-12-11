//! Every fuzz target of the ARCH workspace.

pub mod artifact;
pub mod msbuild_references;
pub mod run_api;
pub mod run_log;
pub mod run_state;
pub mod service_descriptor;

/// All targets, for a driver.
pub const ALL: &[&crate::Target] = &[
    &service_descriptor::TARGET,
    &msbuild_references::TARGET,
    &artifact::TARGET,
    &run_api::TARGET,
    &run_log::TARGET,
    &run_state::TARGET,
];
