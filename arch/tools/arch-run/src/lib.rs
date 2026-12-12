//! `arch-run`: Crossdock's process runner (ARCH 59, JAM-727). It starts signed artifacts (wiki ARCH-Artifact-Format)
//! in their own Linux namespaces and cgroups, and takes its orders over a local socket (wiki ARCH-Run-API-Format).
//!
//! - [`api`]: the run API's frames and messages, format 1.
//! - [`client`] (Unix): the client commands `start`, `stop`, `restart`, `status`, `watch` and `remove`.
//! - [`cgroup`]: cgroup v2 limits and counters for instances, in the delegated subtree of `arch-run-instances.service`.
//! - [`iosupport`]: whether the kernel applies `io.weight` on the devices instances write to (decisions 88 and 89).
//! - [`flags`]: the command-line flags of `arch-run`'s commands.
//! - [`metrics`]: the runner's own metrics, written as OpenMetrics text (decisions 102, 106 and 107).
//! - [`handoff`]: what the runner tells an instance's init stage, and the status init reports back.
//! - [`init`] (Linux): the init stage, PID 1 of an instance's namespaces.
//! - [`recorder`] (Linux): the `arch-run record` command.
//! - [`root`]: an instance's root directory, built from store links.
//! - [`rtnl`]: rtnetlink requests for routed veth networking.
//! - [`record`]: what `arch-run record` writes and prints from the calls it saw (decisions 73 and 98).
//! - [`seccomp`]: the system call allow-list compiler.
//! - [`secrets`]: instances' secrets, kept in a memory-only tmpfs across a runner restart.
//! - [`serve`] (Linux): the runner daemon, `arch-run serve`.
//! - [`start`] (Linux): one start of an instance from its artifact, shared by `serve` and `record`.
//! - [`spawn`] (Linux): starting an instance's init stage in its namespaces, cgroup and network, and stopping it.
//! - [`slots`]: instance slots, host uid ranges, addresses and interface names.
//! - [`runlog`]: the run log, format 1 (wiki ARCH-Run-Log-Format).
//! - [`logcmd`]: `arch-run log`, which prints an instance's run logs (decision 129).
//! - [`state`]: the per-instance state file, format 1 (wiki ARCH-Run-State-Format).
#![forbid(unsafe_code)]

pub mod api;
pub mod cgroup;
#[cfg(unix)]
pub mod client;
pub mod flags;
pub mod handoff;
#[cfg(target_os = "linux")]
pub mod init;
pub mod iosupport;
pub mod logcmd;
pub mod metrics;
pub mod record;
#[cfg(target_os = "linux")]
pub mod recorder;
pub mod root;
pub mod rtnl;
pub mod runlog;
pub mod seccomp;
pub mod secrets;
#[cfg(target_os = "linux")]
pub mod serve;
pub mod slots;
#[cfg(target_os = "linux")]
pub mod spawn;
#[cfg(target_os = "linux")]
pub mod start;
pub mod state;
