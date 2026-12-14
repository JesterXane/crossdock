//! `crossdb-operators-demo [--scene <1-6>] [--repl]`: the DB 42 visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use crossdb_operators_demo::{
    CHANGES, Db, GROUPING, HASH_JOIN, HELP, MARK, MERGE_JOIN, Outcome, RECOMPUTED, Repl, STACK,
    WINDOW, metric_lines, oracles, sorted, table, uses,
};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

/// The cases each logic oracle runs in scene 6.
const ORACLE_CASES: u64 = 100;

fn heading(s: &str) {
    println!("\n{BOLD}{CYAN}{s}{RESET}");
}

fn source(text: &str) {
    println!("   {DIM}|{RESET} {text}");
}

fn indent(text: &str) {
    for line in text.lines() {
        println!("   {line}");
    }
}

fn check(ok: bool, what: &str) -> bool {
    if ok {
        println!("   {GREEN}OK{RESET}   {what}");
    } else {
        println!("   {RED}FAIL{RESET} {what}");
    }
    ok
}

fn details(o: &Outcome) {
    println!("   {YELLOW}plan: {}{RESET}", o.plan.join(" > "));
    for l in metric_lines(o) {
        println!("   {DIM}{l}{RESET}");
    }
}

/// Runs `sql`, prints its first `max` rows, plan and counters; `None` (after printing why) if it failed.
fn show(db: &mut Db, sql: &str, max: usize) -> Option<Outcome> {
    source(sql);
    match db.run(sql) {
        Ok(o) => {
            if !o.names.is_empty() {
                indent(&table(&o.names, &o.rows, max));
            }
            details(&o);
            Some(o)
        }
        Err(e) => {
            check(false, &e.to_string());
            None
        }
    }
}

fn scene_joins(db: &mut Db) -> bool {
    heading("1. Merge join next to hash join: the same join, planned two ways");
    println!("\n   {BOLD}inputs ordered on the key: a merge join{RESET}");
    let Some(m) = show(db, MERGE_JOIN, 4) else {
        return false;
    };
    println!("\n   {BOLD}unordered inputs: a hash join{RESET}");
    let Some(h) = show(db, HASH_JOIN, 4) else {
        return false;
    };
    let mut ok = check(uses(&m, "MergeJoin"), "the first plan is a merge join");
    ok &= check(
        !uses(&h, "MergeJoin") && !uses(&h, "IndexNestedLoopJoin"),
        "the second is a hash join",
    );
    ok &= check(
        sorted(&m.rows) == sorted(&h.rows),
        &format!("both give the same {} rows", m.rows.len()),
    );
    ok
}

fn scene_grouping(db: &mut Db) -> bool {
    heading("2. Grouping sets: ROLLUP, CUBE and GROUPING SETS, with GROUPING()");
    let mut ok = true;
    let mut results = Vec::new();
    for (what, sql) in GROUPING {
        println!("\n   {BOLD}{what}{RESET}");
        match show(db, sql, 16) {
            Some(o) => results.push(o),
            None => return false,
        }
    }
    // ROLLUP over (region, category): 3 x 3 detail rows, 3 region subtotals, 1 grand total.
    ok &= check(
        results[0].rows.len() == 13,
        "ROLLUP gives 9 detail rows, 3 subtotals and the grand total",
    );
    // CUBE: GROUPING() 0 (9 sets), 1 (3 regions), 2 (3 categories), 3 (the total).
    let cube: Vec<String> = results[1].rows.iter().map(|r| r[1].clone()).collect();
    ok &= check(
        cube == ["9", "3", "3", "1"],
        "CUBE gives every combination: 9, 3, 3 and 1 rows",
    );
    ok &= check(
        results[2].rows.last().is_some_and(|r| r[0] == "NULL"),
        "the empty grouping set () adds the total row",
    );
    ok
}

fn scene_mark(db: &mut Db) -> bool {
    heading("3. The mark Apply: IN, NOT IN and EXISTS as values, with SQL's three-valued logic");
    println!(
        "   {DIM}order lines with no item (NULL) make NOT IN unknown for items without a big order{RESET}"
    );
    let Some(o) = show(db, MARK, 12) else {
        return false;
    };
    let never: Vec<&str> = o.rows.iter().map(|r| r[2].as_str()).collect();
    let mut ok = check(
        never.contains(&"NULL") && never.contains(&"false"),
        "NOT IN over a subquery with a NULL gives FALSE or NULL, never TRUE",
    );
    ok &= check(
        o.rows.iter().any(|r| r[1] == "true") && o.rows.iter().any(|r| r[1] == "false"),
        "IN gives TRUE and FALSE",
    );
    ok
}

fn scene_window(db: &mut Db) -> bool {
    heading("4. Segment-tree frames: a moving 7-day window, checked against recomputation");
    let Some(w) = show(db, WINDOW, 5) else {
        return false;
    };
    println!("\n   {BOLD}the same numbers, recomputed row by row with a self-join{RESET}");
    let Some(r) = show(db, RECOMPUTED, 5) else {
        return false;
    };
    let trees: u64 = w.ops.values().map(|s| s.segment_trees).sum();
    let mut ok = check(trees == 2, "SUM and MIN were each read from a segment tree");
    ok &= check(
        w.rows == r.rows,
        &format!("all {} rows match the recomputation", w.rows.len()),
    );
    ok
}

fn scene_changes(db: &mut Db) -> bool {
    heading(
        "5. INSERT, UPDATE, MERGE and DELETE, each passing on the rows it changed, and constraint errors",
    );
    let mut ok = true;
    for (what, sql, fails) in CHANGES {
        println!("\n   {BOLD}{what}{RESET}");
        source(sql);
        let before = db.tables();
        match (db.run(sql), fails) {
            (Ok(o), None) => {
                if !o.names.is_empty() {
                    indent(&table(&o.names, &o.rows, 6));
                }
                println!("   {} rows changed", o.affected.unwrap_or(0));
                for l in metric_lines(&o)
                    .into_iter()
                    .filter(|l| l.starts_with("written"))
                {
                    println!("   {DIM}{l}{RESET}");
                }
            }
            (Err(e), Some(state)) => {
                println!("   {RED}{e}{RESET}");
                ok &= check(
                    e.sqlstate.as_deref() == Some(*state),
                    &format!("refused with SQLSTATE {state}"),
                );
                ok &= check(db.tables() == before, "no table changed");
            }
            (Ok(_), Some(state)) => ok &= check(false, &format!("expected SQLSTATE {state}")),
            (Err(e), None) => ok &= check(false, &e.to_string()),
        }
    }
    let item = db.run("FROM items |> WHERE id = 100 |> SELECT price, with_tax");
    ok &= check(
        item.is_ok_and(|o| o.rows == [["100".to_owned(), "110".to_owned()]]),
        "the inserted item took the default price 100 and with_tax 110",
    );
    ok
}

fn scene_oracles() -> bool {
    heading(&format!(
        "6. The logic oracles: {ORACLE_CASES} generated cases each, on CrossDB"
    ));
    let mut ok = true;
    for r in oracles(ORACLE_CASES) {
        match (&r.result, &r.skipped) {
            (Some(Ok(())), _) => {
                ok &= check(true, &format!("{}: {} cases, no mismatch", r.name, r.cases));
            }
            (Some(Err(report)), _) => {
                ok &= check(false, &format!("{}: a mismatch", r.name));
                indent(report);
            }
            (None, why) => println!(
                "   {DIM}--   {}: skipped ({}){RESET}",
                r.name,
                why.as_deref().unwrap_or("not run")
            ),
        }
    }
    ok
}

fn repl(db: Db) -> bool {
    let mut r = Repl::new(db);
    let tty = std::io::stdin().is_terminal();
    println!("{BOLD}CrossDB DB 42 operators REPL{RESET}");
    println!("{HELP}");
    println!("{DIM}{}{RESET}", r.command("\\tables").unwrap_or_default());
    let prompt = |buf: &str| {
        if tty {
            print!("{}", if buf.is_empty() { "ops> " } else { " ... " });
            let _ = std::io::stdout().flush();
        }
    };
    let mut buf = String::new();
    prompt(&buf);
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let t = line.trim();
        if buf.is_empty() && t.starts_with('\\') {
            match r.command(t) {
                Some(out) => println!("{out}"),
                None => return true,
            }
        } else if !t.is_empty() {
            if !tty {
                println!("ops> {t}");
            }
            buf.push_str(&line);
            buf.push('\n');
            if t.ends_with(';') {
                print!("{}", r.statement(buf.trim()));
                buf.clear();
            }
        }
        prompt(&buf);
    }
    if !buf.trim().is_empty() {
        print!("{}", r.statement(buf.trim()));
    }
    println!();
    true
}

fn run(args: Vec<String>) -> ExitCode {
    let mut interactive = false;
    let mut scene: Option<u32> = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repl" => interactive = true,
            "--scene" => match it.next().and_then(|n| n.parse().ok()) {
                Some(n @ 1..=6) => scene = Some(n),
                _ => return usage(),
            },
            _ => return usage(),
        }
    }
    let root = std::env::temp_dir().join(format!("crossdb-operators-demo-{}", std::process::id()));
    let mut db = match Db::new(&root, 4) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("crossdb-operators-demo: {e}");
            return ExitCode::FAILURE;
        }
    };
    let ok = if interactive {
        repl(db)
    } else {
        println!("{BOLD}CrossDB DB 42: the core operators{RESET}");
        let wanted = |n: u32| scene.is_none_or(|s| s == n);
        let mut ok = true;
        if wanted(1) {
            ok &= scene_joins(&mut db);
        }
        if wanted(2) {
            ok &= scene_grouping(&mut db);
        }
        if wanted(3) {
            ok &= scene_mark(&mut db);
        }
        if wanted(4) {
            ok &= scene_window(&mut db);
        }
        if wanted(5) {
            ok &= scene_changes(&mut db);
        }
        if wanted(6) {
            ok &= scene_oracles();
        }
        println!();
        if ok {
            let what = if scene.is_some() {
                "The scene behaved as it should."
            } else {
                "All six scenes behaved as they should."
            };
            println!("{GREEN}{BOLD}{what}{RESET}");
        } else {
            println!("{RED}{BOLD}A scene did not behave as it should.{RESET}");
        }
        ok
    };
    let _ = std::fs::remove_dir_all(&root);
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: crossdb-operators-demo [--scene <1-6>] [--repl]");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || run(args))
    {
        Ok(h) => h.join().unwrap_or(ExitCode::FAILURE),
        Err(e) => {
            eprintln!("crossdb-operators-demo: {e}");
            ExitCode::FAILURE
        }
    }
}
