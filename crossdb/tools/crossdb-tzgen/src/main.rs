//! `crossdb-tzgen`: compiles the pinned IANA time zone database in `crossdb/data/tz/` into `crossdb-types`
//! (DB 23, JAM-750).
//!
//! - `cargo run -p crossdb-tzgen -- generate` writes `crates/crossdb-types/src/time/generated_tz.rs`.
//! - `cargo run -p crossdb-tzgen -- check` regenerates it in memory and fails if the committed file differs. CI runs
//!   it, so the committed tables always match the pinned data and this generator.
//!
//! The input is zic's source format (zic.8, <https://man7.org/linux/man-pages/man8/zic.8.html>; the tz project's
//! pages are at <https://data.iana.org/time-zones/tz-link.html>). Each zone is compiled as zic compiles it into
//! explicit transitions, up to the year after which only its final yearly rules apply, plus those two rules, which
//! play the part of a TZif file's POSIX TZ string (RFC 9636, section 3.3). The representation is plain sorted arrays
//! searched by binary search; nothing here is a performance claim (rule 20).
#![forbid(unsafe_code)]

mod cal;
mod compile;
mod emit;
mod parse;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The pinned tzdata release: the directory under `crossdb/data/tz/`.
pub const TZ_RELEASE: &str = "2026f";

fn crossdb_root() -> PathBuf {
    // tools/crossdb-tzgen -> crossdb
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn main() -> ExitCode {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode != "generate" && mode != "check" {
        eprintln!("usage: crossdb-tzgen generate|check");
        return ExitCode::from(2);
    }
    let root = crossdb_root();
    let content = match emit::generate(&root.join("data").join("tz").join(TZ_RELEASE), TZ_RELEASE) {
        Ok(content) => content,
        Err(e) => {
            eprintln!("crossdb-tzgen: {e}");
            return ExitCode::FAILURE;
        }
    };
    let path = root
        .join("crates")
        .join("crossdb-types")
        .join("src")
        .join("time")
        .join("generated_tz.rs");
    if mode == "generate" {
        if let Err(e) = std::fs::write(&path, &content) {
            eprintln!("crossdb-tzgen: writing {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
        println!("wrote {} ({} bytes)", path.display(), content.len());
        return ExitCode::SUCCESS;
    }
    // A Windows checkout may have CRLF line endings; the generated text always has LF.
    let on_disk = std::fs::read_to_string(&path)
        .map(|s| s.replace("\r\n", "\n"))
        .unwrap_or_default();
    if on_disk == content {
        println!(
            "crossdb-tzgen: {} matches the pinned tzdata {TZ_RELEASE}",
            path.display()
        );
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "crossdb-tzgen: {} differs from the generator's output",
            path.display()
        );
        eprintln!("run `cargo run -p crossdb-tzgen -- generate` and commit the result");
        ExitCode::FAILURE
    }
}
