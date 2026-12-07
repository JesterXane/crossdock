//! `crossdb-runtime-demo [--work <dir>] [--fio <path>] [--size 256m] [--ramp 1] [--runtime 5] [--cores 4]`: the DB 3
//! visual demo. See the library documentation.
//!
//! `crossdb-runtime-demo digests`: one `<golden file> <digest>` line per golden file, from the workloads run now.
//! `crossdb-runtime-demo traces --out <dir>`: also writes those files into `<dir>`, for the CI cross-OS check.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use crossdb_bench::{fio, gate, parse_size, prepare_file, randread};
use crossdb_rt::sim::SimError;
use crossdb_rt::{
    ReactorChoice, ReactorKind, RealRuntime, Runtime, RuntimeConfig, SimConfig, SimRuntime,
};
use crossdb_runtime_demo::{PrintSink, digest_lines, real_mixed, replay};
use crossdb_sys::events::NoopSink;

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

const USAGE: &str = "usage: crossdb-runtime-demo [--work <dir>] [--fio <path>] [--size 256m] [--ramp 1] [--runtime 5] [--cores 4]\n       crossdb-runtime-demo digests\n       crossdb-runtime-demo traces --out <dir>";

struct Args {
    work: PathBuf,
    fio: PathBuf,
    size: u64,
    ramp: u64,
    runtime: u64,
    cores: usize,
}

fn parse(args: &[String]) -> Option<Args> {
    let mut a = Args {
        work: PathBuf::from("runtime-demo"),
        fio: PathBuf::from("fio"),
        size: 256 << 20,
        ramp: 1,
        runtime: 5,
        cores: 4,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let value = it.next()?;
        match flag.as_str() {
            "--work" => a.work = PathBuf::from(value),
            "--fio" => a.fio = PathBuf::from(value),
            "--size" => a.size = parse_size(value)?,
            "--ramp" => a.ramp = value.parse().ok()?,
            "--runtime" => a.runtime = value.parse().ok()?,
            "--cores" => a.cores = value.parse().ok().filter(|&c| c > 0)?,
            _ => return None,
        }
    }
    Some(a)
}

fn heading(n: u32, text: &str) {
    println!("{BOLD}{CYAN}Part {n}. {text}{RESET}");
}

fn verdict(ok: bool, text: &str) -> bool {
    let color = if ok { GREEN } else { RED };
    println!("  => {color}{text}{RESET}\n");
    ok
}

fn part_probe() -> bool {
    heading(1, "Which completion interface does this machine have?");
    let (kind, reason) = RealRuntime::probe(&PrintSink);
    println!(
        "  auto chooses {BOLD}{}{RESET}{}",
        kind.label(),
        reason.map(|r| format!(" ({r})")).unwrap_or_default()
    );
    let other = if cfg!(windows) {
        ReactorChoice::IoUring
    } else {
        ReactorChoice::Iocp
    };
    let forced = RealRuntime::block_on(
        RuntimeConfig {
            cores: 1,
            reactor: other,
            events: Arc::new(NoopSink),
            ..RuntimeConfig::default()
        },
        |_rt| async {},
    );
    match &forced {
        Err(e) => println!("  forcing {other:?} on this machine is refused: {DIM}{e}{RESET}"),
        Ok(()) => println!("  {RED}forcing {other:?} was accepted{RESET}"),
    }
    let expected = if cfg!(windows) {
        ReactorKind::Iocp
    } else {
        ReactorKind::IoUring
    };
    verdict(
        kind == expected && forced.is_err(),
        &format!(
            "the runtime uses {} here and refuses an interface the OS lacks",
            expected.label()
        ),
    )
}

fn part_bench(a: &Args) -> bool {
    heading(
        2,
        "4 KiB random reads, 32 in flight, one pinned core, direct I/O",
    );
    std::fs::create_dir_all(&a.work).ok();
    let file = a.work.join("randread.dat");
    if let Err(e) = prepare_file(&file, a.size) {
        return verdict(false, &format!("cannot prepare the file: {e}"));
    }
    println!(
        "  file: {} MiB of random data; {} s ramp, {} s measured",
        a.size >> 20,
        a.ramp,
        a.runtime
    );
    let mut best = None;
    let reactors = if cfg!(windows) {
        [ReactorChoice::Iocp, ReactorChoice::Fallback]
    } else {
        [ReactorChoice::IoUring, ReactorChoice::Fallback]
    };
    for choice in reactors {
        let job = randread::RandRead {
            ramp: Duration::from_secs(a.ramp),
            runtime: Duration::from_secs(a.runtime),
            reactor: choice,
            ..randread::RandRead::new(file.clone())
        };
        match randread::run(&job) {
            Ok(r) => {
                println!(
                    "  CrossDB {:<9} {BOLD}{:>9.0} IOPS{RESET}  p50 <= {} us  p99 <= {} us{}",
                    r.reactor.label(),
                    r.iops,
                    r.latency.quantile(0.5) / 1000,
                    r.latency.quantile(0.99) / 1000,
                    if r.registered {
                        "  (registered buffers)"
                    } else {
                        ""
                    }
                );
                if r.reactor != ReactorKind::Fallback {
                    best = Some(r);
                }
            }
            Err(e) => println!("  CrossDB {choice:?}: {RED}{e}{RESET}"),
        }
    }
    let Some(ours) = best else {
        return verdict(false, "the native reactor did not run");
    };
    let version = match fio::version(&a.fio) {
        Ok(v) if !v.is_empty() => v,
        _ => {
            println!(
                "  {YELLOW}fio is not installed here ({}); the CI legs run the gate with it{RESET}",
                a.fio.display()
            );
            return verdict(
                true,
                "the native reactor ran; no fio figure to compare on this machine",
            );
        }
    };
    let job = fio::FioJob {
        ramp: Duration::from_secs(a.ramp),
        runtime: Duration::from_secs(a.runtime),
        ..fio::FioJob::new(a.size)
    };
    match fio::run(&a.fio, &job, &file) {
        Ok(f) => {
            println!(
                "  {:<17} {BOLD}{:>9.0} IOPS{RESET}  (ioengine={})",
                version, f.iops, job.engine
            );
            let v = gate::judge(&ours, &f, gate::THRESHOLD);
            verdict(
                v.pass,
                &format!(
                    "CrossDB reaches {:.1}% of fio (gate: at least {:.0}%)",
                    v.ratio * 100.0,
                    v.threshold * 100.0
                ),
            )
        }
        Err(e) => verdict(false, &format!("fio failed: {e}")),
    }
}

fn part_replay() -> bool {
    heading(3, "A seeded simulation replays byte for byte");
    let r = replay("mixed", 7, 2);
    println!("  mixed workload, seed 7, 2 simulated cores:");
    println!("    run 1: {}", r.first);
    println!("    run 2: {}", r.second);
    match r.golden {
        Some((d, same)) => println!(
            "    golden {}: {d} ({})",
            r.file,
            if same { "identical bytes" } else { "DIFFERENT" }
        ),
        None => println!("    {RED}no golden file {}{RESET}", r.file),
    }
    println!("  the first scheduling steps, decoded:");
    for rec in r.records.iter().take(10) {
        println!("    {DIM}{rec}{RESET}");
    }
    println!("    {DIM}... {} records{RESET}", r.records.len());
    let other = replay("mixed", 8, 2);
    println!(
        "  seed 8: {}; same result: {}",
        other.first,
        other.log == r.log
    );
    let stuck = SimRuntime::run(SimConfig::with_seed(5), |rt| async move {
        let listener = rt.listen("127.0.0.1:0".parse().unwrap())?;
        rt.accept(&listener).await.map(|_| ())
    });
    let deadlock = matches!(stuck.output, Err(SimError::Deadlock { .. }));
    if let Err(e) = &stuck.output {
        println!("  a task accepting a connection nobody makes: {YELLOW}{e}{RESET}");
    }
    verdict(
        r.identical
            && r.golden.is_some_and(|(_, same)| same)
            && other.first != r.first
            && other.log == r.log
            && deadlock,
        "same seed, same bytes as the golden trace; another seed, another path to the same answer; deadlock caught",
    )
}

fn part_metrics(a: &Args) -> bool {
    heading(
        4,
        &format!("The shared workload on the real runtime, {} cores", a.cores),
    );
    match real_mixed(&a.work.join("mixed"), a.cores, Arc::new(PrintSink)) {
        Ok((log, metrics)) => {
            for line in log.iter().take(4) {
                println!("    {DIM}{line}{RESET}");
            }
            for line in metrics.kv_lines() {
                println!("    {line}");
            }
            let t = metrics.total();
            verdict(
                t.io_completed > 0 && t.messages_sent == t.messages_received,
                &format!(
                    "{} I/O operations, {} cross-core messages, every message delivered",
                    t.io_completed, t.messages_sent
                ),
            )
        }
        Err(e) => verdict(false, &format!("the workload failed: {e}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [cmd, flag, dir] = args.as_slice()
        && cmd == "traces"
        && flag == "--out"
    {
        return match crossdb_runtime_demo::write_traces(std::path::Path::new(dir)) {
            Ok(lines) => {
                for line in lines {
                    println!("{line}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("cannot write the traces: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if args.first().map(String::as_str) == Some("digests") {
        for line in digest_lines() {
            println!("{line}");
        }
        return ExitCode::SUCCESS;
    }
    let Some(a) = parse(&args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    println!("{BOLD}CrossDB DB 3: the runtime{RESET}\n");
    let results = [
        part_probe(),
        part_bench(&a),
        part_replay(),
        part_metrics(&a),
    ];
    let passed = results.iter().filter(|&&r| r).count();
    let ok = passed == results.len();
    println!(
        "{BOLD}{}{passed} of {} parts passed{RESET}",
        if ok { GREEN } else { RED },
        results.len()
    );
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
