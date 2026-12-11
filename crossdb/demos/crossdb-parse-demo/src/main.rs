//! `crossdb-parse-demo [--root <workspace>] [--scene <1-5>] [--repl]`: the DB 35 visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use crossdb_crossql::lex::Dialect;
use crossdb_crossql::metrics::parse_observed;
use crossdb_crossql::parse::parse;
use crossdb_parse_demo::{
    MISTAKES, OTHER_SHAPE, Observer, SAME_SHAPE, STACK, TREE_QUERY, corpus, describe_observed,
    fingerprints, metrics_scene, report, tree,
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

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(n - 3).collect::<String>())
    }
}

fn scene_tree() -> bool {
    heading("1. One query over tables, a property graph and documents, parsed into one typed tree");
    source(TREE_QUERY);
    let s = parse(TREE_QUERY, Dialect::CrossQl1);
    let [st] = s.statements.as_slice() else {
        println!("   {RED}FAIL{RESET} {:?}", s.diagnostics);
        return false;
    };
    let rows = tree(TREE_QUERY, st);
    println!(
        "   {} nodes; each with its kind and its exact span (line:column):",
        rows.len()
    );
    for r in &rows {
        let indent = "  ".repeat(r.depth);
        println!(
            "   {indent}{YELLOW}{}{RESET} {DIM}{}{RESET} {}",
            r.kind,
            r.at,
            clip(&r.text, 60usize.saturating_sub(indent.len()))
        );
    }
    true
}

fn scene_fingerprint() -> bool {
    heading("2. Three spellings of one query share a fingerprint; another shape does not");
    let mut all: Vec<&str> = SAME_SHAPE.to_vec();
    all.push(OTHER_SHAPE);
    let fs = match fingerprints(&all) {
        Ok(f) => f,
        Err(e) => {
            println!("   {RED}FAIL{RESET} {e}");
            return false;
        }
    };
    for (q, f) in all.iter().zip(&fs) {
        println!("   {DIM}|{RESET} {q}");
        println!(
            "     {BOLD}{:016x}{RESET}  {DIM}{}{RESET}",
            f.hash,
            f.dialect.name()
        );
    }
    println!(
        "   fingerprint text (literals and parameters masked, constant lists as ?..., names folded):"
    );
    println!("     {}", fs[0].text);
    let same = fs[..3].iter().all(|f| *f == fs[0]);
    let differs = fs[3].hash != fs[0].hash;
    let mark = |ok: bool| {
        if ok {
            format!("{GREEN}OK{RESET}  ")
        } else {
            format!("{RED}FAIL{RESET}")
        }
    };
    println!("   {} the three spellings: one fingerprint", mark(same));
    println!("   {} OR for AND: another fingerprint", mark(differs));
    same && differs
}

fn scene_mistakes() -> bool {
    heading("3. A script of mistakes: each reported where it is, and the parser goes on");
    source(MISTAKES);
    let s = parse(MISTAKES, Dialect::CrossQl1);
    for r in report(MISTAKES, &s) {
        println!();
        for line in r.lines() {
            if line.starts_with("error") {
                println!("   {RED}{line}{RESET}");
            } else if line.trim_start().starts_with("hint")
                || line.trim_start().starts_with("did you mean")
            {
                println!("   {GREEN}{line}{RESET}");
            } else {
                println!("   {line}");
            }
        }
    }
    let total = MISTAKES.split(';').count();
    println!(
        "\n   {} errors in {total} statements; the statement without a mistake parsed ({} of {total})",
        s.diagnostics.len(),
        s.statements.len()
    );
    s.statements.len() == 1 && s.diagnostics.len() == total - 1
}

fn scene_corpus(root: &std::path::Path) -> bool {
    heading("4. The conformance corpus through the parser (the check-parser gate CI runs)");
    match corpus(root) {
        Ok(run) => {
            println!(
                "   {GREEN}OK{RESET}   {} corpus queries: every valid one parsed, printed and parsed back to the same tree;",
                run.checked
            );
            println!("        every lex or parse error on its catalogue code and exact span");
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
    heading(
        "5. Parse metrics: a workload through parse_observed, exported by DB 11's console exporter",
    );
    let s = metrics_scene();
    println!(
        "   {} scripts in CROSSQL 1 and GQL on 4 shards; every tenth followed by one of scene 3's mistakes",
        s.scripts
    );
    for line in s.console.lines() {
        println!("   {DIM}|{RESET} {line}");
    }
    let mut ok = true;
    for (what, passed) in s.checks() {
        let mark = if passed {
            format!("{GREEN}OK{RESET}  ")
        } else {
            format!("{RED}FAIL{RESET}")
        };
        println!("   {mark} {what}");
        ok &= passed;
    }
    ok
}

fn repl() -> bool {
    println!(
        "{BOLD}CrossQL REPL{RESET}: type a statement and end it with ; or an empty line. \\gql or \\crossql sets the session dialect, \\metrics shows the parse metrics, \\q quits."
    );
    let mut session = Dialect::CrossQl1;
    let obs = Observer::new(1);
    let show = |text: &str, d: Dialect| {
        let o = parse_observed(text, d, &obs.metrics, 0);
        print!("{}", describe_observed(text, &o));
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
    prompt(&buf, session);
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
                    session = Dialect::Gql;
                    prompt(&buf, session);
                    continue;
                }
                "\\crossql" => {
                    session = Dialect::CrossQl1;
                    prompt(&buf, session);
                    continue;
                }
                "\\metrics" => {
                    print!("{}", obs.export());
                    prompt(&buf, session);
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
            show(&buf, session);
            buf.clear();
        }
        prompt(&buf, session);
    }
    if !buf.trim().is_empty() {
        show(&buf, session);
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
    println!("{BOLD}CrossDB DB 35: the CrossQL parser{RESET}");
    let wanted = |n: u32| scene.is_none_or(|s| s == n);
    let mut ok = true;
    if wanted(1) {
        ok &= scene_tree();
    }
    if wanted(2) {
        ok &= scene_fingerprint();
    }
    if wanted(3) {
        ok &= scene_mistakes();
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
    eprintln!("usage: crossdb-parse-demo [--root <workspace>] [--scene <1-5>] [--repl]");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The parser needs 4 MiB of stack (user decision 15).
    match std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || run(args))
    {
        Ok(h) => h.join().unwrap_or(ExitCode::FAILURE),
        Err(e) => {
            eprintln!("crossdb-parse-demo: {e}");
            ExitCode::FAILURE
        }
    }
}
