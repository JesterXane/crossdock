//! `crossdb-prims-demo [--vectors <file>] [--elements <n>]`: the DB 4 visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use crossdb_prims::simd::{Tier, dispatch_report};
use crossdb_prims_demo::{check_vectors, epoch_run, throughput};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

fn main() -> ExitCode {
    let mut vectors = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../vectors/hashes-v1.txt");
    let mut elements = 1 << 20;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.next()) {
            ("--vectors", Some(v)) => vectors = PathBuf::from(v),
            ("--elements", Some(v)) if v.parse::<usize>().is_ok() => elements = v.parse().unwrap(),
            _ => {
                eprintln!("usage: crossdb-prims-demo [--vectors <file>] [--elements <n>]");
                return ExitCode::from(2);
            }
        }
    }
    let mut ok = true;

    println!("{BOLD}CrossDB DB 4: primitives{RESET}\n");
    println!("{BOLD}{CYAN}1. SIMD dispatch{RESET}");
    let r = dispatch_report();
    println!("  arch      {}", r.arch);
    let feats: Vec<String> = r
        .features
        .iter()
        .map(|(n, has)| {
            if *has {
                format!("{GREEN}{n}{RESET}")
            } else {
                format!("{DIM}-{n}{RESET}")
            }
        })
        .collect();
    println!("  features  {}", feats.join(" "));
    let tiers: Vec<&str> = r.tiers.iter().map(|t| t.label()).collect();
    println!(
        "  tiers     {}  (best: {BOLD}{}{RESET})",
        tiers.join(", "),
        Tier::best()
    );
    for k in &r.kernels {
        println!("  {:<18} {}", k.kernel, k.tier);
    }
    println!("  {DIM}{}{RESET}\n", r.event().kv_line());

    println!("{BOLD}{CYAN}2. Shared vectors written by .NET, checked by Rust{RESET}");
    println!(
        "  {DIM}{}{RESET}",
        vectors.file_name().unwrap_or_default().to_string_lossy()
    );
    match std::fs::read_to_string(&vectors)
        .map_err(|e| e.to_string())
        .and_then(|t| check_vectors(&t))
    {
        Ok(results) => {
            for (alg, res) in &results {
                let mark = if res.failed.is_empty() {
                    format!("{GREEN}OK{RESET}")
                } else {
                    format!("{RED}FAIL{RESET}")
                };
                println!(
                    "  {mark}  {alg:<9} {} of {} lines match",
                    res.passed,
                    res.passed + res.failed.len()
                );
                for f in res.failed.iter().take(3) {
                    println!("        {RED}{f}{RESET}");
                }
                ok &= res.failed.is_empty();
            }
        }
        Err(e) => {
            println!("  {RED}cannot check the vectors: {e}{RESET}");
            ok = false;
        }
    }
    println!();

    println!(
        "{BOLD}{CYAN}3. Throughput per tier{RESET} {DIM}({elements} elements, best of 3 runs of >= 100 ms){RESET}"
    );
    let results = throughput(elements, Duration::from_millis(100));
    let mut kernel = "";
    for t in &results {
        if t.kernel != kernel {
            kernel = t.kernel;
            println!("  {BOLD}{kernel}{RESET}");
        }
        println!(
            "    {:<8} {:>9.0} M elements/s  {:>7.2} GB/s",
            t.tier.label(),
            t.elements / 1e6,
            t.bytes / 1e9
        );
    }
    println!();

    println!("{BOLD}{CYAN}4. Epoch-based reclamation{RESET}");
    let run = epoch_run(4, 4, 200_000);
    println!(
        "  {} readers, {} writers, {:.2} s",
        run.readers,
        run.writers,
        run.elapsed.as_secs_f64()
    );
    println!("  reads {}  (every read saw a live node)", run.reads);
    println!(
        "  swaps {}  retired {}  epoch advanced to {}",
        run.swaps, run.stats.retired, run.stats.epoch
    );
    println!(
        "  freed while running {}  freed in total {}",
        run.freed_while_running, run.dropped_total
    );
    let all_freed = run.dropped_total == run.swaps + 1 && run.reads == run.readers * 200_000;
    let mark = if all_freed {
        format!("{GREEN}OK{RESET}")
    } else {
        format!("{RED}FAIL{RESET}")
    };
    println!("  {mark}  every replaced node freed exactly once, none while readable");
    ok &= all_freed;

    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
