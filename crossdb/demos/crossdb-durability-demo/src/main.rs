//! `crossdb-durability-demo [--work <dir>] [--network <dir> [--network-label <text>]]`: the DB 2 visual demo. See
//! the library documentation. `--server-child <dir>` is the child process of part 3b, and `--server-table-child <dir>`
//! that of part 3d.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use crossdb_durability_demo::{
    BATCHES, FIRST_ORDER, ORDERS, Step, TableStep, Tee, alias, embedded_flush_failure,
    embedded_table_flush_failure, orders_are_sound, recovery_is_sound, restart, restart_table,
    run_server_child, run_server_table_child, self_test, server_child, server_table_child,
};
use crossdb_io::OpenError;
use crossdb_sys::events::{Event, RecordingSink};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

struct Args {
    work: PathBuf,
    network: Option<PathBuf>,
    network_label: Option<String>,
}

const USAGE: &str =
    "usage: crossdb-durability-demo [--work <dir>] [--network <dir> [--network-label <text>]]";

fn parse(args: &[String]) -> Option<Args> {
    let mut parsed = Args {
        work: PathBuf::from("durability-demo"),
        network: None,
        network_label: None,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let value = it.next()?;
        match flag.as_str() {
            "--work" => parsed.work = PathBuf::from(value),
            "--network" => parsed.network = Some(PathBuf::from(value)),
            "--network-label" => parsed.network_label = Some(value.clone()),
            _ => return None,
        }
    }
    Some(parsed)
}

fn tee(
    recording: &Arc<RecordingSink>,
    map: impl Fn(String) -> String + Send + Sync + 'static,
) -> Arc<Tee> {
    Arc::new(Tee {
        recording: recording.clone(),
        print: Box::new(move |event: &Event| {
            println!("    {DIM}{}{RESET}", event.kv_line_mapped(&map));
        }),
    })
}

fn verdict(ok: bool, text: &str) -> bool {
    let color = if ok { GREEN } else { RED };
    println!("  => {color}{text}{RESET}\n");
    ok
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, dir] = args.as_slice()
        && (flag == "--server-child" || flag == "--server-table-child")
    {
        let child = if flag == "--server-child" {
            server_child
        } else {
            server_table_child
        };
        return match child(Path::new(dir)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::from(1)
            }
        };
    }
    let Some(args) = parse(&args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    for part in [
        "local",
        "embedded",
        "server",
        "table-embedded",
        "table-server",
    ] {
        let _ = std::fs::remove_dir_all(args.work.join(part));
    }
    let recording = Arc::new(RecordingSink::new());
    let plain = |v: String| v;
    let mut all_ok = true;

    println!("{BOLD}CrossDB DB 2: the durability self-test and flush failures{RESET}");
    println!(
        "{DIM}Every open of a data directory writes 16 random pages with direct I/O, flushes them, reads them back and deletes them.{RESET}\n"
    );

    // ---- 1 ----
    println!("{BOLD}{CYAN}1. A local disk{RESET}");
    let local = args.work.join("local");
    let _ = std::fs::create_dir_all(&local);
    println!(
        "  {YELLOW}open {} (server mode, refuse on failure){RESET}",
        local.display()
    );
    let ok = match self_test(&local, tee(&recording, plain)) {
        Ok(storage) => {
            let r = storage.report();
            verdict(
                true,
                &format!(
                    "PASS: {} pages of {} bytes written, flushed and read back identical in {} ms",
                    r.pages,
                    r.page_size,
                    r.micros / 1000
                ),
            )
        }
        Err(error) => verdict(false, &format!("UNEXPECTED: {error}")),
    };
    all_ok &= ok;

    // ---- 2 ----
    println!("{BOLD}{CYAN}2. A network share{RESET}");
    match &args.network {
        None => println!(
            "  {DIM}skipped: pass --network <a directory on an SMB share or an NFS mount>{RESET}\n"
        ),
        Some(dir) => {
            let shown = args
                .network_label
                .clone()
                .unwrap_or_else(|| dir.display().to_string());
            println!("  {YELLOW}open {shown} (server mode, refuse on failure){RESET}");
            let ok = match self_test(dir, tee(&recording, alias(dir, &shown))) {
                Err(OpenError::Refused(report)) => {
                    let details: Vec<String> =
                        report.problems.iter().map(|p| p.describe()).collect();
                    verdict(
                        true,
                        &format!("REFUSED: {}", alias(dir, &shown)(details.join("; "))),
                    )
                }
                Err(error) => verdict(false, &format!("UNEXPECTED: {error}")),
                Ok(_) => verdict(false, "UNEXPECTED: the share was accepted"),
            };
            all_ok &= ok;
        }
    }

    // ---- 3a ----
    println!(
        "{BOLD}{CYAN}3a. Embedded: a flush fails, the instance is poisoned, reopening recovers{RESET}"
    );
    let embedded = args.work.join("embedded");
    let mut sound = true;
    let print_step = |step: &Step| match step {
        Step::Acknowledged {
            first,
            last,
            committed,
        } => println!(
            "  append records {first}-{last}: {GREEN}acknowledged{RESET} ({committed} committed)"
        ),
        Step::Injected => println!(
            "  {YELLOW}inject: the next fdatasync / FlushFileBuffers under {} fails{RESET}",
            embedded.display()
        ),
        Step::Failed {
            first, last, error, ..
        } => println!("  append records {first}-{last}: {RED}error{RESET}: {error}"),
        Step::Refused { call, .. } => {
            println!("  {call} again: {RED}refused{RESET} (poisoned, never retried)")
        }
        Step::Reopened { .. } => println!("  {YELLOW}reopened {}{RESET}", embedded.display()),
        Step::Recovered(recovery) => println!(
            "  recovery: {} records intact (generation {}), {} bytes cut",
            recovery.records.len(),
            recovery.generation,
            recovery.truncated_bytes
        ),
    };
    println!(
        "  {YELLOW}open {} (embedded mode){RESET}",
        embedded.display()
    );
    match embedded_flush_failure(&embedded, tee(&recording, plain), print_step) {
        Ok(steps) => {
            for step in &steps {
                match step {
                    Step::Failed { poisoned, .. } | Step::Refused { poisoned, .. } => {
                        sound &= *poisoned
                    }
                    Step::Reopened { self_test_passed } => sound &= *self_test_passed,
                    Step::Recovered(recovery) => {
                        let acknowledged = BATCHES * 2;
                        sound &= recovery_is_sound(recovery, acknowledged, acknowledged + 2);
                    }
                    Step::Acknowledged { .. } | Step::Injected => {}
                }
            }
            all_ok &= verdict(sound, "no acknowledged record lost, no torn record kept");
        }
        Err(error) => all_ok &= verdict(false, &format!("UNEXPECTED: {error}")),
    }

    // ---- 3b ----
    println!(
        "{BOLD}{CYAN}3b. Server: a flush fails, the process aborts, the restart recovers{RESET}"
    );
    let server = args.work.join("server");
    let exe = std::env::current_exe().expect("the demo's own path");
    println!(
        "  {YELLOW}child process: appends {} batches of 2, then its next flush fails{RESET}",
        BATCHES + 1
    );
    let outcome = run_server_child(&exe, &server).and_then(|child| {
        for line in &child.lines {
            println!("    {DIM}child: {line}{RESET}");
        }
        println!(
            "  child exited: {} ({})",
            if child.aborted() {
                "aborted"
            } else {
                "UNEXPECTED"
            },
            child.status
        );
        println!(
            "  {YELLOW}restart: open {} and recover{RESET}",
            server.display()
        );
        let (passed, recovery) = restart(&server, tee(&recording, plain))?;
        Ok((child, passed, recovery))
    });
    match outcome {
        Ok((child, passed, recovery)) => {
            println!(
                "  recovery: {} records intact (generation {}), {} bytes cut; the child had acknowledged {}",
                recovery.records.len(),
                recovery.generation,
                recovery.truncated_bytes,
                child.acknowledged
            );
            let sound = child.aborted()
                && passed
                && child.acknowledged == (BATCHES + 1) * 2
                && recovery_is_sound(&recovery, child.acknowledged, child.acknowledged + 2);
            all_ok &= verdict(sound, "no acknowledged record lost, no torn record kept");
        }
        Err(error) => all_ok &= verdict(false, &format!("UNEXPECTED: {error}")),
    }

    // ---- 3c ----
    println!(
        "{BOLD}{CYAN}3c. Embedded tables: a commit's flush fails, the engine is poisoned, reopening recovers{RESET}"
    );
    let table_embedded = args.work.join("table-embedded");
    let print_table_step = |step: &TableStep| match step {
        TableStep::Created => {
            println!("  created orders(id INT64 PRIMARY KEY, status TEXT NOT NULL)")
        }
        TableStep::Acknowledged { order, txn } => {
            println!("  commit order {order} (transaction {txn}): {GREEN}acknowledged{RESET}")
        }
        TableStep::Injected => println!(
            "  {YELLOW}inject: the next fdatasync / FlushFileBuffers under {} fails{RESET}",
            table_embedded.display()
        ),
        TableStep::Failed { order, error, .. } => {
            println!("  commit order {order}: {RED}error{RESET}: {error}")
        }
        TableStep::Refused { call, .. } => {
            let what = if *call == "read" {
                "a new read"
            } else {
                "commit again"
            };
            println!("  {what}: {RED}refused{RESET} (poisoned, never retried)")
        }
        TableStep::Reopened { losers, .. } => println!(
            "  {YELLOW}reopened {}{RESET}: recovery rolled back {losers} transaction(s)",
            table_embedded.display()
        ),
        TableStep::Recovered { orders } => {
            println!(
                "  the table holds {} orders: {}",
                orders.len(),
                orders
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            if orders.len() as i64 > ORDERS {
                println!(
                    "  {DIM}order {}'s commit record reached the file before its flush failed; it was never acknowledged, so keeping it is allowed{RESET}",
                    FIRST_ORDER + ORDERS
                );
            }
        }
    };
    println!(
        "  {YELLOW}open {} (embedded mode){RESET}",
        table_embedded.display()
    );
    match embedded_table_flush_failure(&table_embedded, tee(&recording, plain), print_table_step) {
        Ok(steps) => {
            let mut sound = true;
            for step in &steps {
                match step {
                    TableStep::Failed { poisoned, .. } | TableStep::Refused { poisoned, .. } => {
                        sound &= *poisoned
                    }
                    TableStep::Reopened {
                        self_test_passed, ..
                    } => sound &= *self_test_passed,
                    TableStep::Recovered { orders } => {
                        sound &= orders_are_sound(orders, ORDERS, ORDERS + 1)
                    }
                    TableStep::Created | TableStep::Acknowledged { .. } | TableStep::Injected => {}
                }
            }
            all_ok &= verdict(sound, "no acknowledged order lost, no torn order kept");
        }
        Err(error) => all_ok &= verdict(false, &format!("UNEXPECTED: {error}")),
    }

    // ---- 3d ----
    println!(
        "{BOLD}{CYAN}3d. Server tables: a commit's flush fails, the process aborts, the restart recovers{RESET}"
    );
    let table_server = args.work.join("table-server");
    println!(
        "  {YELLOW}child process: commits orders {FIRST_ORDER} to {}, one per commit, then its next flush fails{RESET}",
        FIRST_ORDER + ORDERS - 1
    );
    let outcome = run_server_table_child(&exe, &table_server).and_then(|child| {
        for line in &child.lines {
            println!("    {DIM}child: {line}{RESET}");
        }
        println!(
            "  child exited: {} ({})",
            if child.aborted() {
                "aborted"
            } else {
                "UNEXPECTED"
            },
            child.status
        );
        println!(
            "  {YELLOW}restart: open {} and recover{RESET}",
            table_server.display()
        );
        let (passed, ids) = restart_table(&table_server, tee(&recording, plain))?;
        Ok((child, passed, ids))
    });
    match outcome {
        Ok((child, passed, ids)) => {
            println!(
                "  the table holds {} orders: {}; the child had acknowledged {}",
                ids.len(),
                ids.iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
                child.acknowledged
            );
            if ids.len() as i64 > ORDERS {
                println!(
                    "  {DIM}order {}'s commit record reached the file before its flush failed; it was never acknowledged, so keeping it is allowed{RESET}",
                    FIRST_ORDER + ORDERS
                );
            }
            let acknowledged = child.acknowledged as i64;
            let sound = child.aborted()
                && passed
                && acknowledged == ORDERS
                && orders_are_sound(&ids, acknowledged, acknowledged + 1);
            all_ok &= verdict(sound, "no acknowledged order lost, no torn order kept");
        }
        Err(error) => all_ok &= verdict(false, &format!("UNEXPECTED: {error}")),
    }

    // ---- 4 ----
    println!("{BOLD}{CYAN}4. The event stream{RESET}");
    let events = recording.events();
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for event in &events {
        match counts.iter_mut().find(|(name, _)| *name == event.name()) {
            Some((_, n)) => *n += 1,
            None => counts.push((event.name(), 1)),
        }
    }
    println!(
        "  {} typed events in this process (the child's are above), one key=value line each:",
        events.len()
    );
    for (name, n) in counts {
        println!("    {name:<20} {n}");
    }
    println!();

    if all_ok {
        println!("{BOLD}{GREEN}Every part behaved as expected.{RESET}");
        ExitCode::SUCCESS
    } else {
        println!("{BOLD}{RED}A part did not behave as expected.{RESET}");
        ExitCode::from(1)
    }
}
