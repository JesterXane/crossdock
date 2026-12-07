//! `crossdb-gates-demo [--root <workspace>]`: the DB 1 visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use crossdb_gates_demo::{SCENARIOS, run};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = match args.as_slice() {
        [] => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
        [flag, dir] if flag == "--root" => PathBuf::from(dir),
        _ => {
            eprintln!("usage: crossdb-gates-demo [--root <workspace>]");
            return ExitCode::from(2);
        }
    };
    println!("{BOLD}CrossDB DB 1: the build gates{RESET}");
    println!(
        "{DIM}Each step copies the crossdb/ workspace to a scratch folder, makes one change, and runs crossdb-policy check.{RESET}\n"
    );
    let mut all_as_expected = true;
    for scenario in &SCENARIOS {
        println!("{BOLD}{CYAN}{}{RESET}", scenario.title);
        for line in scenario.change {
            println!("  {YELLOW}{line}{RESET}");
        }
        let outcome = match run(&root, scenario) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("cannot copy the workspace: {e}");
                return ExitCode::from(1);
            }
        };
        for f in &outcome.report.findings {
            println!("  {RED}FAIL{RESET} {f}");
        }
        if outcome.report.is_clean() {
            println!(
                "  {GREEN}OK{RESET}   {} crates and {} source files pass std-only, layering and unsafe.",
                outcome.report.crates, outcome.report.source_files
            );
        }
        let miri = if outcome.miri_crates.is_empty() {
            "none".to_string()
        } else {
            outcome.miri_crates.join(", ")
        };
        println!("  {DIM}nightly Miri would test: {miri}{RESET}");
        let verdict = match (scenario.expect, outcome.as_expected) {
            (None, true) => format!("{GREEN}CI passes{RESET}"),
            (Some(rule), true) => format!(
                "{RED}CI fails{RESET} on the {} gate, as it should",
                rule.tag()
            ),
            (_, false) => {
                all_as_expected = false;
                format!("{RED}UNEXPECTED RESULT{RESET}")
            }
        };
        println!("  => {verdict}\n");
    }
    if all_as_expected {
        println!("{BOLD}{GREEN}Every gate behaved as expected.{RESET}");
        ExitCode::SUCCESS
    } else {
        println!("{BOLD}{RED}A gate did not behave as expected.{RESET}");
        ExitCode::from(1)
    }
}
