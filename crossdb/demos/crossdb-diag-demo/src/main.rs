//! `crossdb-diag-demo [--dir <scratch>] [--root <workspace>]`: the DB 11 visual demo. See the library documentation.
//!
//! The scratch directory (default: a new folder under the system temp directory) keeps the demo's files afterwards,
//! so `crossdb-diag dump <scratch>/scene-1` and `crossdb-diag dump <scratch>/scene-2/telemetry` can read them, and
//! `protoc --decode` can read the payloads written next to them as `<signal>.pb`.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use crossdb_diag::console::{ConsoleExporter, Style};
use crossdb_diag::telemetry::{Config, Severity};
use crossdb_diag::{Error, Telemetry};
use crossdb_diag_demo::{corruption, registry, telemetry};
use crossdb_diag_store::otlp_file;

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

/// The incoming W3C trace context of scene 2 (the example of the Trace Context specification, section 3.2.2.1).
const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn fresh(dir: &Path) -> std::io::Result<PathBuf> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir)?;
    Ok(dir.to_path_buf())
}

fn scene_1(dir: &Path) -> Result<bool, Error> {
    println!("{BOLD}{CYAN}1. A damaged page: reported with its code, quarantined, refused{RESET}");
    println!(
        "{DIM}   orders.cdb: 4 pages of 4096 bytes, each with a crc32c/1 page prefix; one bit of page 2 flipped{RESET}"
    );
    println!("{DIM}   console exporter, key=value style:{RESET}");
    let t = Telemetry::new(Config {
        flush_each_record: true,
        min_severity: Severity::Info,
        ..Config::default()
    });
    t.add_exporter(Arc::new(ConsoleExporter::new(
        std::io::stdout(),
        Style::KeyValue,
    )));
    let c = corruption(dir, &t)?;
    println!(
        "   read page 1: {}",
        if c.healthy_page_ok {
            format!("{GREEN}ok{RESET}")
        } else {
            format!("{RED}failed{RESET}")
        }
    );
    println!("   read page 2: {RED}{}{RESET}", c.first_read);
    println!("   read page 2 again: {YELLOW}{}{RESET}", c.second_read);
    println!(
        "   reopen the quarantine log: page 2 {}",
        if c.quarantined_after_reopen {
            format!("{GREEN}is still quarantined{RESET}")
        } else {
            format!("{RED}is not quarantined{RESET}")
        }
    );
    println!(
        "{DIM}   try it: crossdb-diag dump {}   |   crossdb-diag quarantine list {}{RESET}\n",
        dir.display(),
        dir.display()
    );
    Ok(c.healthy_page_ok
        && c.first_read.sqlstate() == "XX001"
        && c.second_read.code() == crossdb_diag::Code::PageQuarantined
        && c.quarantined_after_reopen)
}

fn scene_2(dir: &Path) -> Result<bool, Error> {
    println!("{BOLD}{CYAN}2. One trace through the console and an OTLP file{RESET}");
    println!("{DIM}   incoming traceparent: {TRACEPARENT}{RESET}");
    println!("{DIM}   workload: orders.scan reads 8 pages, one page.read span each{RESET}");
    let s = telemetry(dir, TRACEPARENT)?;
    for line in s.console.lines() {
        println!("   {line}");
    }
    let c = otlp_file::read(&s.file, &std::fs::read(&s.file)?)?;
    println!(
        "   {}: {} bytes, read back:",
        s.file.display(),
        std::fs::metadata(&s.file)?.len()
    );
    for (signal, payload) in &c.records {
        let pb = s.file.with_file_name(format!("{}.pb", signal.name()));
        std::fs::write(&pb, payload)?;
    }
    for (signal, n) in &s.records {
        println!("     {GREEN}{signal:<8}{RESET} {n} item(s)");
    }
    let trace = TRACEPARENT.split('-').nth(1).unwrap_or_default();
    let same = s.span_trace_ids.iter().all(|t| t == trace);
    println!(
        "   all {} spans carry the caller's trace id: {}",
        s.span_trace_ids.len(),
        if same {
            format!("{GREEN}yes{RESET}")
        } else {
            format!("{RED}no{RESET}")
        }
    );
    println!(
        "{DIM}   try it: crossdb-diag dump {}   |   the payloads are logs.pb, traces.pb, metrics.pb beside it{RESET}\n",
        s.file.parent().unwrap_or(dir).display()
    );
    Ok(same && s.records.len() == 3)
}

fn scene_3(root: &Path) -> Result<bool, String> {
    println!("{BOLD}{CYAN}3. The error-code registry: a name is never renamed{RESET}");
    let text = std::fs::read_to_string(root.join("errors.txt")).map_err(|e| e.to_string())?;
    let s = registry(&text)?;
    println!(
        "   crossdb/errors.txt: {} codes in {} classes; Rust, C# and the wiki page are generated from it",
        s.codes, s.classes
    );
    println!("{DIM}   {}{RESET}", s.row);
    println!("   {YELLOW}a PR renames PageChecksumMismatch to PageCrcMismatch{RESET}");
    for p in &s.rename_problems {
        println!("   {RED}FAIL{RESET} {p}");
    }
    println!(
        "   => {GREEN}refused, as it should be{RESET} {DIM}(CI: crossdb-errgen check --base <PR base>){RESET}"
    );
    Ok(!s.rename_problems.is_empty())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut dir = std::env::temp_dir().join(format!("crossdb-diag-demo-{}", std::process::id()));
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut i = 0;
    while i < args.len() {
        match (args[i].as_str(), args.get(i + 1)) {
            ("--dir", Some(d)) => dir = PathBuf::from(d),
            ("--root", Some(r)) => root = PathBuf::from(r),
            _ => {
                eprintln!("usage: crossdb-diag-demo [--dir <scratch>] [--root <workspace>]");
                return ExitCode::from(2);
            }
        }
        i += 2;
    }
    println!("{BOLD}CrossDB DB 11: errors, diagnostics and telemetry{RESET}\n");
    let r1 = fresh(&dir.join("scene-1"))
        .map_err(Error::from)
        .and_then(|d| scene_1(&d));
    let r2 = fresh(&dir.join("scene-2"))
        .map_err(Error::from)
        .and_then(|d| scene_2(&d));
    let r3 = scene_3(&root);
    let ok = matches!(r1, Ok(true)) && matches!(r2, Ok(true)) && matches!(r3, Ok(true));
    for e in [
        r1.err().map(|e| e.to_string()),
        r2.err().map(|e| e.to_string()),
        r3.err(),
    ]
    .into_iter()
    .flatten()
    {
        println!("{RED}error:{RESET} {e}");
    }
    if ok {
        println!("\n{GREEN}{BOLD}All three scenes behaved as DB 11 specifies.{RESET}");
        ExitCode::SUCCESS
    } else {
        println!("\n{RED}{BOLD}A scene did not behave as specified.{RESET}");
        ExitCode::FAILURE
    }
}
