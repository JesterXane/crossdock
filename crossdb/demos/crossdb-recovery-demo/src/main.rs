//! `crossdb-recovery-demo [--work <dir>]`: the DB 17 visual demo (JAM-744). Since DB 18 (decisions 92 and 96) it runs
//! on the engine and a table of orders, `orders(id INT64 PRIMARY KEY, status TEXT NOT NULL)`, in 64 KiB B+tree
//! nodes.
//!
//! 1. A child process writes orders: it commits them durably, one transaction each, and acknowledges each, taking a
//!    fuzzy checkpoint on another thread while commits go on. It writes the pages once and commits more. Then it
//!    begins a last transaction that places two orders and never commits (the loser), and the parent kills it
//!    (`SIGKILL` on Linux) with the loser still open.
//! 2. Reopen: recovery's analysis (from the checkpoint: the winners and the loser), redo (records whose page is older
//!    than the record), undo (the loser's CLRs and its abort record), then the checkpoint that ends recovery.
//! 3. Every acknowledged order is read back; the loser's orders are gone.
//! 4. The recovery and checkpoint metrics, and the log segments the new checkpoint freed.
//!
//! The demo's log uses 64 KiB segments, the smallest size, so a few dozen commits cross segments (CrossDB's default
//! is 64 MiB). Recovery and checkpoint events (`recovery.*`, `checkpoint.*`) and segment recycling
//! (`wal.segment_recycled`) are printed as their key=value lines as they happen.
//!
//! For trying it by hand: `write <dir> <count>` commits `count` orders and shuts down cleanly, `kill-during <dir>`
//! runs step 1's child and kills it, `checkpoint <dir>` takes a checkpoint on request, `recover <dir>` recovers and
//! prints the report, and `dump <dir>` prints the orders and the log from the latest checkpoint. Each opens the
//! directory and recovers it first.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::ops::Bound;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;

use crossdb_diag::Telemetry;
use crossdb_diag::metrics::MetricValue;
use crossdb_diag::telemetry::Config;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_recovery::RecoveryReport;
use crossdb_sys::events::{Event, EventSink};
use crossdb_table::{ColumnDef, Direction, KeyPart, Table, TableDef, TableStore};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{RecordBody, WalOptions};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

const USAGE: &str = "usage: crossdb-recovery-demo [--work <dir>] | write <dir> <count> | kill-during <dir> | checkpoint <dir> | recover <dir> | dump <dir>";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match a[..] {
        [] => demo(Path::new("recovery-demo")),
        ["--work", dir] => demo(Path::new(dir)),
        ["child", dir] => child(Path::new(dir)),
        ["write", dir, count] => count
            .parse()
            .map_err(|_| "count must be a number".into())
            .and_then(|n| by_hand_write(Path::new(dir), n)),
        ["kill-during", dir] => kill_during(Path::new(dir)).map(|_| ()),
        ["checkpoint", dir] => by_hand_checkpoint(Path::new(dir)),
        ["recover", dir] => open(Path::new(dir), None).map(|e| report(e.recovery())),
        ["dump", dir] => dump(Path::new(dir)),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{RED}error: {error}{RESET}");
            ExitCode::FAILURE
        }
    }
}

/// Prints recovery, checkpoint and recycling events as their key=value lines.
struct Events;

impl EventSink for Events {
    fn emit(&self, event: &Event) {
        let n = event.name();
        if n.starts_with("recovery.") || n.starts_with("checkpoint.") || n == "wal.segment_recycled"
        {
            println!("  {YELLOW}{}{RESET}", event.kv_line());
        }
    }
}

/// Opens `dir` (creating it): the log, the page store and recovery, through the engine.
fn open(dir: &Path, telemetry: Option<&Arc<Telemetry>>) -> Result<Engine> {
    std::fs::create_dir_all(dir)?;
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), Arc::new(Events))?;
    Ok(Engine::open(
        storage,
        telemetry,
        EngineOptions {
            wal: WalOptions {
                segment_size: MIN_SEGMENT_SIZE,
                ..WalOptions::default()
            },
            ..EngineOptions::default()
        },
    )?)
}

fn orders() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("status", Type::Text),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 16,
    }
}

/// The orders table: object 1, created in its own transaction the first time.
fn table(engine: &Engine) -> Result<Table> {
    {
        let r = engine.begin_read();
        if let Ok(t) = Table::open(&r.pages()?, 1, orders(), vec![]) {
            return Ok(t);
        }
    }
    let mut w = engine.begin_write()?;
    let t = Table::create(&mut w, orders(), vec![])?;
    w.commit()?;
    Ok(t)
}

fn order(id: i64, status: &str) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(id)), Some(Value::Text(status.into()))]
}

/// Every order the latest commit holds, as `(id, status)`; empty when the table does not exist yet.
fn all_orders(engine: &Engine) -> Result<Vec<(i64, String)>> {
    let r = engine.begin_read();
    let p = r.pages()?;
    let Ok(t) = Table::open(&p, 1, orders(), vec![]) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for row in t.scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)? {
        match &row?.values[..] {
            [Some(Value::Int64(id)), Some(Value::Text(s))] => out.push((*id, s.clone())),
            _ => return Err("an order row is not (INT64, TEXT)".into()),
        }
    }
    Ok(out)
}

/// Commits order `id` durably, in a transaction of its own.
fn commit_order(engine: &Engine, t: &Table, id: i64) -> Result<()> {
    let mut w = engine.begin_write()?;
    t.insert(&mut w, &order(id, "placed"))?;
    w.commit()?;
    Ok(())
}

fn next_order(engine: &Engine) -> Result<i64> {
    Ok(all_orders(engine)?
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| *id < 10_000)
        .max()
        .map_or(1001, |n| n + 1))
}

fn say(line: &str) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{line}");
    let _ = o.flush();
}

/// Step 1's child: prints `ack <n>` after each durable commit and `ready` once the loser is open for good.
fn child(dir: &Path) -> Result<()> {
    let engine = open(dir, None)?;
    let t = table(&engine)?;
    let first = next_order(&engine)?;
    for n in first..first + 30 {
        commit_order(&engine, &t, n)?;
        say(&format!("ack {n}"));
    }
    // A fuzzy checkpoint on another thread while commits go on.
    std::thread::scope(|s| -> Result<()> {
        let taker = s.spawn(|| engine.checkpoint());
        for n in first + 30..first + 45 {
            commit_order(&engine, &t, n)?;
            say(&format!("ack {n}"));
        }
        if let Some(c) = taker
            .join()
            .map_err(|_| "the checkpoint thread panicked")??
        {
            say(&format!(
                "checkpoint {} begin {} txns {} pages {}",
                c.lsn,
                c.checkpoint.begin_lsn,
                c.checkpoint.txns.len(),
                c.checkpoint.pages.len()
            ));
        }
        Ok(())
    })?;
    let written = engine.cache().flush()?;
    say(&format!("wrote {written} pages"));
    for n in first + 45..first + 60 {
        commit_order(&engine, &t, n)?;
        say(&format!("ack {n}"));
    }
    // The loser: two orders placed by a transaction that never commits. Its records reach the log's disk, so
    // recovery has something to undo.
    let loser = first + 10_000;
    let mut w = engine.begin_write()?;
    t.insert(&mut w, &order(loser, "never committed"))?;
    t.insert(&mut w, &order(loser + 1, "never committed"))?;
    say(&format!(
        "loser: transaction {} placed orders {loser} and {} and stays open",
        w.txn(),
        loser + 1
    ));
    let wal = engine.wal();
    wal.flush_past(wal.next_lsn() - 8)?;
    say("ready");
    loop {
        std::thread::park();
    }
}

/// Runs the child and kills it once it is ready; returns the orders it acknowledged.
fn kill_during(dir: &Path) -> Result<BTreeSet<i64>> {
    std::fs::create_dir_all(dir)?;
    let mut child = Command::new(std::env::current_exe()?)
        .args(["child", dir.to_str().ok_or("a UTF-8 directory")?])
        .stdout(Stdio::piped())
        .spawn()?;
    let out = BufReader::new(child.stdout.take().ok_or("no stdout")?);
    let mut acked = BTreeSet::new();
    let mut shown = 0;
    for line in out.lines() {
        let line = line?;
        if let Some(n) = line.strip_prefix("ack ") {
            acked.insert(n.parse::<i64>()?);
            shown += 1;
            if shown % 15 == 0 {
                println!(
                    "  {DIM}child:{RESET} {} orders committed and acknowledged",
                    acked.len()
                );
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("checkpoint ") {
            let f: Vec<&str> = rest.split(' ').collect();
            println!(
                "  {DIM}child:{RESET} {CYAN}fuzzy checkpoint{RESET} at LSN {} (begin LSN {}), taken while commits ran: {} active transaction(s), {} dirty page(s)",
                f[0], f[2], f[4], f[6]
            );
            continue;
        }
        println!("  {DIM}child:{RESET} {line}");
        if line == "ready" {
            break;
        }
    }
    child.kill()?;
    child.wait()?;
    println!(
        "  {RED}killed{RESET} the child with its loser open: {} acknowledged orders",
        acked.len()
    );
    Ok(acked)
}

fn report(r: &RecoveryReport) {
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
    if r.checkpoint == 0 {
        println!(
            "  {BOLD}analysis{RESET}: no checkpoint; read from the scan start, LSN {}",
            r.analysis_start
        );
    } else {
        println!(
            "  {BOLD}analysis{RESET}: from the checkpoint at LSN {} (begin LSN {}) to the end, LSN {}: {} transaction(s) committed, {} loser(s) ({:.2} ms)",
            r.checkpoint,
            r.analysis_start,
            r.end,
            r.committed.len(),
            r.losers.len(),
            ms(r.phases[0])
        );
    }
    println!(
        "  {BOLD}redo{RESET}: from LSN {}: {} record(s) applied to {} page(s); the rest were already on their pages ({:.2} ms)",
        r.redo_start,
        r.records_redone,
        r.pages_redone.len(),
        ms(r.phases[1])
    );
    for l in &r.losers {
        println!(
            "  {BOLD}undo{RESET}: transaction {} rolled back with {} CLR(s), abort record at LSN {} ({:.2} ms)",
            l.txn,
            l.clrs,
            l.abort_lsn,
            ms(r.phases[2])
        );
    }
    if let Some(t) = &r.taken {
        println!(
            "  {BOLD}checkpoint{RESET} at LSN {}: recovery starts here next time",
            t.lsn
        );
    }
}

fn metrics(t: &Telemetry) {
    for p in t.metrics().snapshot(t.now()).points {
        let n = p.descriptor.name;
        if !n.starts_with("crossdb.recovery.") && !n.starts_with("crossdb.checkpoint.") {
            continue;
        }
        let attrs: Vec<String> = p
            .attributes
            .iter()
            .map(|f| format!("{}={}", f.key, f.value))
            .collect();
        let attrs = if attrs.is_empty() {
            String::new()
        } else {
            format!(" {{{}}}", attrs.join(","))
        };
        let value = match &p.value {
            MetricValue::Counter(0) if !attrs.is_empty() => continue,
            MetricValue::Counter(v) => v.to_string(),
            MetricValue::Gauge(v) => v.to_string(),
            MetricValue::Histogram(h) if h.count > 0 => format!(
                "count {}, mean {:.0} {}",
                h.count,
                h.sum as f64 / h.count as f64,
                p.descriptor.unit
            ),
            _ => continue,
        };
        println!("  {n}{attrs} = {value}");
    }
}

fn demo(work: &Path) -> Result<()> {
    if work.exists() {
        std::fs::remove_dir_all(work)?;
    }
    let dir = work.join("data");

    println!(
        "{BOLD}1. A child process commits orders, then is killed with a transaction open{RESET}"
    );
    let acked = kill_during(&dir)?;
    let before = segments(&dir)?;
    println!("  {DIM}log segments on disk: {}{RESET}", before.join(", "));

    println!("\n{BOLD}2. Reopen: analysis, redo and undo{RESET}");
    let telemetry = Arc::new(Telemetry::new(Config::default()));
    let db = open(&dir, Some(&telemetry))?;
    let r = db.recovery().clone();
    report(&r);

    println!("\n{BOLD}3. Every acknowledged order is back; the loser's orders are gone{RESET}");
    let rows = all_orders(&db)?;
    let present: BTreeSet<i64> = rows.iter().map(|(id, _)| *id).collect();
    let lost: Vec<_> = acked.difference(&present).collect();
    if !lost.is_empty() {
        return Err(format!("acknowledged orders lost: {lost:?}").into());
    }
    println!(
        "  {GREEN}all {} acknowledged orders read back{RESET} (orders {}..={})",
        acked.len(),
        acked.first().unwrap_or(&0),
        acked.last().unwrap_or(&0)
    );
    let loser = acked.last().map_or(0, |n| n - 59 + 10_000);
    if present.contains(&loser) || present.contains(&(loser + 1)) {
        return Err(format!(
            "the loser's orders {loser} and {} are still there",
            loser + 1
        )
        .into());
    }
    for l in &r.losers {
        println!(
            "  {GREEN}transaction {}'s orders are gone{RESET}: no order {loser} or {}; {} orders in all",
            l.txn,
            loser + 1,
            rows.len()
        );
    }

    println!("\n{BOLD}4. Metrics, and the segments the checkpoint freed{RESET}");
    metrics(&telemetry);
    let after = segments(&dir)?;
    let freed: Vec<_> = before.iter().filter(|s| !after.contains(s)).collect();
    println!(
        "  log segments now: {}\n  {GREEN}{} segment(s) no longer kept{RESET}, recycled as new segments or deleted: {}",
        after.join(", "),
        freed.len(),
        freed
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    drop(db);
    std::fs::remove_dir_all(work)?;
    println!("\n{GREEN}done{RESET}");
    Ok(())
}

fn segments(dir: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join(crossdb_wal::wal::DIR))?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| crossdb_wal::format::segment_start(n).is_some())
        .collect();
    names.sort();
    Ok(names)
}

fn by_hand_write(dir: &Path, count: i64) -> Result<()> {
    let engine = open(dir, None)?;
    report(engine.recovery());
    let t = table(&engine)?;
    let first = next_order(&engine)?;
    for n in first..first + count {
        commit_order(&engine, &t, n)?;
    }
    println!("committed orders {first}..={}", first + count - 1);
    // A clean shutdown: write the pages, then a checkpoint, so the next open has nothing to redo.
    engine.close()?;
    Ok(())
}

fn by_hand_checkpoint(dir: &Path) -> Result<()> {
    let engine = open(dir, None)?;
    report(engine.recovery());
    match engine.checkpoint()? {
        Some(t) => println!(
            "checkpoint at LSN {} (begin LSN {}): {} active transaction(s), {} dirty page(s)",
            t.lsn,
            t.checkpoint.begin_lsn,
            t.checkpoint.txns.len(),
            t.checkpoint.pages.len()
        ),
        None => println!("no checkpoint: the log's end is in a wal-segment/1 segment"),
    }
    Ok(())
}

fn dump(dir: &Path) -> Result<()> {
    let engine = open(dir, None)?;
    report(engine.recovery());
    let rows = all_orders(&engine)?;
    println!("{BOLD}{} orders{RESET}", rows.len());
    for (id, status) in rows {
        println!("  {id}: {status}");
    }
    let wal = engine.wal();
    let from = wal
        .latest_checkpoint()?
        .map_or(wal.scan_start(), |(_, c)| c.begin_lsn);
    println!("{BOLD}log from LSN {from}{RESET}");
    for rec in wal.reader(from)? {
        let rec = rec?;
        let what = match &rec.body {
            RecordBody::Change(c) | RecordBody::Clr { change: c, .. } => format!(
                "{} {} page {} slot {}",
                rec.body.kind_name(),
                c.op.name(),
                c.page,
                c.slot
            ),
            RecordBody::Checkpoint(c) => format!(
                "checkpoint begin {} txns {} pages {}",
                c.begin_lsn,
                c.txns.len(),
                c.pages.len()
            ),
            other => other.kind_name().to_string(),
        };
        println!(
            "  LSN {:>7}  txn {:>5}  prev {:>7}  {what}",
            rec.lsn, rec.txn, rec.prev_lsn
        );
    }
    Ok(())
}
