//! `crossdb-fuzz-demo`: the DB 6 visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use crossdb_fuzz_demo::{
    files, fuzz_planted, planted_regressions, shrink_a_property, tlp_catches_a_logic_bug,
};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

fn indent(text: &str) {
    for line in text.lines() {
        println!("  {line}");
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .chunks(16)
        .map(|row| {
            row.iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Scene 1; returns whether it went as the demo says.
fn scene_one() -> bool {
    println!("{BOLD}{CYAN}1. The fuzzer finds a planted crash and shrinks it{RESET}");
    println!(
        "{DIM}The sample TLV parser checks a CRC-32C, then crashes only when a 0x30 record of 4 or more bytes follows 0x10 and 0x20 records.{RESET}"
    );
    if !cfg!(target_os = "linux") {
        println!(
            "  {DIM}Skipped: coverage fuzzing runs on Linux only (rustc's coverage counters do not link on Windows).{RESET}\n"
        );
        return true;
    }
    let before = files(&planted_regressions());
    println!("  {BOLD}Blind random input, 30 seconds:{RESET}");
    let blind = match fuzz_planted(&[
        "--blind",
        "--seconds",
        "30",
        "--no-corpus",
        "--seed",
        "7",
        "--expect",
        "none",
    ]) {
        Ok(r) => r,
        Err(e) => {
            println!("  {RED}cannot run cargo: {e}{RESET}");
            return false;
        }
    };
    match (&blind.crash, blind.execs) {
        (None, Some(n)) => println!("  {n} inputs run, {GREEN}no crash found{RESET}"),
        _ => indent(&blind.lines.join("\n")),
    }
    println!("  {BOLD}Coverage-guided, until the crash (at most 120 seconds):{RESET}");
    let guided = match fuzz_planted(&[
        "--seconds",
        "120",
        "--no-corpus",
        "--seed",
        "7",
        "--expect",
        "crash",
    ]) {
        Ok(r) => r,
        Err(e) => {
            println!("  {RED}cannot run cargo: {e}{RESET}");
            return false;
        }
    };
    let ok = match &guided.crash {
        Some(c) => {
            println!(
                "  {RED}crash{RESET} after {} inputs: {} at {}",
                guided.execs.unwrap_or(0),
                c.kind,
                c.at
            );
            println!("  shrunk from {} to {} bytes:", c.input, c.shrunk);
            if let Ok(bytes) = std::fs::read(&c.saved) {
                indent(&hex(&bytes));
            }
            blind.crash.is_none()
        }
        None => {
            indent(&guided.lines.join("\n"));
            false
        }
    };
    // Leave the committed regressions as they were.
    for f in files(&planted_regressions()) {
        if !before.contains(&f) {
            let _ = std::fs::remove_file(f);
        }
    }
    println!();
    ok
}

fn main() -> ExitCode {
    println!("{BOLD}CrossDB DB 6: fuzzing and property testing{RESET}\n");
    let one = scene_one();

    println!("{BOLD}{CYAN}2. A property fails and shrinks to its smallest case{RESET}");
    println!("{DIM}Property: every u64 in a list encodes to at most 9 bytes of LEB128.{RESET}");
    let two = shrink_a_property();
    indent(&two);
    println!();

    println!("{BOLD}{CYAN}3. TLP catches a planted logic bug{RESET}");
    println!(
        "{DIM}The tiny engine's planted bug: NOT NULL is TRUE. TLP checks that a query's rows equal the union of the rows\nwhere a predicate is TRUE, FALSE and NULL.{RESET}"
    );
    let three = tlp_catches_a_logic_bug();
    indent(&three);
    println!();

    let all = one && two.contains("encodes to 10 bytes") && three.contains("tlp mismatch on tiny");
    if all {
        println!("{BOLD}{GREEN}Every scene went as expected.{RESET}");
        ExitCode::SUCCESS
    } else {
        println!("{BOLD}{RED}A scene did not go as expected.{RESET}");
        ExitCode::from(1)
    }
}
