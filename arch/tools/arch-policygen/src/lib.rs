//! `arch-policygen` (ARCH 13, JAM-680, decisions 13 and 18): turns the repo's resilience policy catalog,
//! `contracts/policies.cxr` (format `resilience-policy/1`, wiki ARCH-Resilience-Policy-Format), into code, so
//! nothing reads the catalog at runtime.
//!
//! - `generate --root <repo>` writes `src/Crossdock.Resilience/Policies.g.cs` and
//!   `arch/crates/arch-resilience/src/policies.rs`, and, from the shared vectors' frozen catalog
//!   (`arch/crates/arch-resilience/golden/resilience-vectors/v1/policies.cxr`), the C# tests' copy
//!   `tests/Crossdock.Resilience.Tests/VectorPolicies.g.cs`.
//! - `check --root <repo>` fails (exit 1) if any of them differs from what `generate` would write, or the catalog
//!   does not parse. CI runs it.
//!
//! Exit codes: 0 done, 1 a check failed or the catalog has an error (`path:line:column: code: message`), 2 usage or
//! I/O.
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::{Path, PathBuf};

/// The C# file, relative to the repository root.
pub const CSHARP_PATH: &str = "src/Crossdock.Resilience/Policies.g.cs";
/// The Rust file, relative to the repository root.
pub const RUST_PATH: &str = "arch/crates/arch-resilience/src/policies.rs";
/// The shared vectors' frozen catalog, relative to the repository root.
pub const VECTORS_CATALOG: &str =
    "arch/crates/arch-resilience/golden/resilience-vectors/v1/policies.cxr";
/// Its C# copy for the C# vector tests, relative to the repository root.
pub const VECTORS_CSHARP_PATH: &str = "tests/Crossdock.Resilience.Tests/VectorPolicies.g.cs";

const USAGE: &str = "usage: arch-policygen generate|check [--root <repo>]";

/// The files `generate` writes for the catalog at `root`: (path relative to root, contents).
pub fn outputs(root: &Path) -> Result<Vec<(&'static str, String)>, String> {
    let path = root.join(arch_policy::CATALOG_PATH);
    let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let catalog =
        arch_policy::parse(&bytes).map_err(|e| format!("{}:{e}", arch_policy::CATALOG_PATH))?;
    let vpath = root.join(VECTORS_CATALOG);
    let vbytes =
        std::fs::read(&vpath).map_err(|e| format!("cannot read {}: {e}", vpath.display()))?;
    let vectors = arch_policy::parse(&vbytes).map_err(|e| format!("{VECTORS_CATALOG}:{e}"))?;
    Ok(vec![
        (CSHARP_PATH, arch_policy::generate_csharp(&catalog)),
        (RUST_PATH, arch_policy::generate_rust(&catalog)),
        (
            VECTORS_CSHARP_PATH,
            arch_policy::generate_csharp_as(
                &vectors,
                VECTORS_CATALOG,
                "Crossdock.Resilience.Tests",
                "VectorPolicies",
            ),
        ),
    ])
}

/// Runs the command line.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut root = PathBuf::from("..");
    let mut command = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                root = PathBuf::from(&args[i + 1]);
                i += 1;
            }
            "generate" | "check" if command.is_none() => command = Some(args[i].clone()),
            "--help" | "-h" => {
                let _ = writeln!(out, "{USAGE}");
                return 0;
            }
            other => {
                let _ = writeln!(
                    err,
                    "arch-policygen: unexpected argument {other:?}\n{USAGE}"
                );
                return 2;
            }
        }
        i += 1;
    }
    let Some(command) = command else {
        let _ = writeln!(err, "{USAGE}");
        return 2;
    };
    let files = match outputs(&root) {
        Ok(f) => f,
        Err(e) => {
            let _ = writeln!(err, "{e}");
            return if e.starts_with("cannot read") { 2 } else { 1 };
        }
    };
    let mut stale = 0;
    for (rel, text) in &files {
        let path = root.join(rel);
        let current = std::fs::read_to_string(&path)
            .ok()
            .map(|s| s.replace("\r\n", "\n"));
        if current.as_deref() == Some(text.as_str()) {
            let _ = writeln!(out, "up to date: {rel}");
            continue;
        }
        if command == "check" {
            let _ = writeln!(
                err,
                "stale: {rel} differs from contracts/policies.cxr; run `cargo run -p arch-policygen -- generate --root ..`"
            );
            stale += 1;
        } else if let Err(e) = std::fs::write(&path, text) {
            let _ = writeln!(err, "cannot write {}: {e}", path.display());
            return 2;
        } else {
            let _ = writeln!(out, "wrote: {rel}");
        }
    }
    i32::from(stale > 0)
}
