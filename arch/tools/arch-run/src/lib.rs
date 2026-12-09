//! `arch-run`: Crossdock's process runner (ARCH 59, JAM-727). It starts signed artifacts (wiki ARCH-Artifact-Format)
//! in their own Linux namespaces and cgroups, and takes its orders over a local socket (wiki ARCH-Run-API-Format).
//!
//! - [`api`]: the run API's frames and messages, format 1.
//! - [`cgroup`]: cgroup v2 limits and counters for instances, in the runner's delegated subtree.
//! - [`runlog`]: the run log, format 1 (wiki ARCH-Run-Log-Format).
#![forbid(unsafe_code)]

pub mod api;
pub mod cgroup;
pub mod runlog;
