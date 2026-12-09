//! `crossdb-bench`: the benchmark harness's commands (DB 9), and DB 3's random-read benchmark and fio gate.
//!
//! ```text
//! crossdb-bench run [--suite <name>]... [--fio <path>] [harness flags]
//! crossdb-bench prims [harness flags] [--only <group>] [--summary <markdown file to append>]
//! crossdb-bench format [harness flags] [--summary <markdown file to append>]
//! crossdb-bench clocks [--cpu 0]
//! crossdb-bench gate --file <path> [--size 1g] [--ramp 5] [--runtime 30] [--fio fio] [--threshold 0.80]
//!                    [--summary <markdown file to append>]
//! crossdb-bench randread --file <path> [--size 1g] [--ramp 5] [--runtime 30] [--reactor auto|io_uring|iocp|fallback]
//!
//! harness flags: [--cpu 0] [--quick] [--rounds N] [--seed N] [--plant <suite/name>=<percent>]...
//!                [--results <results tree>] [--commit <sha>] [--date <text>] [--busy-limit 0.10] [--threshold 0.05]
//! ```
//!
//! `run` runs suites on the harness (`crossdb_bench::session`): one line per benchmark, the rule 8 lines, and with
//! `--results` the comparison with the machine class's baseline and the stored run file. It exits 1 when a
//! benchmark regressed. `prims` and `format` run their suite the same way and add their own views: the cross-core
//! ping-pong limit, and each header check's overhead over the CRC32C limit with its 99% interval.
//!
//! `run --fio <path>` adds the paired fio gate to the `randread` suite (`crossdb_bench::gate`, DB 9 decisions 32-33):
//! 9 pairs of fio and CrossDB on the same file, judged by an exact rank-sum test; it prints an `event=bench.gate` line
//! and exits 1 when the gate fails. The nightly runs it.
//!
//! `gate` is DB 3's single pair: it prepares the file, runs fio, then CrossDB, on the same file and job, prints
//! both and exits 1 if CrossDB is below the threshold.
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
  crossdb-bench run [--suite <name>]... [--fio <path>] [harness flags]
  crossdb-bench prims [harness flags] [--only <group>] [--summary <file>]
  crossdb-bench format [harness flags] [--summary <file>]
  crossdb-bench clocks [--cpu 0]
harness flags: [--cpu 0] [--quick] [--rounds N] [--seed N] [--plant <suite/name>=<percent>]...
  [--results <results tree>] [--commit <sha>] [--date <text>] [--busy-limit 0.10] [--threshold 0.05]"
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

/// The flags every harness command takes, and the ones it doesn't know (for the command's own flags).
struct HarnessArgs {
    opts: crossdb_bench::session::Options,
    quick: bool,
    /// `(flag, value)` pairs this parser doesn't handle; flags without a value have an empty value.
    rest: Vec<(String, String)>,
}

/// Parses `--cpu N --quick --rounds N --seed N --plant <suite/name>=<percent> --results <dir> --commit <sha>
/// --date <text> --busy-limit <fraction> --threshold <fraction>`; `valued` lists the command's own flags that take
/// a value, `bare` those that don't.
fn harness_args(args: &[String], valued: &[&str], bare: &[&str]) -> Option<HarnessArgs> {
    use crossdb_bench::harness::runner;
    let mut h = HarnessArgs {
        opts: crossdb_bench::session::Options::default(),
        quick: false,
        rest: Vec::new(),
    };
    let mut plant = Vec::new();
    let mut rounds = None;
    let mut seed = None;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let f = flag.as_str();
        if bare.contains(&f) {
            h.rest.push((f.to_string(), String::new()));
            continue;
        }
        if f == "--quick" {
            h.quick = true;
            continue;
        }
        let v = it.next()?;
        match f {
            "--cpu" => h.opts.cpu = v.parse().ok()?,
            "--rounds" => rounds = Some(v.parse::<usize>().ok().filter(|&r| r > 0)?),
            "--seed" => seed = Some(v.parse::<u64>().ok()?),
            "--plant" => {
                let (name, pct) = v.rsplit_once('=')?;
                let p = pct
                    .trim_end_matches('%')
                    .parse::<f64>()
                    .ok()
                    .filter(|p| *p > 0.0)?;
                plant.push((name.to_string(), p / 100.0));
            }
            "--results" => h.opts.results = Some(PathBuf::from(v)),
            "--commit" => h.opts.labels.commit = Some(v.clone()),
            "--date" => h.opts.labels.date = Some(v.clone()),
            "--busy-limit" => {
                h.opts.busy_limit = v.parse().ok().filter(|b: &f64| (0.0..=1.0).contains(b))?
            }
            "--threshold" => {
                h.opts.compare.threshold = v.parse().ok().filter(|t: &f64| *t > 0.0)?
            }
            _ if valued.contains(&f) => h.rest.push((f.to_string(), v.clone())),
            _ => return None,
        }
    }
    if h.quick {
        h.opts.cfg = runner::Config::quick();
    }
    if let Some(r) = rounds {
        h.opts.cfg.rounds = r;
    }
    if let Some(s) = seed {
        h.opts.cfg.seed = s;
    }
    h.opts.cfg.plant.extend(plant);
    Some(h)
}

fn rest<'a>(h: &'a HarnessArgs, flag: &str) -> Vec<&'a str> {
    h.rest
        .iter()
        .filter(|(f, _)| f == flag)
        .map(|(_, v)| v.as_str())
        .collect()
}

/// Runs `suites`, prints the run and its rule 8 lines, and returns the session (or prints the error).
fn run_suites(
    suites: Vec<crossdb_bench::harness::runner::Suite>,
    h: &HarnessArgs,
) -> Option<crossdb_bench::session::Session> {
    use crossdb_bench::session;
    let s = match session::execute(suites, &h.opts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("crossdb-bench: {e}");
            return None;
        }
    };
    let f = &s.file;
    println!(
        "run={} class={} clock={} overhead_ns={:.2} seed={} rounds={} cpu={} priority={:?} noisy={:?}",
        f.run.id,
        f.machine.class,
        f.run.clock,
        f.run.overhead_ns,
        f.run.seed,
        f.run.rounds,
        f.run.cpu,
        f.run.priority,
        f.run.noisy.as_deref().unwrap_or("no")
    );
    for m in &s.run.results {
        if let Some(why) = &m.refused {
            println!("{} refused: {why}", m.full_name());
            continue;
        }
        let ci = |i: &Option<crossdb_bench::harness::stats::Interval>| match i {
            Some(i) => format!("[{:.2}, {:.2}]", i.low, i.high),
            None => "n/a".to_string(),
        };
        let gbs = if m.bytes > 0 {
            format!(" gb_per_s={:.3}", m.bytes as f64 / m.median_ns)
        } else {
            String::new()
        };
        println!(
            "{} kind={} median_ns={:.2} {} p99_ns={:.2} {} ops_per_round={} warmup_ms={} steady={}{gbs}{}",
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
    for line in session::metric_lines(f) {
        println!("{line}");
    }
    if let Some(p) = &s.path {
        println!("wrote {}", p.display());
    }
    Some(s)
}

fn append_summary(path: Option<&str>, md: &str) -> bool {
    let Some(path) = path else { return true };
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(md.as_bytes()))
    {
        Ok(()) => true,
        Err(e) => {
            eprintln!("cannot write {path}: {e}");
            false
        }
    }
}

/// `crossdb-bench prims [harness flags] [--only <group>] [--summary <file>]`: the DB 4 suite, then the cross-core
/// ping-pong limit. `--quick` keeps the L1 size only.
fn prims_main(args: &[String]) -> ExitCode {
    use crossdb_bench::{prims, suites};
    let Some(h) = harness_args(args, &["--only", "--summary"], &[]) else {
        return usage();
    };
    // Counted before pinning: on Linux, `available_parallelism` counts the CPUs this thread may run on, which is
    // one once it is pinned, and the ping-pong below needs a second core.
    let cpus = crossdb_sys::thread::available_cpus().max(1);
    let sizes: Vec<(&str, usize)> = if h.quick {
        vec![prims::SIZES[0]]
    } else {
        prims::SIZES.to_vec()
    };
    let only = rest(&h, "--only").first().copied();
    let r = crossdb_prims::simd::dispatch_report();
    println!("{}", r.event().kv_line());
    let Some(s) = run_suites(vec![suites::prims::suite_with(&sizes, only)], &h) else {
        return ExitCode::FAILURE;
    };
    let cpu = h.opts.cpu;
    if only.is_none() {
        let other = (cpu + 2) % cpus;
        if other == cpu {
            eprintln!("ping-pong skipped: one CPU");
        } else {
            match prims::ping_pong(cpu, other, if h.quick { 10_000 } else { 1_000_000 }) {
                Ok(ns) => println!(
                    "bench: group=limit name=\"cache-line hand-off (atomic ping-pong)\" cpus={cpu},{other} one_way_ns={ns:.1}"
                ),
                Err(e) => eprintln!("ping-pong skipped: {e}"),
            }
        }
    }
    let mut md = String::from(
        "### Primitive benchmarks (DB 4)\n\n| benchmark | median ns | 99% interval | GB/s | M elements/s |\n|---|---|---|---|---|\n",
    );
    for m in s.run.results.iter().filter(|m| m.refused.is_none()) {
        let ci = m.median_interval.map_or("n/a".to_string(), |i| {
            format!("[{:.1}, {:.1}]", i.low, i.high)
        });
        md.push_str(&format!(
            "| {} | {:.1} | {ci} | {:.2} | {:.0} |\n",
            m.name,
            m.median_ns,
            m.bytes as f64 / m.median_ns,
            m.elements as f64 / m.median_ns * 1e3
        ));
    }
    if !append_summary(rest(&h, "--summary").first().copied(), &md) {
        return ExitCode::FAILURE;
    }
    if s.regressed() {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// `crossdb-bench format [harness flags] [--summary <file>]`: the DB 10 suite, then each check's overhead over the
/// CRC32C limit at its page size, with its 99% interval (`crossdb_bench::format`).
fn format_main(args: &[String]) -> ExitCode {
    use crossdb_bench::{format, suites};
    let Some(h) = harness_args(args, &["--summary"], &[]) else {
        return usage();
    };
    let Some(s) = run_suites(vec![suites::format::suite()], &h) else {
        return ExitCode::FAILURE;
    };
    let at = |name: &str, size: &str| {
        s.run.results.iter().find(|m| {
            m.name.starts_with(&format!("{name} [")) && m.name.ends_with(&format!(", {size}]"))
        })
    };
    let mut md = String::from(
        "### Format header check (DB 10)\n\n| page | case | median ns | GB/s | overhead over crc32c, median ns | 99% interval ns | within noise |\n|---|---|---|---|---|---|---|\n",
    );
    for &(size, _) in &format::PAGE_SIZES {
        let Some(crc) = at("crc32c only", size) else {
            continue;
        };
        md.push_str(&format!(
            "| {size} | crc32c only (limit) | {:.1} | {:.2} | - | - | - |\n",
            crc.median_ns,
            crc.bytes as f64 / crc.median_ns
        ));
        for name in [
            "reference check + match",
            "check + match",
            "check + table",
            "check + match + counter",
        ] {
            let Some(c) = at(name, size) else { continue };
            let o = format::overhead(&c.samples, &crc.samples);
            println!(
                "overhead: size={size} case=\"{name}\" median_ns={:.2} low_ns={:.2} high_ns={:.2} coverage={:.4} within_noise={}",
                o.median_ns,
                o.low_ns,
                o.high_ns,
                o.coverage,
                o.within_noise()
            );
            md.push_str(&format!(
                "| {size} | {name} | {:.1} | {:.2} | {:.2} | [{:.2}, {:.2}] | {} |\n",
                c.median_ns,
                c.bytes as f64 / c.median_ns,
                o.median_ns,
                o.low_ns,
                o.high_ns,
                if o.within_noise() { "yes" } else { "no" }
            ));
        }
    }
    if let Some(c) = s
        .run
        .results
        .iter()
        .find(|m| m.name.starts_with("counter ["))
    {
        md.push_str(&format!(
            "\nOne `format::count`: {:.2} ns (median).\n",
            c.median_ns
        ));
    }
    if !append_summary(rest(&h, "--summary").first().copied(), &md) {
        return ExitCode::FAILURE;
    }
    if s.regressed() {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// `crossdb-bench run [--suite <name>]... [--fio <path>] [harness flags]`: runs suites on the harness, prints each
/// benchmark and the rule 8 lines and, with `--results <tree>`, compares with the class's baseline and stores the
/// run. With `--fio`, adds and judges the paired fio gate. Exits 1 when a benchmark regressed or the gate failed.
fn run_main(args: &[String]) -> ExitCode {
    let Some(h) = harness_args(args, &["--suite", "--fio"], &[]) else {
        return usage();
    };
    let only: Vec<String> = rest(&h, "--suite")
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut suites = match crossdb_bench::suites::select(&only) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let fio = rest(&h, "--fio").last().map(PathBuf::from);
    if let Some(fio) = &fio {
        match crossdb_bench::fio::version(fio) {
            Ok(v) => println!("fio version: {v}"),
            Err(e) => {
                eprintln!("cannot run {}: {e}", fio.display());
                return ExitCode::FAILURE;
            }
        }
        let Some(rr) = suites.iter_mut().find(|s| s.name == "randread") else {
            eprintln!("--fio adds the paired gate to the randread suite, which is not selected");
            return ExitCode::from(2);
        };
        rr.benchmarks
            .push(crossdb_bench::suites::randread::gate(fio.clone()));
    }
    let Some(s) = run_suites(suites, &h) else {
        return ExitCode::FAILURE;
    };
    let mut failed = s.regressed();
    if fio.is_some() {
        use crossdb_bench::gate::{THRESHOLD, paired_verdict};
        match paired_verdict(&s.file.benches, THRESHOLD) {
            Some(v) => {
                println!("{}", v.kv_line());
                failed |= !v.pass;
            }
            None => {
                println!("event=bench.gate name=randread result=fail reason=\"no paired result\"");
                failed = true;
            }
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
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
