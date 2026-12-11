//! `crossdb-ir-demo [--root <workspace>] [--scene <1-5>] [--repl]`: the DB 37 visual demo. See the library
//! documentation.
#![forbid(unsafe_code)]

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use crossdb_crossql::lex::Dialect;
use crossdb_ir::op::Op;
use crossdb_ir_demo::{
    QUERY, ROUNDS, Repl, STACK, corpus, goldens, lower_query, metrics_scene, pairs,
};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

fn heading(s: &str) {
    println!("\n{BOLD}{CYAN}{s}{RESET}");
}

fn source(text: &str) {
    for line in text.lines() {
        println!("   {DIM}|{RESET} {line}");
    }
}

fn mark(ok: bool) -> String {
    if ok {
        format!("{GREEN}OK{RESET}  ")
    } else {
        format!("{RED}FAIL{RESET}")
    }
}

/// Prints IR text, node lines in yellow and property lines dimmed.
fn ir(text: &str) {
    for line in text.lines() {
        if line.starts_with("  {") {
            println!("   {DIM}{line}{RESET}");
        } else if line.starts_with('%') || line.starts_with("return") {
            println!("   {YELLOW}{line}{RESET}");
        } else {
            println!("   {line}");
        }
    }
}

fn scene_query() -> bool {
    heading("1. A query over tables and a property graph, lowered to one logical IR");
    source(QUERY);
    match lower_query() {
        Ok((text, ops)) => {
            ir(&text);
            let ok = ["Scan", "Filter", "Match", "Aggregate", "Sort"]
                .iter()
                .all(|o| ops.contains(o));
            println!(
                "   {} one plan: the graph Match beside the Scan, Filter, Aggregate and Sort, each with its keys, cardinality and provenance",
                mark(ok)
            );
            ok
        }
        Err(e) => {
            println!("   {RED}FAIL{RESET} {e}");
            false
        }
    }
}

fn scene_pairs() -> bool {
    heading("2. A pipe query and its nested SQL lower to the same bytes (decision 21)");
    let rows = match pairs() {
        Ok(r) => r,
        Err(e) => {
            println!("   {RED}FAIL{RESET} {e}");
            return false;
        }
    };
    let mut ok = true;
    for p in &rows {
        println!();
        println!("   {DIM}pipe{RESET} {}", p.pipe);
        println!("   {DIM}SQL {RESET} {}", p.sql);
        ir(&p.ir);
        println!("   {} same IR text with --no-names", mark(p.same));
        ok &= p.same;
    }
    ok
}

fn scene_goldens(root: &std::path::Path) -> bool {
    heading(
        "3. Hand-written IR for every operator family: each golden file reads back byte for byte",
    );
    match goldens(root, "graph-03.cxir") {
        Ok(g) => {
            println!("   {DIM}{}{RESET}", g.shown.0);
            ir(&g.shown.1);
            for u in &g.unstable {
                println!("   {RED}FAIL{RESET} {u}");
            }
            let all = g.ops.len() == Op::NAMES.len();
            println!(
                "   {} {} golden files read and printed back unchanged",
                mark(g.unstable.is_empty()),
                g.files
            );
            println!(
                "   {} they use {} of the {} operators",
                mark(all),
                g.ops.len(),
                Op::NAMES.len()
            );
            g.unstable.is_empty() && all
        }
        Err(e) => {
            println!("   {RED}FAIL{RESET} {e}");
            false
        }
    }
}

fn scene_corpus(root: &std::path::Path) -> bool {
    heading("4. The conformance corpus through lowering (the check-lower gate CI runs)");
    match corpus(root) {
        Ok(run) => {
            println!(
                "   {GREEN}OK{RESET}   {} corpus cases lowered to IR that reads back canonically, or rejected with",
                run.checked
            );
            println!(
                "        the expected lowering code ({} not bound: lexer, parser, binder or DB 50)",
                run.skipped
            );
            true
        }
        Err(problems) => {
            for p in problems.iter().take(5) {
                println!("   {RED}FAIL{RESET} {p}");
            }
            false
        }
    }
}

fn scene_metrics() -> bool {
    heading("5. The lowering metrics through DB 11, by statement kind and model family");
    match metrics_scene() {
        Ok(s) => {
            let total: u64 = s.lowered.values().sum();
            println!(
                "   {total} statements ({ROUNDS} rounds of scenes 1 and 2 and six more) through lower_observed on 4 shards, exported:"
            );
            for line in s
                .console
                .lines()
                .filter(|l| l.contains("crossql.lower.duration"))
            {
                println!("   {DIM}|{RESET} {line}");
            }
            let mut ok = true;
            for (what, passed) in s.checks() {
                println!("   {} {what}", mark(passed));
                ok &= passed;
            }
            ok
        }
        Err(e) => {
            println!("   {RED}FAIL{RESET} {e}");
            false
        }
    }
}

fn repl() -> bool {
    println!(
        "{BOLD}CrossQL to IR REPL{RESET}: each statement is bound and lowered; the catalog starts with the demo's schema and keeps your CREATE, ALTER and DROP statements. End a statement with ; or an empty line. \\gql or \\crossql sets the dialect, \\metrics shows the lowering metrics, \\q quits."
    );
    let mut r = match Repl::new() {
        Ok(r) => r,
        Err(e) => {
            println!("{RED}{e}{RESET}");
            return false;
        }
    };
    let mut buf = String::new();
    let stdin = std::io::stdin();
    // Input from a file or pipe is echoed after the prompt, so a scripted session reads like a typed one.
    let echo = !stdin.is_terminal();
    let prompt = |buf: &str, d: Dialect| {
        let p = if buf.is_empty() {
            format!("{} > ", d.name())
        } else {
            "  ... ".to_string()
        };
        print!("{p}");
        let _ = std::io::stdout().flush();
    };
    prompt(&buf, r.dialect);
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if echo {
            println!("{line}");
        }
        let t = line.trim();
        if buf.is_empty() {
            match t {
                "\\q" => return true,
                "\\gql" => {
                    r.dialect = Dialect::Gql;
                    prompt(&buf, r.dialect);
                    continue;
                }
                "\\crossql" => {
                    r.dialect = Dialect::CrossQl1;
                    prompt(&buf, r.dialect);
                    continue;
                }
                "\\metrics" => {
                    print!("{}", r.observer.export());
                    prompt(&buf, r.dialect);
                    continue;
                }
                _ => {}
            }
        }
        if !t.is_empty() {
            if !buf.is_empty() {
                buf.push('\n');
            }
            buf.push_str(&line);
        }
        if (t.is_empty() || t.ends_with(';')) && !buf.trim().is_empty() {
            print!("{}", r.run(&buf));
            buf.clear();
        }
        prompt(&buf, r.dialect);
    }
    if !buf.trim().is_empty() {
        print!("{}", r.run(&buf));
    }
    println!();
    true
}

fn run(args: Vec<String>) -> ExitCode {
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut interactive = false;
    let mut scene: Option<u32> = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repl" => interactive = true,
            "--scene" => match it.next().and_then(|n| n.parse().ok()) {
                Some(n @ 1..=5) => scene = Some(n),
                _ => return usage(),
            },
            "--root" => match it.next() {
                Some(d) => root = PathBuf::from(d),
                None => return usage(),
            },
            _ => return usage(),
        }
    }
    if interactive {
        return if repl() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    println!("{BOLD}CrossDB DB 37: the logical IR{RESET}");
    let wanted = |n: u32| scene.is_none_or(|s| s == n);
    let mut ok = true;
    if wanted(1) {
        ok &= scene_query();
    }
    if wanted(2) {
        ok &= scene_pairs();
    }
    if wanted(3) {
        ok &= scene_goldens(&root);
    }
    if wanted(4) {
        ok &= scene_corpus(&root);
    }
    if wanted(5) {
        ok &= scene_metrics();
    }
    println!();
    if ok {
        let what = if scene.is_some() {
            "The scene behaved as it should."
        } else {
            "All five scenes behaved as they should."
        };
        println!("{GREEN}{BOLD}{what}{RESET}");
        ExitCode::SUCCESS
    } else {
        println!("{RED}{BOLD}A scene did not behave as it should.{RESET}");
        ExitCode::FAILURE
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: crossdb-ir-demo [--root <workspace>] [--scene <1-5>] [--repl]");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The parser needs 4 MiB of stack (DB 35's user decision 15).
    match std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || run(args))
    {
        Ok(h) => h.join().unwrap_or(ExitCode::FAILURE),
        Err(e) => {
            eprintln!("crossdb-ir-demo: {e}");
            ExitCode::FAILURE
        }
    }
}
