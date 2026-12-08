//! The rustc wrapper that instruments only the code under test (DB 6, JAM-733; design decision I, 2026-12-08).
//!
//! `crossdb-fuzz run` builds the fuzz binary with cargo's `RUSTC_WRAPPER` set to itself (cargo then runs
//! `<wrapper> <rustc> <args>` for every crate: <https://doc.rust-lang.org/cargo/reference/config.html#buildrustc-wrapper>).
//! For each CrossDB crate the wrapper adds `--cfg fuzzing`; for each crate under test it also adds rustc's
//! SanitizerCoverage flags. Crates under test are every CrossDB crate **except the `crossdb-fuzz` library** (the
//! engine): that is the engine crates the targets call, and the `crossdb-fuzz` binary, which holds the targets. LLVM's
//! own allow and ignore lists for the pass are clang driver options that rustc does not accept (checked 2026-12-08:
//! "Unknown command line argument '-sanitizer-coverage-allowlist'"), hence the per-crate choice here.

use std::process::Command;

/// The environment variable that puts the `crossdb-fuzz` binary in wrapper mode.
pub const ENV: &str = "CROSSDB_FUZZ_WRAPPER";

/// The SanitizerCoverage flags added to a crate under test.
pub const COVERAGE_FLAGS: [&str; 6] = [
    "-C",
    "passes=sancov-module",
    "-C",
    "llvm-args=-sanitizer-coverage-level=3",
    "-C",
    "llvm-args=-sanitizer-coverage-inline-8bit-counters",
];

/// What to add to one rustc invocation, given its arguments (without the rustc path).
pub fn extra_flags(args: &[String]) -> Vec<String> {
    let value_of = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let Some(name) = value_of("--crate-name") else {
        // Not a compile (for example `rustc -vV`): pass through.
        return Vec::new();
    };
    if !name.starts_with("crossdb_") {
        return Vec::new();
    }
    let mut extra = vec![
        "--cfg".to_string(),
        "fuzzing".to_string(),
        "--check-cfg".to_string(),
        "cfg(fuzzing)".to_string(),
    ];
    let types: Vec<String> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--crate-type")
        .filter_map(|(i, _)| args.get(i + 1).cloned())
        .collect();
    let engine_library = name == "crossdb_fuzz" && !types.iter().any(|t| t == "bin");
    let build_script = name.starts_with("build_script_");
    if !engine_library && !build_script {
        extra.extend(COVERAGE_FLAGS.iter().map(|s| s.to_string()));
    }
    extra
}

/// Runs rustc (`args[0]`) with the extra flags; returns its exit code.
pub fn run(args: &[String]) -> i32 {
    let Some((rustc, rest)) = args.split_first() else {
        eprintln!("crossdb-fuzz wrapper: no rustc given");
        return 2;
    };
    let extra = extra_flags(rest);
    match Command::new(rustc).args(rest).args(&extra).status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            eprintln!("crossdb-fuzz wrapper: cannot run {rustc}: {e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn only_crates_under_test_get_coverage() {
        let lib = extra_flags(&args(
            "--crate-name crossdb_fuzz --edition 2024 --crate-type lib src/lib.rs",
        ));
        assert!(lib.contains(&"fuzzing".to_string()));
        assert!(
            !lib.iter().any(|a| a.contains("sancov")),
            "the engine is not instrumented"
        );

        let bin = extra_flags(&args(
            "--crate-name crossdb_fuzz --crate-type bin src/main.rs",
        ));
        assert!(
            bin.iter().any(|a| a == "passes=sancov-module"),
            "the targets are"
        );

        let prims = extra_flags(&args(
            "--crate-name crossdb_prims --crate-type lib src/lib.rs",
        ));
        assert!(prims.iter().any(|a| a == "passes=sancov-module"));

        assert!(extra_flags(&args("-vV")).is_empty());
        assert!(extra_flags(&args("--crate-name std --crate-type lib")).is_empty());
    }
}
