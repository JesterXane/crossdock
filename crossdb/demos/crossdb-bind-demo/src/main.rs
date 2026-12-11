//! `crossdb-bind-demo [--root <workspace>] [--scene <1-5>] [--repl]`: the DB 36 visual demo. See the library
//! documentation.
#![forbid(unsafe_code)]

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use crossdb_bind::print;
use crossdb_bind_demo::{
    MISTAKES, QUERY, Repl, STACK, authorizer_scene, bind_query, collation_of_name, corpus,
    metrics_scene, mistakes, types_scene,
};
use crossdb_crossql::lex::Dialect;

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

fn scene_query() -> bool {
    heading("1. A query over tables and a property graph, bound against the catalog");
    source(QUERY);
    match bind_query() {
        Ok(st) => {
            println!("   bound ($min given as DECIMAL(10, 2)):");
            for line in print::statement(&st, QUERY).lines() {
                println!("   {YELLOW}{line}{RESET}");
            }
            let cols = st.result_columns();
            let ok = cols.len() == 1
                && cols[0].len() == 3
                && cols[0][1].ty.name() == "DECIMAL(38, 2)"
                && !st.privileges.is_empty();
            println!(
                "   {} one result: city, late_total DECIMAL(38, 2), orders; and the privileges it needs",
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

fn scene_types() -> bool {
    heading(
        "2. Expression types: integers, SQL Server's decimals, SUM and AVG, an inferred parameter",
    );
    let rows = match types_scene() {
        Ok(r) => r,
        Err(e) => {
            println!("   {RED}FAIL{RESET} {e}");
            return false;
        }
    };
    let mut ok = true;
    for r in &rows {
        let param = r
            .param
            .as_ref()
            .map(|p| format!("  {DIM}($1 inferred as {p}){RESET}"))
            .unwrap_or_default();
        println!(
            "   {} {:<16} {BOLD}{}{RESET}{param}",
            mark(r.ok()),
            r.expr,
            r.got
        );
        ok &= r.ok();
    }
    match collation_of_name() {
        Ok(c) => {
            let good = c.contains("und-u-ks-level2");
            println!(
                "   {} customers.name keeps its column's collation: {c}",
                mark(good)
            );
            ok &= good;
        }
        Err(e) => {
            println!("   {RED}FAIL{RESET} {e}");
            ok = false;
        }
    }
    ok
}

fn scene_mistakes() -> bool {
    heading(
        "3. One semantic mistake per statement: each reported with its code, SQLSTATE and span",
    );
    let rows = match mistakes() {
        Ok(r) => r,
        Err(e) => {
            println!("   {RED}FAIL{RESET} {e}");
            return false;
        }
    };
    let mut ok = true;
    for m in &rows {
        println!();
        for line in m.report.lines() {
            if line.starts_with("error") {
                println!("   {RED}{line}{RESET}");
            } else {
                println!("   {line}");
            }
        }
        let good = m.got == m.expected;
        if !good {
            println!("   {RED}FAIL{RESET} expected {}, got {}", m.expected, m.got);
        }
        ok &= good;
    }
    println!(
        "\n   {} {} statements, {} codes, each as expected",
        mark(ok),
        MISTAKES.len(),
        rows.iter()
            .map(|m| m.got.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    );
    ok
}

fn scene_corpus(root: &std::path::Path) -> bool {
    heading("4. The conformance corpus through the binder (the check-binder gate CI runs)");
    match corpus(root) {
        Ok(run) => {
            println!(
                "   {GREEN}OK{RESET}   {} corpus cases: every bind error on its code and exact span; every other case",
                run.checked
            );
            println!(
                "        binds, with its expected result columns ({} left to the lexer, the parser or DB 50)",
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

fn scene_auth_metrics() -> bool {
    heading("5. The authorizer refuses one column of an UPDATE; the bind metrics through DB 11");
    let mut ok = true;
    match authorizer_scene() {
        Ok(rows) => {
            for (i, (text, needs, answer)) in rows.iter().enumerate() {
                source(text);
                for n in needs {
                    println!("     needs {n}");
                }
                match answer {
                    Ok(()) => println!("     {GREEN}allowed{RESET}"),
                    Err(r) => {
                        for line in r.lines() {
                            println!("     {RED}{line}{RESET}");
                        }
                    }
                }
                ok &= answer.is_ok() == (i == 0);
            }
            println!(
                "   {} the authorizer allows status and refuses total (CQ-AUTH-0001)",
                mark(ok)
            );
        }
        Err(e) => {
            println!("   {RED}FAIL{RESET} {e}");
            return false;
        }
    }
    match metrics_scene() {
        Ok(s) => {
            println!(
                "\n   {} statements from scenes 2 and 3 through bind_observed on 4 shards, exported:",
                s.statements
            );
            for line in s.console.lines() {
                println!("   {DIM}|{RESET} {line}");
            }
            for (what, passed) in s.checks() {
                println!("   {} {what}", mark(passed));
                ok &= passed;
            }
        }
        Err(e) => {
            println!("   {RED}FAIL{RESET} {e}");
            ok = false;
        }
    }
    ok
}

fn repl() -> bool {
    println!(
        "{BOLD}CrossQL binder REPL{RESET}: the catalog starts with the demo's schema and keeps your CREATE, ALTER and DROP statements. End a statement with ; or an empty line. \\gql or \\crossql sets the dialect, \\metrics shows the bind metrics, \\q quits."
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
    println!("{BOLD}CrossDB DB 36: the CrossQL binder{RESET}");
    let wanted = |n: u32| scene.is_none_or(|s| s == n);
    let mut ok = true;
    if wanted(1) {
        ok &= scene_query();
    }
    if wanted(2) {
        ok &= scene_types();
    }
    if wanted(3) {
        ok &= scene_mistakes();
    }
    if wanted(4) {
        ok &= scene_corpus(&root);
    }
    if wanted(5) {
        ok &= scene_auth_metrics();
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
    eprintln!("usage: crossdb-bind-demo [--root <workspace>] [--scene <1-5>] [--repl]");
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
            eprintln!("crossdb-bind-demo: {e}");
            ExitCode::FAILURE
        }
    }
}
