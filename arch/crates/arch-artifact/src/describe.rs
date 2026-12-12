//! A manifest's settings from a service descriptor's `run:` section (format 3; decision 34). The unit is the
//! descriptor's name; durations become microseconds; env, ports and extra syscalls are sorted as the manifest needs.

use crate::manifest::{ExtraSyscall, Manifest, Protocol, Resources, Runtime};
use arch_catalog_model::{PortProtocol, ServiceDescriptor};

/// Everything but the file list, which [`crate::build::from_dir`] fills in. `None` if the descriptor has no `run:`.
pub fn spec(d: &ServiceDescriptor, release: &str) -> Option<Manifest> {
    let r = d.run.as_ref()?;
    let mut env = r.env.clone();
    env.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut ports: Vec<(Protocol, u16)> = r
        .ports
        .iter()
        .map(|(p, n)| {
            let p = match p {
                PortProtocol::Tcp => Protocol::Tcp,
                PortProtocol::Udp => Protocol::Udp,
            };
            (p, *n)
        })
        .collect();
    ports.sort();
    let mut extra_syscalls: Vec<ExtraSyscall> = r
        .syscalls
        .iter()
        .map(|(name, reason)| ExtraSyscall {
            name: name.clone(),
            reason: reason.clone(),
        })
        .collect();
    extra_syscalls.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    Some(Manifest {
        unit: d.name.name.clone(),
        release: release.to_string(),
        runtime: match r.runtime {
            arch_catalog_model::Runtime::DotnetSelfContained => Runtime::DotnetSelfContained,
            arch_catalog_model::Runtime::StaticNative => Runtime::StaticNative,
        },
        entry: r.entry.clone(),
        args: r.args.clone(),
        env,
        resources: Resources {
            cpu_weight: r.cpu_weight,
            // A duration is at most 3,600,000 ms, so 3.6e9 microseconds, which fits a u32.
            cpu_quota_us: r.cpu_quota.map_or(0, |q| q.0 * 1000),
            cpu_period_us: r.cpu_period.0 * 1000,
            memory_max: r.memory_bytes,
            io_weight: r.io_weight,
            pids_max: r.pids,
        },
        ports,
        identity: r.identity.clone(),
        extra_syscalls,
        files: Vec::new(),
    })
}
