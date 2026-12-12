//! The command line: `arch-fitness check` and `arch-fitness pages` (JAM-668 decision 26).

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use crate::{Finding, code};

pub const USAGE: &str = "\
usage:
  arch-fitness check [--root <repo>] [--github]
      Runs the architecture fitness functions over the service.cxd descriptors and the projects they describe.
  arch-fitness pages [--root <repo>] [--check] [--github]
      Writes the generated wiki pages docs/wiki/Context-Map.md, docs/wiki/Services.md and docs/wiki/Problem-Types.md.
      --check  writes nothing; fails if any page differs from what would be written
--root    the repository root (default: the current folder)
--github  also print a GitHub Actions error annotation for each finding
Exit code: 0 if clean, 1 on findings, 2 on a usage or I/O error.";

/// Runs the command line with `args` (without the program name), writing to `out` and `err`. Returns the exit code.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let Some((command, rest)) = args.split_first() else {
        let _ = writeln!(err, "{USAGE}");
        return 2;
    };
    let mut root = PathBuf::from(".");
    let mut github = false;
    let mut check_only = false;
    let mut i = 0;
    while i < rest.len() {
        match (rest[i].as_str(), rest.get(i + 1)) {
            ("--root", Some(v)) => {
                root = PathBuf::from(v);
                i += 1;
            }
            ("--github", _) => github = true,
            ("--check", _) if command == "pages" => check_only = true,
            (other, _) => {
                let _ = writeln!(err, "arch-fitness: unexpected argument '{other}'\n{USAGE}");
                return 2;
            }
        }
        i += 1;
    }
    match command.as_str() {
        "check" => {
            let (repo, findings) = crate::check(&root);
            report(out, &findings, github);
            if findings.is_empty() {
                let services = repo
                    .descriptors
                    .iter()
                    .filter(|d| d.desc.service().is_some())
                    .count();
                let _ = writeln!(
                    out,
                    "arch-fitness: OK. {} descriptors ({services} services) and {} projects pass every fitness function.",
                    repo.descriptors.len(),
                    repo.projects.len()
                );
                0
            } else {
                let _ = writeln!(
                    out,
                    "arch-fitness: {} finding(s). See the wiki page ARCH-Service-Descriptor-Format, \"Checks after parsing\".",
                    findings.len()
                );
                1
            }
        }
        "pages" => {
            let (repo, mut findings) = crate::discover::load(&root);
            findings.sort();
            if !findings.is_empty() {
                report(out, &findings, github);
                let _ = writeln!(
                    out,
                    "arch-fitness: the descriptors must read cleanly before the pages are generated."
                );
                return 1;
            }
            let mut stale = Vec::new();
            for (path, text) in crate::pages::render(&repo) {
                let file = root.join(path);
                if check_only {
                    let current = fs::read_to_string(&file).map(|t| t.replace("\r\n", "\n"));
                    if current.as_deref().ok() != Some(text.as_str()) {
                        stale.push(Finding::new(
                            path,
                            None,
                            code::STALE_PAGE,
                            "is not what the descriptors generate; run `arch-fitness pages` and commit the result",
                        ));
                    }
                } else if let Err(e) = fs::write(&file, text) {
                    let _ = writeln!(err, "arch-fitness: cannot write {}: {e}", file.display());
                    return 2;
                } else {
                    let _ = writeln!(out, "arch-fitness: wrote {path}");
                }
            }
            report(out, &stale, github);
            if stale.is_empty() {
                if check_only {
                    let _ = writeln!(
                        out,
                        "arch-fitness: OK. The Context Map, Services and Problem Types pages are up to date."
                    );
                }
                0
            } else {
                1
            }
        }
        "--help" | "-h" | "help" => {
            let _ = writeln!(out, "{USAGE}");
            0
        }
        other => {
            let _ = writeln!(err, "arch-fitness: unknown command '{other}'\n{USAGE}");
            2
        }
    }
}

fn report(out: &mut dyn Write, findings: &[Finding], github: bool) {
    for f in findings {
        let _ = writeln!(out, "FAIL {f}");
    }
    if github {
        for f in findings {
            let pos = f
                .pos
                .map(|p| format!(",line={},col={}", p.line, p.column))
                .unwrap_or_default();
            // https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands
            let _ = writeln!(
                out,
                "::error file={}{pos},title={}::{}",
                f.file,
                escape_property(&format!("arch-fitness {}", f.code)),
                escape_data(&f.message)
            );
        }
    }
}

fn escape_data(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn escape_property(s: &str) -> String {
    escape_data(s).replace(':', "%3A").replace(',', "%2C")
}
