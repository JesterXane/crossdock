//! The DB 6 visual demo (JAM-733, decision 15), in three scenes:
//!
//! 1. the coverage-guided fuzzer finds the planted crash in the sample TLV parser and shrinks it, where blind random
//!    input finds nothing in the same time (Linux only: rustc's coverage counters do not link on Windows);
//! 2. a property test fails and shrinks to its smallest case: "a LEB128 varint of a u64 takes at most 9 bytes" is
//!    false, and the smallest counterexample is 2^63, the first value that needs a 10th byte;
//! 3. TLP (ternary logic partitioning) catches the tiny engine's planted logic bug, `NOT NULL` evaluating to TRUE,
//!    and shrinks the query to a few statements.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use crossdb_fuzz::Choices;
use crossdb_fuzz::prop::{self, Config};
use crossdb_logic::oracle;
use crossdb_logic::tiny::{Bugs, Tiny};
use crossdb_prims::varint;
use crossdb_sys::events::RecordingSink;

/// The CrossDB workspace folder.
pub fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// One `crossdb-fuzz run` and what it printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzRun {
    pub execs: Option<u64>,
    pub crash: Option<Crash>,
    pub lines: Vec<String>,
    pub exit: i32,
}

/// The crash line of a run: `crash kind=.. at=.. input=N bytes shrunk=M bytes saved=PATH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crash {
    pub kind: String,
    pub at: String,
    pub input: usize,
    pub shrunk: usize,
    pub saved: PathBuf,
}

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let start = line.find(&format!("{key}="))? + key.len() + 1;
    let rest = &line[start..];
    Some(rest.split(' ').next().unwrap_or(rest))
}

/// Reads `crossdb-fuzz run`'s standard output.
pub fn parse_run(stdout: &str, exit: i32) -> FuzzRun {
    let lines: Vec<String> = stdout.lines().map(str::to_string).collect();
    let mut run = FuzzRun {
        execs: None,
        crash: None,
        lines: lines.clone(),
        exit,
    };
    for l in &lines {
        if l.starts_with("crossdb-fuzz: target=") {
            run.execs = field(l, "execs").and_then(|v| v.parse().ok());
        }
        if l.starts_with("crossdb-fuzz: crash ") {
            let saved = l
                .split(" saved=")
                .nth(1)
                .map(PathBuf::from)
                .unwrap_or_default();
            run.crash = Some(Crash {
                kind: field(l, "kind").unwrap_or("").to_string(),
                at: field(l, "at").unwrap_or("").to_string(),
                input: field(l, "input").and_then(|v| v.parse().ok()).unwrap_or(0),
                shrunk: field(l, "shrunk").and_then(|v| v.parse().ok()).unwrap_or(0),
                saved,
            });
        }
    }
    run
}

/// Runs `cargo run -p crossdb-fuzz -- run planted <args>` in the workspace.
pub fn fuzz_planted(args: &[&str]) -> std::io::Result<FuzzRun> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .current_dir(workspace())
        .args([
            "run",
            "-q",
            "--locked",
            "-p",
            "crossdb-fuzz",
            "--",
            "run",
            "planted",
        ])
        .args(args)
        .output()?;
    Ok(parse_run(
        &String::from_utf8_lossy(&out.stdout),
        out.status.code().unwrap_or(1),
    ))
}

/// The committed regressions folder of the planted target, so the demo can leave it as it found it.
pub fn planted_regressions() -> PathBuf {
    crossdb_fuzz::cli::regressions_root().join("planted")
}

/// The files in `dir`, sorted.
pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|r| r.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// Scene 2's property: every u64 in a generated list encodes to at most 9 bytes of LEB128. False: values from 2^63
/// up need 10 (64 bits at 7 bits per byte).
pub fn varint_property(c: &mut Choices) -> Result<(), String> {
    let values = c.list(1, 8, 3, |c| c.u64());
    c.note(|| format!("values = {values:?}"));
    let mut buf = [0u8; varint::MAX_LEN];
    for &v in &values {
        let n = varint::encode(v, &mut buf);
        if n > 9 {
            return Err(format!("{v} encodes to {n} bytes"));
        }
    }
    Ok(())
}

/// Scene 2: the property's failure report, shrunk (the seed is fixed by the property's name).
pub fn shrink_a_property() -> String {
    let config = Config {
        cases: 10_000,
        ..Config::default()
    };
    match prop::find_failure(
        "demo.varint-at-most-9-bytes",
        config,
        &RecordingSink::new(),
        &varint_property,
    ) {
        Ok(()) => "the property held in every case".into(),
        Err(report) => report,
    }
}

/// Scene 3: TLP against the tiny engine with `NOT NULL` evaluating to TRUE; the shrunk failure report.
pub fn tlp_catches_a_logic_bug() -> String {
    let config = Config {
        cases: 20_000,
        ..Config::default()
    };
    let bugs = Bugs {
        not_null_true: true,
        ..Bugs::NONE
    };
    match oracle::check("demo.tlp", config, &RecordingSink::new(), |c| {
        let mut engine = Tiny::new(bugs);
        oracle::tlp(&mut engine, c)
    }) {
        Ok(()) => "TLP found nothing".into(),
        Err(report) => report,
    }
}
