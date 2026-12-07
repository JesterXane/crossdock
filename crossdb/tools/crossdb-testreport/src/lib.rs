//! `crossdb-testreport`: runs `cargo test`, streams its output, and reports the results and durations as Markdown
//! for the GitHub Actions run summary (rule 8: the CrossDB CI job reports its test results and durations).
//!
//! Stable Rust's test runner (libtest) prints human-readable text only; its JSON output and per-test times need
//! nightly-only flags (`-Z unstable-options --format json --report-time`). So this tool reads the stable text
//! output, which has the same shape on every platform:
//!
//! ```text
//!      Running unittests src/lib.rs (target/debug/deps/crossdb_sys-0123abcd)
//! running 2 tests
//! test tests::a ... ok
//! test tests::b ... FAILED
//! test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
//!    Doc-tests crossdb_sys
//! ```
//!
//! Durations are per test binary (libtest's "finished in"), plus the wall time of the whole command.
#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::time::Duration;

/// One test binary's results (a crate's unit tests, one integration test file, or a crate's doctests).
#[derive(Debug, Clone, PartialEq)]
pub struct Suite {
    /// The test binary: the crate for unit tests and doctests (`crossdb-sys`), the file stem for an integration
    /// test (`gates` for `tests/gates.rs`).
    pub krate: String,
    /// The target, such as `unittests src/lib.rs`, `tests/gates.rs` or `doctests`.
    pub target: String,
    pub passed: u64,
    pub failed: u64,
    pub ignored: u64,
    pub filtered: u64,
    /// libtest's "finished in" time.
    pub seconds: f64,
    /// The names of the failed tests.
    pub failures: Vec<String>,
    /// Whether the suite printed its `test result:` line. A suite that crashed or was killed never does.
    pub finished: bool,
}

/// Parses cargo test output (stdout and stderr interleaved) into suites, in order.
pub fn parse(output: &str) -> Vec<Suite> {
    let mut suites: Vec<Suite> = Vec::new();
    // libtest ends a failed run with a `failures:` header followed by the failed test names, indented by four
    // spaces. That list is read too, because a test that prints to the console can split a `... FAILED` line.
    let mut failure_list: Option<Vec<String>> = None;
    let output = strip_ansi(output);
    for raw in output.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if line == "failures:" {
            failure_list = Some(Vec::new());
            continue;
        }
        if let Some(list) = failure_list.as_mut() {
            if let Some(name) = line.strip_prefix("    ").filter(|n| !n.starts_with(' ')) {
                list.push(name.to_string());
                continue;
            }
            if !line.is_empty() && !line.starts_with("test result: ") {
                // The first `failures:` block holds the captured output, not the list.
                failure_list = None;
            }
        }
        if let Some(rest) = trimmed.strip_prefix("Running ") {
            // `Running unittests src/lib.rs (target/debug/deps/crossdb_sys-0123abcd)` or
            // `Running tests/gates.rs (target/debug/deps/gates-0123abcd.exe)`.
            let (target, binary) = match rest.rfind(" (") {
                Some(i) if rest.ends_with(')') => (&rest[..i], &rest[i + 2..rest.len() - 1]),
                _ => (rest, ""),
            };
            suites.push(Suite {
                krate: crate_from_binary(binary),
                target: target.to_string(),
                ..empty_suite()
            });
        } else if let Some(name) = trimmed.strip_prefix("Doc-tests ") {
            suites.push(Suite {
                krate: name.replace('_', "-"),
                target: "doctests".to_string(),
                ..empty_suite()
            });
        } else if let Some(rest) = line
            .strip_prefix("test ")
            .filter(|_| !line.starts_with("test result: "))
        {
            let Some(suite) = suites.last_mut() else {
                continue;
            };
            if let Some(name) = rest.strip_suffix(" ... FAILED") {
                suite.failures.push(name.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("test result: ") {
            let Some(suite) = suites.last_mut() else {
                continue;
            };
            suite.finished = true;
            for name in failure_list.take().unwrap_or_default() {
                if !suite.failures.contains(&name) {
                    suite.failures.push(name);
                }
            }
            for part in rest.split(';') {
                let part = part
                    .trim()
                    .trim_start_matches("ok.")
                    .trim_start_matches("FAILED.")
                    .trim();
                let mut words = part.split_whitespace();
                match (words.next(), words.next(), words.next()) {
                    (Some(n), Some("passed"), _) => suite.passed = n.parse().unwrap_or(0),
                    (Some(n), Some("failed"), _) => suite.failed = n.parse().unwrap_or(0),
                    (Some(n), Some("ignored"), _) => suite.ignored = n.parse().unwrap_or(0),
                    (Some(n), Some("filtered"), _) => suite.filtered = n.parse().unwrap_or(0),
                    (Some("finished"), Some("in"), Some(t)) => {
                        suite.seconds = t.trim_end_matches('s').parse().unwrap_or(0.0)
                    }
                    _ => {}
                }
            }
        }
    }
    suites
}

/// Removes ANSI escape sequences (CSI sequences such as `ESC [ 1 ; 32 m`), so colored cargo and libtest output
/// parses like plain output (ECMA-48, section 5.4).
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            // Parameter and intermediate bytes, then one final byte in 0x40..=0x7E.
            for c in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn empty_suite() -> Suite {
    Suite {
        krate: String::new(),
        target: String::new(),
        passed: 0,
        failed: 0,
        ignored: 0,
        filtered: 0,
        seconds: 0.0,
        failures: Vec::new(),
        finished: false,
    }
}

/// `target/debug/deps/crossdb_sys-0123abcd.exe` -> `crossdb-sys`. Cargo names test binaries
/// `<crate or test name>-<hash>`, with `-` in the crate name turned into `_`.
fn crate_from_binary(binary: &str) -> String {
    let file = binary.rsplit(['/', '\\']).next().unwrap_or(binary);
    let file = file.strip_suffix(".exe").unwrap_or(file);
    let stem = match file.rfind('-') {
        Some(i) => &file[..i],
        None => file,
    };
    stem.replace('_', "-")
}

/// Renders the run summary as GitHub-flavored Markdown.
pub fn markdown(
    title: &str,
    command: &str,
    exit_code: i32,
    wall: Duration,
    suites: &[Suite],
) -> String {
    let mut md = String::new();
    let passed: u64 = suites.iter().map(|s| s.passed).sum();
    let failed: u64 = suites.iter().map(|s| s.failed).sum();
    let ignored: u64 = suites.iter().map(|s| s.ignored).sum();
    let unfinished = suites.iter().filter(|s| !s.finished).count();
    let status = if exit_code == 0 { "passed" } else { "FAILED" };
    let _ = writeln!(md, "## {title}\n");
    let _ = writeln!(
        md,
        "`{command}` {status} (exit code {exit_code}) in {:.1} s: **{passed} passed, {failed} failed, {ignored} ignored** in {} test binaries.\n",
        wall.as_secs_f64(),
        suites.len()
    );
    if suites.is_empty() {
        let _ = writeln!(
            md,
            "No test results were found in the output; see the uploaded log.\n"
        );
        return md;
    }
    if unfinished > 0 {
        let _ = writeln!(
            md,
            "**{unfinished} test binary(ies) did not finish** (no `test result:` line): a crash, a timeout or a build failure. See the uploaded log.\n"
        );
    }
    let failures: Vec<(&Suite, &String)> = suites
        .iter()
        .flat_map(|s| s.failures.iter().map(move |f| (s, f)))
        .collect();
    if !failures.is_empty() {
        let _ = writeln!(md, "### Failed tests\n");
        for (s, f) in failures {
            let _ = writeln!(md, "- `{}` {}: `{f}`", s.krate, s.target);
        }
        md.push('\n');
    }
    let with_tests: Vec<&Suite> = suites
        .iter()
        .filter(|s| s.passed + s.failed + s.ignored > 0 || !s.finished)
        .collect();
    let empty = suites.len() - with_tests.len();
    let _ = writeln!(
        md,
        "| Test binary | Target | Passed | Failed | Ignored | Time (s) |"
    );
    let _ = writeln!(md, "| -- | -- | --: | --: | --: | --: |");
    for s in &with_tests {
        let time = if s.finished {
            format!("{:.2}", s.seconds)
        } else {
            "did not finish".to_string()
        };
        let _ = writeln!(
            md,
            "| `{}` | {} | {} | {} | {} | {time} |",
            s.krate, s.target, s.passed, s.failed, s.ignored
        );
    }
    if empty > 0 {
        let _ = writeln!(
            md,
            "\n<details><summary>{empty} test binaries with no tests yet</summary>\n"
        );
        let names: Vec<String> = suites
            .iter()
            .filter(|s| !with_tests.contains(s))
            .map(|s| format!("`{}` {}", s.krate, s.target))
            .collect();
        let _ = writeln!(md, "{}\n\n</details>", names.join(", "));
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: &str = "\
   Compiling crossdb-sys v0.1.0 (/w/crates/crossdb-sys)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.20s
     Running unittests src/lib.rs (target/debug/deps/crossdb_sys-0123abcd)

running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running tests/gates.rs (target\\debug\\deps\\gates-89ab.exe)

running 3 tests
test a_registry_dependency_fails ... ok
test slow ... ignored, takes a minute
test layering::a_violation_fails ... FAILED

failures:

---- layering::a_violation_fails stdout ----
test result: this line is test output, not the summary

failures:
    layering::a_violation_fails

test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 2 filtered out; finished in 0.42s

   Doc-tests crossdb_policy

running 1 test
test src/lib.rs - doc (line 3) ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.50s

     Running unittests src/main.rs (target/debug/deps/crossdb_cli-ffff)

running 1 test
";

    #[test]
    fn parses_suites_results_failures_and_times() {
        let suites = parse(OUTPUT);
        assert_eq!(suites.len(), 4);
        assert_eq!(
            (suites[0].krate.as_str(), suites[0].target.as_str()),
            ("crossdb-sys", "unittests src/lib.rs")
        );
        assert!(suites[0].finished);
        let gates = &suites[1];
        assert_eq!(
            (gates.krate.as_str(), gates.target.as_str()),
            ("gates", "tests/gates.rs")
        );
        assert_eq!(
            (gates.passed, gates.failed, gates.ignored, gates.filtered),
            (1, 1, 1, 2)
        );
        assert_eq!(gates.seconds, 0.42);
        assert_eq!(
            gates.failures,
            vec!["layering::a_violation_fails".to_string()]
        );
        assert_eq!(
            (suites[2].krate.as_str(), suites[2].target.as_str()),
            ("crossdb-policy", "doctests")
        );
        assert_eq!(suites[2].seconds, 1.5);
        assert!(!suites[3].finished);
    }

    #[test]
    fn renders_a_summary() {
        let md = markdown(
            "CrossDB tests (ubuntu-latest)",
            "cargo test --workspace",
            101,
            Duration::from_millis(12_340),
            &parse(OUTPUT),
        );
        assert!(md.starts_with("## CrossDB tests (ubuntu-latest)\n"), "{md}");
        assert!(md.contains("`cargo test --workspace` FAILED (exit code 101) in 12.3 s: **2 passed, 1 failed, 1 ignored** in 4 test binaries."), "{md}");
        assert!(md.contains("**1 test binary(ies) did not finish**"), "{md}");
        assert!(
            md.contains("- `gates` tests/gates.rs: `layering::a_violation_fails`"),
            "{md}"
        );
        assert!(
            md.contains("| `gates` | tests/gates.rs | 1 | 1 | 1 | 0.42 |"),
            "{md}"
        );
        assert!(
            md.contains("| `crossdb-cli` | unittests src/main.rs | 0 | 0 | 0 | did not finish |"),
            "{md}"
        );
        assert!(
            md.contains("<summary>1 test binaries with no tests yet</summary>"),
            "{md}"
        );
        assert!(
            md.contains("\n`crossdb-sys` unittests src/lib.rs\n\n</details>"),
            "{md}"
        );
    }

    #[test]
    fn parses_colored_output() {
        let colored = "\u{1b}[1m\u{1b}[92m   Doc-tests\u{1b}[0m crossdb_wal\n\nrunning 1 test\ntest x ... \u{1b}[32mok\u{1b}[0m\n\ntest result: \u{1b}[32mok\u{1b}[0m. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.25s\n";
        let suites = parse(colored);
        assert_eq!(suites.len(), 1);
        assert_eq!(
            (
                suites[0].krate.as_str(),
                suites[0].passed,
                suites[0].seconds
            ),
            ("crossdb-wal", 1, 0.25)
        );
        assert_eq!(strip_ansi("a\u{1b}[1;32mb\u{1b}[0mc"), "abc");
    }

    #[test]
    fn says_when_nothing_was_parsed() {
        let md = markdown("T", "cargo test", 101, Duration::from_secs(1), &[]);
        assert!(md.contains("No test results were found"), "{md}");
    }
}
