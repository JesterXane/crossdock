//! One start of an instance, from its artifact to a launched init (JAM-727 decisions 9, 15, 17, 53, 62, 72, 80 and
//! 104), shared by `arch-run serve` and `arch-run record`. Linux only.
//!
//! In order, each step failing with the run API's error code for it (wiki ARCH-Run-API-Format, "Errors"):
//!
//! 1. open `<source>/artifacts/<unit>/<release>.cxa` and check its signature against the trusted keys
//!    (`artifact-missing`, `artifact-refused`);
//! 2. fill the node's store with every file the manifest lists, each checked by its hash (`files-missing`);
//! 3. check the volumes' host directories, and give each writable one to the instance's user (decision 53);
//! 4. build the root from store links (decision 72), make or reuse the cgroup with the manifest's limits, create the
//!    run log with its header (decision 80), and compile the seccomp filter for the runtime (decision 15) or the
//!    recording filter (decision 104);
//! 5. launch init (`spawn::launch`).
//!
//! Steps 3 to 5 fail as `start-failed`, naming the step. On any failure the root is deleted again.

use crate::api::{InstanceId, Secret, Volume};
use crate::cgroup::{Cgroup, Tree};
use crate::handoff::{Handoff, Insn, Net};
use crate::root;
use crate::runlog::{Header, Writer};
use crate::seccomp::{self, Arch};
use crate::slots::{GATEWAY, INNER_INTERFACE, host_interface};
use crate::spawn::{self, Launched, Spec};
use crate::state::id_hex;
use arch_artifact::manifest::{Manifest, Runtime};
use arch_artifact::signed;
use arch_artifact::store::Store;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The user and group the entry runs as inside its namespace (decision 52).
pub const ENTRY_ID: u32 = 1000;

/// The node's fixed settings, from `serve`'s or `record`'s flags.
#[derive(Debug)]
pub struct Node {
    /// The runner's own binary, which init is started from: `/proc/self/exe` in the daemon.
    pub exe: PathBuf,
    pub store: Store,
    pub source: Store,
    pub trusted: Vec<[u8; 32]>,
    pub state: PathBuf,
    pub tree: Tree,
    pub log_max_bytes: u64,
    /// The node's name, written in each run log's header.
    pub node: String,
}

/// Which filter the entry runs under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    /// The runtime's allow-list plus the manifest's extra calls (decision 15).
    Enforce,
    /// Every call stops for `arch-run record` (decisions 99 and 104).
    Record,
}

/// What one start needs besides the node.
#[derive(Debug)]
pub struct Request<'a> {
    pub id: InstanceId,
    pub unit: &'a str,
    pub release: &'a str,
    pub volumes: &'a [Volume],
    pub secrets: &'a [Secret],
    /// The run log's number: 1 for the first start, one more for each restart.
    pub start: u32,
    /// The slot the instance holds (decision 71); it names the host end of the veth pair (decision 69).
    pub slot: u32,
    pub uid_base: u32,
    pub address: [u8; 4],
    pub filter: Filter,
}

/// A start that failed, with its run API error code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartError {
    pub code: &'static str,
    pub message: String,
}

impl StartError {
    pub fn new(code: &'static str, message: impl Into<String>) -> StartError {
        StartError {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// A launched instance.
#[derive(Debug)]
pub struct Started {
    pub launched: Launched,
    pub cgroup: Cgroup,
    pub manifest: Manifest,
    pub root: PathBuf,
    pub log: PathBuf,
}

/// The allow-list profile of a runtime: its files are `seccomp/<profile>.<arch>.list` (decisions 100 and 122).
pub fn profile(r: Runtime) -> &'static str {
    match r {
        Runtime::DotnetSelfContained => "dotnet-self-contained",
        Runtime::StaticNative => "static-native",
    }
}

/// The checked-in allow-list of a runtime on an architecture, compiled in (decisions 73, 74 and 122).
pub fn allow_list(r: Runtime, arch: Arch) -> Vec<String> {
    seccomp::parse_list(match (r, arch) {
        (Runtime::DotnetSelfContained, Arch::X86_64) => {
            include_str!("../seccomp/dotnet-self-contained.x86_64.list")
        }
        (Runtime::DotnetSelfContained, Arch::Aarch64) => {
            include_str!("../seccomp/dotnet-self-contained.aarch64.list")
        }
        (Runtime::StaticNative, Arch::X86_64) => {
            include_str!("../seccomp/static-native.x86_64.list")
        }
        (Runtime::StaticNative, Arch::Aarch64) => {
            include_str!("../seccomp/static-native.aarch64.list")
        }
    })
}

/// The recording filter: one instruction that stops every call for the listener (`SECCOMP_RET_USER_NOTIF`,
/// `linux/seccomp.h`). The recorder reads each call's architecture and number from the notification.
pub fn recording_filter() -> Vec<Insn> {
    vec![Insn {
        code: 0x06,
        jt: 0,
        jf: 0,
        k: crossdb_sys::isolation::SECCOMP_RET_USER_NOTIF,
    }]
}

/// The enforcing filter for a manifest on this machine's architecture.
pub fn enforcing_filter(m: &Manifest) -> Result<Vec<Insn>, String> {
    let arch = Arch::native().ok_or("this architecture has no system call table")?;
    let list = allow_list(m.runtime, arch);
    if list.is_empty() {
        return Err(format!(
            "the {} allow-list for {} (seccomp/{}.{}.list) has no calls yet: record it with `arch-run record` on \
             that architecture and review it (decision 98)",
            profile(m.runtime),
            arch.name(),
            profile(m.runtime),
            arch.name()
        ));
    }
    seccomp::compile(
        arch,
        list.iter()
            .map(String::as_str)
            .chain(m.extra_syscalls.iter().map(|s| s.name.as_str())),
    )
}

/// Steps 1 and 2: the verified manifest, with every file in the store.
pub fn open_artifact(node: &Node, unit: &str, release: &str) -> Result<Manifest, StartError> {
    let path = node.source.artifact_path(unit, release);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(StartError::new(
                "artifact-missing",
                format!("{} does not exist", path.display()),
            ));
        }
        Err(e) => {
            return Err(StartError::new(
                "artifact-missing",
                format!("{}: {e}", path.display()),
            ));
        }
    };
    let m = signed::open(&bytes, &node.trusted)
        .map_err(|e| StartError::new("artifact-refused", format!("{}: {e}", e.code())))?
        .manifest;
    if m.unit != unit || m.release != release {
        return Err(StartError::new(
            "artifact-refused",
            format!(
                "bad-entry: {} holds unit {} release {}",
                path.display(),
                m.unit,
                m.release
            ),
        ));
    }
    node.store
        .fill_from(&node.source, &m)
        .map_err(|e| StartError::new("files-missing", e.to_string()))?;
    Ok(m)
}

/// Step 3: each host directory exists, and each writable one belongs to the instance's user, mode 0700.
fn prepare_volumes(volumes: &[Volume], uid_base: u32) -> io::Result<()> {
    let owner = uid_base + ENTRY_ID;
    for v in volumes {
        let md = fs::metadata(&v.host)
            .map_err(|e| io::Error::new(e.kind(), format!("volume {}: {e}", v.host)))?;
        if !md.is_dir() {
            return Err(io::Error::other(format!(
                "volume {} is not a directory",
                v.host
            )));
        }
        if !v.read_only {
            std::os::unix::fs::chown(&v.host, Some(owner), Some(owner))
                .map_err(|e| io::Error::new(e.kind(), format!("volume {}: chown: {e}", v.host)))?;
            fs::set_permissions(&v.host, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

fn failed(step: &str) -> impl Fn(io::Error) -> StartError + '_ {
    move |e| StartError::new("start-failed", format!("{step}: {e}"))
}

/// Starts one instance. The manifest comes from [`open_artifact`], so a caller can refuse a bad artifact before it
/// holds a slot.
pub fn start(node: &Node, r: &Request<'_>, m: Manifest) -> Result<Started, StartError> {
    let filter = match r.filter {
        Filter::Enforce => enforcing_filter(&m)
            .map_err(|e| StartError::new("start-failed", format!("seccomp: {e}")))?,
        Filter::Record => recording_filter(),
    };
    prepare_volumes(r.volumes, r.uid_base).map_err(failed("volumes"))?;
    let hex = id_hex(&r.id);
    let root_dir = root::dir(&node.state, &hex);
    let mounts: Vec<&str> = r.volumes.iter().map(|v| v.mount.as_str()).collect();
    let result = (|| {
        root::build(&node.store, &m, &root_dir, &mounts).map_err(failed("root"))?;
        let cgroup = node
            .tree
            .create(&r.id, &m.resources)
            .map_err(failed("cgroup"))?;
        let log = spawn::log_path(&node.state, &r.id, r.start);
        if let Some(dir) = log.parent() {
            fs::create_dir_all(dir).map_err(failed("run log"))?;
        }
        let header = Header {
            instance: r.id,
            start: r.start,
            unit: r.unit.to_string(),
            release: r.release.to_string(),
            node: node.node.clone(),
        };
        let file = Writer::create_file(&log, &header).map_err(failed("run log"))?;
        let handoff = Handoff {
            hostname: r.unit.to_string(),
            root: root_dir.to_string_lossy().into_owned(),
            volumes: r.volumes.to_vec(),
            secrets: r.secrets.to_vec(),
            entry: m.entry.clone(),
            args: m.args.clone(),
            env: m.env.clone(),
            uid: ENTRY_ID,
            gid: ENTRY_ID,
            net: Some(Net {
                interface: INNER_INTERFACE.into(),
                address: r.address,
                prefix: 32,
                gateway: GATEWAY,
            }),
            seccomp: filter,
            record: r.filter == Filter::Record,
            log_max_bytes: node.log_max_bytes,
        };
        let launched = spawn::launch(Spec {
            id: r.id,
            exe: node.exe.clone(),
            uid_base: r.uid_base,
            address: r.address,
            host_interface: host_interface(r.slot),
            handoff,
            log: file,
            cgroup: &cgroup,
        })
        .map_err(failed("launch"))?;
        Ok((launched, cgroup, log))
    })();
    match result {
        Ok((launched, cgroup, log)) => Ok(Started {
            launched,
            cgroup,
            manifest: m,
            root: root_dir,
            log,
        }),
        Err(e) => {
            let _ = root::remove(&root_dir);
            Err(e)
        }
    }
}

/// Deletes what a start left once its run has ended: the root (decision 72) and the host end of the veth pair.
pub fn clean_up_run(state: &Path, id: &InstanceId, slot: u32) -> io::Result<()> {
    let hex = id_hex(id);
    root::remove(&root::dir(state, &hex))?;
    spawn::remove_host_link(&host_interface(slot))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_name_exists_in_its_architectures_table() {
        for r in [Runtime::DotnetSelfContained, Runtime::StaticNative] {
            for arch in seccomp::ARCHES {
                let list = allow_list(r, arch);
                if let Err(e) = seccomp::compile(arch, list.iter().map(String::as_str)) {
                    panic!("{}.{}: {e}", profile(r), arch.name());
                }
            }
        }
    }

    #[test]
    fn the_recording_filter_stops_every_call_for_the_listener() {
        let f = recording_filter();
        for nr in [0, 39, 59, 435] {
            assert_eq!(
                seccomp::evaluate(&f, Arch::X86_64.audit(), nr),
                Ok(crossdb_sys::isolation::SECCOMP_RET_USER_NOTIF)
            );
        }
    }
}
