//! `crossdb-errgen`: generates the error-code tables and the wiki error-code page from `crossdb/errors.txt`
//! (DB 11, JAM-738).
//!
//! - `cargo run -p crossdb-errgen -- generate` writes the three generated files.
//! - `cargo run -p crossdb-errgen -- check [--base <rev>]` regenerates them in memory and fails if a committed file
//!   differs. With `--base`, it also compares `errors.txt` with the one at `<rev>` (through `git show`): a name is
//!   never removed, renamed or reused, and its SQLSTATE and transient flag never change. CI runs it with
//!   `--base origin/main`.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crossdb_errgen::{Registry, check_history, csharp_table, parse, rust_table, wiki_page};

/// The repository root: `crossdb/tools/crossdb-errgen` -> the repository.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
}

/// The generated files, relative to the repository root, with their content.
fn outputs(reg: &Registry) -> Vec<(&'static str, String)> {
    vec![
        ("crossdb/crates/crossdb-diag/src/codes.rs", rust_table(reg)),
        (
            "src/Crossdock.Infrastructure/CrossDb/CrossDbCodes.g.cs",
            csharp_table(reg),
        ),
        ("docs/wiki/CrossDB-Error-Codes.md", wiki_page(reg)),
    ]
}

fn load(text: &str, what: &str) -> Result<Registry, ExitCode> {
    parse(text).map_err(|problems| {
        for p in problems {
            eprintln!("crossdb-errgen: {what}:{}: {}", p.line, p.message);
        }
        ExitCode::FAILURE
    })
}

fn run() -> Result<(), ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).unwrap_or("");
    let base = match (mode, args.get(1..).unwrap_or_default()) {
        ("generate" | "check", []) => None,
        ("check", [flag, rev]) if flag == "--base" => Some(rev.clone()),
        _ => {
            eprintln!("usage: crossdb-errgen generate | check [--base <rev>]");
            return Err(ExitCode::from(2));
        }
    };
    let root = repo_root();
    let registry_path = root.join("crossdb").join("errors.txt");
    let text = std::fs::read_to_string(&registry_path).map_err(|e| {
        eprintln!("crossdb-errgen: reading {}: {e}", registry_path.display());
        ExitCode::FAILURE
    })?;
    let reg = load(&text, "errors.txt")?;

    let mut failed = false;
    if let Some(rev) = &base {
        let out = Command::new("git")
            .current_dir(&root)
            .args(["show", &format!("{rev}:crossdb/errors.txt")])
            .output()
            .map_err(|e| {
                eprintln!("crossdb-errgen: cannot run git: {e}");
                ExitCode::FAILURE
            })?;
        if out.status.success() {
            let base_text = String::from_utf8_lossy(&out.stdout);
            let base_reg = load(&base_text, &format!("{rev}:errors.txt"))?;
            for p in check_history(&base_reg, &reg) {
                eprintln!("crossdb-errgen: {p}");
                failed = true;
            }
        } else {
            // The base has no registry yet (the commit that adds it): nothing to compare.
            println!("crossdb-errgen: {rev} has no crossdb/errors.txt; history not checked");
        }
    }

    for (rel, content) in outputs(&reg) {
        let path = root.join(rel);
        if mode == "generate" {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            std::fs::write(&path, &content).map_err(|e| {
                eprintln!("crossdb-errgen: writing {}: {e}", path.display());
                ExitCode::FAILURE
            })?;
            println!("wrote {rel} ({} bytes)", content.len());
        } else {
            // A Windows checkout may have CRLF line endings; the generated text always has LF.
            let on_disk = std::fs::read_to_string(&path)
                .map(|s| s.replace("\r\n", "\n"))
                .unwrap_or_default();
            if on_disk != content {
                eprintln!(
                    "crossdb-errgen: {rel} differs from the generator's output; run `cargo run -p crossdb-errgen -- generate`"
                );
                failed = true;
            }
        }
    }
    if failed {
        return Err(ExitCode::FAILURE);
    }
    if mode == "check" {
        println!(
            "crossdb-errgen: OK. {} codes in {} classes ({} retired); the generated files match errors.txt",
            reg.codes.len(),
            reg.classes.len(),
            reg.retired.len()
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => code,
    }
}
