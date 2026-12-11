//! cgroup v2 limits for instances (JAM-727 decisions 13, 59, 60 and 61). cgroup v2 is a file system, so this module is
//! plain file I/O: each setting is a file in a cgroup's directory (kernel documentation `admin-guide/cgroup-v2.rst`).
//!
//! The runner's subtree is the cgroup systemd delegated to its service (`Delegate=yes`, systemd.resource-control).
//! The unit also sets `DelegateSubgroup=runner` (systemd 254 and later; decision 128), so systemd starts the runner in
//! `runner/` every time: once controllers are enabled for the delegated cgroup's children, the kernel refuses processes
//! in it, so a runner restarted beside surviving instances (`KillMode=process`) could not be placed there.
//!
//! ```text
//! <delegated>/                cgroup.subtree_control = +cpu +io +memory +pids
//!   runner/                   the runner's own processes (cgroup v2 allows no processes in a cgroup that has
//!                             controllers enabled for its children: "no internal process" rule)
//!   instances/                cgroup.subtree_control = +cpu +io +memory +pids
//!     <instance id>/          one per instance: its limits, its counters, cgroup.kill
//! ```

use crate::api::InstanceId;
use arch_artifact::manifest::Resources;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The controllers every instance is limited by.
pub const CONTROLLERS: [&str; 4] = ["cpu", "io", "memory", "pids"];
const ENABLE: &str = "+cpu +io +memory +pids";

fn other(msg: String) -> io::Error {
    io::Error::other(msg)
}

fn write(path: &Path, value: &str) -> io::Result<()> {
    fs::write(path, value).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("{}: writing {value:?}: {e}", path.display()),
        )
    })
}

/// The cgroup v2 path in `/proc/self/cgroup` text: the `0::<path>` line (`man 7 cgroups`, "/proc/[pid]/cgroup").
pub fn own_path(proc_self_cgroup: &str) -> io::Result<String> {
    proc_self_cgroup
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .filter(|p| p.starts_with('/') && !p.split('/').any(|c| c == ".."))
        .map(str::to_string)
        .ok_or_else(|| other("no cgroup v2 line (`0::/...`) in /proc/self/cgroup: is the unified hierarchy mounted?".into()))
}

/// The delegated cgroup for the runner's own cgroup path: its parent if the runner is already in `runner/`
/// (`DelegateSubgroup=runner`, decision 128), else the path itself.
pub fn delegated_root(own: &str) -> String {
    match own.strip_suffix("/runner") {
        Some(parent) if !parent.is_empty() => parent.to_string(),
        _ => own.to_string(),
    }
}

/// The runner's delegated subtree.
#[derive(Debug)]
pub struct Tree {
    root: PathBuf,
}

impl Tree {
    /// Takes over the delegated cgroup at `mount` + the `0::` path of `proc_self_cgroup`: moves every process in it
    /// into `runner/`, enables the controllers for the children, and makes `instances/`. Fails, so the runner stops,
    /// if a controller is not available there (decision 59).
    /// A runner already in a leaf named `runner` (`DelegateSubgroup=runner`, decision 128) takes its parent.
    pub fn adopt(mount: &Path, proc_self_cgroup: &str) -> io::Result<Tree> {
        let rel = delegated_root(&own_path(proc_self_cgroup)?);
        let mut root = mount.to_path_buf();
        root.extend(rel.split('/').filter(|c| !c.is_empty()));
        Tree::adopt_at(root)
    }

    /// As [`Tree::adopt`], with the delegated cgroup's directory given.
    pub fn adopt_at(root: PathBuf) -> io::Result<Tree> {
        let available = fs::read_to_string(root.join("cgroup.controllers")).map_err(|e| {
            other(format!(
                "{}: {e}: not a cgroup v2 directory",
                root.display()
            ))
        })?;
        let have: Vec<&str> = available.split_whitespace().collect();
        let missing: Vec<&str> = CONTROLLERS
            .iter()
            .copied()
            .filter(|c| !have.contains(c))
            .collect();
        if !missing.is_empty() {
            return Err(other(format!(
                "{}: controllers {missing:?} are not available; the runner's systemd unit needs Delegate=yes",
                root.display()
            )));
        }
        let runner = root.join("runner");
        fs::create_dir_all(&runner)?;
        // Move every process out of the delegated cgroup first: controllers can't be enabled for children while it
        // holds processes. Writing a PID to cgroup.procs moves the whole process.
        let procs = fs::read_to_string(root.join("cgroup.procs"))?;
        for pid in procs.split_whitespace() {
            write(&runner.join("cgroup.procs"), pid)?;
        }
        write(&root.join("cgroup.subtree_control"), ENABLE)?;
        let instances = root.join("instances");
        fs::create_dir_all(&instances)?;
        write(&instances.join("cgroup.subtree_control"), ENABLE)?;
        Ok(Tree { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory of an instance's cgroup.
    pub fn dir(&self, id: &InstanceId) -> PathBuf {
        self.root
            .join("instances")
            .join(arch_artifact::signed::hex(id))
    }

    /// Makes an instance's cgroup with its limits. An existing directory, left by a start that failed, is reused
    /// once it is empty.
    pub fn create(&self, id: &InstanceId, r: &Resources) -> io::Result<Cgroup> {
        let dir = self.dir(id);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let cg = Cgroup { dir };
        cg.apply(r)?;
        Ok(cg)
    }

    /// The cgroup of an existing instance, for a runner that restarted.
    pub fn open(&self, id: &InstanceId) -> Option<Cgroup> {
        let dir = self.dir(id);
        dir.is_dir().then_some(Cgroup { dir })
    }
}

/// The values written for `r`, as (file, value) pairs in the order written.
pub fn settings(r: &Resources) -> Vec<(&'static str, String)> {
    let quota = if r.cpu_quota_us == 0 {
        "max".to_string()
    } else {
        r.cpu_quota_us.to_string()
    };
    vec![
        ("cpu.weight", r.cpu_weight.to_string()),
        ("cpu.max", format!("{quota} {}", r.cpu_period_us)),
        ("memory.max", r.memory_max.to_string()),
        // Decision 60: no swap, so memory.max is a hard limit on RAM.
        ("memory.swap.max", "0".into()),
        // Decision 61: an OOM kill takes the whole instance.
        ("memory.oom.group", "1".into()),
        ("io.weight", format!("default {}", r.io_weight)),
        ("pids.max", r.pids_max.to_string()),
    ]
}

/// One instance's cgroup.
#[derive(Debug)]
pub struct Cgroup {
    dir: PathBuf,
}

/// Reads `key value` lines (the flat-keyed files `memory.events`, `cpu.stat`, `cgroup.events`).
fn keyed(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(' ')?;
        (k == key).then(|| v.trim().parse().ok()).flatten()
    })
}

impl Cgroup {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn read_key(&self, file: &str, key: &str) -> io::Result<u64> {
        let p = self.dir.join(file);
        let text = fs::read_to_string(&p)?;
        keyed(&text, key).ok_or_else(|| other(format!("{}: no {key}", p.display())))
    }

    /// Writes the limits (see [`settings`]).
    pub fn apply(&self, r: &Resources) -> io::Result<()> {
        for (file, value) in settings(r) {
            write(&self.dir.join(file), &value)?;
        }
        Ok(())
    }

    /// Moves a process (all its threads) into this cgroup.
    pub fn add(&self, pid: u32) -> io::Result<()> {
        write(&self.dir.join("cgroup.procs"), &pid.to_string())
    }

    /// How many processes the kernel's OOM killer has killed here (`memory.events`, `oom_kill`).
    pub fn oom_kills(&self) -> io::Result<u64> {
        self.read_key("memory.events", "oom_kill")
    }

    /// Whether any process is still in the cgroup (`cgroup.events`, `populated`).
    pub fn populated(&self) -> io::Result<bool> {
        Ok(self.read_key("cgroup.events", "populated")? != 0)
    }

    /// Memory in use, in bytes (`memory.current`).
    pub fn memory_current(&self) -> io::Result<u64> {
        let p = self.dir.join("memory.current");
        fs::read_to_string(&p)?
            .trim()
            .parse()
            .map_err(|_| other(format!("{}: not a number", p.display())))
    }

    /// CPU time used, in microseconds (`cpu.stat`, `usage_usec`).
    pub fn cpu_usage_us(&self) -> io::Result<u64> {
        self.read_key("cpu.stat", "usage_usec")
    }

    /// The processes in the cgroup (`cgroup.procs`), as host pids.
    pub fn procs(&self) -> io::Result<Vec<u32>> {
        let p = self.dir.join("cgroup.procs");
        fs::read_to_string(&p)?
            .lines()
            .map(|l| {
                l.trim()
                    .parse()
                    .map_err(|_| other(format!("{}: not a pid list", p.display())))
            })
            .collect()
    }

    /// Freezes (`true`) or thaws the cgroup (`cgroup.freeze`). Freezing is asynchronous; [`Cgroup::frozen`] says
    /// when every process has stopped (`cgroup.events`, `frozen`). SIGKILL still ends a frozen process.
    pub fn set_frozen(&self, frozen: bool) -> io::Result<()> {
        write(
            &self.dir.join("cgroup.freeze"),
            if frozen { "1" } else { "0" },
        )
    }

    pub fn frozen(&self) -> io::Result<bool> {
        Ok(self.read_key("cgroup.events", "frozen")? != 0)
    }

    /// Kills every process in the cgroup at once with SIGKILL (`cgroup.kill`, Linux 5.14).
    pub fn kill(&self) -> io::Result<()> {
        write(&self.dir.join("cgroup.kill"), "1")
    }

    /// Removes the cgroup. It must hold no process (the kernel refuses with EBUSY otherwise).
    pub fn remove(self) -> io::Result<()> {
        fs::remove_dir(&self.dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res() -> Resources {
        Resources {
            cpu_weight: 100,
            cpu_quota_us: 0,
            cpu_period_us: 100_000,
            memory_max: 256 << 20,
            io_weight: 100,
            pids_max: 64,
        }
    }

    #[test]
    fn the_cgroup_v2_line_is_found_and_checked() {
        let text = "12:cpuset:/\n0::/system.slice/arch-run.service\n";
        assert_eq!(own_path(text).unwrap(), "/system.slice/arch-run.service");
        assert!(own_path("1:name=systemd:/x\n").is_err());
        assert!(own_path("0::relative\n").is_err());
        assert!(own_path("0::/a/../b\n").is_err());
    }

    #[test]
    fn a_runner_started_in_its_runner_leaf_takes_the_parent() {
        let unit = "/system.slice/arch-run.service";
        assert_eq!(delegated_root(&format!("{unit}/runner")), unit);
        assert_eq!(delegated_root(unit), unit);
        assert_eq!(delegated_root("/runner"), "/runner");
        assert_eq!(delegated_root("/a/runners"), "/a/runners");
    }

    #[test]
    fn settings_follow_the_manifest_and_decisions_60_and_61() {
        let mut r = res();
        let s = settings(&r);
        assert_eq!(s[1], ("cpu.max", "max 100000".to_string()));
        assert!(s.contains(&("memory.swap.max", "0".to_string())));
        assert!(s.contains(&("memory.oom.group", "1".to_string())));
        assert!(s.contains(&("io.weight", "default 100".to_string())));
        r.cpu_quota_us = 50_000;
        assert_eq!(settings(&r)[1], ("cpu.max", "50000 100000".to_string()));
    }

    #[test]
    fn keyed_files_are_read_by_key() {
        let events = "low 0\nhigh 0\nmax 3\noom 1\noom_kill 1\noom_group_kill 1\n";
        assert_eq!(keyed(events, "oom_kill"), Some(1));
        assert_eq!(keyed(events, "oom"), Some(1));
        assert_eq!(keyed(events, "missing"), None);
    }

    /// A directory that looks like a delegated cgroup: the layout and the files written are checked; the kernel's
    /// behaviour is checked by the isolation tests, which run as root on Linux.
    #[test]
    fn adopt_and_create_write_the_expected_files() {
        let d = std::env::temp_dir().join(format!("arch-run-cgroup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("cgroup.controllers"),
            "cpuset cpu io memory hugetlb pids rdma misc\n",
        )
        .unwrap();
        fs::write(d.join("cgroup.procs"), "4242\n").unwrap();
        let tree = Tree::adopt_at(d.clone()).unwrap();
        assert_eq!(
            fs::read_to_string(d.join("runner/cgroup.procs")).unwrap(),
            "4242"
        );
        assert_eq!(
            fs::read_to_string(d.join("cgroup.subtree_control")).unwrap(),
            ENABLE
        );
        assert_eq!(
            fs::read_to_string(d.join("instances/cgroup.subtree_control")).unwrap(),
            ENABLE
        );
        let cg = tree.create(&[0xab; 16], &res()).unwrap();
        assert_eq!(cg.dir(), d.join("instances").join("ab".repeat(16)));
        assert_eq!(
            fs::read_to_string(cg.dir().join("memory.max")).unwrap(),
            (256u64 << 20).to_string()
        );
        assert_eq!(fs::read_to_string(cg.dir().join("pids.max")).unwrap(), "64");
        assert!(tree.open(&[0xab; 16]).is_some() && tree.open(&[0xcd; 16]).is_none());
        fs::write(cg.dir().join("cgroup.procs"), "7\n12\n").unwrap();
        assert_eq!(cg.procs().unwrap(), [7, 12]);
        cg.set_frozen(true).unwrap();
        assert_eq!(
            fs::read_to_string(cg.dir().join("cgroup.freeze")).unwrap(),
            "1"
        );
        fs::write(cg.dir().join("cgroup.events"), "populated 1\nfrozen 1\n").unwrap();
        assert!(cg.frozen().unwrap());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_tree_without_the_controllers_is_refused() {
        let d =
            std::env::temp_dir().join(format!("arch-run-cgroup-missing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("cgroup.controllers"), "cpu pids\n").unwrap();
        let e = Tree::adopt_at(d.clone()).unwrap_err().to_string();
        assert!(
            e.contains("io") && e.contains("memory") && e.contains("Delegate=yes"),
            "{e}"
        );
        fs::remove_dir_all(&d).unwrap();
    }
}
