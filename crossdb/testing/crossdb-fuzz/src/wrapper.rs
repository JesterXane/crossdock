//! The rustc wrapper that instruments only the code under test (DB 6, JAM-733; design decision I, 2026-12-08).
//!
//! `crossdb-fuzz run` builds the fuzz binary with cargo's `RUSTC_WRAPPER` set to itself (cargo then runs
//! `<wrapper> <rustc> <args>` for every crate: <https://doc.rust-lang.org/cargo/reference/config.html#buildrustc-wrapper>).
//! Crates under test are those whose names start with one of the tool's prefixes ([`crate::cli::Tool::instrument`];
//! `crossdb_` for `crossdb-fuzz`): the crates the targets call, and the fuzz binary, which holds the targets. Each gets
//! `--cfg fuzzing` and rustc's SanitizerCoverage flags. The `crossdb-fuzz` library (the engine) gets `--cfg fuzzing`
//! only, so it is never instrumented, whichever tool builds it. LLVM's
//! own allow and ignore lists for the pass are clang driver options that rustc does not accept (checked 2026-12-08:
//! "Unknown command line argument '-sanitizer-coverage-allowlist'"), hence the per-crate choice here.

use std::process::Command;

use crate::cli::Tool;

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

/// What to add to one rustc invocation for `tool`, given its arguments (without the rustc path).
pub fn extra_flags(tool: &Tool, args: &[String]) -> Vec<String> {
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
    let types: Vec<String> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "--crate-type")
        .filter_map(|(i, _)| args.get(i + 1).cloned())
        .collect();
    let engine_library = name == "crossdb_fuzz" && !types.iter().any(|t| t == "bin");
    let under_test = tool.instrument.iter().any(|p| name.starts_with(p));
    if !engine_library && !under_test {
        return Vec::new();
    }
    let mut extra = vec![
        "--cfg".to_string(),
        "fuzzing".to_string(),
        "--check-cfg".to_string(),
        "cfg(fuzzing)".to_string(),
    ];
    let build_script = name.starts_with("build_script_");
    if !engine_library && !build_script {
        extra.extend(COVERAGE_FLAGS.iter().map(|s| s.to_string()));
    }
    extra
}

/// Runs rustc (`args[0]`) with the extra flags; returns its exit code.
pub fn run(tool: &Tool, args: &[String]) -> i32 {
    let Some((rustc, rest)) = args.split_first() else {
        eprintln!("{} wrapper: no rustc given", tool.bin);
        return 2;
    };
    let extra = extra_flags(tool, rest);
    match Command::new(rustc).args(rest).args(&extra).status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            eprintln!("{} wrapper: cannot run {rustc}: {e}", tool.bin);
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
        let lib = extra_flags(
            &Tool::CROSSDB,
            &args("--crate-name crossdb_fuzz --edition 2024 --crate-type lib src/lib.rs"),
        );
        assert!(lib.contains(&"fuzzing".to_string()));
        assert!(
            !lib.iter().any(|a| a.contains("sancov")),
            "the engine is not instrumented"
        );

        let bin = extra_flags(
            &Tool::CROSSDB,
            &args("--crate-name crossdb_fuzz --crate-type bin src/main.rs"),
        );
        assert!(
            bin.iter().any(|a| a == "passes=sancov-module"),
            "the targets are"
        );

        let prims = extra_flags(
            &Tool::CROSSDB,
            &args("--crate-name crossdb_prims --crate-type lib src/lib.rs"),
        );
        assert!(prims.iter().any(|a| a == "passes=sancov-module"));

        assert!(extra_flags(&Tool::CROSSDB, &args("-vV")).is_empty());
        assert!(extra_flags(&Tool::CROSSDB, &args("--crate-name std --crate-type lib")).is_empty());
    }

    /// Another workspace's tool (arch's, as crossdock-arch asked) instruments its own prefixes, its binary included,
    /// leaves CrossDB crates it does not name alone, and still builds the fuzz engine with `--cfg fuzzing` and no
    /// counters.
    #[test]
    fn another_tool_instruments_its_own_prefixes() {
        const ARCH: Tool = Tool {
            package: "arch-fuzz",
            bin: "arch-fuzz",
            dir: "/nowhere",
            instrument: &["arch_", "decl_lex"],
        };
        let has_cov = |v: &[String]| v.iter().any(|a| a == "passes=sancov-module");
        let has_cfg = |v: &[String]| v.iter().any(|a| a == "fuzzing");
        let bin = extra_flags(
            &ARCH,
            &args("--crate-name arch_fuzz --crate-type bin src/main.rs"),
        );
        assert!(has_cov(&bin) && has_cfg(&bin));
        let lexer = extra_flags(
            &ARCH,
            &args("--crate-name decl_lex --crate-type lib src/lib.rs"),
        );
        assert!(has_cov(&lexer));
        let engine = extra_flags(
            &ARCH,
            &args("--crate-name crossdb_fuzz --crate-type lib src/lib.rs"),
        );
        assert!(has_cfg(&engine) && !has_cov(&engine));
        assert!(
            extra_flags(
                &ARCH,
                &args("--crate-name crossdb_prims --crate-type lib src/lib.rs")
            )
            .is_empty()
        );
        assert!(
            extra_flags(
                &ARCH,
                &args("--crate-name serde --crate-type lib src/lib.rs")
            )
            .is_empty()
        );
    }
}
