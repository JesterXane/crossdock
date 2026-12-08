//! The `crossdb-fuzz` command line (DB 6, JAM-733; design decision A, 2026-12-08).
//!
//! ```text
//! cargo run -p crossdb-fuzz -- list
//! cargo run -p crossdb-fuzz -- run <target> [--seconds N] [--runs N] [--jobs N] [--seed N]
//!                                           [--timeout-ms N] [--memory-mb N] [--blind]
//!                                           [--expect crash|none] [--no-corpus]
//! cargo run -p crossdb-fuzz -- replay <target> [path ...]
//! cargo run -p crossdb-fuzz -- shrink <target> <crash-file>
//! cargo run -p crossdb-fuzz -- minimize <target>
//! ```
//!
//! `run` and `minimize` need coverage, so they first build the fuzz binary (release, with debug assertions and
//! overflow checks: decision J) into `crossdb/target/fuzz` through the rustc wrapper ([`crate::wrapper`]) and run it.
//! That works on Linux only (see [`crate::coverage`]). `replay` and `shrink` run in any build on any OS.
//!
//! Defaults: 5-second time limit per execution (decision M), 2 GiB live-heap limit (decision L), one job, stop at the
//! first crash (decision K). Corpus: `crossdb/testing/crossdb-fuzz/corpus/<target>/`; regressions:
//! `crossdb/testing/crossdb-fuzz/regressions/<target>/`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crossdb_sys::events::WriterSink;

use crate::engine::Options;
use crate::supervise::{self, Campaign, ChildArgs, Isolation};
use crate::target::Target;
use crate::wrapper;

/// The folder of the `crossdb-fuzz` package.
pub fn package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The committed corpus folder of a target.
pub fn corpus_dir(target: &str) -> PathBuf {
    package_dir().join("corpus").join(target)
}

/// The committed regressions folder (one sub-folder per target).
pub fn regressions_root() -> PathBuf {
    package_dir().join("regressions")
}

fn usage() -> i32 {
    eprintln!(
        "usage: crossdb-fuzz list | run <target> [options] | replay <target> [path ...] | \
         shrink <target> <file> | minimize <target>"
    );
    2
}

/// Parsed `--name value` options and bare flags.
struct Flags {
    values: Vec<(String, String)>,
    switches: Vec<String>,
    positional: Vec<String>,
}

/// Targets whose names start with this are the supervisor's self-tests; `list` hides them.
pub const HIDDEN_PREFIX: &str = "selftest-";

const SWITCHES: [&str; 2] = ["--blind", "--no-corpus"];

fn parse(args: &[String]) -> Flags {
    let mut f = Flags {
        values: Vec::new(),
        switches: Vec::new(),
        positional: Vec::new(),
    };
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if SWITCHES.contains(&a.as_str()) {
            f.switches.push(a.clone());
        } else if a.starts_with("--") && i + 1 < args.len() {
            f.values.push((a.clone(), args[i + 1].clone()));
            i += 1;
        } else {
            f.positional.push(a.clone());
        }
        i += 1;
    }
    f
}

impl Flags {
    fn get(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn num(&self, name: &str) -> Result<Option<u64>, String> {
        self.get(name)
            .map(|v| {
                v.parse::<u64>()
                    .map_err(|_| format!("{name} needs a number, got {v:?}"))
            })
            .transpose()
    }

    fn has(&self, name: &str) -> bool {
        self.switches.iter().any(|s| s == name)
    }
}

fn find<'t>(targets: &'t [Target], name: &str) -> Option<&'t Target> {
    targets.iter().find(|t| t.name == name)
}

/// The entry point of the `crossdb-fuzz` binary. `targets` is the binary's registry.
pub fn main(targets: &[Target]) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if std::env::var_os(wrapper::ENV).is_some() {
        return wrapper::run(&args);
    }
    let Some((command, rest)) = args.split_first() else {
        return usage();
    };
    let flags = parse(rest);
    let target = flags.positional.first().and_then(|n| find(targets, n));
    let result = match command.as_str() {
        "list" => {
            for t in targets
                .iter()
                .filter(|t| !t.name.starts_with(HIDDEN_PREFIX))
            {
                println!("{}", t.name);
            }
            Ok(0)
        }
        "run" | "minimize" if !cfg!(fuzzing) => build_and_rerun(&args),
        "run" => match target {
            Some(t) => run(t, &flags),
            None => Err(unknown(&flags, targets)),
        },
        "minimize" => match target {
            Some(t) => minimize(t),
            None => Err(unknown(&flags, targets)),
        },
        "replay" => match target {
            Some(t) => replay(t, &flags),
            None => Err(unknown(&flags, targets)),
        },
        "shrink" => match target {
            Some(t) => shrink(t, &flags),
            None => Err(unknown(&flags, targets)),
        },
        "__child" => match target {
            Some(t) => child(t, &flags),
            None => Err(unknown(&flags, targets)),
        },
        "__shrink" => match target {
            Some(t) => shrink_child(t, &flags),
            None => Err(unknown(&flags, targets)),
        },
        "__exec" => match target {
            Some(t) => exec(t, &flags),
            None => Err(unknown(&flags, targets)),
        },
        _ => return usage(),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("crossdb-fuzz: {e}");
            2
        }
    }
}

fn unknown(flags: &Flags, targets: &[Target]) -> String {
    let names: Vec<&str> = targets.iter().map(|t| t.name).collect();
    match flags.positional.first() {
        Some(n) => format!("unknown target {n:?}; targets: {}", names.join(", ")),
        None => format!("name a target: {}", names.join(", ")),
    }
}

/// Builds the instrumented fuzz binary and runs it with the same arguments.
fn build_and_rerun(args: &[String]) -> Result<i32, String> {
    if !cfg!(target_os = "linux") {
        return Err(
            "coverage fuzzing runs on Linux only: rustc's coverage counters do not link on Windows (MSVC). \
             Use `replay` here, or run in WSL or CI."
                .to_string(),
        );
    }
    let workspace = package_dir().join("..").join("..");
    let target_dir = workspace.join("target").join("fuzz");
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    eprintln!(
        "crossdb-fuzz: building the instrumented fuzz binary in {}",
        target_dir.display()
    );
    let status = Command::new(cargo)
        .current_dir(&workspace)
        .args([
            "build",
            "--release",
            "--locked",
            "-p",
            "crossdb-fuzz",
            "--bin",
            "crossdb-fuzz",
            "--config",
            "profile.release.debug-assertions=true",
            "--config",
            "profile.release.overflow-checks=true",
        ])
        .env("RUSTC_WRAPPER", &me)
        .env(wrapper::ENV, "1")
        .env("CARGO_TARGET_DIR", &target_dir)
        .status()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if !status.success() {
        return Err("building the fuzz binary failed".to_string());
    }
    let inner = target_dir.join("release").join("crossdb-fuzz");
    let status = Command::new(&inner)
        .args(args)
        .status()
        .map_err(|e| format!("cannot run {}: {e}", inner.display()))?;
    Ok(status.code().unwrap_or(1))
}

fn run(target: &Target, flags: &Flags) -> Result<i32, String> {
    let expect = flags.get("--expect");
    if !matches!(expect, None | Some("crash") | Some("none")) {
        return Err("--expect takes crash or none".to_string());
    }
    let campaign = Campaign {
        jobs: flags.num("--jobs")?.unwrap_or(1) as usize,
        seed: flags.num("--seed")?.unwrap_or(1),
        runs: flags.num("--runs")?,
        duration: flags.num("--seconds")?.map(Duration::from_secs),
        corpus_dir: (!flags.has("--no-corpus")).then(|| corpus_dir(target.name)),
        regressions_dir: regressions_root(),
        timeout: Duration::from_millis(flags.num("--timeout-ms")?.unwrap_or(5_000)),
        memory_bytes: (flags.num("--memory-mb")?.unwrap_or(2048) as usize) << 20,
        blind: flags.has("--blind"),
        work_dir: work_dir(),
    };
    if campaign.runs.is_none() && campaign.duration.is_none() {
        return Err("give --seconds or --runs".to_string());
    }
    let sink = WriterSink::stderr();
    let result = supervise::supervise(target, &campaign, &sink).map_err(|e| e.to_string())?;
    println!(
        "crossdb-fuzz: target={} execs={}",
        target.name, result.execs
    );
    match (&result.crash, expect) {
        (Some(c), _) => {
            println!(
                "crossdb-fuzz: crash kind={} at={} input={} bytes shrunk={} bytes saved={}",
                c.kind.label(),
                c.location.as_deref().unwrap_or("-"),
                c.input.len(),
                c.shrunk.len(),
                c.saved.display()
            );
            if !c.message.is_empty() {
                println!("crossdb-fuzz: message: {}", c.message);
            }
            println!(
                "crossdb-fuzz: reproduce with: cargo run -p crossdb-fuzz -- replay {} {}",
                target.name,
                c.saved.display()
            );
            Ok(if expect == Some("crash") { 0 } else { 1 })
        }
        (None, Some("crash")) => {
            println!("crossdb-fuzz: no crash found, but one was expected");
            Ok(1)
        }
        (None, _) => Ok(0),
    }
}

fn work_dir() -> PathBuf {
    package_dir()
        .join("..")
        .join("..")
        .join("target")
        .join("fuzz")
        .join("work")
}

fn isolation(flags: &Flags) -> Result<Isolation, String> {
    Ok(Isolation {
        exe: std::env::current_exe().map_err(|e| e.to_string())?,
        work_dir: work_dir(),
        timeout: Duration::from_millis(flags.num("--timeout-ms")?.unwrap_or(5_000)),
        memory_bytes: (flags.num("--memory-mb")?.unwrap_or(2048) as usize) << 20,
    })
}

fn replay(target: &Target, flags: &Flags) -> Result<i32, String> {
    let mut paths: Vec<PathBuf> = flags.positional[1..].iter().map(PathBuf::from).collect();
    if paths.is_empty() {
        paths = [
            corpus_dir(target.name),
            regressions_root().join(target.name),
        ]
        .into_iter()
        .filter(|p| p.exists())
        .collect();
    }
    let results =
        supervise::replay(target, &isolation(flags)?, &paths).map_err(|e| e.to_string())?;
    let mut crashes = 0;
    for (path, r) in &results {
        if let Some(kind) = r.kind {
            crashes += 1;
            println!(
                "crossdb-fuzz: {} crashes: kind={} at={} {}",
                path.display(),
                kind.label(),
                r.location.as_deref().unwrap_or("-"),
                r.message
            );
        }
    }
    println!(
        "crossdb-fuzz: replay {}: {} input(s), {} crashing",
        target.name,
        results.len(),
        crashes
    );
    Ok(i32::from(crashes > 0))
}

/// `shrink`: shrinks a crash file, as a campaign does (the target runs only in child processes), and saves the
/// result under `regressions/<target>/`.
fn shrink(target: &Target, flags: &Flags) -> Result<i32, String> {
    let file = flags.positional.get(1).ok_or("name the crash file")?;
    let data = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    let iso = isolation(flags)?;
    let first = supervise::exec_isolated(target, &iso, &data).map_err(|e| e.to_string())?;
    let Some(kind) = first.kind else {
        return Err(format!("{file} does not crash"));
    };
    let shrunk = supervise::shrink_input(target, &iso, kind, first.location.as_deref(), &data);
    let dir = regressions_root().join(target.name);
    let hash = crate::corpus::save(&dir, &shrunk).map_err(|e| e.to_string())?;
    println!(
        "crossdb-fuzz: {} crash shrunk from {} to {} bytes: {}",
        kind.label(),
        data.len(),
        shrunk.len(),
        dir.join(crate::corpus::file_name(hash)).display()
    );
    Ok(0)
}

fn shrink_child(target: &Target, flags: &Flags) -> Result<i32, String> {
    let file = flags.positional.get(1).ok_or("name the input file")?;
    let out = flags.get("--out").ok_or("--out is required")?;
    let data = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    let location = flags.get("--location").filter(|l| !l.is_empty());
    let memory = flags.num("--memory-bytes")?.unwrap_or(2 << 30) as usize;
    Ok(supervise::shrink_main(
        target,
        &data,
        Path::new(out),
        location,
        memory,
    ))
}

/// Keeps the smallest set of corpus files that reaches every feature the whole corpus reaches; deletes the rest.
fn minimize(target: &Target) -> Result<i32, String> {
    use crate::coverage::{CounterMap, Hits};
    let dir = corpus_dir(target.name);
    let mut files = crate::corpus::list(&dir).map_err(|e| e.to_string())?;
    let mut inputs: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for f in files.drain(..) {
        let d = std::fs::read(&f).map_err(|e| e.to_string())?;
        inputs.push((f, d));
    }
    // Smallest first, so each feature is credited to the smallest input that reaches it.
    inputs.sort_by_key(|(_, d)| d.len());
    let mut map = CounterMap::new();
    map.clear();
    let mut hits = Hits::default();
    let mut keep = Vec::new();
    let mut drop = Vec::new();
    for (path, data) in inputs {
        let run = target.run;
        map.discard();
        let _ = crate::prop::quietly(|| run(&data));
        map.collect(&mut hits);
        if hits.new_count() > 0 {
            keep.push(path);
        } else {
            drop.push(path);
        }
    }
    for p in &drop {
        std::fs::remove_file(p).map_err(|e| e.to_string())?;
    }
    println!(
        "crossdb-fuzz: minimize {}: kept {}, removed {}",
        target.name,
        keep.len(),
        drop.len()
    );
    Ok(0)
}

fn child(target: &Target, flags: &Flags) -> Result<i32, String> {
    let slot = flags.get("--slot").ok_or("--slot is required")?;
    let options = Options {
        seed: flags.num("--seed")?.unwrap_or(1),
        runs: flags.num("--runs")?,
        duration: flags.num("--millis")?.map(Duration::from_millis),
        corpus_dir: flags.get("--corpus").map(PathBuf::from),
        guided: !flags.has("--blind"),
        ..Options::default()
    };
    let args = ChildArgs {
        slot: PathBuf::from(slot),
        options,
        memory_bytes: flags.num("--memory-bytes")?.unwrap_or(2 << 30) as usize,
    };
    Ok(supervise::child_main(target, args, &WriterSink::stderr()))
}

fn exec(target: &Target, flags: &Flags) -> Result<i32, String> {
    let file = flags.positional.get(1).ok_or("name the input file")?;
    let slot = flags.get("--slot").ok_or("--slot is required")?;
    let data = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    let memory = flags.num("--memory-bytes")?.unwrap_or(2 << 30) as usize;
    Ok(supervise::exec_main(target, Path::new(slot), &data, memory))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_parse_values_switches_and_positionals() {
        let args: Vec<String> = "planted --seconds 10 --blind extra --jobs 2"
            .split_whitespace()
            .map(str::to_string)
            .collect();
        let f = parse(&args);
        assert_eq!(f.positional, vec!["planted", "extra"]);
        assert_eq!(f.num("--seconds").unwrap(), Some(10));
        assert_eq!(f.num("--jobs").unwrap(), Some(2));
        assert!(f.has("--blind"));
        assert!(!f.has("--no-corpus"));
        assert!(parse(&["--runs".into(), "x".into()]).num("--runs").is_err());
    }
}
