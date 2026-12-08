//! The command line: `crossdb-policy check` and `crossdb-policy unsafe-crates`.

use std::io::Write;
use std::path::PathBuf;

pub const USAGE: &str = "\
usage:
  crossdb-policy check [--root <dir>] [--github <path-prefix>]
      Runs the std-only, crate-layering and unsafe gates. Exit code 0 if clean, 1 on findings, 2 on usage errors.
      --root    the workspace folder (default: the current folder)
      --github  also print GitHub Actions error annotations, with file paths prefixed by <path-prefix>
  crossdb-policy unsafe-crates [--root <dir>]
      Prints the workspace members whose sources use `unsafe`, one per line (the crates Miri tests).
  crossdb-policy formats [--root <dir>] [--base <commit>] [--github <path-prefix>] [--write-digests]
      Runs the format gate (rule 14): formats.txt, the golden directories and their DIGESTS files.
      --base           also compare with <commit>: committed golden files are frozen, and a change to a format's
                       source files needs its wiki page and golden directory, or a commit trailer
                       `Format-unchanged: <id>/<version> <reason>`
      --write-digests  first append a DIGESTS line for each golden file not listed yet (never changes a line)";

/// Runs the command line with `args` (without the program name), writing to `out` and `err`. Returns the exit code.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let Some((command, rest)) = args.split_first() else {
        let _ = writeln!(err, "{USAGE}");
        return 2;
    };
    let mut root = PathBuf::from(".");
    let mut github: Option<String> = None;
    let mut base: Option<String> = None;
    let mut write_digests = false;
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--write-digests" && command == "formats" {
            write_digests = true;
            i += 1;
            continue;
        }
        match (rest[i].as_str(), rest.get(i + 1)) {
            ("--root", Some(v)) => root = PathBuf::from(v),
            ("--github", Some(v)) if command == "check" || command == "formats" => {
                github = Some(v.clone())
            }
            ("--base", Some(v)) if command == "formats" => base = Some(v.clone()),
            (other, _) => {
                let _ = writeln!(
                    err,
                    "crossdb-policy: unexpected argument '{other}'\n{USAGE}"
                );
                return 2;
            }
        }
        i += 2;
    }
    match command.as_str() {
        "check" => {
            let report = crate::check(&root);
            for f in &report.findings {
                let _ = writeln!(out, "FAIL {f}");
            }
            if let Some(prefix) = github {
                let _ = write!(out, "{}", report.github_annotations(&prefix));
            }
            if report.is_clean() {
                let _ = writeln!(
                    out,
                    "crossdb-policy: OK. {} crates and {} Rust source files pass the std-only (rule 12), crate-layering and unsafe (rule 15) gates.",
                    report.crates, report.source_files
                );
                0
            } else {
                let _ = writeln!(
                    out,
                    "crossdb-policy: {} finding(s) in {} crates. See CLAUDE.md rules 12 and 15 and the CrossDB-Architecture wiki page.",
                    report.findings.len(),
                    report.crates
                );
                1
            }
        }
        "formats" => {
            let report = crate::formats::run(&root, base.as_deref(), write_digests);
            for f in &report.findings {
                let _ = writeln!(out, "FAIL {f}");
            }
            if let Some(prefix) = github {
                let _ = write!(out, "{}", report.github_annotations(&prefix));
            }
            let compared = base
                .map(|b| format!(", compared with {b}"))
                .unwrap_or_default();
            if report.is_clean() {
                let _ = writeln!(
                    out,
                    "crossdb-policy formats: OK. {} format versions, their golden directories and DIGESTS pass the format gate (rule 14){compared}.",
                    report.formats
                );
                0
            } else {
                let _ = writeln!(
                    out,
                    "crossdb-policy formats: {} finding(s){compared}. See CLAUDE.md rule 14 and the wiki page CrossDB-Storage-Format, section \"Format policy\".",
                    report.findings.len()
                );
                1
            }
        }
        "unsafe-crates" => match crate::unsafe_crates(&root) {
            Ok(names) => {
                for n in names {
                    let _ = writeln!(out, "{n}");
                }
                0
            }
            Err(report) => {
                for f in &report.findings {
                    let _ = writeln!(err, "FAIL {f}");
                }
                1
            }
        },
        "--help" | "-h" | "help" => {
            let _ = writeln!(out, "{USAGE}");
            0
        }
        other => {
            let _ = writeln!(err, "crossdb-policy: unknown command '{other}'\n{USAGE}");
            2
        }
    }
}
