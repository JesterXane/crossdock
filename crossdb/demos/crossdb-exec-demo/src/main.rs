//! `crossdb-exec-demo [--scene <1-4>] [--repl]`: the DB 41 visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use crossdb_exec_demo::{
    BIG_SORT, Demo, HELP, OPERATORS, Outcome, PLENTY, Repl, Run, SMALL, SPILLS, STACK, bytes,
    same_rows, spill_lines, table, workers_line,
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

fn leaks_none(o: &Outcome) -> bool {
    check(
        o.held_after == 0 && o.files_after == 0,
        &format!(
            "after the query: {} granted, {} spill files",
            bytes(o.held_after),
            o.files_after
        ),
    )
}

fn scene_operators(demo: &Demo) -> bool {
    let run = Run::all_cores();
    heading(&format!(
        "1. Every operator, on all {} cores: CrossQL bound, lowered, planned and run by the executor",
        run.workers
    ));
    let mut ok = true;
    for (what, sql) in OPERATORS {
        println!("\n   {BOLD}{what}{RESET}");
        source(sql);
        let o = demo.run(sql, run);
        match &o.result {
            Ok((names, rows)) => indent(&table(names, rows, 6)),
            Err(e) => {
                ok &= check(false, &format!("{}: {}", e.code, e.message));
                continue;
            }
        }
        println!(
            "   {YELLOW}morsels per worker: {}{RESET}   {DIM}{} ms{RESET}",
            workers_line(&o.per_worker),
            o.elapsed.as_millis()
        );
    }
    ok
}

fn scene_spills(demo: &Demo) -> bool {
    heading(&format!(
        "2. Spilling: the same queries with plenty of memory, then with a {} grant",
        bytes(SMALL)
    ));
    let mut ok = true;
    for (what, sql) in SPILLS {
        println!("\n   {BOLD}{what}{RESET}");
        source(sql);
        let big = demo.run(sql, Run::all_cores());
        let small = demo.run(
            sql,
            Run {
                memory: SMALL,
                ..Run::all_cores()
            },
        );
        let (Ok((_, a)), Ok((_, b))) = (&big.result, &small.result) else {
            let e = big.result.err().or(small.result.err());
            return check(false, &format!("{e:?}"));
        };
        println!(
            "   in memory: {} rows, peak grant {}, {} ms",
            a.len(),
            bytes(big.peak),
            big.elapsed.as_millis()
        );
        println!(
            "   in {}:   {} rows, peak grant {}, {} ms",
            bytes(SMALL),
            b.len(),
            bytes(small.peak),
            small.elapsed.as_millis()
        );
        for l in spill_lines(&small) {
            println!("   {YELLOW}spilled: {l}{RESET}");
        }
        ok &= check(
            big.total().spill_files == 0,
            "no spill with plenty of memory",
        );
        ok &= check(small.total().spill_files > 0, "the small grant spills");
        ok &= check(same_rows(a, b), "the same rows either way");
        ok &= check(small.peak <= SMALL, "the grant was never exceeded");
        ok &= leaks_none(&small);
    }
    ok
}

fn scene_progress(demo: &Arc<Demo>) -> bool {
    heading(&format!(
        "3. Live progress: a spilling sort, read from another thread while it runs ({} grant)",
        bytes(SMALL)
    ));
    source(BIG_SORT);
    let run = Run {
        memory: SMALL,
        ..Run::all_cores()
    };
    let running = demo.start(BIG_SORT, run);
    let mut last = String::new();
    let mut snapshots = 0;
    loop {
        let finished = running.handle.is_finished();
        let mut line = String::new();
        for p in running.progress.pipelines() {
            line.push_str(&format!(
                "{}: {}/{} morsels, {} rows   ",
                p.name,
                p.morsels_done(),
                p.morsels,
                p.rows()
            ));
        }
        if !line.is_empty() && line != last {
            println!("   {DIM}{}{RESET}", line.trim_end());
            last = line;
            snapshots += 1;
        }
        if finished {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let o = match running.handle.join() {
        Ok(o) => o,
        Err(_) => return check(false, "the query's thread panicked"),
    };
    let mut ok = check(
        o.result
            .as_ref()
            .is_ok_and(|(_, r)| r.len() == demo.lines as usize),
        "the sort returned every row",
    );
    println!(
        "   {YELLOW}morsels per worker: {}{RESET}",
        workers_line(&o.per_worker)
    );
    for l in spill_lines(&o) {
        println!("   {YELLOW}spilled: {l}{RESET}");
    }
    ok &= check(snapshots >= 1, &format!("{snapshots} progress snapshots"));
    ok &= leaks_none(&o);
    ok
}

fn scene_cancel(demo: &Demo) -> bool {
    heading("4. Cancellation: the same sort, cancelled after 3 of its morsels were read");
    source(BIG_SORT);
    let o = demo.run_cancelled(
        BIG_SORT,
        Run {
            memory: SMALL,
            ..Run::all_cores()
        },
        "order_lines",
        3,
    );
    let mut ok = match &o.result {
        Err(e) => {
            println!("   {RED}{}: {} ({}){RESET}", e.code, e.message, e.sqlstate);
            check(
                (e.code, e.sqlstate) == ("CQ-EXEC-0001", "57014"),
                "the query stopped with CQ-EXEC-0001",
            )
        }
        Ok(_) => check(false, "the query was not cancelled"),
    };
    ok &= leaks_none(&o);
    // A deadline that passes mid-query cancels it the same way.
    let o = demo.run(
        BIG_SORT,
        Run {
            memory: PLENTY,
            timeout: Some(Duration::from_millis(1)),
            ..Run::all_cores()
        },
    );
    ok &= check(
        o.result.as_ref().is_err_and(|e| e.code == "CQ-EXEC-0001"),
        "a 1 ms deadline cancels it too",
    );
    ok &= leaks_none(&o);
    ok
}

fn repl(demo: Arc<Demo>) -> bool {
    let mut r = Repl::new(demo);
    let tty = std::io::stdin().is_terminal();
    println!("{BOLD}CrossDB DB 41 executor REPL{RESET}");
    println!("{HELP}");
    println!("{DIM}{}{RESET}", r.command("\\tables").unwrap_or_default());
    let prompt = |buf: &str| {
        if tty {
            print!("{}", if buf.is_empty() { "exec> " } else { "  ... " });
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
                println!("exec> {t}");
            }
            buf.push_str(&line);
            buf.push('\n');
            if t.ends_with(';') {
                print!("{}", r.query(buf.trim().trim_end_matches(';')));
                buf.clear();
            }
        }
        prompt(&buf);
    }
    if !buf.trim().is_empty() {
        print!("{}", r.query(buf.trim().trim_end_matches(';')));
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
                Some(n @ 1..=4) => scene = Some(n),
                _ => return usage(),
            },
            _ => return usage(),
        }
    }
    let root = std::env::temp_dir().join(format!("crossdb-exec-demo-{}", std::process::id()));
    let demo = match Demo::new(&root) {
        Ok(d) => Arc::new(d),
        Err(e) => {
            eprintln!("crossdb-exec-demo: {e}");
            return ExitCode::FAILURE;
        }
    };
    let ok = if interactive {
        repl(demo)
    } else {
        println!("{BOLD}CrossDB DB 41: the vectorized, morsel-driven executor{RESET}");
        let wanted = |n: u32| scene.is_none_or(|s| s == n);
        let mut ok = true;
        if wanted(1) {
            ok &= scene_operators(&demo);
        }
        if wanted(2) {
            ok &= scene_spills(&demo);
        }
        if wanted(3) {
            ok &= scene_progress(&demo);
        }
        if wanted(4) {
            ok &= scene_cancel(&demo);
        }
        println!();
        if ok {
            let what = if scene.is_some() {
                "The scene behaved as it should."
            } else {
                "All four scenes behaved as they should."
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
    eprintln!("usage: crossdb-exec-demo [--scene <1-4>] [--repl]");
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
            eprintln!("crossdb-exec-demo: {e}");
            ExitCode::FAILURE
        }
    }
}
