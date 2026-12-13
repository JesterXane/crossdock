//! `crossdb-ucdgen`: generates `crossdb-unicode`'s lookup tables from the pinned data in `crossdb/data/`
//! (DB 24, JAM-751).
//!
//! - `cargo run -p crossdb-ucdgen -- generate` writes `crates/crossdb-unicode/src/generated/*.rs`.
//! - `cargo run -p crossdb-ucdgen -- check` regenerates them in memory and fails if a committed file differs. CI runs
//!   it, so the committed tables always match the pinned data and this generator.
//!
//! The tables are sorted ranges searched by binary search: a simple, correct representation. How the tables are laid
//! out for speed is decided by the spike JAM-942 (rule 18); until then nothing here is a performance claim.
#![forbid(unsafe_code)]

mod cldr;
mod emit;
mod locale;
mod norm;
mod regex;
mod rules;
mod uca;
mod ucd;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The pinned Unicode version: the directory under `crossdb/data/unicode/`.
pub const UNICODE_VERSION: &str = "18.0.0";

fn crossdb_root() -> PathBuf {
    // tools/crossdb-ucdgen -> crossdb
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn main() -> ExitCode {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode != "generate" && mode != "check" {
        eprintln!("usage: crossdb-ucdgen generate|check");
        return ExitCode::from(2);
    }
    let root = crossdb_root();
    let files = match emit::generate(&root.join("data")) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("crossdb-ucdgen: {e}");
            return ExitCode::FAILURE;
        }
    };
    let out_dir = root
        .join("crates")
        .join("crossdb-unicode")
        .join("src")
        .join("generated");
    let mut stale = Vec::new();
    for (name, content) in &files {
        let path = out_dir.join(name);
        if mode == "generate" {
            if let Err(e) =
                std::fs::create_dir_all(&out_dir).and_then(|()| std::fs::write(&path, content))
            {
                eprintln!("crossdb-ucdgen: writing {}: {e}", path.display());
                return ExitCode::FAILURE;
            }
            println!("wrote {} ({} bytes)", path.display(), content.len());
        } else {
            // A Windows checkout may have CRLF line endings; the generated text always has LF.
            let on_disk = std::fs::read_to_string(&path)
                .map(|s| s.replace("\r\n", "\n"))
                .unwrap_or_default();
            if on_disk != *content {
                stale.push(path);
            }
        }
    }
    if stale.is_empty() {
        if mode == "check" {
            println!(
                "crossdb-ucdgen: {} generated files match the pinned data",
                files.len()
            );
        }
        ExitCode::SUCCESS
    } else {
        for path in &stale {
            eprintln!(
                "crossdb-ucdgen: {} differs from the generator's output",
                path.display()
            );
        }
        eprintln!("run `cargo run -p crossdb-ucdgen -- generate` and commit the result");
        ExitCode::FAILURE
    }
}
