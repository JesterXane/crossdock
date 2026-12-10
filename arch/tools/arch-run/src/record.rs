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
        "# System calls seen by arch-run record for runtime kind {kind} on {arch:?} ({} names).\n\
         # Review before copying into the checked-in list (JAM-727 decision 98).\n",
        names.len()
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
