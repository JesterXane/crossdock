//! `crossdb-format-demo [--root <workspace>]`: the DB 10 visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use crossdb_format_demo::{EDITED, broken_decoder, corpus, edited_golden_file};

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
            eprintln!("usage: crossdb-format-demo [--root <workspace>]");
            return ExitCode::from(2);
        }
    };
    let mut ok = true;
    println!("{BOLD}CrossDB DB 10: formats are forever (rule 14){RESET}\n");

    println!("{BOLD}{CYAN}1. Every registered format version reads its golden files{RESET}");
    println!(
        "{DIM}   crossdb/formats.txt, each golden directory's DIGESTS (whole-file XXH64), then each format's decoder{RESET}"
    );
    let (outcomes, stats) = corpus(&root);
    for o in &outcomes {
        match &o.result {
            Ok((decoded, digests)) => println!(
                "   {GREEN}OK{RESET}   {:<22} {decoded} file(s) decoded, {digests} digest(s)  {DIM}{}{RESET}",
                o.name, o.golden
            ),
            Err(e) => {
                ok = false;
                println!("   {RED}FAIL{RESET} {:<22} {e}", o.name);
            }
        }
    }
    println!("   {DIM}per-version counters (crossdb_prims::format::stats):{RESET}");
    for s in stats.iter().filter(|s| s.reads > 0) {
        println!("   {DIM}{}{RESET}", s.kv_line());
    }

    println!("\n{BOLD}{CYAN}2. An incompatible decoder change fails the golden test{RESET}");
    println!(
        "   {YELLOW}seq-pack/1 decoder changed: value 7 of the 5-bit run comes back with its low bit flipped{RESET}"
    );
    match broken_decoder(&root) {
        Err(e) => println!(
            "   {RED}FAIL{RESET} {e}\n   => the file {}, offset {}, field \"{}\": {GREEN}caught, as it should be{RESET}",
            e.file, e.offset, e.field
        ),
        Ok(_) => {
            ok = false;
            println!("   {RED}UNEXPECTED: the broken decoder passed{RESET}");
        }
    }

    println!("\n{BOLD}{CYAN}3. The format gate rejects an edit to a committed golden file{RESET}");
    println!(
        "{DIM}   in a temporary git worktree of this commit (the checkout is not touched){RESET}"
    );
    match edited_golden_file(&root) {
        Ok(edit) => {
            println!(
                "   {YELLOW}{EDITED}: byte {} changed from '{}' to '{}', committed{RESET}",
                edit.offset, edit.old as char, edit.new as char
            );
            println!(
                "   {DIM}$ crossdb-policy formats --base {}{RESET}",
                &edit.base[..12]
            );
            for f in &edit.report.findings {
                println!("   {RED}FAIL{RESET} {f}");
            }
            if edit.report.is_clean() {
                ok = false;
                println!("   {RED}UNEXPECTED: the gate passed{RESET}");
            } else {
                println!("   => {RED}CI fails{RESET} on the format gate, as it should");
            }
        }
        Err(e) => {
            ok = false;
            println!("   {RED}cannot run part 3: {e}{RESET}");
        }
    }

    if ok {
        println!("\n{BOLD}{GREEN}Every check behaved as expected.{RESET}");
        ExitCode::SUCCESS
    } else {
        println!("\n{BOLD}{RED}A check did not behave as expected.{RESET}");
        ExitCode::from(1)
    }
}
