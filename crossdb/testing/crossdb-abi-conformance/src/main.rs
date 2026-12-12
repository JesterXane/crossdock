//! `crossdb-abi-conformance`: the C ABI conformance suite's command line (wiki CrossDB-C-ABI, "Conformance
//! protocol"). The C# driver uses it; the C driver's test calls the library directly.
//!
//! - `plan <execute|queue> <db-dir>`: prints the step script of one run.
//! - `compare <execute|queue>`: reads a transcript on standard input and checks it against the cases.
#![forbid(unsafe_code)]

use std::io::Read;
use std::path::Path;
use std::process::ExitCode;

use crossdb_abi_conformance::{Cases, Mode, Transcript, compare, load, plan};

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  crossdb-abi-conformance plan <execute|queue> <db-dir>\n  crossdb-abi-conformance compare <execute|queue>   (transcript on stdin)"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let files = match load() {
        Ok(f) => f,
        Err(problems) => {
            for p in problems {
                eprintln!("FAIL {p}");
            }
            return ExitCode::FAILURE;
        }
    };
    let cases = Cases::of(&files);
    let mode = |s: &String| Mode::parse(s);
    match args.as_slice() {
        [cmd, m, dir] if cmd == "plan" => {
            let Some(m) = mode(m) else { return usage() };
            match plan(&cases, m, Path::new(dir)) {
                Ok(script) => {
                    print!("{script}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("FAIL {e}");
                    ExitCode::FAILURE
                }
            }
        }
        [cmd, m] if cmd == "compare" => {
            let Some(m) = mode(m) else { return usage() };
            let mut text = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut text) {
                eprintln!("FAIL reading the transcript: {e}");
                return ExitCode::FAILURE;
            }
            let t = match Transcript::read(&text) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("FAIL {e}");
                    return ExitCode::FAILURE;
                }
            };
            let problems = compare(&cases, m, &t);
            if problems.is_empty() {
                println!(
                    "crossdb-abi-conformance: OK. {} cases match in mode {}",
                    cases.cases.len(),
                    m.name()
                );
                ExitCode::SUCCESS
            } else {
                for p in &problems {
                    eprintln!("FAIL {p}");
                }
                ExitCode::FAILURE
            }
        }
        _ => usage(),
    }
}
