//! Every fuzz target of the ARCH workspace.

pub mod service_descriptor;

/// All targets, for a driver.
pub const ALL: &[&crate::Target] = &[&service_descriptor::TARGET];
