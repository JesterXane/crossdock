//! `crossdb-bench-demo [--results <dir>] [--quick]`: the DB 9 visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use crossdb_bench::harness::runner::Config;
use crossdb_bench_demo::{AGREEMENT, PLANT, PLANTED, SUITE, agreement, machine, run, tally};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut results =
        std::env::temp_dir().join(format!("crossdb-bench-demo-{}", std::process::id()));
    let mut cfg = Config::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.next()) {
            ("--results", Some(dir)) => results = PathBuf::from(dir),
            ("--quick", None) => cfg = Config::quick(),
            _ => {
                eprintln!("usage: crossdb-bench-demo [--results <dir>] [--quick]");
                return ExitCode::from(2);
            }
        }
    }
    match demo(&results, &cfg) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{RED}crossdb-bench-demo: {e}{RESET}");
            ExitCode::FAILURE
        }
    }
}

fn demo(results: &std::path::Path, cfg: &Config) -> std::io::Result<bool> {
    println!("{BOLD}CrossDB DB 9: benchmark harness and performance regression gate{RESET}\n");

    println!("{BOLD}{CYAN}1. The machine, its class and its clocks{RESET}");
    let (fp, clocks) = machine();
    println!(
        "   {} | {} cores, {} threads | {} GiB | disk {} | {} {} {}",
        fp.cpu_model,
        fp.physical_cores,
        fp.logical_cores,
        fp.memory_gib,
        fp.disk_model,
        fp.os_family,
        fp.arch,
        fp.os_build
    );
    println!(
        "   class {GREEN}{}{RESET}  {DIM}(results are compared only within a class){RESET}",
        fp.class()
    );
    println!("   {DIM}{}{RESET}", clocks.instant.kv());
    println!("   {DIM}{}{RESET}", clocks.counter.kv());
    println!("   chosen clock: {GREEN}{}{RESET}", clocks.chosen.label());

    println!(
        "\n{BOLD}{CYAN}2. The {SUITE} suite, run twice: do the medians agree within {:.0}%?{RESET}",
        AGREEMENT * 100.0
    );
    let first = run(results, cfg, 0.0, None)?;
    let second = run(results, cfg, 0.0, Some(first.file.run.unix_s))?;
    let rows = agreement(&first.file, &second.file);
    for r in &rows {
        let c = r.change();
        let color = if c.abs() <= AGREEMENT { GREEN } else { YELLOW };
        println!(
            "   {:<46} {:>9.2} ns  {:>9.2} ns  {color}{:+.2}%{RESET}",
            r.name,
            r.first_ns,
            r.second_ns,
            c * 100.0
        );
    }
    let within = rows
        .iter()
        .filter(|r| r.change().abs() <= AGREEMENT)
        .count();
    let worst = rows.iter().map(|r| r.change().abs()).fold(0.0, f64::max);
    println!(
        "   => {within} of {} within {:.0}%; the largest difference is {:.2}%",
        rows.len(),
        AGREEMENT * 100.0,
        worst * 100.0
    );
    for s in [&first, &second] {
        if let Some(why) = &s.file.run.noisy {
            println!("   {YELLOW}run {} was noisy: {why}{RESET}", s.file.run.id);
        }
    }

    println!(
        "\n{BOLD}{CYAN}3. A planted {:.0}% slowdown in \"{PLANTED}\", judged against the baseline{RESET}",
        PLANT * 100.0
    );
    let mut last = second.file.run.unix_s;
    for _ in 0..2 {
        let s = run(results, cfg, 0.0, Some(last))?;
        println!(
            "   {DIM}baseline run {}: {}{RESET}",
            s.file.run.id,
            summary(&s.file)
        );
        last = s.file.run.unix_s;
    }
    let planted = run(results, cfg, PLANT, Some(last))?;
    println!(
        "   planted run {}: {}",
        planted.file.run.id,
        summary(&planted.file)
    );
    let mut ok = false;
    for v in &planted.file.verdicts {
        if v.name == PLANTED || v.result == "regression" {
            let color = if v.result == "regression" {
                RED
            } else {
                YELLOW
            };
            println!(
                "   {color}{}{RESET} {}  change {}  baseline {} ns over {} runs  p = {}",
                v.result,
                v.name,
                v.change
                    .map_or("none".into(), |c| format!("{:+.1}%", c * 100.0)),
                v.baseline_median_ns
                    .map_or("none".into(), |b| format!("{b:.2}")),
                v.baseline_runs,
                v.p_value.map_or("none".into(), |p| format!("{p:.4}"))
            );
        }
        if v.name == PLANTED && v.result == "regression" {
            ok = true;
        }
    }
    println!(
        "   => {}",
        if ok {
            format!("{GREEN}the planted slowdown is flagged{RESET}")
        } else {
            format!("{RED}the planted slowdown was not flagged{RESET}")
        }
    );

    println!("\n{BOLD}{CYAN}4. The run history, charted by TermRecord{RESET}");
    println!("   results tree: {}", results.display());
    println!(
        "   {DIM}$ dotnet run --project tools/Crossdock.TermRecord -- chart history --results {} --class {} --bench \"{PLANTED}\" --out <path>{RESET}",
        results.display(),
        planted.file.machine.class
    );
    Ok(ok)
}

fn summary(file: &crossdb_bench_format::RunFile) -> String {
    tally(file)
        .iter()
        .map(|(r, n)| format!("{n} {r}"))
        .collect::<Vec<_>>()
        .join(", ")
}
