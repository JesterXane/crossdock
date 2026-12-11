//! `crossdb-plan-demo [--scene <1-5>] [--paths <ddl file>] [--repl]`: the DB 46 visual demo. See the library
//! documentation.
#![forbid(unsafe_code)]

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use crossdb_bind::ScanPolicy;
use crossdb_opt::{Planned, write_rows};
use crossdb_plan_demo::{
    EXEMPT_OTHER, EXEMPT_QUERY, EXPLAINS, FORBID_INDEX, FORBID_QUERY, ROUNDS, Repl, STACK, catalog,
    exempt_scene, explain, forbid_scene, metrics_scene, outcome, plan_paths, tree,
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

fn fail(e: &str) -> bool {
    println!("   {RED}FAIL{RESET} {e}");
    false
}

/// Prints a plan tree, each access line in yellow.
fn draw(text: &str) {
    for line in text.lines() {
        if line.contains(" [") {
            println!("   {YELLOW}{line}{RESET}");
        } else {
            println!("   {line}");
        }
    }
}

fn result(r: &Result<Planned, crossdb_opt::PlanError>) {
    let text = outcome(r);
    let color = if r.is_ok() { GREEN } else { RED };
    println!("   {color}{text}{RESET}");
}

fn scene_explain() -> bool {
    heading("1. EXPLAIN returns the plan as rows (crossdb-plan/1), drawn here as a tree");
    let mut cat = match catalog() {
        Ok(c) => c,
        Err(e) => return fail(&e),
    };
    let mut ok = true;
    for (i, q) in EXPLAINS.iter().enumerate() {
        println!();
        source(q);
        let rows = match explain(q, &mut cat) {
            Ok(r) => r,
            Err(e) => return fail(&e),
        };
        if i == 0 {
            println!("   {DIM}rows, in their text form:{RESET}");
            for line in write_rows(&rows).lines() {
                println!("   {DIM}{line}{RESET}");
            }
            println!("   {DIM}the same rows as a tree:{RESET}");
        }
        draw(&tree(&rows));
        let want = if i == 0 {
            "IndexNestedLoopJoin"
        } else {
            "ElementScan"
        };
        let seeks = rows
            .iter()
            .filter(|r| r.access.as_deref() == Some("index-seek"))
            .count();
        let all = rows.iter().filter(|r| r.access.is_some()).count();
        let good = rows.iter().any(|r| r.operator == want) && seeks == all && all > 1;
        println!(
            "   {} {want}: every read is an index seek ({seeks} of {all})",
            mark(good)
        );
        ok &= good;
    }
    ok
}

fn scene_forbid() -> bool {
    heading(
        "2. SCAN POLICY FORBID, the default, refuses a full scan of a table until an index serves the query",
    );
    let s = match forbid_scene() {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    source(FORBID_QUERY);
    result(&s.before);
    println!("   {DIM}SET SESSION SCAN POLICY ALLOW{RESET}");
    result(&s.allowed);
    source(FORBID_INDEX);
    source(FORBID_QUERY);
    result(&s.after);
    let mut ok = true;
    for (what, passed) in s.checks() {
        println!("   {} {what}", mark(passed));
        ok &= passed;
    }
    ok
}

fn scene_exempt() -> bool {
    heading(
        "3. An exempt query path: PATH by_kind (kind) ALLOW SCAN 'reason' allows its own lookup to read the table",
    );
    let (path, other) = match exempt_scene() {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    source(EXEMPT_QUERY);
    result(&path);
    source(EXEMPT_OTHER);
    result(&other);
    let exempt = matches!(&path, Ok(Planned::Run(p)) if p.accesses()[0].exemption.is_some());
    let refused = matches!(&other, Err(e) if e.code == "CQ-PLAN-0001");
    println!(
        "   {} the path's equality lookup reads codes whole, by its declared reason",
        mark(exempt)
    );
    println!(
        "   {} a query without the path's equality is still refused",
        mark(refused)
    );
    exempt && refused
}

fn scene_paths(paths: Option<&str>) -> bool {
    heading("4. Every declared query path of a schema, planned under FORBID");
    let Some(file) = paths else {
        println!(
            "   {DIM}skipped: give the DDL with --paths <file>, for example the Messaging schema's:{RESET}"
        );
        println!(
            "   {DIM}cargo run --manifest-path ../orm/Cargo.toml -p orm-compile-demo -- check \\{RESET}"
        );
        println!(
            "   {DIM}  ../src/Modules/Crossdock.Messaging/messaging.cxs --ddl > messaging.ddl{RESET}"
        );
        return true;
    };
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => return fail(&format!("{file}: {e}")),
    };
    let plans = match plan_paths(&text) {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    for p in plans.iter().take(4) {
        println!("   {DIM}{}{RESET}", p.path);
        source(&p.statement);
        result(&p.outcome);
    }
    println!(
        "   {DIM}… and {} more{RESET}",
        plans.len().saturating_sub(4)
    );
    let bad: Vec<_> = plans.iter().filter(|p| !p.ok()).collect();
    for p in bad.iter().take(5) {
        println!("   {RED}FAIL{RESET} {}: {}", p.path, outcome(&p.outcome));
    }
    let ok = bad.is_empty() && !plans.is_empty();
    println!(
        "   {} {} of {} declared paths are index accesses under FORBID",
        mark(ok),
        plans.len() - bad.len(),
        plans.len()
    );
    ok
}

fn scene_metrics() -> bool {
    heading("5. The planning metrics through DB 11");
    let s = match metrics_scene() {
        Ok(s) => s,
        Err(e) => return fail(&e),
    };
    println!(
        "   {} statements ({ROUNDS} rounds of six) through plan_observed on 4 shards, exported:",
        ROUNDS * 6
    );
    for line in s
        .console
        .lines()
        .filter(|l| l.contains("crossql.plan.") && !l.contains("duration"))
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

fn repl() -> bool {
    println!(
        "{BOLD}CrossQL planner REPL{RESET}: each statement is bound and planned under the session's scan policy (FORBID until SET SESSION SCAN POLICY ALLOW); the catalog starts with the demo's schema (item, stock, codes, customers, warehouses, ships_to and the graph supply) and keeps your CREATE, ALTER and DROP statements. EXPLAIN prints the plan as a tree. End a statement with ; or an empty line. \\rows toggles EXPLAIN's text rows, \\metrics shows the planning metrics, \\q quits."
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
    let prompt = |buf: &str, policy: ScanPolicy| {
        let p = if !buf.is_empty() {
            "  ... ".to_string()
        } else if policy == ScanPolicy::Forbid {
            "forbid > ".to_string()
        } else {
            "allow > ".to_string()
        };
        print!("{p}");
        let _ = std::io::stdout().flush();
    };
    prompt(&buf, r.session.scan_policy);
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if echo {
            println!("{line}");
        }
        let t = line.trim();
        if buf.is_empty() {
            match t {
                "\\q" => return true,
                "\\rows" => {
                    r.rows = !r.rows;
                    println!(
                        "EXPLAIN prints {}",
                        if r.rows { "its rows" } else { "a tree" }
                    );
                    prompt(&buf, r.session.scan_policy);
                    continue;
                }
                "\\metrics" => {
                    print!("{}", r.observer.export());
                    prompt(&buf, r.session.scan_policy);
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
        prompt(&buf, r.session.scan_policy);
    }
    if !buf.trim().is_empty() {
        print!("{}", r.run(&buf));
    }
    println!();
    true
}

fn run(args: Vec<String>) -> ExitCode {
    let mut interactive = false;
    let mut scene: Option<u32> = None;
    let mut paths: Option<String> = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repl" => interactive = true,
            "--scene" => match it.next().and_then(|n| n.parse().ok()) {
                Some(n @ 1..=5) => scene = Some(n),
                _ => return usage(),
            },
            "--paths" => match it.next() {
                Some(f) => paths = Some(f),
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
    println!("{BOLD}CrossDB DB 46: EXPLAIN, access paths and SCAN POLICY FORBID{RESET}");
    let wanted = |n: u32| scene.is_none_or(|s| s == n);
    let mut ok = true;
    if wanted(1) {
        ok &= scene_explain();
    }
    if wanted(2) {
        ok &= scene_forbid();
    }
    if wanted(3) {
        ok &= scene_exempt();
    }
    if wanted(4) {
        ok &= scene_paths(paths.as_deref());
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
    eprintln!("usage: crossdb-plan-demo [--scene <1-5>] [--paths <ddl file>] [--repl]");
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
            eprintln!("crossdb-plan-demo: {e}");
            ExitCode::FAILURE
        }
    }
}
