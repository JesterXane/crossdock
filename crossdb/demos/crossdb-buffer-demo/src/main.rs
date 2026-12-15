//! `crossdb-buffer-demo [--work <dir>]`: the DB 14 visual demo (JAM-741), four scenes, each on its own data
//! directory under the work directory, with a buffer budget of a few 64 KiB pages. Since DB 18 (decision 86) the
//! data is a table of orders, `orders(id INT64 PRIMARY KEY, status TEXT NOT NULL, note TEXT NOT NULL)`, in 64 KiB
//! B+tree nodes; each order carries a 1 KB note so that a few thousand orders fill tens of leaves (decision 97).
//!
//! 1. **Ten times the budget.** One transaction writes 1,600 orders, about 40 leaves, through a budget of 4 pages;
//!    the engine reopens and reads all of them back, with the pool's hits, misses and evictions.
//! 2. **The background writer.** Relaxed commits make pages dirty; past 10% of the budget the background writer
//!    writes the oldest down to 5%. Every page it wrote has a page LSN below the log's flushed LSN: the log reached
//!    disk first (the WAL rule).
//! 3. **Spilling.** A reader opens a snapshot; a writer larger than the budget changes every order, so its private
//!    pages spill to `spill/txn-<t>.16`; it commits, and the reader's old versions spill to `spill/versions.16`. The
//!    reader still sees its snapshot; when it ends, the old versions are dropped.
//! 4. **Every frame pinned.** With a budget of 2 pages, a reader holds two leaves; reading an order on a third fails
//!    with `OutOfMemory` (SQLSTATE 53200), and works once a leaf is released.
//!
//! Buffer events (`buffer.*`) are printed as their key=value lines as they happen.
//!
//! For trying it by hand: `shell <dir> [budget in pages]` reads commands from standard input (`help` lists them).
#![forbid(unsafe_code)]

use std::io::BufRead;
use std::ops::Bound;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossdb_access::Pages;
use crossdb_buffer::{BufferOptions, PageRef, PoolStats};
use crossdb_diag::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::{BtreePage, LogFlush, PageId};
use crossdb_sys::events::{Event, EventSink};
use crossdb_table::{ColumnDef, Direction, KeyPart, Table, TableDef, TableStore};
use crossdb_txn::{Engine, EngineOptions, MvccOptions, ReadTxn, WriteTxn};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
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

/// The first order's id; the demo's orders are numbered from here.
const FIRST: i64 = 1001;

/// 1,600 orders of about 1 KB fill about 40 leaves of 64 KiB: ten times a 4-page budget.
const TENFOLD: i64 = 1600;

fn orders() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("status", Type::Text),
            ColumnDef::new("note", Type::Text),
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

/// Order `id`'s note: 1,000 bytes that name the order, so a misplaced note shows.
fn note(id: i64) -> String {
    let head = format!("note for order {id}: ");
    let mut s = head.clone();
    while s.len() < 1000 {
        s.push_str(&head);
    }
    s.truncate(1000);
    s
}

fn order(id: i64, status: &str) -> Vec<Option<Value>> {
    vec![
        Some(Value::Int64(id)),
        Some(Value::Text(status.into())),
        Some(Value::Text(note(id))),
    ]
}

/// Sets order `id`'s status, inserting the order when it does not exist.
fn put(t: &Table, w: &mut WriteTxn<'_>, id: i64, status: &str) -> Result<()> {
    match t.get_by_key(&w.pages(), &[Some(Value::Int64(id))])? {
        Some(row) => {
            t.update(w, row.uid, &order(id, status))?;
        }
        None => {
            t.insert(w, &order(id, status))?;
        }
    }
    Ok(())
}

/// Order `id` as `id: status`, checking its note; `None` when it does not exist.
fn get<P: Pages>(t: &Table, p: &P, id: i64) -> Result<Option<String>> {
    match t.get_by_key(p, &[Some(Value::Int64(id))])? {
        Some(row) => Ok(Some(show(&row.values)?)),
        None => Ok(None),
    }
}

fn show(values: &[Option<Value>]) -> Result<String> {
    match values {
        [
            Some(Value::Int64(id)),
            Some(Value::Text(s)),
            Some(Value::Text(n)),
        ] if *n == note(*id) => Ok(format!("{id}: {s}")),
        _ => Err("an order row is not (id, status, its note)".into()),
    }
}

/// Every order in `p`'s view, as `id: status`.
fn all<P: Pages>(t: &Table, p: &P) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for r in t.scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)? {
        out.push(show(&r?.values)?);
    }
    Ok(out)
}

/// The table's leaves, left to right: down the first children to the leftmost leaf, then along the right links.
fn leaves<P: Pages>(t: &Table, p: &P) -> Result<Vec<PageId>> {
    let mut id = t.tree().root();
    loop {
        let bytes = p.page(id)?.ok_or("a B+tree node is missing")?;
        let node = BtreePage::trusted(&bytes[..]);
        if node.is_leaf() {
            break;
        }
        id = node
            .first_child()
            .ok_or("an inner node has no first child")?;
    }
    let mut out = vec![id];
    while let Some(next) = {
        let bytes = p.page(id)?.ok_or("a B+tree leaf is missing")?;
        BtreePage::trusted(&bytes[..]).right()
    } {
        out.push(next);
        id = next;
    }
    Ok(out)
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

/// One write transaction inserts orders `FIRST..FIRST + n`, all `placed`.
fn seed(engine: &Engine, n: i64) -> Result<Table> {
    let t = table(engine)?;
    let mut w = engine.begin_write()?;
    for id in FIRST..FIRST + n {
        t.insert(&mut w, &order(id, "placed"))?;
    }
    let c = w.commit()?;
    println!(
        "  transaction {} inserted {n} orders: {} pages committed",
        c.txn, c.pages
    );
    Ok(t)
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
    let t = seed(&engine, TENFOLD)?;
    let n = leaves(&t, &engine.begin_read().pages()?)?.len();
    println!("  the orders table has {n} leaves of 64 KiB");
    print_stats(&engine);
    engine.close()?;
    let engine = open(&dir, 4)?;
    let t = table(&engine)?;
    let back = all(&t, &engine.begin_read().pages()?)?;
    let right = back
        .iter()
        .zip(FIRST..)
        .filter(|(row, id)| **row == format!("{id}: placed"))
        .count();
    let last = FIRST + TENFOLD - 1;
    for _ in 0..5 {
        get(&t, &engine.begin_read().pages()?, last)?;
    }
    print_stats(&engine);
    let s = engine.pool().stats();
    check(
        right == TENFOLD as usize && back.len() == right && n >= 36,
        "all 1600 orders read back after a restart, notes intact",
    )?;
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
    let t = table(&engine)?;
    for c in 0..12 {
        // 40 orders fill most of a leaf: each commit dirties a new leaf.
        let mut w = engine.begin_write()?;
        for id in FIRST + 40 * c..FIRST + 40 * (c + 1) {
            t.insert(&mut w, &order(id, "placed"))?;
        }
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
    let ids = leaves(&t, &engine.begin_read().pages()?)?;
    println!("  the orders table has {} leaves", ids.len());
    for id in ids {
        if let Ok(b) = engine.pool().store().read(id) {
            let lsn = BtreePage::open(&b[..], id, 0)?.header().lsn;
            println!(
                "  leaf {} on disk: page LSN {lsn:#x} < log flushed to {flushed:#x}",
                id.index()
            );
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
    let count = 400;
    let t = seed(&engine, count)?;
    let reader: ReadTxn<'_> = engine.begin_read();
    println!(
        "  a reader opens its snapshot: {}",
        get(&t, &reader.pages()?, FIRST)?.ok_or("order 1001 exists")?
    );
    let mut w = engine.begin_write()?;
    for id in FIRST..FIRST + count {
        put(&t, &mut w, id, "shipped")?;
    }
    println!(
        "  the writer shipped {count} orders; spill files: {:?}",
        spill_files(&dir)
    );
    let txn = w.txn();
    w.commit()?;
    println!(
        "  transaction {txn} committed; spill files: {:?}",
        spill_files(&dir)
    );
    print_stats(&engine);
    let old = all(&t, &reader.pages()?)?;
    let old_ok = old.len() == count as usize && old.iter().all(|r| r.ends_with(": placed"));
    check(
        engine.pool().stats().spills > 0 && spill_files(&dir).contains(&"versions.16".into()),
        "private pages and old versions went to spill files, not to the data files",
    )?;
    check(
        old_ok,
        &format!("the reader still sees its snapshot: all {count} orders placed"),
    )?;
    let new = all(&t, &engine.begin_read().pages()?)?;
    check(
        new.len() == count as usize && new.iter().all(|r| r.ends_with(": shipped")),
        &format!("a new reader sees the whole commit: all {count} orders shipped"),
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
    let t = seed(&engine, 120)?;
    engine.close()?;
    let engine = open(&dir, 2)?;
    let r = engine.begin_read();
    let p = r.pages()?;
    let ids = leaves(&t, &p)?;
    let last = FIRST + 119;
    let a: PageRef = p.page(ids[0])?.ok_or("the first leaf exists")?;
    let b: PageRef = p.page(ids[1])?.ok_or("the second leaf exists")?;
    println!(
        "  the reader holds the first two leaves of {} ({} KiB pinned)",
        ids.len(),
        (a.len() + b.len()) / 1024
    );
    let err = get(&t, &p, last)
        .err()
        .ok_or("reading the last order should fail")?;
    println!("  {RED}reading order {last}: {err}{RESET}");
    let code = err
        .downcast_ref::<crossdb_table::TableError>()
        .map(|e| e.code());
    if let Some(code) = code {
        println!(
            "  {RED}(code {}, SQLSTATE {}, transient: {}){RESET}",
            code.name(),
            code.sqlstate(),
            code.transient()
        );
    }
    check(
        code.is_some_and(|c| c.sqlstate() == "53200"),
        "the load failed with OutOfMemory 53200",
    )?;
    drop(a);
    println!("  the reader releases the first leaf");
    check(
        get(&t, &p, last)? == Some(format!("{last}: placed")),
        "the last order now loads: the first leaf's frame was evicted",
    )?;
    drop(b);
    drop(r);
    engine.close()?;
    println!("\n{BOLD}{GREEN}done{RESET}");
    Ok(())
}

const HELP: &str = "commands:
  write <n> <status>        one write transaction sets orders 1001..1001+n to <status> (inserting new ones)
  hold <n> <status>         the same, but keep the transaction open (commit or rollback ends it)
  commit | rollback         end the open write transaction
  read <id>                 order <id> as a new reader sees it
  scan                      read every order
  snap                      open a read snapshot and keep it
  snapread <k> <id>         order <id> as snapshot k sees it
  drop <k>                  end snapshot k
  leaves                    the orders table's leaves
  pin <i>                   hold a guard on the table's leaf i, counting from 0 (as of a new snapshot)
  unpin                     release every guard
  stats                     the pool's numbers
  spill                     the files in spill/
  flush                     write every dirty page and take a checkpoint
  crash | quit              exit without closing | close cleanly and exit";

/// `shell <dir> [pages]`: one command per line from standard input.
fn shell(dir: &Path, pages: u64) -> Result<()> {
    let engine = open(dir, pages)?;
    let t = table(&engine)?;
    let mut writer: Option<WriteTxn<'_>> = None;
    let mut snaps: Vec<Option<ReadTxn<'_>>> = Vec::new();
    let mut pins: Vec<(ReadTxn<'_>, PageRef)> = Vec::new();
    println!("{HELP}");
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let words: Vec<&str> = line.split_whitespace().collect();
        println!("{DIM}> {}{RESET}", line.trim());
        let num =
            |i: usize| -> Result<i64> { Ok(words.get(i).ok_or("a number is missing")?.parse()?) };
        let result: Result<()> = (|| {
            match words.first().copied().unwrap_or("") {
                "" => {}
                "help" => println!("{HELP}"),
                cmd @ ("write" | "hold") => {
                    if writer.is_some() {
                        return Err("a write transaction is open: commit or rollback".into());
                    }
                    let n = num(1)?;
                    let status = words[2..].join(" ");
                    let mut w = engine.begin_write()?;
                    for id in FIRST..FIRST + n {
                        put(&t, &mut w, id, &status)?;
                    }
                    if cmd == "write" {
                        let c = w.commit()?;
                        println!(
                            "  transaction {} committed {n} orders, {} pages",
                            c.txn, c.pages
                        );
                    } else {
                        println!("  transaction {} holds {n} changed orders", w.txn());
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
                    let id = num(1)?;
                    let row = get(&t, &engine.begin_read().pages()?, id)?;
                    println!("  {}", row.unwrap_or_else(|| format!("no order {id}")));
                }
                "scan" => {
                    let rows = all(&t, &engine.begin_read().pages()?)?;
                    println!("  read {} orders", rows.len());
                }
                "snap" => {
                    snaps.push(Some(engine.begin_read()));
                    println!("  snapshot {} opened", snaps.len() - 1);
                }
                "snapread" => {
                    let k = num(1)? as usize;
                    let id = num(2)?;
                    let s = snaps
                        .get(k)
                        .and_then(Option::as_ref)
                        .ok_or("no such snapshot")?;
                    let row = get(&t, &s.pages()?, id)?;
                    println!("  {}", row.unwrap_or_else(|| format!("no order {id}")));
                }
                "drop" => {
                    let k = num(1)? as usize;
                    snaps
                        .get_mut(k)
                        .and_then(Option::take)
                        .ok_or("no such snapshot")?;
                    println!("  snapshot {k} ended");
                }
                "leaves" => {
                    let ids = leaves(&t, &engine.begin_read().pages()?)?;
                    let shown: Vec<String> = ids.iter().map(|id| id.index().to_string()).collect();
                    println!("  {} leaves, pages {}", ids.len(), shown.join(" "));
                }
                "pin" => {
                    let i = num(1)? as usize;
                    let r = engine.begin_read();
                    let p = r.pages()?;
                    let id = *leaves(&t, &p)?.get(i).ok_or("no such leaf")?;
                    let page = p.page(id)?.ok_or("no such page")?;
                    pins.push((r, page));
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
