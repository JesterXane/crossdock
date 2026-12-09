//! `crossdb-crossql-corpus`: checks the CrossQL grammar and corpus. Subcommands are added with the checks.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use crossdb_crossql_corpus::{analysis, ebnf, workspace_root};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("check-grammar") => {
            let path = workspace_root().join("crates/crossdb-crossql/grammar/crossql-1.ebnf");
            let src = match std::fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("{}: {e}", path.display());
                    return ExitCode::FAILURE;
                }
            };
            let g = match ebnf::parse(&src) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("{}: {e}", path.display());
                    return ExitCode::FAILURE;
                }
            };
            let a = analysis::analyse(&g);
            for p in &a.problems {
                eprintln!("{p}");
            }
            if a.problems.is_empty() {
                println!(
                    "{} rules, {} conflicts covered by exceptions",
                    g.rules.len(),
                    a.conflicts.len()
                );
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        _ => {
            eprintln!("usage: crossdb-crossql-corpus check-grammar");
            ExitCode::from(2)
        }
    }
}
