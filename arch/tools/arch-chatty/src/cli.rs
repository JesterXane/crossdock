//! The command line: `arch-chatty check`.

use std::io::Write;
use std::path::PathBuf;

use crate::Finding;

pub const USAGE: &str = "\
usage:
  arch-chatty check [--root <repo>] [--github]
      Finds calls to generated client methods (not @batch) inside loops in the arch/ crates that use a wire crate.
--root    the repository root (default: the current folder)
--github  also print a GitHub Actions error annotation for each finding
Exit code: 0 if clean, 1 on findings, 2 on a usage or I/O error.";

/// Runs the command line with `args` (without the program name), writing to `out` and `err`. Returns the exit code.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let Some((command, rest)) = args.split_first() else {
        let _ = writeln!(err, "{USAGE}");
        return 2;
    };
    if command != "check" {
        let _ = writeln!(err, "arch-chatty: unknown command '{command}'\n{USAGE}");
        return 2;
    }
    let mut root = PathBuf::from(".");
    let mut github = false;
    let mut i = 0;
    while i < rest.len() {
        match (rest[i].as_str(), rest.get(i + 1)) {
            ("--root", Some(v)) => {
                root = PathBuf::from(v);
                i += 1;
            }
            ("--github", _) => github = true,
            (other, _) => {
                let _ = writeln!(err, "arch-chatty: unexpected argument '{other}'\n{USAGE}");
                return 2;
            }
        }
        i += 1;
    }
    match crate::check(&root) {
        Err(e) => {
            let _ = writeln!(err, "arch-chatty: {e}");
            2
        }
        Ok((summary, findings)) => {
            for f in &findings {
                let _ = writeln!(out, "FAIL {f}");
            }
            if github {
                annotate(out, &findings);
            }
            if findings.is_empty() {
                let _ = writeln!(
                    out,
                    "arch-chatty: OK. {} crates ({} files) make no chatty call to the {} generated methods of {} ({} @batch methods exempt).",
                    summary.crates.len(),
                    summary.files,
                    summary.methods.len(),
                    summary.wire_crates.join(", "),
                    summary.batch.len()
                );
                0
            } else {
                let _ = writeln!(out, "arch-chatty: {} findings.", findings.len());
                1
            }
        }
    }
}

/// GitHub Actions error annotations
/// (<https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands>).
fn annotate(out: &mut dyn Write, findings: &[Finding]) {
    for f in findings {
        let line = f.line.map(|l| format!(",line={l}")).unwrap_or_default();
        let _ = writeln!(
            out,
            "::error file={}{line},title=arch-chatty::{}",
            f.file,
            escape_data(&f.message)
        );
    }
}

fn escape_data(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}
