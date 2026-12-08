//! `crossdb-bench`: the DB 3 random-read benchmark and its fio gate.
//!
//! ```text
//! crossdb-bench gate --file <path> [--size 1g] [--ramp 5] [--runtime 30] [--fio fio] [--threshold 0.80]
//!                    [--summary <markdown file to append>]
//! crossdb-bench randread --file <path> [--size 1g] [--ramp 5] [--runtime 30] [--reactor auto|io_uring|iocp|fallback]
//! ```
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
        "usage:\n  crossdb-bench gate --file <path> [--size 1g] [--ramp 5] [--runtime 30] [--fio fio] [--threshold 0.80] [--summary <file>]\n  crossdb-bench randread --file <path> [--size 1g] [--ramp 5] [--runtime 30] [--reactor auto|io_uring|iocp|fallback]"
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

fn main() -> ExitCode {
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
