//! What `arch-run record` makes of the calls it saw (JAM-727 decisions 73 and 98): the sorted, de-duplicated names,
//! written to a new file, and what they add to or miss from the checked-in list for the runtime kind. A person then
//! updates the list; `record` never changes it.

use crate::seccomp::Arch;
use std::collections::BTreeSet;

/// The names of the call numbers seen on `arch`, sorted and de-duplicated. A number the table lacks is kept as
/// `#<number>` so nothing seen is lost; the list compiler refuses it, so a person must look at it.
pub fn names(arch: Arch, numbers: impl IntoIterator<Item = u32>) -> BTreeSet<String> {
    let table = arch.table();
    numbers
        .into_iter()
        .map(|n| {
            table
                .name(n)
                .map_or_else(|| format!("#{n}"), str::to_string)
        })
        .collect()
}

/// The text of the new file: a header comment, then one name per line.
pub fn file_text(kind: &str, arch: Arch, names: &BTreeSet<String>) -> String {
    let mut s = format!(
        "# System calls seen by arch-run record for runtime kind {kind} on {} ({} names).\n\
         # Review before copying into seccomp/{kind}.{}.list (JAM-727 decisions 98 and 122).\n",
        arch.name(),
        names.len(),
        arch.name()
    );
    for n in names {
        s.push_str(n);
        s.push('\n');
    }
    s
}

/// What the recording adds to the checked-in list, and what the list has that the recording never saw.
#[derive(Debug, PartialEq, Eq)]
pub struct Diff {
    pub added: Vec<String>,
    pub missing: Vec<String>,
}

pub fn diff(recorded: &BTreeSet<String>, list: &[String]) -> Diff {
    let list: BTreeSet<&str> = list.iter().map(String::as_str).collect();
    Diff {
        added: recorded
            .iter()
            .filter(|n| !list.contains(n.as_str()))
            .cloned()
            .collect(),
        missing: list
            .iter()
            .filter(|n| !recorded.contains(**n))
            .map(|n| n.to_string())
            .collect(),
    }
}

/// The printed report: `+ name` for each added call, `- name` for each missing one.
pub fn report(d: &Diff) -> String {
    let mut s = String::new();
    for n in &d.added {
        s.push_str(&format!("+ {n}\n"));
    }
    for n in &d.missing {
        s.push_str(&format!("- {n}\n"));
    }
    s.push_str(&format!(
        "{} added, {} missing against the checked-in list\n",
        d.added.len(),
        d.missing.len()
    ));
    s
}

/// What `/proc/<pid>/fd/<n>` reads as for a seccomp listener (the kernel names its anonymous inode
/// `seccomp notify`, `kernel/seccomp.c`).
pub const LISTENER_LINK: &str = "anon_inode:seccomp notify";

/// The descriptor number of the seccomp listener a process holds, if any, read from `/proc/<pid>/fd`
/// (`man 5 proc`). The entry installs its recording filter with a listener and then stops at its very next system
/// call until the recorder answers (decision 99), so the descriptor is still there when the recorder looks.
pub fn listener_fd(proc_root: &std::path::Path, pid: u32) -> std::io::Result<Option<i32>> {
    let dir = proc_root.join(pid.to_string()).join("fd");
    let mut found = None;
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let Ok(target) = std::fs::read_link(e.path()) else {
            // The descriptor was closed between the listing and the read.
            continue;
        };
        if target.as_os_str() == LISTENER_LINK
            && let Some(n) = e.file_name().to_str().and_then(|s| s.parse().ok())
        {
            found = Some(n);
        }
    }
    Ok(found)
}

/// Lets every stopped call run and keeps its number, until no process holds the filter any more. A call made in
/// another architecture's mode (x86_64's 32-bit entry points) is refused by the enforcing filter anyway, so only
/// `arch`'s calls are kept; the others are counted.
#[cfg(target_os = "linux")]
pub fn collect(
    listener: &crossdb_sys::isolation::Listener,
    arch: Arch,
) -> std::io::Result<(BTreeSet<u32>, u64)> {
    let (mut seen, mut foreign) = (BTreeSet::new(), 0u64);
    while let Some(n) = listener.recv()? {
        if n.arch == arch.audit() {
            seen.insert(n.nr as u32);
        } else {
            foreign += 1;
        }
        listener.resume(n.id)?;
    }
    Ok((seen, foreign))
}

#[cfg(all(test, unix))]
mod runtime_tests {
    use super::*;

    #[test]
    fn the_listener_is_found_by_its_link_name() {
        let root = std::env::temp_dir().join(format!("arch-run-procfd-{}", std::process::id()));
        let fd = root.join("42").join("fd");
        std::fs::create_dir_all(&fd).unwrap();
        std::os::unix::fs::symlink("/dev/null", fd.join("0")).unwrap();
        std::os::unix::fs::symlink("pipe:[123]", fd.join("1")).unwrap();
        assert_eq!(listener_fd(&root, 42).unwrap(), None);
        std::os::unix::fs::symlink(LISTENER_LINK, fd.join("7")).unwrap();
        assert_eq!(listener_fd(&root, 42).unwrap(), Some(7));
        assert!(listener_fd(&root, 43).is_err(), "no such process");
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_become_sorted_unique_names_and_unknown_ones_stay_visible() {
        let n = names(Arch::X86_64, [1, 0, 1, 59, 9999]);
        assert_eq!(
            n.into_iter().collect::<Vec<_>>(),
            ["#9999", "execve", "read", "write"]
        );
    }

    #[test]
    fn the_diff_names_what_was_added_and_what_was_never_seen() {
        let rec: BTreeSet<String> = ["read", "write", "openat"].map(String::from).into();
        let list = ["read", "close"].map(String::from);
        let d = diff(&rec, &list);
        assert_eq!(d.added, ["openat", "write"]);
        assert_eq!(d.missing, ["close"]);
        assert_eq!(
            report(&d),
            "+ openat\n+ write\n- close\n2 added, 1 missing against the checked-in list\n"
        );
        let text = file_text("static-native", Arch::X86_64, &rec);
        assert!(text.ends_with("openat\nread\nwrite\n") && text.contains("3 names"));
    }
}
