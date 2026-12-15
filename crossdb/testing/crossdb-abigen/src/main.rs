//! `crossdb-abigen`: generates a C ABI's header, Rust structs and C# declarations from its declaration file: CrossDB's
//! embedded-mode C ABI, `crossdb/crates/crossdb-ffi/abi/crossdb.abi` (DB 27, JAM-754), or ARCH's RPC FFI,
//! `arch/crates/arch-rpc-ffi/abi/archrpc.abi` (ARCH 8, JAM-675) and
//! `arch/crates/arch-topology-ffi/abi/archtopo.abi` (ARCH 9, JAM-676).
//!
//! - `cargo run -p crossdb-abigen -- generate [crossdb|archrpc|archtopo]` writes the three generated files.
//! - `cargo run -p crossdb-abigen -- check [crossdb|archrpc|archtopo]` regenerates them in memory and fails if a committed
//!   file differs. CI runs both. The profile is `crossdb` when none is given.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crossdb_abigen::{Abi, CROSSDB, Profile, c_header_as, csharp_as, parse_as, rust_abi_as};

/// The repository root: `crossdb/testing/crossdb-abigen` -> the repository.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
}

/// The generated files, relative to the repository root, with their content.
fn outputs(abi: &Abi, profile: &Profile) -> Vec<(&'static str, String)> {
    vec![
        (profile.header, c_header_as(abi, profile)),
        (profile.rust, rust_abi_as(abi, profile)),
        (profile.csharp, csharp_as(abi, profile)),
    ]
}

fn run() -> Result<(), ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = || {
        eprintln!("usage: crossdb-abigen generate|check [crossdb|archrpc|archtopo]");
        ExitCode::from(2)
    };
    let (mode, profile) = match args.as_slice() {
        [m] => (m.as_str(), &CROSSDB),
        [m, p] => (m.as_str(), Profile::named(p).ok_or_else(usage)?),
        _ => return Err(usage()),
    };
    if mode != "generate" && mode != "check" {
        return Err(usage());
    }
    let file = profile.decl.rsplit('/').next().unwrap_or(profile.decl);
    let root = repo_root();
    let decl = root.join(profile.decl);
    let text = std::fs::read_to_string(&decl).map_err(|e| {
        eprintln!("crossdb-abigen: reading {}: {e}", decl.display());
        ExitCode::FAILURE
    })?;
    let abi = parse_as(&text, profile).map_err(|problems| {
        for p in problems {
            eprintln!("crossdb-abigen: {file}:{}: {}", p.line, p.message);
        }
        ExitCode::FAILURE
    })?;
    let mut failed = false;
    for (rel, content) in outputs(&abi, profile) {
        let path = root.join(rel);
        if mode == "generate" {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            std::fs::write(&path, &content).map_err(|e| {
                eprintln!("crossdb-abigen: writing {}: {e}", path.display());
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
                    "crossdb-abigen: {rel} differs from the generator's output; run `cargo run -p crossdb-abigen -- generate {}`",
                    profile.name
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
            "crossdb-abigen: OK. {} {}: {} constants, {} handles, {} structs, {} exports; the generated files match {file}",
            profile.name,
            abi.version,
            abi.consts.len(),
            abi.handles.len(),
            abi.structs.len(),
            abi.exports.len()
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
