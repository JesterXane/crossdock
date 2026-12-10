//! Whether the kernel applies `io.weight` (JAM-727 decisions 87 to 89). `serve` checks this at start and refuses to
//! run without it; the isolation tests run the same check and fail with the same message.
//!
//! The kernel's [Control Group v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) doc, section "IO": "weight
//! based proportional distribution is provided by the iocost cost model controller (CONFIG_BLK_CGROUP_IOCOST) and,
//! when the BFQ I/O scheduler is in use for a device, by BFQ's own cgroup support". Of `io.cost.qos`, which
//! "currently implements "io.weight" proportional control": "The controller is disabled by default and can be enabled
//! by setting "enable" to 1." So the check needs, for each block device the instances write to:
//!
//! 1. `io.weight` in an instance cgroup, and
//! 2. either `enable=1` on the device's line of the root cgroup's `io.cost.qos`, or `bfq` as the device's active
//!    scheduler (`/sys/dev/block/<maj>:<min>/queue/scheduler`, the active one in brackets).
//!
//! A partition is checked through its whole disk, whose `queue` and `io.cost.qos` line apply to it. A path on a
//! file system with no block device (major number 0: tmpfs, proc and the like) writes to no disk, so it adds no
//! device to check. The runner never turns iocost on itself (decision 88).

use std::fs;
use std::path::{Path, PathBuf};

/// The requirement, as `serve` and the tests print it.
pub const REQUIREMENT: &str = "the kernel must apply io.weight: each block device the instances write to needs \
     iocost enabled (enable=1 in /sys/fs/cgroup/io.cost.qos; CONFIG_BLK_CGROUP_IOCOST) or the BFQ scheduler \
     (docs.kernel.org/admin-guide/cgroup-v2.html, section \"IO\"); arch-run never enables iocost itself";

/// Where the check reads: the cgroup v2 mount and `/sys`. Tests point both at fake trees.
#[derive(Clone, Debug)]
pub struct Roots {
    pub cgroup: PathBuf,
    pub sys: PathBuf,
}

impl Default for Roots {
    fn default() -> Roots {
        Roots {
            cgroup: PathBuf::from("/sys/fs/cgroup"),
            sys: PathBuf::from("/sys"),
        }
    }
}

/// A device number's major and minor, as glibc's `gnu_dev_major` and `gnu_dev_minor` split it.
pub fn split_dev(dev: u64) -> (u32, u32) {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (major as u32, minor as u32)
}

/// The scheduler in brackets in a `queue/scheduler` file (`none [mq-deadline] bfq` gives `mq-deadline`).
pub fn active_scheduler(text: &str) -> Option<&str> {
    let start = text.find('[')? + 1;
    let end = start + text[start..].find(']')?;
    Some(&text[start..end])
}

/// Whether the `io.cost.qos` text has `enable=1` on the line for `maj:min`.
pub fn iocost_enabled(qos: &str, device: (u32, u32)) -> bool {
    let key = format!("{}:{}", device.0, device.1);
    qos.lines().any(|l| {
        let mut f = l.split_whitespace();
        f.next() == Some(key.as_str()) && f.any(|kv| kv == "enable=1")
    })
}

/// The whole disk a block device belongs to: itself, or for a partition its parent's `dev`.
fn whole_disk(roots: &Roots, device: (u32, u32)) -> Result<(u32, u32), String> {
    let dir = roots
        .sys
        .join("dev/block")
        .join(format!("{}:{}", device.0, device.1));
    if !dir.join("partition").exists() {
        return Ok(device);
    }
    let parent = fs::canonicalize(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("{}: no parent disk", dir.display()))?;
    let text = fs::read_to_string(parent.join("dev"))
        .map_err(|e| format!("{}: {e}", parent.join("dev").display()))?;
    let (a, b) = text
        .trim()
        .split_once(':')
        .ok_or_else(|| format!("{}: not maj:min", parent.join("dev").display()))?;
    match (a.parse(), b.parse()) {
        (Ok(a), Ok(b)) => Ok((a, b)),
        _ => Err(format!("{}: not maj:min", parent.join("dev").display())),
    }
}

/// Checks one disk: iocost enabled on it, or BFQ its scheduler.
fn check_disk(roots: &Roots, disk: (u32, u32)) -> Result<(), String> {
    let qos = fs::read_to_string(roots.cgroup.join("io.cost.qos")).unwrap_or_default();
    if iocost_enabled(&qos, disk) {
        return Ok(());
    }
    let sched_path = roots
        .sys
        .join("dev/block")
        .join(format!("{}:{}", disk.0, disk.1))
        .join("queue/scheduler");
    let sched = fs::read_to_string(&sched_path).unwrap_or_default();
    match active_scheduler(&sched) {
        Some("bfq") => Ok(()),
        active => Err(format!(
            "block device {}:{} has neither iocost enabled nor BFQ (scheduler: {})",
            disk.0,
            disk.1,
            active.unwrap_or("unknown")
        )),
    }
}

/// The check (decision 88): `io.weight` in `instance_cgroup`, then the block device of every number in `devices`
/// (see [`devices_of`]). The error names what is missing, then [`REQUIREMENT`].
pub fn check(roots: &Roots, instance_cgroup: &Path, devices: &[u64]) -> Result<(), String> {
    let fail = |what: String| Err(format!("{what}; {REQUIREMENT}"));
    if !instance_cgroup.join("io.weight").exists() {
        return fail(format!("{} has no io.weight", instance_cgroup.display()));
    }
    let mut seen = Vec::new();
    for &dev in devices {
        let device = split_dev(dev);
        if device.0 == 0 {
            continue;
        }
        let disk = match whole_disk(roots, device) {
            Ok(d) => d,
            Err(e) => return fail(e),
        };
        if seen.contains(&disk) {
            continue;
        }
        seen.push(disk);
        if let Err(e) = check_disk(roots, disk) {
            return fail(e);
        }
    }
    Ok(())
}

/// [`check`] in a throwaway cgroup `instances/io-check` of the runner's tree, removed afterwards: what `serve` runs
/// at start, before any instance exists.
pub fn check_tree(
    roots: &Roots,
    tree: &crate::cgroup::Tree,
    devices: &[u64],
) -> Result<(), String> {
    let probe = tree.root().join("instances").join("io-check");
    fs::create_dir_all(&probe).map_err(|e| format!("{}: {e}", probe.display()))?;
    let r = check(roots, &probe, devices);
    let _ = fs::remove_dir(&probe);
    r
}

/// The device numbers of the given paths (`st_dev`).
#[cfg(unix)]
pub fn devices_of(paths: &[&Path]) -> Result<Vec<u64>, String> {
    use std::os::unix::fs::MetadataExt;
    paths
        .iter()
        .map(|p| {
            fs::metadata(p)
                .map(|m| m.dev())
                .map_err(|e| format!("{}: {e}", p.display()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_numbers_split_like_glibc() {
        assert_eq!(split_dev((8 << 8) | 1), (8, 1));
        // makedev(259, 300): minor's high bits go above bit 12.
        let dev = ((259u64 & 0xfff) << 8) | (300 & 0xff) | ((300 & !0xff) << 12);
        assert_eq!(split_dev(dev), (259, 300));
    }

    #[test]
    fn the_active_scheduler_is_the_bracketed_one() {
        assert_eq!(
            active_scheduler("none [mq-deadline] bfq\n"),
            Some("mq-deadline")
        );
        assert_eq!(active_scheduler("[bfq] none"), Some("bfq"));
        assert_eq!(active_scheduler("none"), None);
    }

    #[test]
    fn iocost_counts_only_with_enable_1_on_the_device_line() {
        let qos = "8:0 enable=1 ctrl=auto rpct=0.00\n259:0 enable=0 ctrl=auto\n";
        assert!(iocost_enabled(qos, (8, 0)));
        assert!(!iocost_enabled(qos, (259, 0)));
        assert!(!iocost_enabled(qos, (8, 1)));
    }

    // Names like `8:0` are not valid file names on Windows.
    #[cfg(unix)]
    fn tree(name: &str) -> (Roots, PathBuf) {
        let d = std::env::temp_dir().join(format!("arch-run-io-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let roots = Roots {
            cgroup: d.join("cgroup"),
            sys: d.join("sys"),
        };
        let inst = roots.cgroup.join("inst");
        fs::create_dir_all(&inst).unwrap();
        fs::create_dir_all(roots.sys.join("dev/block/8:0/queue")).unwrap();
        (roots, inst)
    }

    #[cfg(unix)]
    #[test]
    fn the_check_follows_decision_88() {
        let (roots, inst) = tree("check");
        let disk = 8u64 << 8;
        let e = check(&roots, &inst, &[disk]).unwrap_err();
        assert!(e.contains("no io.weight") && e.contains(REQUIREMENT), "{e}");
        fs::write(inst.join("io.weight"), "default 100\n").unwrap();
        fs::write(
            roots.sys.join("dev/block/8:0/queue/scheduler"),
            "none [mq-deadline]\n",
        )
        .unwrap();
        let e = check(&roots, &inst, &[disk]).unwrap_err();
        assert!(e.contains("8:0") && e.contains("mq-deadline"), "{e}");
        fs::write(
            roots.sys.join("dev/block/8:0/queue/scheduler"),
            "none [bfq]\n",
        )
        .unwrap();
        check(&roots, &inst, &[disk]).unwrap();
        fs::write(roots.sys.join("dev/block/8:0/queue/scheduler"), "[none]\n").unwrap();
        fs::write(roots.cgroup.join("io.cost.qos"), "8:0 enable=1 ctrl=auto\n").unwrap();
        check(&roots, &inst, &[disk]).unwrap();
        // A file system with no block device (major 0) adds nothing to check.
        check(&roots, &inst, &[42]).unwrap();
        fs::remove_dir_all(roots.cgroup.parent().unwrap()).unwrap();
    }
}
