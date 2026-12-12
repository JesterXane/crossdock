//! `crossdb-abigen`: generates the embedded-mode C ABI's header, Rust structs and C# declarations from
//! `crossdb/crates/crossdb-ffi/abi/crossdb.abi` (DB 27, JAM-754).
//!
//! - `cargo run -p crossdb-abigen -- generate` writes the three generated files.
//! - `cargo run -p crossdb-abigen -- check` regenerates them in memory and fails if a committed file differs. CI runs
//!   it.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crossdb_abigen::{Abi, c_header, csharp, parse, rust_abi};

/// The repository root: `crossdb/testing/crossdb-abigen` -> the repository.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
}

/// The generated files, relative to the repository root, with their content.
fn outputs(abi: &Abi) -> Vec<(&'static str, String)> {
    vec![
        (
            "crossdb/crates/crossdb-ffi/include/crossdb.h",
            c_header(abi),
        ),
        ("crossdb/crates/crossdb-ffi/src/abi.rs", rust_abi(abi)),
        (
            "src/Crossdock.CrossDb.Native/CrossDbNative.g.cs",
            csharp(abi),
        ),
    ]
}

fn run() -> Result<(), ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match args.as_slice() {
        [m] if m == "generate" || m == "check" => m.as_str(),
        _ => {
            eprintln!("usage: crossdb-abigen generate | check");
            return Err(ExitCode::from(2));
        }
    };
    let root = repo_root();
    let decl = root.join("crossdb/crates/crossdb-ffi/abi/crossdb.abi");
    let text = std::fs::read_to_string(&decl).map_err(|e| {
        eprintln!("crossdb-abigen: reading {}: {e}", decl.display());
        ExitCode::FAILURE
    })?;
    let abi = parse(&text).map_err(|problems| {
        for p in problems {
            eprintln!("crossdb-abigen: crossdb.abi:{}: {}", p.line, p.message);
        }
        ExitCode::FAILURE
    })?;
    let mut failed = false;
    for (rel, content) in outputs(&abi) {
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
                    "crossdb-abigen: {rel} differs from the generator's output; run `cargo run -p crossdb-abigen -- generate`"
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
            "crossdb-abigen: OK. c-abi {}: {} constants, {} handles, {} structs, {} exports; the generated files match crossdb.abi",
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
