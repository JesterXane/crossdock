//! `crossdb-buffer-demo [--work <dir>]`: the DB 14 visual demo (JAM-741), four scenes, each on its own data
//! directory under the work directory, with a buffer budget of a few 64 KiB pages.
//!
//! 1. **Ten times the budget.** One transaction writes 40 pages through a budget of 4; the engine reopens and reads
//!    all of them back, with the pool's hits, misses and evictions.
//! 2. **The background writer.** Relaxed commits make pages dirty; past 10% of the budget the background writer
//!    writes the oldest down to 5%. Every page it wrote has a page LSN below the log's flushed LSN: the log reached
//!    disk first (the WAL rule).
//! 3. **Spilling.** A reader opens a snapshot; a writer larger than the budget changes every page, so its private
//!    pages spill to `spill/txn-<t>.16`; it commits, and the reader's old versions spill to `spill/versions.16`. The
//!    reader still sees its snapshot; when it ends, the old versions are dropped.
//! 4. **Every frame pinned.** With a budget of 2 pages, a reader holds two pages; reading a third fails with
//!    `OutOfMemory` (SQLSTATE 53200), and works once a page is released.
//!
//! Buffer events (`buffer.*`) are printed as their key=value lines as they happen.
//!
//! For trying it by hand: `shell <dir> [budget in pages]` reads commands from standard input (`help` lists them).
#![forbid(unsafe_code)]

use std::io::BufRead;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossdb_buffer::{BufferOptions, PageRef, PoolStats};
use crossdb_diag::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::{LogFlush, PageId, RowPage};
use crossdb_sys::events::{Event, EventSink};
use crossdb_txn::{Engine, EngineOptions, MvccOptions, ReadTxn, Row, tuple};
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{Durability, WalOptions};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

const USAGE: &str = "usage: crossdb-buffer-demo [--work <dir>] | shell <dir> [budget in pages]";

/// The demo's pages are class 16: 64 KiB.
const PAGE: u64 = 1 << 16;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match a[..] {
        [] => demo(Path::new("buffer-demo")),
        ["--work", dir] => demo(Path::new(dir)),
        ["shell", dir] => shell(Path::new(dir), 4),
        ["shell", dir, pages] => match pages.parse() {
            Ok(n) if n > 0 => shell(Path::new(dir), n),
            _ => Err("the budget is a number of pages, at least 1".into()),
        },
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

/// Prints buffer events as their key=value lines.
struct Events;

impl EventSink for Events {
    fn emit(&self, event: &Event) {
        if event.name().starts_with("buffer.") {
            println!("  {YELLOW}{}{RESET}", event.kv_line());
        }
    }
}

fn page(index: u64) -> PageId {
    PageId::new(16, index).expect("a small page index")
}

/// Opens `dir` (creating it) with a budget of `pages` pages and recovers it. The log uses 64 KiB segments, the
/// smallest size.
fn open(dir: &Path, pages: u64) -> Result<Engine> {
    open_with(dir, pages, MvccOptions::default())
}

/// [`open`] with the version store's options (DB 28).
fn open_with(dir: &Path, pages: u64, mvcc: MvccOptions) -> Result<Engine> {
    std::fs::create_dir_all(dir)?;
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), Arc::new(Events))?;
    let engine = Engine::open(
        storage,
        None,
        EngineOptions {
            wal: WalOptions {
                segment_size: MIN_SEGMENT_SIZE,
                ..WalOptions::default()
            },
            buffer: BufferOptions {
                budget: pages * PAGE,
                ..BufferOptions::default()
            },
            mvcc,
            ..EngineOptions::default()
        },
    )?;
    println!(
        "  {DIM}opened {} with a budget of {pages} pages ({} KiB){RESET}",
        dir.display(),
        pages * PAGE / 1024
    );
    Ok(engine)
}

fn stats(s: &PoolStats) -> String {
    format!(
        "hits={} misses={} evictions={} writebacks={} spills={} used={}KiB dirty={}KiB spilled={}KiB",
        s.hits,
        s.misses,
        s.evictions,
        s.writebacks,
        s.spills,
        s.bytes_used / 1024,
        s.dirty_bytes / 1024,
        s.spilled_bytes / 1024
    )
}

fn print_stats(engine: &Engine) {
    println!("  {CYAN}pool{RESET} {}", stats(&engine.pool().stats()));
}

fn body(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|r| String::from_utf8_lossy(r.body()).into_owned())
        .collect()
}

fn spill_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir.join("spill"))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn scene(n: u32, title: &str) {
    println!("\n{BOLD}{n}. {title}{RESET}");
}

fn check(cond: bool, what: &str) -> Result<()> {
    if cond {
        println!("  {GREEN}ok:{RESET} {what}");
        Ok(())
    } else {
        Err(format!("check failed: {what}").into())
    }
}

/// One write transaction formats pages `0..n` and inserts `row <i>` into each.
fn seed(engine: &Engine, n: u64) -> Result<()> {
    let mut w = engine.begin_write()?;
    for i in 0..n {
        w.format(page(i))?;
        w.insert(page(i), &tuple(format!("row {i}").as_bytes()))?;
    }
    let c = w.commit()?;
    println!("  transaction {} committed {} pages", c.txn, c.pages);
    Ok(())
}

fn demo(work: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(work);
    println!(
        "{BOLD}DB 14: the buffer manager{RESET} {DIM}(work directory {}){RESET}",
        work.display()
    );

    scene(1, "A data set ten times the budget");
    let dir = work.join("tenfold");
    let engine = open(&dir, 4)?;
    seed(&engine, 40)?;
    print_stats(&engine);
    engine.close()?;
    let engine = open(&dir, 4)?;
    let mut right = 0;
    for i in 0..40 {
        if body(&engine.begin_read().rows(page(i))?) == [format!("row {i}")] {
            right += 1;
        }
    }
    for _ in 0..5 {
        engine.begin_read().rows(page(39))?;
    }
    print_stats(&engine);
    let s = engine.pool().stats();
    check(right == 40, "all 40 pages read back after a restart")?;
    check(
        s.bytes_used <= 4 * PAGE && s.evictions >= 36,
        "memory stayed within the 4-page budget: the clock evicted the rest",
    )?;
    check(s.hits >= 5, "re-reading a resident page is a hit")?;
    engine.close()?;

    scene(2, "The background writer keeps dirty pages under the ratio");
    let dir = work.join("writer");
    let engine = open(&dir, 40)?;
    println!(
        "  dirty ratios: start 10% (4 pages), stop 5% (2 pages); commits are relaxed, so the log lags"
    );
    for i in 0..12 {
        let mut w = engine.begin_write()?;
        w.format(page(i))?;
        w.insert(page(i), &tuple(format!("row {i}").as_bytes()))?;
        w.commit_with(Durability::Relaxed)?;
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while engine.pool().stats().dirty_bytes > 4 * PAGE && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    print_stats(&engine);
    let flushed = LogFlush::flushed_lsn(&**engine.wal());
    let mut written = 0;
    let mut wal_first = true;
    for i in 0..12 {
        if let Ok(b) = engine.pool().store().read(page(i)) {
            let lsn = RowPage::open(&b[..], page(i), 0)?.header().lsn;
            println!("  page {i} on disk: page LSN {lsn:#x} < log flushed to {flushed:#x}");
            wal_first &= lsn < flushed;
            written += 1;
        }
    }
    let s = engine.pool().stats();
    check(
        s.dirty_bytes <= 4 * PAGE && written >= 8,
        "the background writer wrote the oldest pages: at most 10% of the budget is dirty",
    )?;
    check(
        wal_first,
        "every page on disk is below the log's flushed LSN: the log was flushed first",
    )?;
    engine.close()?;

    scene(
        3,
        "A writer larger than the budget spills; a reader keeps its old versions",
    );
    let dir = work.join("spill");
    // Since DB 28 a small change keeps row undo, not a whole old page; with a 0% page-copy threshold every change
    // keeps a page copy, so the reader's old versions are whole pages that must spill.
    let engine = open_with(
        &dir,
        4,
        MvccOptions {
            copy_percent: 0,
            ..MvccOptions::default()
        },
    )?;
    println!("  {DIM}every change keeps a whole old page (page-copy threshold 0%, DB 28){RESET}");
    seed(&engine, 20)?;
    let reader: ReadTxn<'_> = engine.begin_read();
    println!(
        "  a reader opens its snapshot: page 0 has {:?}",
        body(&reader.rows(page(0))?)
    );
    let mut w = engine.begin_write()?;
    for i in 0..20 {
        w.insert(page(i), &tuple(format!("new {i}").as_bytes()))?;
    }
    println!(
        "  the writer changed 20 pages; spill files: {:?}",
        spill_files(&dir)
    );
    let txn = w.txn();
    w.commit()?;
    println!(
        "  transaction {txn} committed; spill files: {:?}",
        spill_files(&dir)
    );
    print_stats(&engine);
    let mut old_ok = true;
    for i in 0..20 {
        old_ok &= body(&reader.rows(page(i))?) == [format!("row {i}")];
    }
    check(
        engine.pool().stats().spills > 0 && spill_files(&dir).contains(&"versions.16".into()),
        "private pages and old versions went to spill files, not to the data files",
    )?;
    check(old_ok, "the reader still sees its snapshot on all 20 pages")?;
    check(
        body(&engine.begin_read().rows(page(7))?) == ["row 7", "new 7"],
        "a new reader sees the whole commit",
    )?;
    drop(reader);
    print_stats(&engine);
    check(
        engine.pool().stats().spilled_bytes == 0,
        "the reader ended: its old versions are dropped from the spill file",
    )?;
    engine.close()?;
    check(
        spill_files(&dir).is_empty(),
        "spill/ is empty after a clean close",
    )?;

    scene(4, "Every frame pinned gives OutOfMemory");
    let dir = work.join("pinned");
    let engine = open(&dir, 4)?;
    seed(&engine, 3)?;
    engine.close()?;
    let engine = open(&dir, 2)?;
    let r = engine.begin_read();
    let a: PageRef = r.page(page(0))?.ok_or("page 0 exists")?;
    let b: PageRef = r.page(page(1))?.ok_or("page 1 exists")?;
    println!(
        "  the reader holds pages 0 and 1 ({} KiB pinned)",
        (a.len() + b.len()) / 1024
    );
    let err = r.page(page(2)).err().ok_or("reading page 2 should fail")?;
    println!(
        "  {RED}reading page 2: {} (code {}, SQLSTATE {}, transient: {}){RESET}",
        err,
        err.code().name(),
        err.code().sqlstate(),
        err.code().transient()
    );
    check(
        err.code().sqlstate() == "53200",
        "the load failed with OutOfMemory 53200",
    )?;
    drop(a);
    println!("  the reader releases page 0");
    check(
        body(&r.rows(page(2))?) == ["row 2"],
        "page 2 now loads: page 0's frame was evicted",
    )?;
    drop(b);
    drop(r);
    engine.close()?;
    println!("\n{BOLD}{GREEN}done{RESET}");
    Ok(())
}

const HELP: &str = "commands:
  write <n> <text>          one write transaction puts <text> on pages 0..n (formats new pages)
  hold <n> <text>           the same, but keep the transaction open (commit or rollback ends it)
  commit | rollback         end the open write transaction
  read <i>                  page i's rows as a new reader sees them
  scan <n>                  read pages 0..n
  snap                      open a read snapshot and keep it
  snapread <k> <i>          page i's rows as snapshot k sees them
  drop <k>                  end snapshot k
  pin <i>                   hold a guard on page i (as of a new snapshot)
  unpin                     release every guard
  stats                     the pool's numbers
  spill                     the files in spill/
  flush                     write every dirty page and take a checkpoint
  crash | quit              exit without closing | close cleanly and exit";

/// `shell <dir> [pages]`: one command per line from standard input.
fn shell(dir: &Path, pages: u64) -> Result<()> {
    let engine = open(dir, pages)?;
    let mut writer = None;
    let mut snaps: Vec<Option<ReadTxn<'_>>> = Vec::new();
    let mut pins: Vec<(ReadTxn<'_>, PageRef)> = Vec::new();
    println!("{HELP}");
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let words: Vec<&str> = line.split_whitespace().collect();
        println!("{DIM}> {}{RESET}", line.trim());
        let num =
            |i: usize| -> Result<u64> { Ok(words.get(i).ok_or("a number is missing")?.parse()?) };
        let result: Result<()> = (|| {
            match words.first().copied().unwrap_or("") {
                "" => {}
                "help" => println!("{HELP}"),
                cmd @ ("write" | "hold") => {
                    if writer.is_some() {
                        return Err("a write transaction is open: commit or rollback".into());
                    }
                    let n = num(1)?;
                    let text = words[2..].join(" ");
                    let mut w = engine.begin_write()?;
                    for i in 0..n {
                        if w.page(page(i))?.is_none() {
                            w.format(page(i))?;
                        }
                        w.insert(page(i), &tuple(text.as_bytes()))?;
                    }
                    if cmd == "write" {
                        let c = w.commit()?;
                        println!("  transaction {} committed {} pages", c.txn, c.pages);
                    } else {
                        println!("  transaction {} holds {n} changed pages", w.txn());
                        writer = Some(w);
                    }
                }
                "commit" => {
                    let c = writer.take().ok_or("no write transaction")?.commit()?;
                    println!("  transaction {} committed {} pages", c.txn, c.pages);
                }
                "rollback" => {
                    writer.take().ok_or("no write transaction")?.rollback()?;
                    println!("  rolled back");
                }
                "read" => {
                    let rows = engine.begin_read().rows(page(num(1)?))?;
                    println!("  {:?}", body(&rows));
                }
                "scan" => {
                    let n = num(1)?;
                    let r = engine.begin_read();
                    let found = (0..n)
                        .map(|i| r.rows(page(i)).map(|rows| !rows.is_empty()))
                        .collect::<std::result::Result<Vec<bool>, _>>()?;
                    println!(
                        "  read {n} pages, {} exist",
                        found.iter().filter(|b| **b).count()
                    );
                }
                "snap" => {
                    snaps.push(Some(engine.begin_read()));
                    println!("  snapshot {} opened", snaps.len() - 1);
                }
                "snapread" => {
                    let k = num(1)? as usize;
                    let s = snaps
                        .get(k)
                        .and_then(Option::as_ref)
                        .ok_or("no such snapshot")?;
                    println!("  {:?}", body(&s.rows(page(num(2)?))?));
                }
                "drop" => {
                    let k = num(1)? as usize;
                    snaps
                        .get_mut(k)
                        .and_then(Option::take)
                        .ok_or("no such snapshot")?;
                    println!("  snapshot {k} ended");
                }
                "pin" => {
                    let i = num(1)?;
                    let r = engine.begin_read();
                    let p = r.page(page(i))?.ok_or("no such page")?;
                    pins.push((r, p));
                    println!("  {} guards held", pins.len());
                }
                "unpin" => {
                    pins.clear();
                    println!("  every guard released");
                }
                "stats" => print_stats(&engine),
                "spill" => println!("  spill/: {:?}", spill_files(dir)),
                "flush" => {
                    let n = engine.cache().flush()?;
                    engine.checkpoint()?;
                    println!("  {n} dirty pages written, checkpoint taken");
                }
                "crash" | "quit" => {}
                other => return Err(format!("unknown command {other:?}; try help").into()),
            }
            Ok(())
        })();
        if let Err(e) = result {
            println!("  {RED}error: {e}{RESET}");
        }
        match words.first().copied() {
            Some("crash") => {
                std::mem::forget(writer.take());
                println!("  crashed: nothing closed, no page written");
                return Ok(());
            }
            Some("quit") => break,
            _ => {}
        }
    }
    drop(writer);
    drop(pins);
    drop(snaps);
    engine.close()?;
    println!("  {DIM}closed cleanly{RESET}");
    Ok(())
}
