//! `crossdb-txn-demo [--work <dir>]`: the DB 28a visual demo (JAM-1004), four scenes on one data directory. Since
//! DB 18 (JAM-745, decisions 86 and 96) its orders are rows of a table, `orders(id INT64 PRIMARY KEY, status TEXT NOT
//! NULL)`, in a B+tree.
//!
//! 1. **A commit survives a restart.** Orders are committed, the engine closes cleanly and reopens; another order is
//!    committed and the process "crashes" (the engine is dropped without closing, so its pages were never written);
//!    recovery redoes the commit on the next open.
//! 2. **A rollback leaves no trace.** A write transaction replaces, deletes and inserts, sees its own changes, then
//!    rolls back: one CLR per logged change and an abort record; the committed leaf is byte for byte what it was,
//!    except its page LSN, which moves to the abort record (DB 14 decision 19).
//! 3. **A reader keeps its snapshot.** A read transaction begins; the writer commits a change; the old reader still
//!    sees the old rows while a new reader sees the new ones. When the old reader ends, the old version is dropped.
//! 4. **A second writer times out.** While one write transaction holds the writer's turn, a second waits first in,
//!    first out, then fails with `WriterBusy` (SQLSTATE 55P03) at its deadline (1 second here; 5 seconds by
//!    default).
//!
//! Transaction events (`txn.*`) and recovery and checkpoint events are printed as their key=value lines as they
//! happen.
//!
//! For trying it by hand: `shell <dir>` reads commands from standard input (`help` lists them): begin a write
//! transaction, insert, replace or delete an order by id, commit or roll back, open and read snapshots, try a second writer, crash or
//! quit. `rows <dir>` opens the directory, recovers it and prints the rows.
#![forbid(unsafe_code)]

use std::io::BufRead;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use std::ops::Bound;

use crossdb_access::Pages;
use crossdb_diag::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::{Event, EventSink};
use crossdb_table::{ColumnDef, Direction, KeyPart, Table, TableDef, TableStore};
use crossdb_txn::{Engine, EngineOptions, ReadTxn, WriteTxn};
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

const USAGE: &str = "usage: crossdb-txn-demo [--work <dir>] | shell <dir> | rows <dir>";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match a[..] {
        [] => demo(Path::new("txn-demo")),
        ["--work", dir] => demo(Path::new(dir)),
        ["shell", dir] => shell(Path::new(dir)),
        ["rows", dir] => open(Path::new(dir)).and_then(|e| {
            let t = table(&e)?;
            print_rows("rows", &read(&e, &t)?);
            close(e)
        }),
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

/// Prints transaction, recovery and checkpoint events as their key=value lines.
struct Events;

impl EventSink for Events {
    fn emit(&self, event: &Event) {
        let n = event.name();
        if n.starts_with("txn.") || n.starts_with("recovery.") || n.starts_with("checkpoint.") {
            println!("  {YELLOW}{}{RESET}", event.kv_line());
        }
    }
}

/// `orders(id INT64 PRIMARY KEY, status TEXT NOT NULL)`, 64 KiB nodes.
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

/// The UID of order `id` in `p`'s view.
fn uid_of<P: Pages>(t: &Table, p: &P, id: i64) -> Result<u64> {
    Ok(t.get_by_key(p, &[Some(Value::Int64(id))])?
        .ok_or_else(|| format!("no order {id}"))?
        .uid)
}

fn set(t: &Table, w: &mut WriteTxn<'_>, id: i64, status: &str) -> Result<()> {
    let uid = uid_of(t, &w.pages(), id)?;
    t.update(w, uid, &order(id, status))?;
    Ok(())
}

fn remove(t: &Table, w: &mut WriteTxn<'_>, id: i64) -> Result<()> {
    let uid = uid_of(t, &w.pages(), id)?;
    t.delete(w, uid)?;
    Ok(())
}

/// The orders in `p`'s view, as `id: status`.
fn rows_in<P: Pages>(t: &Table, p: &P) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for r in t.scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)? {
        let r = r?;
        match (&r.values[0], &r.values[1]) {
            (Some(Value::Int64(id)), Some(Value::Text(s))) => out.push(format!("{id}: {s}")),
            _ => return Err("an order row is not (INT64, TEXT)".into()),
        }
    }
    Ok(out)
}

fn snapshot_rows(t: &Table, r: &ReadTxn<'_>) -> Result<Vec<String>> {
    rows_in(t, &r.pages()?)
}

/// Opens `dir` (creating it) and recovers it. The demo's log uses 64 KiB segments, the smallest size; the writer
/// waits at most 1 second.
fn open(dir: &Path) -> Result<Engine> {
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
            writer_wait: Duration::from_secs(1),
            ..EngineOptions::default()
        },
    )?;
    let r = engine.recovery();
    println!(
        "  {DIM}opened: recovery redid {} records, rolled back {} transactions{RESET}",
        r.records_redone,
        r.losers.len()
    );
    Ok(engine)
}

fn close(engine: Engine) -> Result<()> {
    engine.close()?;
    println!("  {DIM}closed cleanly: committed pages written, shutdown checkpoint taken{RESET}");
    Ok(())
}

fn print_rows(who: &str, rows: &[String]) {
    let shown = if rows.is_empty() {
        "(no rows)".to_string()
    } else {
        rows.join(" | ")
    };
    println!("  {CYAN}{who:<22}{RESET} {shown}");
}

/// The orders a new read transaction sees.
fn read(engine: &Engine, t: &Table) -> Result<Vec<String>> {
    snapshot_rows(t, &engine.begin_read())
}

fn scene(n: u32, title: &str) {
    println!("\n{BOLD}{n}. {title}{RESET}");
}

fn ok(what: &str) {
    println!("  {GREEN}ok:{RESET} {what}");
}

fn check(cond: bool, what: &str) -> Result<()> {
    if cond {
        ok(what);
        Ok(())
    } else {
        Err(format!("check failed: {what}").into())
    }
}

fn demo(dir: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(dir);
    println!(
        "{BOLD}DB 28a: single-writer transactions{RESET} {DIM}(data directory {}){RESET}",
        dir.display()
    );

    scene(1, "A commit survives a restart");
    let engine = open(dir)?;
    let t = table(&engine)?;
    let mut w = engine.begin_write()?;
    for n in 1001..=1003 {
        t.insert(&mut w, &order(n, "placed"))?;
    }
    let c = w.commit()?;
    println!(
        "  committed transaction {} durably: commit record at LSN {:#x}, {} pages published",
        c.txn,
        c.lsn.unwrap_or(0),
        c.pages
    );
    close(engine)?;
    let engine = open(dir)?;
    let t = table(&engine)?;
    let after = read(&engine, &t)?;
    print_rows("after a clean restart", &after);
    check(after.len() == 3, "all three orders are back")?;
    let mut w = engine.begin_write()?;
    t.insert(&mut w, &order(1004, "placed"))?;
    let c = w.commit()?;
    println!(
        "  committed transaction {}, then the process crashes: the engine is dropped, its pages never written",
        c.txn
    );
    drop(engine);
    let engine = open(dir)?;
    let t = table(&engine)?;
    let after = read(&engine, &t)?;
    print_rows("after the crash", &after);
    check(
        after.len() == 4 && engine.recovery().committed.contains(&c.txn),
        "recovery redid the commit: order 1004 is back",
    )?;

    scene(2, "A rollback leaves no trace");
    let leaf = t.tree().root();
    let before = engine.cache().page(leaf)?;
    let rows_before = read(&engine, &t)?;
    let mut w = engine.begin_write()?;
    set(&t, &mut w, 1001, "CANCELLED")?;
    remove(&t, &mut w, 1002)?;
    t.insert(&mut w, &order(1005, "placed"))?;
    print_rows("the writer sees", &rows_in(&t, &w.pages())?);
    print_rows("a reader sees", &read(&engine, &t)?);
    let r = w.rollback()?;
    println!(
        "  rolled back transaction {}: {} CLRs, abort record at LSN {:#x}",
        r.txn,
        r.clrs,
        r.abort_lsn.unwrap_or(0)
    );
    print_rows("after the rollback", &read(&engine, &t)?);
    // The leaf's content is unchanged; only its LSN moves to the abort record (DB 14 decision 19).
    let after = engine.cache().page(leaf)?;
    let unchanged = match (&before, &after, r.abort_lsn) {
        (Some(b), Some(a), Some(lsn)) => {
            let mut expected = b.to_vec();
            crossdb_page::header::set_lsn(&mut expected, lsn);
            a.to_vec() == expected
        }
        _ => false,
    };
    check(
        unchanged && read(&engine, &t)? == rows_before,
        "the committed leaf is byte for byte what it was, its LSN now the abort record's",
    )?;

    scene(3, "A reader keeps its snapshot while the writer commits");
    let old: ReadTxn<'_> = engine.begin_read();
    print_rows("old reader (begins)", &snapshot_rows(&t, &old)?);
    let mut w = engine.begin_write()?;
    set(&t, &mut w, 1001, "shipped")?;
    set(&t, &mut w, 1003, "shipped")?;
    w.commit()?;
    println!("  the writer committed: orders 1001 and 1003 shipped");
    let old_rows = snapshot_rows(&t, &old)?;
    let new_rows = read(&engine, &t)?;
    print_rows("old reader (after)", &old_rows);
    print_rows("new reader", &new_rows);
    check(
        old_rows != new_rows && old_rows.len() == new_rows.len(),
        "the old reader still sees its snapshot; the new one sees the whole commit",
    )?;
    println!(
        "  row versions in memory (DB 28): {}",
        engine.mvcc().stats().versions
    );
    drop(old);
    println!(
        "  the old reader ends; row versions in memory: {}",
        engine.mvcc().stats().versions
    );
    check(
        engine.mvcc().stats().versions == 0,
        "the old versions are dropped once no reader can see them",
    )?;

    scene(4, "A second writer waits, then times out with WriterBusy");
    let mut first: WriteTxn<'_> = engine.begin_write()?;
    t.insert(&mut first, &order(1006, "placed"))?;
    println!(
        "  transaction {} holds the writer's turn; a second writer begins on another thread",
        first.txn()
    );
    let second = std::thread::scope(|s| s.spawn(|| engine.begin_write().err()).join())
        .map_err(|_| "the second writer's thread panicked")?;
    let Some(err) = second else {
        return Err("the second writer should have timed out".into());
    };
    println!(
        "  {RED}second writer: {} (code {}, SQLSTATE {}, transient: {}){RESET}",
        err,
        err.code().name(),
        err.code().sqlstate(),
        err.code().transient()
    );
    println!(
        "  the first writer is dropped without committing: it rolls back and gives up the turn"
    );
    drop(first);
    let started = std::time::Instant::now();
    let mut next = engine.begin_write()?;
    check(
        started.elapsed() < Duration::from_millis(100),
        "the next writer begins at once",
    )?;
    check(
        !rows_in(&t, &next.pages())?
            .iter()
            .any(|r| r.contains("1006")),
        "order 1006 left no trace",
    )?;
    drop(next);
    close(engine)?;
    println!("\n{BOLD}{GREEN}done{RESET}");
    Ok(())
}

const HELP: &str = "commands:
  begin                     begin the write transaction
  insert <id> <status>      insert an order
  replace <id> <status>     change an order's status
  delete <id>               delete an order
  commit | relaxed          commit durably | commit relaxed
  rollback                  roll back
  snap                      open a read snapshot and keep it
  read [n]                  rows as a new reader sees them, or as snapshot n sees them
  drop <n>                  end snapshot n
  busy                      try a second writer on another thread (waits up to 1 s)
  crash | quit              exit without closing | close cleanly and exit";

/// `shell <dir>`: one command per line from standard input.
fn shell(dir: &Path) -> Result<()> {
    let engine = open(dir)?;
    let t = table(&engine)?;
    let mut writer: Option<WriteTxn<'_>> = None;
    let mut snaps: Vec<Option<ReadTxn<'_>>> = Vec::new();
    println!("{HELP}");
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let (cmd, rest) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
        println!("{DIM}> {}{RESET}", line.trim());
        let result: Result<()> = (|| {
            match cmd {
                "" => {}
                "help" => println!("{HELP}"),
                "begin" => {
                    if writer.is_some() {
                        return Err("a write transaction is already open".into());
                    }
                    let w = engine.begin_write()?;
                    println!("  began write transaction {}", w.txn());
                    writer = Some(w);
                }
                "insert" | "replace" | "delete" => {
                    let w = writer.as_mut().ok_or("no write transaction: begin first")?;
                    let (id, status) = rest.split_once(' ').unwrap_or((rest, ""));
                    let id: i64 = id.parse()?;
                    match cmd {
                        "insert" => {
                            t.insert(w, &order(id, status))?;
                            println!("  inserted order {id}");
                        }
                        "replace" => set(&t, w, id, status)?,
                        _ => remove(&t, w, id)?,
                    }
                    print_rows("the writer sees", &rows_in(&t, &w.pages())?);
                }
                "commit" | "relaxed" => {
                    let w = writer.take().ok_or("no write transaction")?;
                    let d = if cmd == "commit" {
                        Durability::Durable
                    } else {
                        Durability::Relaxed
                    };
                    w.commit_with(d)?;
                }
                "rollback" => {
                    writer.take().ok_or("no write transaction")?.rollback()?;
                }
                "snap" => {
                    snaps.push(Some(engine.begin_read()));
                    println!("  snapshot {} opened", snaps.len() - 1);
                }
                "read" if rest.is_empty() => print_rows("a new reader sees", &read(&engine, &t)?),
                "read" => {
                    let n: usize = rest.parse()?;
                    let s = snaps
                        .get(n)
                        .and_then(Option::as_ref)
                        .ok_or("no such snapshot")?;
                    print_rows(&format!("snapshot {n} sees"), &snapshot_rows(&t, s)?);
                }
                "drop" => {
                    let n: usize = rest.parse()?;
                    snaps
                        .get_mut(n)
                        .and_then(Option::take)
                        .ok_or("no such snapshot")?;
                    println!("  snapshot {n} ended");
                }
                "busy" => {
                    let got = std::thread::scope(|s| {
                        s.spawn(|| {
                            engine
                                .begin_write()
                                .map(|w| w.txn())
                                .map_err(|e| e.to_string())
                        })
                        .join()
                    })
                    .map_err(|_| "the thread panicked")?;
                    match got {
                        Ok(txn) => println!(
                            "  the second writer got the turn (transaction {txn}) and ended"
                        ),
                        Err(e) => println!("  {RED}second writer: {e}{RESET}"),
                    }
                }
                _ => return Err(format!("unknown command {cmd:?}; try help").into()),
            }
            Ok(())
        })();
        match cmd {
            "crash" => {
                std::mem::forget(writer.take());
                println!("  crashed: nothing closed, no page written");
                return Ok(());
            }
            "quit" => break,
            _ => {}
        }
        if let Err(e) = result {
            println!("  {RED}error: {e}{RESET}");
        }
    }
    drop(writer);
    drop(snaps);
    close(engine)
}
