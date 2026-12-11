//! Snapshots, version bumps and the Kernel's change log: wiki ARCH-Contract-IDL-Format, "Snapshots and version bumps"
//! and "The Kernel" (ARCH 2).

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use arch_idl::api::{self, Bump};
use arch_idl::{File, Model};

/// The snapshot's file extension: `contracts/<package>.api`.
pub const EXTENSION: &str = "api";

/// The extension of a package's C# reflection snapshot, `contracts/<package>.cs.api` (ARCH 2 decision 26). The .NET
/// snapshot test owns those files, so the stale-snapshot check skips them.
pub const CS_EXTENSION: &str = "cs.api";

/// The Kernel's change log, in the contracts folder.
pub const KERNEL_CHANGES: &str = "kernel.changes";

/// Something wrong with a package's snapshot or version, or with the Kernel's change log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The package has no snapshot yet.
    NoSnapshot { package: String },
    /// The snapshot could not be read as format-1 `.cxi`, or is for another package.
    BadSnapshot { package: String, message: String },
    /// A snapshot whose package no longer exists.
    StaleSnapshot { file: String },
    /// The version is not the one the changes since the snapshot need.
    WrongVersion {
        package: String,
        version: String,
        snapshot: String,
        bump: Bump,
        needed: String,
        reason: String,
    },
    /// The Kernel's change log is missing or malformed.
    KernelChanges { line: usize, message: String },
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Problem::NoSnapshot { package } => write!(
                f,
                "package `{package}` has no snapshot contracts/{package}.{EXTENSION}; run `arch-idlgen snapshot`"
            ),
            Problem::BadSnapshot { package, message } => write!(
                f,
                "the snapshot contracts/{package}.{EXTENSION} cannot be read: {message}"
            ),
            Problem::StaleSnapshot { file } => {
                write!(f, "the snapshot contracts/{file} has no package; delete it")
            }
            Problem::WrongVersion {
                package,
                version,
                snapshot,
                bump,
                needed,
                reason,
            } => {
                if *bump == Bump::None {
                    write!(
                        f,
                        "package `{package}` is {version}, but nothing changed since its snapshot ({snapshot}), so it must stay {needed}"
                    )
                } else {
                    write!(
                        f,
                        "package `{package}` is {version}, but its changes since {snapshot} need a {} bump to {needed}: {reason}",
                        bump.as_str()
                    )
                }
            }
            Problem::KernelChanges { line, message } => {
                if *line == 0 {
                    write!(f, "contracts/{KERNEL_CHANGES}: {message}")
                } else {
                    write!(f, "contracts/{KERNEL_CHANGES}:{line}: {message}")
                }
            }
        }
    }
}

/// Reads and parses `contracts/<package>.api`. `Ok(None)` if there is none.
fn read_snapshot(contracts: &Path, package: &str) -> Result<Option<File>, Problem> {
    let path = contracts.join(format!("{package}.{EXTENSION}"));
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(Problem::BadSnapshot {
                package: package.to_string(),
                message: e.to_string(),
            });
        }
    };
    let file = arch_idl::parse(&bytes).map_err(|e| Problem::BadSnapshot {
        package: package.to_string(),
        message: e.to_string(),
    })?;
    if file.name.text != package {
        return Err(Problem::BadSnapshot {
            package: package.to_string(),
            message: format!("it is a snapshot of package `{}`", file.name.text),
        });
    }
    Ok(Some(file))
}

/// Grades one package against its snapshot. `Ok(())` when its version is the one its changes need.
pub fn grade_package(contracts: &Path, file: &File) -> Result<(), Problem> {
    let package = file.name.text.clone();
    let Some(old) = read_snapshot(contracts, &package)? else {
        return Err(Problem::NoSnapshot { package });
    };
    let grade = api::grade(&old, file);
    let from = api::version(&old);
    let needed = api::next_version(from, grade.bump);
    let version = api::version(file);
    if version == needed {
        Ok(())
    } else {
        Err(Problem::WrongVersion {
            package,
            version: api::version_text(version),
            snapshot: api::version_text(from),
            bump: grade.bump,
            needed: api::version_text(needed),
            reason: grade.reason,
        })
    }
}

/// Every problem with the snapshots and versions of `model`'s packages, and with the Kernel's change log.
pub fn check(contracts: &Path, model: &Model) -> Vec<Problem> {
    let mut problems = Vec::new();
    for file in &model.files {
        if let Err(p) = grade_package(contracts, file) {
            problems.push(p);
        }
    }
    problems.extend(stale(contracts, model));
    if let Some(kernel) = model.package("kernel") {
        let text = fs::read(contracts.join(KERNEL_CHANGES));
        match text {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => {
                    if let Err(p) = kernel_changes(&text, &api::version_text(api::version(kernel)))
                    {
                        problems.push(p);
                    }
                }
                Err(_) => problems.push(Problem::KernelChanges {
                    line: 0,
                    message: "is not UTF-8".into(),
                }),
            },
            Err(e) => problems.push(Problem::KernelChanges {
                line: 0,
                message: format!("cannot be read: {e}"),
            }),
        }
    }
    problems
}

/// Snapshots in `contracts` whose package does not exist.
fn stale(contracts: &Path, model: &Model) -> Vec<Problem> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(contracts) else {
        return out;
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        if let Some(stem) = name.strip_suffix(&format!(".{EXTENSION}"))
            && !name.ends_with(&format!(".{CS_EXTENSION}"))
            && model.package(stem).is_none()
        {
            out.push(Problem::StaleSnapshot { file: name });
        }
    }
    out
}

/// What `snapshot` did for one package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    Wrote(String),
    Unchanged(String),
}

/// Writes `contracts/<package>.api` for every package whose version is the one its changes need, or that has no
/// snapshot yet. Returns what was written, and the problems of the packages it refused.
pub fn write(contracts: &Path, model: &Model) -> io::Result<(Vec<Written>, Vec<Problem>)> {
    let mut written = Vec::new();
    let mut refused = Vec::new();
    for file in &model.files {
        match grade_package(contracts, file) {
            Ok(()) | Err(Problem::NoSnapshot { .. }) => {}
            Err(p) => {
                refused.push(p);
                continue;
            }
        }
        let name = format!("{}.{EXTENSION}", file.name.text);
        let path = contracts.join(&name);
        let text = api::print(file);
        if fs::read(&path).ok().as_deref() == Some(text.as_bytes()) {
            written.push(Written::Unchanged(name));
        } else {
            fs::write(&path, text)?;
            written.push(Written::Wrote(name));
        }
    }
    Ok((written, refused))
}

/// Checks the Kernel's change log against the Kernel's version: wiki ARCH-Contract-IDL-Format, "The Kernel".
pub fn kernel_changes(text: &str, version: &str) -> Result<(), Problem> {
    let err = |line: usize, message: String| Problem::KernelChanges { line, message };
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut blocks: Vec<([u64; 3], usize)> = Vec::new();
    let mut reason = true;
    for (i, line) in lines.iter().enumerate() {
        let n = i + 1;
        if line.starts_with('#') {
            if let Some(&(_, at)) = blocks.last()
                && !reason
            {
                return Err(err(at, "the block has no reason".into()));
            }
            let v = heading(line).ok_or_else(|| {
                err(
                    n,
                    "a heading must be `## <major>.<minor>.<patch> (<YYYY-MM-DD>)`".into(),
                )
            })?;
            if let Some(&(prev, _)) = blocks.last()
                && v >= prev
            {
                return Err(err(
                    n,
                    format!(
                        "{} is not older than {}; blocks are newest first",
                        api::version_text(v),
                        api::version_text(prev)
                    ),
                ));
            }
            blocks.push((v, n));
            reason = false;
        } else if !line.trim().is_empty() {
            if blocks.is_empty() {
                return Err(err(n, "text before the first heading".into()));
            }
            reason = true;
        }
    }
    match blocks.last() {
        None => return Err(err(0, "has no blocks".into())),
        Some(&(_, at)) if !reason => return Err(err(at, "the block has no reason".into())),
        Some(_) => {}
    }
    if !blocks.iter().any(|(v, _)| api::version_text(*v) == version) {
        return Err(err(
            0,
            format!("has no block for the Kernel's version {version}"),
        ));
    }
    Ok(())
}

/// `## 1.2.3 (2026-12-11)`: the version, if the heading is well formed and the date is a real one.
fn heading(line: &str) -> Option<[u64; 3]> {
    let rest = line.strip_prefix("## ")?;
    let (version, date) = rest.split_once(" (")?;
    let date = date.strip_suffix(')')?;
    let mut v = [0u64; 3];
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    for (slot, p) in v.iter_mut().zip(&parts) {
        if p.is_empty()
            || !p.bytes().all(|b| b.is_ascii_digit())
            || (p.len() > 1 && p.starts_with('0'))
        {
            return None;
        }
        *slot = p.parse().ok()?;
    }
    valid_date(date).then_some(v)
}

/// A `YYYY-MM-DD` date in the proleptic Gregorian calendar ([ISO 8601-1:2019](https://www.iso.org/standard/70907.html)).
fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| -> Option<u32> {
        let t = &s[r];
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())?
    };
    let (Some(y), Some(m), Some(d)) = (digits(0..4), digits(5..7), digits(8..10)) else {
        return false;
    };
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&d)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str =
        "## 1.1.0 (2026-12-12)\n\nAdded X.\n\n## 1.0.0 (2026-12-11)\n\nThe first Kernel.\n";

    #[test]
    fn a_well_formed_log_with_the_version_passes() {
        assert_eq!(kernel_changes(GOOD, "1.1.0"), Ok(()));
        assert_eq!(kernel_changes(GOOD, "1.0.0"), Ok(()));
        assert_eq!(kernel_changes(&GOOD.replace('\n', "\r\n"), "1.0.0"), Ok(()));
    }

    #[test]
    fn a_malformed_log_fails_at_its_line() {
        let line = |t: &str, v: &str| match kernel_changes(t, v) {
            Err(Problem::KernelChanges { line, .. }) => line,
            other => panic!("{other:?}"),
        };
        assert_eq!(line(GOOD, "1.2.0"), 0);
        assert_eq!(line("", "1.0.0"), 0);
        assert_eq!(line("intro\n## 1.0.0 (2026-12-11)\nx\n", "1.0.0"), 1);
        assert_eq!(
            line(
                "## 1.0.0 (2026-12-11)\n\n## 0.9.0 (2026-12-10)\nx\n",
                "1.0.0"
            ),
            1
        );
        assert_eq!(
            line("## 1.0.0 (2026-12-11)\nx\n## 0.9.0 (2026-12-10)\n", "1.0.0"),
            3
        );
        assert_eq!(
            line(
                "## 1.0.0 (2026-12-11)\nx\n## 1.0.0 (2026-12-10)\ny\n",
                "1.0.0"
            ),
            3
        );
        assert_eq!(
            line(
                "## 1.0.0 (2026-12-11)\nx\n## 1.1.0 (2026-12-10)\ny\n",
                "1.0.0"
            ),
            3
        );
        assert_eq!(line("## 1.0 (2026-12-11)\nx\n", "1.0.0"), 1);
        assert_eq!(line("## 01.0.0 (2026-12-11)\nx\n", "1.0.0"), 1);
        assert_eq!(line("# 1.0.0 (2026-12-11)\nx\n", "1.0.0"), 1);
        assert_eq!(line("## 1.0.0 (2026-02-30)\nx\n", "1.0.0"), 1);
        assert_eq!(line("## 1.0.0 (2026-13-01)\nx\n", "1.0.0"), 1);
        assert_eq!(line("## 1.0.0 (26-12-11)\nx\n", "1.0.0"), 1);
    }

    #[test]
    fn dates_follow_the_gregorian_calendar() {
        assert!(valid_date("2024-02-29"));
        assert!(valid_date("2000-02-29"));
        assert!(!valid_date("1900-02-29"));
        assert!(!valid_date("2026-02-29"));
        assert!(!valid_date("2026-04-31"));
        assert!(!valid_date("2026-00-10"));
        assert!(!valid_date("2026-1-010"));
        assert!(!valid_date("+026-01-10"));
    }
}
