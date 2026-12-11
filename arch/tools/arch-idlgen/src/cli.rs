//! The command line: `arch-idlgen generate`, `arch-idlgen snapshot` and `arch-idlgen check`.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{Finding, Output};

pub const USAGE: &str = "\
usage:
  arch-idlgen generate [--root <repo>] [--contracts <dir>] [--out <dir>]
      Reads every .cxi file in the contracts folder, checks them, and writes each package's C# project, service.cxd,
      C# code, Cargo manifest and Rust code. Writes only the files that change.
  arch-idlgen snapshot [--root <repo>] [--contracts <dir>]
      Writes each package's snapshot, contracts/<package>.api. Refuses a package whose version is not the one its
      changes since its last snapshot need.
  arch-idlgen check [--root <repo>] [--contracts <dir>] [--out <dir>] [--github]
      Writes nothing; fails if a .cxi file has an error, or if a generated file differs, is missing, or belongs to a
      package that no longer exists; if a package has no snapshot, or its version is not the one its changes since
      its snapshot need; or if contracts/kernel.changes has no block for the Kernel's version.
--root       the repository root (default: the current folder)
--contracts  the folder of .cxi files (default: <root>/contracts)
--out        where the generated files go (default: <root>)
--github     also print a GitHub Actions error annotation for each finding
Exit code: 0 if clean, 1 on findings, 2 on a usage or I/O error.";

/// Runs the command line with `args` (without the program name), writing to `out` and `err`. Returns the exit code.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let Some((command, rest)) = args.split_first() else {
        let _ = writeln!(err, "{USAGE}");
        return 2;
    };
    if !matches!(command.as_str(), "generate" | "snapshot" | "check") {
        let _ = writeln!(err, "arch-idlgen: unknown command '{command}'\n{USAGE}");
        return 2;
    }
    let mut root = PathBuf::from(".");
    let mut contracts = None;
    let mut out_dir = None;
    let mut github = false;
    let mut i = 0;
    while i < rest.len() {
        match (rest[i].as_str(), rest.get(i + 1)) {
            ("--root", Some(v)) => {
                root = PathBuf::from(v);
                i += 1;
            }
            ("--contracts", Some(v)) => {
                contracts = Some(PathBuf::from(v));
                i += 1;
            }
            ("--out", Some(v)) if command != "snapshot" => {
                out_dir = Some(PathBuf::from(v));
                i += 1;
            }
            ("--github", _) if command == "check" => github = true,
            (other, _) => {
                let _ = writeln!(err, "arch-idlgen: unexpected argument '{other}'\n{USAGE}");
                return 2;
            }
        }
        i += 1;
    }
    let contracts = contracts.unwrap_or_else(|| root.join("contracts"));
    let out_dir = out_dir.unwrap_or_else(|| root.clone());
    let (model, paths) = match arch_idl::read_contracts(&contracts) {
        Ok(m) => m,
        Err(e) => {
            match &e {
                arch_idl::LoadError::Idl(p, e) => {
                    let _ = writeln!(out, "arch-idlgen: {}:{e}", label(&root, p));
                    if github {
                        let _ = writeln!(
                            out,
                            "::error file={},line={},col={}::{}: {}",
                            label(&root, p),
                            e.pos.line,
                            e.pos.column,
                            e.code,
                            e.message
                        );
                    }
                }
                arch_idl::LoadError::Io(..) => {
                    let _ = writeln!(out, "arch-idlgen: {e}");
                }
            }
            return 1;
        }
    };
    if command == "snapshot" {
        return snapshot(&contracts, &model, out, err);
    }
    let sources: Vec<String> = paths.iter().map(|p| label(&root, p)).collect();
    let outputs: Vec<Output> = crate::all_outputs(&model, &sources);
    if command == "generate" {
        match crate::write(&out_dir, &outputs) {
            Ok(written) => {
                for w in &written {
                    let _ = writeln!(out, "wrote {w}");
                }
                let stale: Vec<Finding> = crate::compare(&out_dir, &outputs)
                    .into_iter()
                    .filter(|f| matches!(f, Finding::Stale(_)))
                    .collect();
                for s in &stale {
                    let _ = writeln!(out, "arch-idlgen: {s}");
                }
                let _ = writeln!(
                    out,
                    "arch-idlgen: {} package(s), {} file(s) written, {} unchanged.",
                    model.files.len(),
                    written.len(),
                    outputs.len() - written.len()
                );
                i32::from(!stale.is_empty())
            }
            Err(e) => {
                let _ = writeln!(err, "arch-idlgen: cannot write: {e}");
                2
            }
        }
    } else {
        let findings = crate::compare(&out_dir, &outputs);
        let problems = crate::snapshot::check(&contracts, &model);
        for p in &problems {
            let _ = writeln!(out, "arch-idlgen: {p}");
            if github {
                let _ = writeln!(out, "::error::{p}");
            }
        }
        for f in &findings {
            let _ = writeln!(out, "arch-idlgen: {f}");
            if github {
                let p = match f {
                    Finding::Differs(p) | Finding::Missing(p) | Finding::Stale(p) => p,
                };
                let _ = writeln!(out, "::error file={p}::{f}");
            }
        }
        if findings.is_empty() && problems.is_empty() {
            let _ = writeln!(
                out,
                "arch-idlgen check: OK. {} package(s); {} generated file(s) are current; versions match their snapshots.",
                model.files.len(),
                outputs.len()
            );
            0
        } else {
            if !findings.is_empty() {
                let _ = writeln!(
                    out,
                    "arch-idlgen check: {} generated-file finding(s). Run `arch-idlgen generate` and commit the result.",
                    findings.len()
                );
            }
            if !problems.is_empty() {
                let _ = writeln!(
                    out,
                    "arch-idlgen check: {} snapshot or version finding(s).",
                    problems.len()
                );
            }
            1
        }
    }
}

/// `arch-idlgen snapshot`.
fn snapshot(
    contracts: &Path,
    model: &arch_idl::Model,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    match crate::snapshot::write(contracts, model) {
        Ok((written, refused)) => {
            let mut wrote = 0;
            for w in &written {
                if let crate::snapshot::Written::Wrote(name) = w {
                    let _ = writeln!(out, "wrote contracts/{name}");
                    wrote += 1;
                }
            }
            for p in &refused {
                let _ = writeln!(out, "arch-idlgen: refused: {p}");
            }
            let _ = writeln!(
                out,
                "arch-idlgen: {} snapshot(s) written, {} unchanged, {} refused.",
                wrote,
                written.len() - wrote,
                refused.len()
            );
            i32::from(!refused.is_empty())
        }
        Err(e) => {
            let _ = writeln!(err, "arch-idlgen: cannot write a snapshot: {e}");
            2
        }
    }
}

/// A path with `/` separators.
fn slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// How a `.cxi` file is named in generated headers: relative to the root if it is inside it, else its file name.
fn label(root: &Path, p: &Path) -> String {
    match p.strip_prefix(root) {
        Ok(rel) => slash(rel),
        Err(_) => p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}
