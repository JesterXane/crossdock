//! `crossdb-crossql-e2e-demo [--scene <1-5>] [--repl]`: JAM-1057's visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use crossdb_crossql_e2e_demo::{Conn, Db, HELP, SCENES, SCHEMA, repl_statement, run_step};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

/// A fresh database directory for this run, removed afterwards.
fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("crossdb-crossql-e2e-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn scene(conn: &Conn, n: usize) -> bool {
    let s = &SCENES[n];
    println!("\n{BOLD}{CYAN}{}{RESET}", s.title);
    let mut ok = true;
    for st in s.steps {
        if !st.note.is_empty() {
            println!("\n   {BOLD}{}{RESET}", st.note);
        }
        println!("   {DIM}|{RESET} {}", st.text);
        for (i, (t, v)) in st.params.iter().enumerate() {
            println!("   {DIM}| ${} = {v} ({t}){RESET}", i + 1);
        }
        let o = run_step(conn, st);
        for l in &o.lines {
            println!("   {l}");
        }
        match (&o.detail, o.ok) {
            (Some(d), true) => println!("   {YELLOW}{d}{RESET}"),
            (Some(d), false) => println!("   {RED}FAIL{RESET} {d}"),
            (None, true) => {}
            (None, false) => println!("   {RED}FAIL{RESET}"),
        }
        ok &= o.ok;
    }
    ok
}

fn repl(conn: &Conn) {
    let tty = std::io::stdin().is_terminal();
    println!("{BOLD}CrossQL end to end, through the C ABI{RESET}");
    println!("{HELP}");
    let prompt = |buf: &str| {
        if tty {
            print!(
                "{}",
                if buf.is_empty() {
                    "crossql> "
                } else {
                    "     ... "
                }
            );
            let _ = std::io::stdout().flush();
        }
    };
    let statement = |text: &str| {
        for l in repl_statement(conn, text) {
            println!("{l}");
        }
    };
    let mut buf = String::new();
    prompt(&buf);
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let t = line.trim();
        if buf.is_empty() && t.starts_with('\\') {
            match t {
                "\\q" => return,
                "\\help" => println!("{HELP}"),
                _ => println!("unknown command {t}; \\help lists them"),
            }
        } else if !t.is_empty() {
            if !tty {
                println!(
                    "{}{t}",
                    if buf.is_empty() {
                        "crossql> "
                    } else {
                        "     ... "
                    }
                );
            }
            buf.push_str(&line);
            buf.push('\n');
            if t.ends_with(';') {
                statement(buf.trim().trim_end_matches(';'));
                buf.clear();
            }
        }
        prompt(&buf);
    }
    if !buf.trim().is_empty() {
        statement(buf.trim().trim_end_matches(';'));
    }
    println!();
}

fn main() -> ExitCode {
    let mut interactive = false;
    let mut only: Option<usize> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--repl" => interactive = true,
            "--scene" => match args.next().and_then(|n| n.parse::<usize>().ok()) {
                Some(n) if (1..=SCENES.len()).contains(&n) => only = Some(n - 1),
                _ => {
                    eprintln!("--scene takes 1 to {}", SCENES.len());
                    return ExitCode::from(2);
                }
            },
            _ => {
                eprintln!(
                    "usage: crossdb-crossql-e2e-demo [--scene <1-{}>] [--repl]",
                    SCENES.len()
                );
                return ExitCode::from(2);
            }
        }
    }
    let dir = scratch();
    let ok = {
        let db = match Db::open(&dir) {
            Ok(db) => db,
            Err(f) => {
                eprintln!("{}", f.line());
                return ExitCode::FAILURE;
            }
        };
        let conn = db.connect().expect("connects");
        let ok = if interactive {
            // The REPL starts with scene 1's tables.
            for s in SCHEMA {
                let _ = run_step(&conn, s);
            }
            repl(&conn);
            true
        } else {
            let scenes: Vec<usize> = match only {
                Some(n) => vec![n],
                None => (0..SCENES.len()).collect(),
            };
            let mut ok = true;
            for n in scenes {
                // Each scene after the first reads scene 1's tables, on its own connection's database.
                if n > 0 && only.is_some() {
                    for s in SCHEMA {
                        let _ = run_step(&conn, s);
                    }
                }
                ok &= scene(&conn, n);
            }
            if ok {
                println!("\n{GREEN}every step did what it should{RESET}");
            }
            ok
        };
        conn.disconnect().expect("disconnects");
        db.close().expect("closes");
        ok
    };
    let _ = std::fs::remove_dir_all(&dir);
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
