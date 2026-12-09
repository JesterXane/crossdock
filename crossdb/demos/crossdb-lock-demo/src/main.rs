//! `crossdb-lock-demo [--work <dir>]`: the DB 17a visual demo (JAM-953).
//!
//! 1. Process A (a child: `crossdb-lock-demo hold <dir>`) opens a data directory in embedded mode and holds it.
//! 2. Process B (this process) opens the same directory and is refused with `OpenError::InUse`, which names A from
//!    the holder record; the `storage.in_use` event is printed too.
//! 3. A is killed, with no clean shutdown. Its holder record is still in `crossdb.lock`.
//! 4. B opens again at once: only the OS lock decides, never the stale record. The record now names B.
//!
//! For trying it by hand in two terminals: `crossdb-lock-demo hold <dir>` holds a directory until Enter is pressed
//! (or the process is killed), and `crossdb-lock-demo open <dir>` tries once and says what happened.
#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::time::Instant;

use crossdb_io::{HolderRecord, LOCK_FILE, Mode, OpenError, Storage, StorageOptions};
use crossdb_sys::events::{Event, EventSink, NoopSink, WriterSink};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

const USAGE: &str =
    "usage: crossdb-lock-demo [--work <dir>] | hold <dir> [server|embedded] | open <dir>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => demo(Path::new("lock-demo")),
        ["--work", dir] => demo(Path::new(dir)),
        ["hold", dir] => hold(Path::new(dir), Mode::Embedded),
        ["hold", dir, "server"] => hold(Path::new(dir), Mode::Server),
        ["hold", dir, "embedded"] => hold(Path::new(dir), Mode::Embedded),
        ["open", dir] => open_once(Path::new(dir)),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{RED}error: {error}{RESET}");
            ExitCode::FAILURE
        }
    }
}

fn open(dir: &Path, mode: Mode, sink: Arc<dyn EventSink>) -> Result<Storage, OpenError> {
    Storage::open(dir, StorageOptions::new(mode), sink)
}

/// The record in `dir`'s lock file, if it decodes.
fn record_in(dir: &Path) -> Option<HolderRecord> {
    HolderRecord::decode(&std::fs::read(dir.join(LOCK_FILE)).ok()?).ok()
}

/// `hold <dir>`: holds the directory until a line arrives on stdin (or the process is killed).
fn hold(dir: &Path, mode: Mode) -> std::io::Result<ExitCode> {
    std::fs::create_dir_all(dir)?;
    let storage = open(dir, mode, Arc::new(NoopSink)).map_err(std::io::Error::other)?;
    let record =
        record_in(dir).map_or_else(|| "(record unreadable)".to_string(), |r| r.to_string());
    println!("HOLDING {record}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    drop(storage);
    println!("released");
    Ok(ExitCode::SUCCESS)
}

/// `open <dir>`: tries once.
fn open_once(dir: &Path) -> std::io::Result<ExitCode> {
    match open(dir, Mode::Embedded, Arc::new(WriterSink::stderr())) {
        Ok(storage) => {
            println!(
                "{GREEN}opened{RESET}: {}",
                record_in(dir).map(|r| r.to_string()).unwrap_or_default()
            );
            drop(storage);
            Ok(ExitCode::SUCCESS)
        }
        Err(error @ OpenError::InUse { .. }) => {
            println!("{RED}refused{RESET}: {error}");
            Ok(ExitCode::from(1))
        }
        Err(error) => Err(std::io::Error::other(error)),
    }
}

/// Prints only the `storage.in_use` event, with the data directory shown as the path the demo was given (not the
/// absolute path, which would show the user's home folder in a recording).
struct InUsePrinter {
    absolute: String,
    shown: String,
}

impl EventSink for InUsePrinter {
    fn emit(&self, event: &Event) {
        if event.name() == "storage.in_use" {
            let line = event.kv_line_mapped(|v| v.replace(&self.absolute, &self.shown));
            println!("   {DIM}{line}{RESET}");
        }
    }
}

fn step(n: u32, text: &str) {
    println!("\n{BOLD}{CYAN}{n}. {text}{RESET}");
}

/// Starts process A and returns once it holds `dir`, with the line it printed.
fn spawn_holder(dir: &Path) -> std::io::Result<(Child, String)> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg("hold")
        .arg(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut lines = BufReader::new(child.stdout.take().expect("piped"));
    let mut line = String::new();
    lines.read_line(&mut line)?;
    let Some(record) = line.trim_end().strip_prefix("HOLDING ") else {
        let _ = child.kill();
        return Err(std::io::Error::other(format!(
            "process A did not hold the directory: {line:?}"
        )));
    };
    let record = record.to_string();
    // Read A's later output to its end, so it never writes into a closed pipe.
    std::thread::spawn(move || for _ in lines.lines() {});
    Ok((child, record))
}

fn demo(work: &Path) -> std::io::Result<ExitCode> {
    let _ = std::fs::remove_dir_all(work);
    std::fs::create_dir_all(work)?;
    let dir = std::path::absolute(work)?;
    println!("{BOLD}CrossDB DB 17a: one process at a time holds a data directory{RESET}");
    println!(
        "{DIM}data directory: {}  (this process, B, is PID {}){RESET}",
        work.display(),
        std::process::id()
    );

    step(
        1,
        "Process A opens the data directory (embedded) and holds it",
    );
    let (mut a, record) = spawn_holder(&dir)?;
    println!("   A holds it: {record}");

    step(2, "Process B opens the same directory");
    let sink: Arc<dyn EventSink> = Arc::new(InUsePrinter {
        absolute: dir.display().to_string(),
        shown: work.display().to_string(),
    });
    match open(&dir, Mode::Embedded, sink) {
        Err(error @ OpenError::InUse { .. }) => println!("   {RED}refused{RESET}: {error}"),
        Ok(_) => return Err(std::io::Error::other("B opened a held directory")),
        Err(error) => return Err(std::io::Error::other(error)),
    }

    step(3, "Kill process A (no clean shutdown)");
    let killed_pid = a.id();
    a.kill()?;
    a.wait()?;
    let stale = record_in(&dir).map(|r| r.pid);
    println!(
        "   A (PID {killed_pid}) is gone; crossdb.lock still names PID {}",
        stale.map_or("?".into(), |p| p.to_string())
    );

    step(4, "Process B opens again, at once");
    let started = Instant::now();
    let storage = open(&dir, Mode::Embedded, Arc::new(NoopSink)).map_err(std::io::Error::other)?;
    let took = started.elapsed();
    let now = record_in(&dir).map_or_else(|| "(record unreadable)".to_string(), |r| r.to_string());
    println!(
        "   {GREEN}opened{RESET} in {:.1} ms (self-test included): only the OS lock decides, never the stale record",
        took.as_secs_f64() * 1e3
    );
    println!("   crossdb.lock now names B: {now}");
    drop(storage);
    let _ = std::fs::remove_dir_all(work);
    Ok(ExitCode::SUCCESS)
}
