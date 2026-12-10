//! `crossdb-mvcc-spike-demo --run <bench-result file> --log <bench log> [--tsv <path>]`: the JAM-954 visual demo.
//! See the library documentation.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use crossdb_bench_format::RunFile;
use crossdb_mvcc_spike_demo::{
    DECISION_GROUP, MARGIN, Row, Verdict, bytes, duration, groups, parse_log, peak_tsv, rate, rows,
    rule18,
};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

const USAGE: &str =
    "usage: crossdb-mvcc-spike-demo --run <bench-result file> --log <bench log> [--tsv <path>]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut run, mut log, mut tsv) = (None, None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.next()) {
            ("--run", Some(p)) => run = Some(PathBuf::from(p)),
            ("--log", Some(p)) => log = Some(PathBuf::from(p)),
            ("--tsv", Some(p)) => tsv = Some(PathBuf::from(p)),
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(run), Some(log)) = (run, log) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let tsv = tsv.unwrap_or_else(|| std::env::temp_dir().join("crossdb-mvcc-spike-peak.tsv"));
    match overnight(&run, &log, &tsv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{RED}crossdb-mvcc-spike-demo: {e}{RESET}");
            ExitCode::FAILURE
        }
    }
}

/// Part 2: the overnight run's tables, the rule 18 verdict, and the peak-bytes TSV.
fn overnight(
    run_path: &std::path::Path,
    log_path: &std::path::Path,
    tsv: &std::path::Path,
) -> Result<(), String> {
    let read = |p: &std::path::Path| {
        std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
    };
    let run =
        RunFile::parse(&read(run_path)?).map_err(|e| format!("{}: {e}", run_path.display()))?;
    let log = parse_log(&read(log_path)?)?;
    let rows = rows(&run, &log);

    println!("{BOLD}{CYAN}2. The overnight run{RESET}");
    println!(
        "   run {} | {} | {} cores, {} threads | class {}",
        run.run.id,
        run.machine.cpu_model,
        run.machine.cores,
        run.machine.threads,
        run.machine.class
    );
    println!(
        "   {DIM}throughput: committed transactions per second, median of the runs with its 99% interval{RESET}"
    );
    for g in groups(&rows) {
        println!("\n   {BOLD}{g}{RESET}");
        println!(
            "   {DIM}{:<30} {:>9} {:>21} {:>12} {:>10} {:>8}{RESET}",
            "design", "tx/s", "99% interval", "old read p99", "peak", "aborts"
        );
        for r in rows.iter().filter(|r| r.group == g) {
            print_row(r);
        }
    }

    println!("\n   {BOLD}Rule 18 at the decision cell, {DECISION_GROUP}{RESET}");
    println!(
        "   {DIM}a candidate is recommended only if it is at least {:.0}% faster than hyper-steam and the 99% intervals do not overlap{RESET}",
        MARGIN * 100.0
    );
    match rule18(&rows, DECISION_GROUP) {
        Err(why) => println!("   {YELLOW}no verdict: {why}{RESET}"),
        Ok(verdicts) => {
            for (d, v) in verdicts {
                match v {
                    Verdict::Recommended { gain } => println!(
                        "   {:<16} {:+6.1}%  {GREEN}recommended{RESET}",
                        d.label(),
                        gain * 100.0
                    ),
                    Verdict::NotRecommended { gain, why } => println!(
                        "   {:<16} {:+6.1}%  {YELLOW}not recommended{RESET}: {why}",
                        d.label(),
                        gain * 100.0
                    ),
                    Verdict::NotMeasured { why } => println!(
                        "   {:<16} {:>7}  {DIM}not measured: {why}{RESET}",
                        d.label(),
                        ""
                    ),
                }
            }
            println!("   {DIM}the user decides either way (rule 18){RESET}");
        }
    }

    let group = if groups(&rows).iter().any(|g| g == DECISION_GROUP) {
        DECISION_GROUP.to_string()
    } else {
        groups(&rows)
            .into_iter()
            .last()
            .ok_or("the run has no mvcc results")?
    };
    std::fs::write(tsv, peak_tsv(&rows, &group)).map_err(|e| format!("{}: {e}", tsv.display()))?;
    println!(
        "\n   peak version-store bytes for {group} written to {}",
        tsv.display()
    );
    println!(
        "   {DIM}chart: dotnet run --project tools/Crossdock.TermRecord -- chart values --in {} --unit bytes --title \"Peak version-store bytes, {group}\" --out <path>{RESET}",
        tsv.display()
    );
    Ok(())
}

fn print_row(r: &Row) {
    let name = if r.limit {
        format!("{} (limit)", r.design)
    } else {
        r.design.clone()
    };
    if let Some(why) = &r.refused {
        println!("   {:<30} {YELLOW}refused: {why}{RESET}", name);
        return;
    }
    let Some(t) = r.tps else {
        println!("   {:<30} {DIM}no throughput{RESET}", name);
        return;
    };
    let p99 = r.old_read_p99_ns.map_or("-".to_string(), duration);
    let peak = if r.limit {
        "-".to_string()
    } else {
        r.peak_bytes.map_or("n/m".to_string(), bytes)
    };
    let aborts = r.aborts.map_or("-".to_string(), |a| a.to_string());
    println!(
        "   {:<30} {:>9} {:>21} {:>12} {:>10} {:>8}",
        name,
        rate(t.median),
        format!("[{}, {}]", rate(t.low), rate(t.high)),
        p99,
        peak,
        aborts
    );
}
