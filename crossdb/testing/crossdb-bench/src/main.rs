//! `crossdb-bench`: the DB 3 random-read benchmark and its fio gate.
//!
//! ```text
//! crossdb-bench gate --file <path> [--size 1g] [--ramp 5] [--runtime 30] [--fio fio] [--threshold 0.80]
//!                    [--summary <markdown file to append>]
//! crossdb-bench randread --file <path> [--size 1g] [--ramp 5] [--runtime 30] [--reactor auto|io_uring|iocp|fallback]
//! crossdb-bench prims [--cpu 0] [--quick] [--only <group>] [--summary <markdown file to append>]
//! crossdb-bench format [--cpu 0] [--quick] [--summary <markdown file to append>]
//! ```
//!
//! `format` runs the DB 10 header-check benchmark (`crossdb_bench::format`) and prints, per page size, each check's
//! overhead over the CRC32C limit with its 99% interval.
//!
//! `prims` runs the DB 4 primitive benchmarks and the hardware-limit probes on one pinned CPU and prints one
//! `bench:` line per result.
//!
//! `gate` prepares the file, runs fio, then CrossDB, on the same file and job, prints both and exits 1 if CrossDB
//! is below the threshold.
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use crossdb_bench::{fio, gate, parse_size, prepare_file, randread};
use crossdb_rt::ReactorChoice;

struct Args {
    command: String,
    file: Option<PathBuf>,
    size: u64,
    ramp: u64,
    runtime: u64,
    fio: PathBuf,
    threshold: f64,
    summary: Option<PathBuf>,
    reactor: ReactorChoice,
}

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  crossdb-bench gate --file <path> [--size 1g] [--ramp 5] [--runtime 30] [--fio fio] [--threshold 0.80] [--summary <file>]\n  crossdb-bench randread --file <path> [--size 1g] [--ramp 5] [--runtime 30] [--reactor auto|io_uring|iocp|fallback]
  crossdb-bench prims [--cpu 0] [--quick] [--only <group>] [--summary <file>]
  crossdb-bench format [--cpu 0] [--quick] [--summary <file>]
  crossdb-bench clocks [--cpu 0]
  crossdb-bench run [--suite <name>]... [--quick] [--cpu 0] [--rounds N] [--seed N] [--plant <suite/name>=<percent>]..."
    );
    ExitCode::from(2)
}

fn parse() -> Option<Args> {
    let mut it = std::env::args().skip(1);
    let mut a = Args {
        command: it.next()?,
        file: None,
        size: 1 << 30,
        ramp: 5,
        runtime: 30,
        fio: PathBuf::from("fio"),
        threshold: gate::THRESHOLD,
        summary: None,
        reactor: ReactorChoice::Auto,
    };
    while let Some(flag) = it.next() {
        let value = it.next()?;
        match flag.as_str() {
            "--file" => a.file = Some(PathBuf::from(value)),
            "--size" => a.size = parse_size(&value)?,
            "--ramp" => a.ramp = value.parse().ok()?,
            "--runtime" => a.runtime = value.parse().ok()?,
            "--fio" => a.fio = PathBuf::from(value),
            "--threshold" => a.threshold = value.parse().ok()?,
            "--summary" => a.summary = Some(PathBuf::from(value)),
            "--reactor" => {
                a.reactor = match value.as_str() {
                    "auto" => ReactorChoice::Auto,
                    "io_uring" => ReactorChoice::IoUring,
                    "iocp" => ReactorChoice::Iocp,
                    "fallback" => ReactorChoice::Fallback,
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    Some(a)
}

fn crossdb(a: &Args, file: &Path) -> std::io::Result<randread::RandReadResult> {
    let job = randread::RandRead {
        ramp: Duration::from_secs(a.ramp),
        runtime: Duration::from_secs(a.runtime),
        reactor: a.reactor,
        ..randread::RandRead::new(file.to_path_buf())
    };
    let r = randread::run(&job)?;
    println!(
        "crossdb reactor={} registered_buffers={} reads={} iops={:.0} p50_us<={} p99_us<={} max_us={}",
        r.reactor.label(),
        r.registered,
        r.reads,
        r.iops,
        r.latency.quantile(0.5) / 1000,
        r.latency.quantile(0.99) / 1000,
        r.latency.max / 1000
    );
    Ok(r)
}

/// `crossdb-bench prims`: see `crossdb_bench::prims`.
fn prims_main(args: &[String]) -> ExitCode {
    use crossdb_bench::prims;
    let mut cpu = 0;
    let mut quick = false;
    let mut summary = None;
    let mut only: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.clone().next()) {
            ("--cpu", Some(v)) if v.parse::<usize>().is_ok() => {
                cpu = v.parse().unwrap();
                it.next();
            }
            ("--summary", Some(v)) => {
                summary = Some(PathBuf::from(v));
                it.next();
            }
            ("--only", Some(v)) => {
                only = Some(v.clone());
                it.next();
            }
            ("--quick", _) => quick = true,
            _ => return usage(),
        }
    }
    // Counted before pinning: on Linux, `available_parallelism` counts the CPUs this thread may run on, which is
    // one once it is pinned, and the ping-pong below needs a second core.
    let cpus = crossdb_sys::thread::available_cpus().max(1);
    if let Err(e) = crossdb_sys::thread::pin_current_thread(cpu) {
        eprintln!("cannot pin to CPU {cpu}: {e}");
        return ExitCode::FAILURE;
    }
    let cfg = if quick {
        prims::Config {
            sample: Duration::from_millis(1),
            rounds: 5,
        }
    } else {
        prims::Config::default()
    };
    let r = crossdb_prims::simd::dispatch_report();
    println!("{}", r.event().kv_line());
    println!(
        "pinned to cpu {cpu}; {} rounds of ~{:?} per case, interleaved",
        cfg.rounds, cfg.sample
    );
    let sizes: Vec<(&str, usize)> = if quick {
        vec![prims::SIZES[0]]
    } else {
        prims::SIZES.to_vec()
    };
    let mut all = Vec::new();
    for (name, cases) in [
        ("limits", prims::limit_cases()),
        ("kernels", prims::kernel_cases(&sizes)),
        ("hashes", prims::hash_cases()),
        ("structures", prims::structure_cases()),
    ] {
        let cases: Vec<prims::Case> = cases
            .into_iter()
            .filter(|c| only.as_deref().is_none_or(|g| c.group == g))
            .collect();
        if cases.is_empty() {
            continue;
        }
        eprintln!("running {name} ({} cases)", cases.len());
        for s in prims::run(cases, cfg) {
            println!("{}", s.line());
            all.push(s);
        }
    }
    if only.is_some() {
        return ExitCode::SUCCESS;
    }
    let other = (cpu + 2) % cpus;
    if other == cpu {
        eprintln!("ping-pong skipped: one CPU");
    } else {
        match prims::ping_pong(cpu, other, if quick { 10_000 } else { 1_000_000 }) {
            Ok(ns) => println!(
                "bench: group=limit name=\"cache-line hand-off (atomic ping-pong)\" cpus={cpu},{other} one_way_ns={ns:.1}"
            ),
            Err(e) => eprintln!("ping-pong skipped: {e}"),
        }
    }
    if let Some(path) = summary {
        let mut md = String::from(
            "### Primitive benchmarks (DB 4)

| group | case | tier | size | median ns | GB/s | M elements/s |
|---|---|---|---|---|---|---|
",
        );
        for s in &all {
            md.push_str(&format!(
                "| {} | {} | {} | {} | {:.1} | {:.2} | {:.0} |
",
                s.group,
                s.name,
                s.tier,
                s.size,
                s.median_ns,
                s.gb_per_s(),
                s.elements_per_s() / 1e6
            ));
        }
        if let Err(e) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(md.as_bytes()))
        {
            eprintln!("cannot write {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// `crossdb-bench format`: see `crossdb_bench::format`.
fn format_main(args: &[String]) -> ExitCode {
    use crossdb_bench::{format, prims};
    let mut cpu = 0;
    let mut quick = false;
    let mut summary = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.clone().next()) {
            ("--cpu", Some(v)) if v.parse::<usize>().is_ok() => {
                cpu = v.parse().unwrap();
                it.next();
            }
            ("--summary", Some(v)) => {
                summary = Some(PathBuf::from(v));
                it.next();
            }
            ("--quick", _) => quick = true,
            _ => return usage(),
        }
    }
    if let Err(e) = crossdb_sys::thread::pin_current_thread(cpu) {
        eprintln!("cannot pin to CPU {cpu}: {e}");
        return ExitCode::FAILURE;
    }
    // 31 rounds: enough for a 99% order-statistic interval that is not the whole range (crossdb_bench::format).
    let cfg = prims::Config {
        sample: Duration::from_millis(if quick { 1 } else { 10 }),
        rounds: if quick { 11 } else { 31 },
    };
    println!(
        "pinned to cpu {cpu}; {} rounds of ~{:?} per case, interleaved",
        cfg.rounds, cfg.sample
    );
    let samples = prims::run(format::cases(), cfg);
    for s in &samples {
        println!("{}", s.line());
    }
    let mut md = String::from(
        "### Format header check (DB 10)

| page | case | median ns | GB/s | overhead over crc32c, median ns | 99% interval ns | within noise |
|---|---|---|---|---|---|---|
",
    );
    for &(size, _) in &format::PAGE_SIZES {
        let at = |name: &str| {
            samples
                .iter()
                .find(|s| s.size == size && s.name == name)
                .unwrap()
        };
        let crc = at("crc32c only");
        md.push_str(&format!(
            "| {size} | crc32c only (limit) | {:.1} | {:.2} | - | - | - |
",
            crc.median_ns,
            crc.gb_per_s()
        ));
        for name in [
            "reference check + match",
            "check + match",
            "check + table",
            "check + match + counter",
        ] {
            let s = at(name);
            let o = format::overhead(s, crc);
            println!(
                "overhead: size={size} case=\"{name}\" median_ns={:.2} low_ns={:.2} high_ns={:.2} coverage={:.4} within_noise={}",
                o.median_ns,
                o.low_ns,
                o.high_ns,
                o.coverage,
                o.within_noise()
            );
            md.push_str(&format!(
                "| {size} | {name} | {:.1} | {:.2} | {:.2} | [{:.2}, {:.2}] | {} |
",
                s.median_ns,
                s.gb_per_s(),
                o.median_ns,
                o.low_ns,
                o.high_ns,
                if o.within_noise() { "yes" } else { "no" }
            ));
        }
    }
    if let Some(c) = samples.iter().find(|s| s.name == "counter") {
        md.push_str(&format!(
            "
One `format::count`: {:.2} ns (median).
",
            c.median_ns
        ));
    }
    if let Some(path) = summary
        && let Err(e) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(md.as_bytes()))
    {
        eprintln!("cannot write {}: {e}", path.display());
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// `crossdb-bench run [--suite <name>]... [--quick] [--cpu N] [--plant <suite/name>=<percent>]... [--rounds N]
/// [--seed N]`: runs suites on the harness and prints each benchmark's result.
fn run_main(args: &[String]) -> ExitCode {
    use crossdb_bench::harness::{clock, runner};
    let mut cfg = runner::Config::default();
    let mut only = Vec::new();
    let mut plant = Vec::new();
    let mut cpu = None;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--quick" => {
                let p = std::mem::take(&mut cfg.plant);
                cfg = runner::Config {
                    plant: p,
                    ..runner::Config::quick()
                };
            }
            "--suite" => match it.next() {
                Some(v) => only.push(v.clone()),
                None => return usage(),
            },
            "--cpu" => match it.next().and_then(|v| v.parse::<usize>().ok()) {
                Some(c) => cpu = Some(c),
                None => return usage(),
            },
            "--rounds" => match it.next().and_then(|v| v.parse::<usize>().ok()) {
                Some(r) if r > 0 => cfg.rounds = r,
                _ => return usage(),
            },
            "--seed" => match it.next().and_then(|v| v.parse::<u64>().ok()) {
                Some(s) => cfg.seed = s,
                None => return usage(),
            },
            "--plant" => match it.next().and_then(|v| v.rsplit_once('=')) {
                Some((name, pct)) => match pct.trim_end_matches('%').parse::<f64>() {
                    Ok(p) if p > 0.0 => plant.push((name.to_string(), p / 100.0)),
                    _ => return usage(),
                },
                None => return usage(),
            },
            _ => return usage(),
        }
    }
    cfg.plant.extend(plant);
    if let Some(c) = cpu
        && let Err(e) = crossdb_sys::thread::pin_current_thread(c)
    {
        eprintln!("cannot pin to CPU {c}: {e}");
        return ExitCode::FAILURE;
    }
    let suites = match crossdb_bench::suites::select(&only) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let (c, report) = clock::choose(Duration::from_millis(50));
    println!("{}", report.instant.kv());
    println!("{}", report.counter.kv());
    println!("chosen={}", report.chosen.label());
    let run = runner::run(suites, c, report, &cfg);
    println!(
        "overhead_ns={:.2} seed={} rounds={}",
        run.overhead_ns, run.seed, cfg.rounds
    );
    for m in &run.results {
        if let Some(why) = &m.refused {
            println!("{} refused: {why}", m.full_name());
            continue;
        }
        let ci = |i: &Option<crossdb_bench::harness::stats::Interval>| match i {
            Some(i) => format!("[{:.2}, {:.2}]", i.low, i.high),
            None => "n/a".to_string(),
        };
        println!(
            "{} kind={} median_ns={:.2} {} p99_ns={:.2} {} ops_per_round={} warmup_ms={} steady={}{}",
            m.full_name(),
            m.kind.label(),
            m.median_ns,
            ci(&m.median_interval),
            m.p99_ns,
            ci(&m.p99_interval),
            m.ops_per_round,
            m.warmup.as_millis(),
            m.steady,
            if m.planted > 0.0 {
                format!(" planted={:.0}%", m.planted * 100.0)
            } else {
                String::new()
            }
        );
    }
    ExitCode::SUCCESS
}

/// `crossdb-bench clocks [--cpu N]`: both clocks' read cost and resolution, and which one the harness chooses.
fn clocks_main(args: &[String]) -> ExitCode {
    match args {
        [] => {}
        [flag, cpu] if flag == "--cpu" => match cpu.parse::<usize>() {
            Ok(c) => {
                if let Err(e) = crossdb_sys::thread::pin_current_thread(c) {
                    eprintln!("cannot pin to CPU {c}: {e}");
                    return ExitCode::FAILURE;
                }
            }
            Err(_) => return usage(),
        },
        _ => return usage(),
    }
    let (_, report) = crossdb_bench::harness::clock::choose(Duration::from_millis(50));
    println!("{}", report.instant.kv());
    println!("{}", report.counter.kv());
    println!("chosen={}", report.chosen.label());
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().map(String::as_str) == Some("prims") {
        return prims_main(&raw[1..]);
    }
    if raw.first().map(String::as_str) == Some("format") {
        return format_main(&raw[1..]);
    }
    if raw.first().map(String::as_str) == Some("clocks") {
        return clocks_main(&raw[1..]);
    }
    if raw.first().map(String::as_str) == Some("run") {
        return run_main(&raw[1..]);
    }
    let Some(a) = parse() else {
        return usage();
    };
    let Some(file) = a.file.clone() else {
        return usage();
    };
    match prepare_file(&file, a.size) {
        Ok(made) => println!(
            "file {} size={} {}",
            file.display(),
            a.size,
            if made { "created" } else { "reused" }
        ),
        Err(e) => {
            eprintln!("cannot prepare {}: {e}", file.display());
            return ExitCode::FAILURE;
        }
    }
    match a.command.as_str() {
        "randread" => match crossdb(&a, &file) {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("randread failed: {e}");
                ExitCode::FAILURE
            }
        },
        "gate" => {
            match fio::version(&a.fio) {
                Ok(v) => println!("fio version: {v}"),
                Err(e) => {
                    eprintln!("cannot run {}: {e}", a.fio.display());
                    return ExitCode::FAILURE;
                }
            }
            let job = fio::FioJob {
                ramp: Duration::from_secs(a.ramp),
                runtime: Duration::from_secs(a.runtime),
                ..fio::FioJob::new(a.size)
            };
            println!("fio {}", job.args(&file).join(" "));
            let f = match fio::run(&a.fio, &job, &file) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("fio failed: {e}");
                    return ExitCode::FAILURE;
                }
            };
            println!(
                "fio version={} iops={:.0} runtime_ms={}",
                f.version, f.iops, f.runtime_ms
            );
            let ours = match crossdb(&a, &file) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("randread failed: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let verdict = gate::judge(&ours, &f, a.threshold);
            println!("{}", verdict.kv_line());
            if let Some(path) = &a.summary {
                let md = verdict.markdown(&ours, &f);
                let written = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .and_then(|mut s| s.write_all(md.as_bytes()));
                if let Err(e) = written {
                    eprintln!("cannot write the summary: {e}");
                }
            }
            if verdict.pass {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        _ => usage(),
    }
}
