//! `crossdb-crossql-demo [--root <workspace>]`: the DB 167 visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use crossdb_crossql_demo::{CONFLICT, Inputs, OUT_OF_SYNC, WRONG_CODE};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

fn caught(problems: &[String]) {
    for p in problems.iter().take(3) {
        println!("   {RED}FAIL{RESET} {p}");
    }
    if problems.len() > 3 {
        println!("   {DIM}... and {} more{RESET}", problems.len() - 3);
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = match args.as_slice() {
        [] => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
        [flag, dir] if flag == "--root" => PathBuf::from(dir),
        _ => {
            eprintln!("usage: crossdb-crossql-demo [--root <workspace>]");
            return ExitCode::from(2);
        }
    };
    let inputs = match Inputs::load(&root) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut ok = true;
    println!("{BOLD}CrossDB DB 167: CrossQL 1, the grammar and its conformance corpus{RESET}\n");

    println!(
        "{BOLD}{CYAN}1. The grammar, the corpus and the reference page pass the gates CI runs{RESET}"
    );
    match inputs.pass() {
        Ok((report, cases)) => {
            println!(
                "   {GREEN}OK{RESET}   check-grammar  {} rules, LL(1) apart from {} listed conflicts; {} keywords, {} reserved",
                report.rules, report.conflicts, report.keywords, report.reserved
            );
            println!(
                "   {GREEN}OK{RESET}   check-grammar  {} corpus queries accepted or rejected where their cases say",
                report.run.checked
            );
            println!(
                "   {GREEN}OK{RESET}   check-corpus   {cases} cases in {} files: ids, references, spec anchors, error codes",
                inputs.files.len()
            );
            println!(
                "   {GREEN}OK{RESET}   render-grammar the reference page's generated regions match the grammar files"
            );
            let fams: Vec<String> = inputs
                .families()
                .iter()
                .map(|(f, n)| format!("{f} {n}"))
                .collect();
            println!(
                "   {DIM}cases per family: {}; and {} setups (fixture){RESET}",
                fams.join(", "),
                inputs.setups()
            );
        }
        Err(problems) => {
            ok = false;
            caught(&problems);
        }
    }

    println!("\n{BOLD}{CYAN}2. An LL(1) conflict in the grammar fails check-grammar{RESET}");
    println!("   {YELLOW}edit: {}{RESET}", CONFLICT.1.trim_end());
    match inputs.conflict() {
        Ok(problems) => {
            caught(&problems);
            println!("   => {GREEN}caught: two branches start with DISTINCT{RESET}");
        }
        Err(e) => {
            ok = false;
            println!("   {RED}NOT CAUGHT{RESET} {e}");
        }
    }

    let (id, from, to) = WRONG_CODE;
    println!("\n{BOLD}{CYAN}3. A reject case with the wrong error code fails check-grammar{RESET}");
    println!(
        "   {YELLOW}edit: case {id} expects {to} (a lex error) instead of {from} (a parse error){RESET}"
    );
    match inputs.wrong_code() {
        Ok((corpus, problems)) => {
            match corpus {
                Ok(_) => println!(
                    "   {DIM}check-corpus passes: {to} is in the catalogue with the case's SQLSTATE 42601{RESET}"
                ),
                Err(p) => println!("   {DIM}check-corpus also fails: {}{RESET}", p.join("; ")),
            }
            caught(&problems);
            println!("   => {GREEN}caught: the query lexes, so it can't be a lex error{RESET}");
        }
        Err(e) => {
            ok = false;
            println!("   {RED}NOT CAUGHT{RESET} {e}");
        }
    }

    println!(
        "\n{BOLD}{CYAN}4. A reference page out of sync with the error catalogue fails render-grammar --check{RESET}"
    );
    println!(
        "   {YELLOW}edit: errors-1.txt: {}{RESET}",
        OUT_OF_SYNC.1.trim_end()
    );
    match inputs.out_of_sync() {
        Ok((line, page, want)) => {
            println!("   {RED}FAIL{RESET} CrossDB-CrossQL-Reference.md differs from line {line}");
            println!("   {DIM}page: {page}{RESET}");
            println!("   {DIM}want: {want}{RESET}");
            println!("   => {GREEN}caught: run render-grammar to regenerate the page{RESET}");
        }
        Err(e) => {
            ok = false;
            println!("   {RED}NOT CAUGHT{RESET} {e}");
        }
    }

    println!("\n{BOLD}{CYAN}5. Every edit was made in memory{RESET}");
    let changed = inputs.unchanged();
    if changed.is_empty() {
        println!(
            "   {GREEN}OK{RESET}   the {} files the demo read are byte for byte as before",
            inputs.files_watched()
        );
    } else {
        ok = false;
        for p in changed {
            println!("   {RED}CHANGED{RESET} {}", p.display());
        }
    }

    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
