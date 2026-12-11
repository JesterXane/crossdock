//! `crossdb-recovery-demo [--work <dir>]`: the DB 17 visual demo (JAM-744).
//!
//! 1. A child process writes orders: it commits them durably and acknowledges each, leaves one transaction open
//!    (the loser), and takes a fuzzy checkpoint on another thread while commits go on. It writes the pages once,
//!    commits more, then the parent kills it (`SIGKILL` on Linux) with the loser still open.
//! 2. Reopen: recovery's analysis (from the checkpoint: the winners and the loser), redo (records whose page is older
//!    than the record), undo (the loser's CLRs and its abort record), then the checkpoint that ends recovery.
//! 3. Every acknowledged order is read back; the loser's rows are gone.
//! 4. The recovery and checkpoint metrics, and the log segments the new checkpoint freed.
//!
//! The demo's log uses 64 KiB segments, the smallest size, so a few dozen commits cross segments (CrossDB's default
//! is 64 MiB). Recovery and checkpoint events (`recovery.*`, `checkpoint.*`) and segment recycling
//! (`wal.segment_recycled`) are printed as their key=value lines as they happen.
//!
//! For trying it by hand: `write <dir> <count>` commits `count` orders and shuts down cleanly, `kill-during <dir>`
//! runs step 1's child and kills it, `checkpoint <dir>` takes a checkpoint on request, `recover <dir>` recovers and
//! prints the report, and `dump <dir>` prints the rows and the log from the latest checkpoint. Each opens the
//! directory and recovers it first.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;

use crossdb_buffer::{BufferOptions, BufferPool};
use crossdb_diag::Telemetry;
use crossdb_diag::metrics::MetricValue;
use crossdb_diag::telemetry::Config;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::{LogFlush, PageId, PageStore, RowPage};
use crossdb_recovery::{
    CheckpointOptions, Checkpointer, PageCache, RecoveryReport, Trigger, recover,
};
use crossdb_sys::events::{Event, EventSink};
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{Durability, PageChange, RecordBody, RowOp, Wal, WalOptions};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

/// Pages 1 to 4 hold the orders.
const PAGES: u64 = 4;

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
        ["recover", dir] => open(Path::new(dir), None).map(|(_, r)| report(&r)),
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

struct Db {
    wal: Arc<Wal>,
    cache: Arc<PageCache>,
}

/// Opens `dir`'s log, page store and cache, and recovers it.
fn open(dir: &Path, telemetry: Option<&Arc<Telemetry>>) -> Result<(Db, RecoveryReport)> {
    std::fs::create_dir_all(dir)?;
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), Arc::new(Events))?;
    let wal = Arc::new(Wal::open(
        storage.clone(),
        telemetry,
        WalOptions {
            segment_size: MIN_SEGMENT_SIZE,
            ..WalOptions::default()
        },
    )?);
    let log: Arc<dyn LogFlush> = wal.clone();
    let (store, _) = PageStore::open(storage, telemetry, Some(log))?;
    let pool = BufferPool::new(Arc::new(store), BufferOptions::default(), telemetry)?;
    let cache = Arc::new(PageCache::new(pool, wal.clone()));
    let report = recover(&wal, &cache, telemetry)?;
    Ok((Db { wal, cache }, report))
}

fn page(index: u64) -> PageId {
    PageId::new(16, index).expect("a small page index")
}

fn tuple(body: &[u8]) -> Vec<u8> {
    let mut t = vec![0u8; 8 + body.len()];
    t[2] = 1;
    t[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
    t[8..].copy_from_slice(body);
    t
}

/// The live rows of page `index`, as text.
fn rows(cache: &PageCache, index: u64) -> Result<Vec<String>> {
    let Some(bytes) = cache.page(page(index))? else {
        return Ok(Vec::new());
    };
    Ok(RowPage::trusted(&bytes[..])
        .tuples()
        .map(|(_, t)| String::from_utf8_lossy(t.body).into_owned())
        .collect())
}

fn all_rows(cache: &PageCache) -> Result<Vec<String>> {
    let mut all = Vec::new();
    for p in 1..=PAGES {
        all.extend(rows(cache, p)?);
    }
    Ok(all)
}

/// The order number in a row `order <n>...`.
fn number(row: &str) -> Option<u64> {
    row.strip_prefix("order ")?
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// Formats the order pages if they do not exist yet.
fn format_pages(cache: &PageCache) -> Result<()> {
    if cache.page(page(1))?.is_some() {
        return Ok(());
    }
    for p in 1..=PAGES {
        cache.change(
            1,
            PageChange {
                page: page(p),
                slot: 0,
                op: RowOp::Format.into(),
            },
        )?;
    }
    cache.commit(1, Durability::Durable)?;
    Ok(())
}

/// Logs an insert of `text` by `txn` into the next new slot of `page`.
fn insert(cache: &PageCache, txn: u64, index: u64, text: &str) -> Result<()> {
    let bytes = cache
        .page(page(index))?
        .ok_or("the page is not formatted")?;
    let slot = RowPage::trusted(&bytes[..]).slot_count();
    cache.change(
        txn,
        PageChange {
            page: page(index),
            slot,
            op: RowOp::Insert {
                new: tuple(text.as_bytes()),
            }
            .into(),
        },
    )?;
    Ok(())
}

/// Commits order `n` (transaction `n`) durably.
fn order(cache: &PageCache, n: u64) -> Result<()> {
    insert(cache, n, 1 + n % PAGES, &format!("order {n}"))?;
    cache.commit(n, Durability::Durable)?;
    Ok(())
}

fn next_order(cache: &PageCache) -> Result<u64> {
    Ok(all_rows(cache)?
        .iter()
        .filter_map(|r| number(r))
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
    let (db, _) = open(dir, None)?;
    format_pages(&db.cache)?;
    let first = next_order(&db.cache)?;
    let loser = first + 10_000;
    for n in first..first + 30 {
        order(&db.cache, n)?;
        say(&format!("ack {n}"));
    }
    insert(
        &db.cache,
        loser,
        1,
        &format!("order {loser}, never committed"),
    )?;
    say(&format!("loser {loser} open"));
    // A fuzzy checkpoint on another thread while commits go on.
    let ckpt = Arc::new(Checkpointer::start(
        db.wal.clone(),
        db.cache.clone(),
        CheckpointOptions::default(),
        None,
    )?);
    let taker = {
        let ckpt = Arc::clone(&ckpt);
        std::thread::spawn(move || ckpt.take(Trigger::Request))
    };
    for n in first + 30..first + 45 {
        order(&db.cache, n)?;
        say(&format!("ack {n}"));
    }
    if let Some(t) = taker
        .join()
        .map_err(|_| "the checkpoint thread panicked")??
    {
        say(&format!(
            "checkpoint {} begin {} txns {} pages {}",
            t.lsn,
            t.checkpoint.begin_lsn,
            t.checkpoint.txns.len(),
            t.checkpoint.pages.len()
        ));
    }
    let written = db.cache.flush()?;
    say(&format!("wrote {written} pages"));
    for n in first + 45..first + 60 {
        order(&db.cache, n)?;
        say(&format!("ack {n}"));
    }
    insert(
        &db.cache,
        loser,
        2,
        &format!("order {loser}, second row, never committed"),
    )?;
    db.wal.flush_past(db.wal.next_lsn() - 8)?;
    say("ready");
    loop {
        std::thread::park();
    }
}

/// Runs the child and kills it once it is ready; returns the orders it acknowledged.
fn kill_during(dir: &Path) -> Result<BTreeSet<u64>> {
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
            acked.insert(n.parse::<u64>()?);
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
    let (db, r) = open(&dir, Some(&telemetry))?;
    report(&r);

    println!("\n{BOLD}3. Every acknowledged order is back; the loser's rows are gone{RESET}");
    let rows = all_rows(&db.cache)?;
    let present: BTreeSet<u64> = rows.iter().filter_map(|r| number(r)).collect();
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
    for l in &r.losers {
        if present.contains(&l.txn) {
            return Err(format!("the loser {} still has rows", l.txn).into());
        }
        println!(
            "  {GREEN}transaction {}'s rows are gone{RESET}: no row says \"order {}\"",
            l.txn, l.txn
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

fn by_hand_write(dir: &Path, count: u64) -> Result<()> {
    let (db, r) = open(dir, None)?;
    report(&r);
    format_pages(&db.cache)?;
    let first = next_order(&db.cache)?;
    for n in first..first + count {
        order(&db.cache, n)?;
    }
    println!("committed orders {first}..={}", first + count - 1);
    // A clean shutdown: write the pages, then a checkpoint, so the next open has nothing to redo.
    db.cache.flush()?;
    let ckpt = Checkpointer::start(
        db.wal.clone(),
        db.cache.clone(),
        CheckpointOptions::default(),
        None,
    )?;
    ckpt.take(Trigger::Shutdown)?;
    Ok(())
}

fn by_hand_checkpoint(dir: &Path) -> Result<()> {
    let (db, r) = open(dir, None)?;
    report(&r);
    let ckpt = Checkpointer::start(
        db.wal.clone(),
        db.cache.clone(),
        CheckpointOptions::default(),
        None,
    )?;
    match ckpt.take(Trigger::Request)? {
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
    let (db, r) = open(dir, None)?;
    report(&r);
    for p in 1..=PAGES {
        println!("{BOLD}page {}{RESET}: {:?}", page(p), rows(&db.cache, p)?);
    }
    let from = db
        .wal
        .latest_checkpoint()?
        .map_or(db.wal.scan_start(), |(_, c)| c.begin_lsn);
    println!("{BOLD}log from LSN {from}{RESET}");
    for rec in db.wal.reader(from)? {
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
