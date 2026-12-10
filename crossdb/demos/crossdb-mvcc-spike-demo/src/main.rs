//! `crossdb-mvcc-spike-demo [--no-live] [--seconds N] [--run <bench-result file> --log <bench log> [--tsv <path>]]`:
//! the JAM-954 visual demo. Part 1 (live, needs `CROSSDB_PCORES` with at least 3 CPUs) runs unless `--no-live`;
//! part 2 runs when `--run` and `--log` are given. See the library documentation.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use crossdb_bench::harness::machine::Fingerprint;
use crossdb_bench::mvcc::{Design, count};

use crossdb_bench_format::RunFile;
use crossdb_mvcc_spike_demo::{
    DECISION_GROUP, MARGIN, Row, Verdict, bytes, duration, groups, live, parse_log, peak_tsv, rate,
    rows, rule18,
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
    let (mut live_part, mut seconds) = (true, live::SECONDS);
    let mut i = 0;
    while i < args.len() {
        let value = args.get(i + 1);
        match (args[i].as_str(), value) {
            ("--no-live", _) => {
                live_part = false;
                i += 1;
                continue;
            }
            ("--seconds", Some(v)) if v.parse::<u64>().is_ok_and(|n| n > 0) => {
                seconds = v.parse().unwrap_or(live::SECONDS)
            }
            ("--run", Some(p)) => run = Some(PathBuf::from(p)),
            ("--log", Some(p)) => log = Some(PathBuf::from(p)),
            ("--tsv", Some(p)) => tsv = Some(PathBuf::from(p)),
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
        i += 2;
    }
    if run.is_some() != log.is_some() || (!live_part && run.is_none()) {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    println!("{BOLD}CrossDB spike JAM-954: MVCC version storage and garbage collection{RESET}\n");
    if live_part && let Err(e) = live_runs(seconds) {
        eprintln!("{RED}crossdb-mvcc-spike-demo: {e}{RESET}");
        return ExitCode::FAILURE;
    }
    if let (Some(run), Some(log)) = (run, log) {
        let tsv = tsv.unwrap_or_else(|| std::env::temp_dir().join("crossdb-mvcc-spike-peak.tsv"));
        if let Err(e) = overnight(&run, &log, &tsv) {
            eprintln!("{RED}crossdb-mvcc-spike-demo: {e}{RESET}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// Part 1: each design live, in turn, on the same P-cores, then the side-by-side table.
fn live_runs(seconds: u64) -> Result<(), String> {
    let cores = crossdb_bench::mvcc::performance_cores().map_err(|e| e.to_string())?;
    let threads = live::WRITERS + 1;
    if cores.len() < threads {
        return Err(format!(
            "part 1 needs {threads} P-cores in CROSSDB_PCORES, it lists {}",
            cores.len()
        ));
    }
    let fp = Fingerprint::collect(&std::env::temp_dir());
    println!(
        "{BOLD}{CYAN}1. Live: YCSB A, {} records, {} writers plus one long reader, {seconds} s per design{RESET}",
        count(live::RECORDS),
        live::WRITERS
    );
    println!(
        "   machine: {} | {} cores, {} threads | {} GiB | {} {}",
        fp.cpu_model, fp.physical_cores, fp.logical_cores, fp.memory_gib, fp.os_family, fp.arch
    );
    println!(
        "   P-cores used: CPUs {:?} (writers, then the reader)",
        &cores[..threads]
    );
    println!(
        "   {DIM}the long reader keeps one snapshot open for the whole run; no warm-up and one run each, so this shows behaviour, not results (those are part 2){RESET}"
    );
    let mut summaries = Vec::new();
    for (n, d) in live::DESIGNS.into_iter().enumerate() {
        println!("\n   {BOLD}{}{RESET}  {DIM}{}{RESET}", d.label(), about(d));
        println!(
            "   {DIM}{:>5} {:>10} {:>14} {:>14}{RESET}",
            "s", "tx/s", "version bytes", "longest chain"
        );
        let s = live::run(
            &live::Live {
                design: d,
                records: live::RECORDS,
                writers: live::WRITERS,
                duration: Duration::from_secs(seconds),
                tick: Duration::from_secs(1),
                cores: Some(&cores[..threads]),
                seed: 0x4A41_4D39_3534 ^ n as u64,
            },
            &mut |t| {
                println!(
                    "   {:>5.0} {:>10} {:>14} {:>14}",
                    t.at.as_secs_f64(),
                    rate(t.tps),
                    bytes(t.version_bytes),
                    t.longest_chain
                )
            },
        )
        .map_err(|e| format!("{}: {e}", d.label()))?;
        summaries.push(s);
    }
    println!("\n   {BOLD}Side by side{RESET}");
    println!(
        "   {DIM}{:<16} {:>10} {:>14} {:>14} {:>10} {:>12}{RESET}",
        "design", "tx/s", "peak bytes", "longest chain", "aborts", "old reads"
    );
    for s in &summaries {
        println!(
            "   {:<16} {:>10} {:>14} {:>14} {:>10} {:>12}",
            s.design.label(),
            rate(s.tps),
            bytes(s.peak_bytes),
            s.longest_chain,
            s.aborts,
            s.old_reads
        );
    }
    println!(
        "   {DIM}peak bytes: the largest of the once-a-second samples; tx/s: committed transactions over the whole run{RESET}\n"
    );
    Ok(())
}

/// One line on what a design is.
fn about(d: Design) -> &'static str {
    match d {
        Design::Proven => "the proven design: HyPer undo buffers + Steam's eager pruning",
        Design::NoEpo => "ablation: HyPer's collection alone, no eager pruning",
        Design::CopyOnPin => "candidate 2 (conjecture): the long reader copies what it needs",
        Design::InRow => "candidate 1: an in-row slot for the newest older version",
        Design::Arrays => "candidate 3 (conjecture): per-row version arrays, SIMD search",
        _ => "",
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
