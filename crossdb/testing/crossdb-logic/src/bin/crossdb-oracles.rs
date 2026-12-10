//! Builds the reference engines that come from source.
//!
//! `crossdb-oracles sqlite` fetches the pinned SQLite amalgamation, verifies it and compiles the shell into
//! `crossdb/target/oracles/` (or `CROSSDB_ORACLES_DIR`), then prints its path. A second run only prints the path.
#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["sqlite"] => match crossdb_logic::oracles::build_sqlite() {
            Ok(path) => {
                println!("{}", path.display());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!("usage: crossdb-oracles sqlite");
            ExitCode::from(2)
        }
    }
}
