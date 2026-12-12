//! `crossdb-mvcc-demo [--work <dir>]`: the DB 28 visual demo (JAM-755), five scenes, each on its own data directory
//! under `<dir>`.
//!
//! 1. **Snapshots at several commits.** Three snapshots open between commits that ship, cancel and place orders;
//!    each still reads its own rows, from row undo, while a new reader sees the latest commit.
//! 2. **The version store grows to its size alert.** A long report holds a snapshot while the writer keeps
//!    replacing rows; the row undo grows until it passes 25% of the buffer budget, and `txn.version_store_large`
//!    fires once. When the report ends, the store is empty again.
//! 3. **The age limit.** A snapshot older than the limit (500 ms here; 15 minutes by default) fails with
//!    `SnapshotTooOld` (SQLSTATE 72000), and its versions are released at once.
//! 4. **GC reclaims what no snapshot reads.** As the oldest snapshot ends, the versions only it read are freed
//!    inline; when the last ends, nothing is left.
//! 5. **The hybrid and the pruner.** A small change keeps row undo; a change of over half the page keeps a page
//!    copy. Then ten commits replace one row between an old and a new snapshot: the chain holds ten versions, nine
//!    of which no snapshot reads, and the pruner removes them (`mvcc.pruned`).
//!
//! Transaction and version store events (`txn.*`, `mvcc.*`) are printed as their key=value lines as they happen.
//!
//! For trying it by hand: `shell <dir>` reads commands from standard input (`help` lists them): write transactions,
//! snapshots, reads by row or page, the version store's numbers and chains, and the pruner.
#![forbid(unsafe_code)]

use std::io::BufRead;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use crossdb_buffer::BufferOptions;
use crossdb_diag::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::PageId;
use crossdb_page::row::TUPLE_HEADER_LEN;
use crossdb_sys::events::{Event, EventSink};
use crossdb_txn::{Engine, EngineOptions, MvccOptions, Name, ReadTxn, Row, WriteTxn, tuple};
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

const USAGE: &str = "usage: crossdb-mvcc-demo [--work <dir>] | shell <dir>";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match a[..] {
        [] => demo(Path::new("mvcc-demo")),
        ["--work", dir] => demo(Path::new(dir)),
        ["shell", dir] => shell(Path::new(dir)),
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

/// Prints transaction and version store events, except the commit of every transaction, as their key=value lines.
struct Events;

impl EventSink for Events {
    fn emit(&self, event: &Event) {
        let n = event.name();
        if (n.starts_with("txn.") && n != "txn.commit") || n.starts_with("mvcc.") {
            println!("  {YELLOW}{}{RESET}", event.kv_line());
        }
    }
}

/// The orders are on page 1, a 64 KiB page.
fn page() -> PageId {
    PageId::new(16, 1).expect("a small page index")
}

/// The demo's options: 64 KiB log segments, the smallest; a 1 MiB buffer budget, so the size alert is at 256 KiB;
/// and a pruner that runs only when asked, so every run prints the same.
fn options() -> EngineOptions {
    EngineOptions {
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE,
            ..WalOptions::default()
        },
        buffer: BufferOptions {
            budget: 1 << 20,
            ..BufferOptions::default()
        },
        mvcc: MvccOptions {
            prune_chain: usize::MAX,
            prune_every: Duration::from_secs(3600),
            ..MvccOptions::default()
        },
        ..EngineOptions::default()
    }
}

fn open(dir: &Path, options: EngineOptions) -> Result<Engine> {
    std::fs::create_dir_all(dir)?;
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), Arc::new(Events))?;
    Ok(Engine::open(storage, None, options)?)
}

fn body(t: &[u8]) -> String {
    let b = String::from_utf8_lossy(&t[TUPLE_HEADER_LEN..]);
    if b.len() > 24 {
        format!("{}... ({} bytes)", &b[..16], b.len())
    } else {
        b.into_owned()
    }
}

fn print_rows(who: &str, rows: &[Row]) {
    let shown = if rows.is_empty() {
        "(no rows)".to_string()
    } else {
        rows.iter()
            .map(|r| format!("{}: {}", r.slot, body(&r.tuple)))
            .collect::<Vec<_>>()
            .join(" | ")
    };
    println!("  {CYAN}{who:<22}{RESET} {shown}");
}

fn bodies(rows: &[Row]) -> Vec<String> {
    rows.iter().map(|r| body(&r.tuple)).collect()
}

/// The version store's numbers and the page cache's versions of the orders page.
fn print_store(engine: &Engine) {
    let s = engine.mvcc().stats();
    println!(
        "  {DIM}version store: {} row versions, {} bytes of row undo, {} bytes of page copies, longest chain {}; \
         page versions {}{RESET}",
        s.versions,
        s.undo_bytes,
        s.copy_bytes,
        s.longest_chain,
        engine.cache().versions(page())
    );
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

/// One committed write transaction.
fn commit(
    engine: &Engine,
    what: &str,
    f: impl FnOnce(&mut WriteTxn<'_>) -> Result<()>,
) -> Result<()> {
    let mut w = engine.begin_write()?;
    f(&mut w)?;
    w.commit()?;
    println!("  the writer committed: {what}");
    Ok(())
}

fn seed(engine: &Engine, rows: &[&str]) -> Result<()> {
    let what = match rows.len() {
        1 => "1 order placed".to_string(),
        n => format!("{n} orders placed"),
    };
    commit(engine, &what, |w| {
        w.format(page())?;
        for r in rows {
            w.insert(page(), &tuple(r.as_bytes()))?;
        }
        Ok(())
    })
}

fn demo(dir: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(dir);
    snapshots(&dir.join("1-snapshots"))?;
    alert(&dir.join("2-alert"))?;
    too_old(&dir.join("3-too-old"))?;
    gc(&dir.join("4-gc"))?;
    hybrid(&dir.join("5-hybrid"))?;
    println!("\n{BOLD}done{RESET}");
    Ok(())
}

fn snapshots(dir: &Path) -> Result<()> {
    scene(1, "Snapshots at several commits each read their own rows");
    let e = open(dir, options())?;
    seed(
        &e,
        &[
            "order 1001 placed",
            "order 1002 placed",
            "order 1003 placed",
        ],
    )?;
    let a = e.begin_read();
    println!("  snapshot A opens at commit {}", a.seq());
    commit(&e, "order 1001 shipped", |w| {
        Ok(w.replace(page(), 0, &tuple(b"order 1001 shipped"))?)
    })?;
    let b = e.begin_read();
    println!("  snapshot B opens at commit {}", b.seq());
    commit(&e, "order 1002 cancelled, order 1004 placed", |w| {
        w.delete(page(), 1)?;
        w.insert(page(), &tuple(b"order 1004 placed"))?;
        Ok(())
    })?;
    let c = e.begin_read();
    println!("  snapshot C opens at commit {}", c.seq());
    commit(&e, "order 1003 shipped", |w| {
        Ok(w.replace(page(), 2, &tuple(b"order 1003 shipped"))?)
    })?;
    let (ra, rb, rc) = (a.rows(page())?, b.rows(page())?, c.rows(page())?);
    let now = e.begin_read().rows(page())?;
    print_rows("snapshot A", &ra);
    print_rows("snapshot B", &rb);
    print_rows("snapshot C", &rc);
    print_rows("a new reader", &now);
    print_store(&e);
    check(
        bodies(&ra)
            == [
                "order 1001 placed",
                "order 1002 placed",
                "order 1003 placed",
            ]
            && bodies(&rb)
                == [
                    "order 1001 shipped",
                    "order 1002 placed",
                    "order 1003 placed",
                ]
            && bodies(&rc)
                == [
                    "order 1001 shipped",
                    "order 1004 placed",
                    "order 1003 placed",
                ]
            && bodies(&now)
                == [
                    "order 1001 shipped",
                    "order 1004 placed",
                    "order 1003 shipped",
                ],
        "each snapshot reads the rows of its own commit",
    )?;
    check(
        e.cache().versions(page()) == 1 && e.mvcc().stats().versions == 3,
        "small changes keep row undo: one page version, three row versions",
    )?;
    let one = a.row(page(), 1)?.map(|t| body(&t));
    println!(
        "  snapshot A reads slot 1 alone: {}",
        one.as_deref().unwrap_or("(none)")
    );
    check(
        one.as_deref() == Some("order 1002 placed"),
        "a single row reads the same",
    )?;
    drop((a, b, c));
    e.close()?;
    Ok(())
}

fn alert(dir: &Path) -> Result<()> {
    scene(2, "The version store grows to its size alert");
    let e = open(dir, options())?;
    println!(
        "  buffer budget 1 MiB: the size alert is at 25% of it, {} bytes",
        e.mvcc().options().alert_bytes
    );
    let line = "x".repeat(1500);
    let rows: Vec<String> = (0..20).map(|n| format!("item {n:02} {line}")).collect();
    seed(&e, &rows.iter().map(String::as_str).collect::<Vec<_>>())?;
    let report = e.begin_read();
    println!(
        "  a long report opens a snapshot at commit {}",
        report.seq()
    );
    let mut round = 0;
    while e.mvcc().stats().undo_bytes <= e.mvcc().options().alert_bytes {
        round += 1;
        let mut w = e.begin_write()?;
        for slot in 0..20 {
            w.replace(
                page(),
                slot,
                &tuple(format!("item {slot:02} v{round} {line}").as_bytes()),
            )?;
        }
        w.commit()?;
        println!(
            "  commit {round}: 20 rows repriced; row undo {} bytes",
            e.mvcc().stats().undo_bytes
        );
        if round > 50 {
            return Err("the store never reached the alert".into());
        }
    }
    let r = &report.rows(page())?;
    check(
        r.len() == 20
            && r.iter().all(|row| {
                body(&row.tuple).starts_with("item ") && !body(&row.tuple).contains(" v")
            }),
        "the report still reads every row as it was",
    )?;
    drop(report);
    println!("  the report ends");
    print_store(&e);
    check(
        e.mvcc().stats().undo_bytes == 0,
        "every version is freed with it",
    )?;
    e.close()?;
    Ok(())
}

fn too_old(dir: &Path) -> Result<()> {
    scene(3, "A snapshot past the age limit fails with SnapshotTooOld");
    let e = open(
        dir,
        EngineOptions {
            snapshot_age: Duration::from_millis(500),
            ..options()
        },
    )?;
    seed(&e, &["order 2001 placed"])?;
    let idle = e.begin_read();
    println!("  a snapshot opens; the age limit is 500 ms");
    commit(&e, "order 2001 shipped", |w| {
        Ok(w.replace(page(), 0, &tuple(b"order 2001 shipped"))?)
    })?;
    print_store(&e);
    std::thread::sleep(Duration::from_millis(600));
    println!("  600 ms later, the snapshot reads");
    match idle.rows(page()) {
        Ok(_) => return Err("the old snapshot still read".into()),
        Err(err) => println!(
            "  {RED}{err}{RESET} (code {:?}, SQLSTATE {}, transient: {})",
            err.code(),
            err.code().sqlstate(),
            err.code().transient()
        ),
    }
    print_store(&e);
    check(
        e.mvcc().stats().versions == 0 && e.readers() == 0,
        "its pin is released at once, and with it the versions it held",
    )?;
    drop(idle);
    e.close()?;
    Ok(())
}

fn gc(dir: &Path) -> Result<()> {
    scene(4, "GC reclaims what no snapshot reads");
    let e = open(dir, options())?;
    seed(&e, &["stock A 10", "stock B 20"])?;
    let mut snaps = Vec::new();
    for n in 1..=3 {
        snaps.push(e.begin_read());
        commit(&e, &format!("stock A {}", 10 - n), |w| {
            Ok(w.replace(page(), 0, &tuple(format!("stock A {}", 10 - n).as_bytes()))?)
        })?;
    }
    print_store(&e);
    let mut last = e.mvcc().stats().versions;
    for (n, s) in snaps.into_iter().enumerate() {
        let seq = s.seq();
        drop(s);
        let now = e.mvcc().stats().versions;
        println!(
            "  the snapshot at commit {seq} ends: {} version(s) freed, {now} left",
            last - now
        );
        check(now == 2 - n as u64, "the version only it read is gone")?;
        last = now;
    }
    e.close()?;
    Ok(())
}

fn hybrid(dir: &Path) -> Result<()> {
    scene(5, "Row undo or a page copy, and the pruner");
    let e = open(dir, options())?;
    let big = format!("catalogue {}", "c".repeat(40 * 1024));
    seed(&e, &["price 100", &big])?;
    let s1 = e.begin_read();
    commit(&e, "price 101 (a few bytes changed)", |w| {
        Ok(w.replace(page(), 0, &tuple(b"price 101"))?)
    })?;
    print_store(&e);
    check(
        e.cache().versions(page()) == 1 && e.cache().row_undo_commits(page()) == 1,
        "a small change keeps row undo",
    )?;
    let s2 = e.begin_read();
    commit(
        &e,
        "the 40 KiB catalogue row replaced (over half the 64 KiB page)",
        |w| Ok(w.replace(page(), 1, &tuple(b"catalogue v2"))?),
    )?;
    print_store(&e);
    check(
        e.cache().versions(page()) == 2,
        "a change over half the page keeps a page copy",
    )?;
    check(
        bodies(&s1.rows(page())?) == ["price 100", "catalogue cccccc... (40970 bytes)"]
            && bodies(&s2.rows(page())?) == ["price 101", "catalogue cccccc... (40970 bytes)"],
        "both snapshots read their rows, from row undo and from the copy",
    )?;
    drop((s1, s2));
    let old = e.begin_read();
    println!("  an old snapshot opens at commit {}", old.seq());
    for n in 102..=111 {
        let mut w = e.begin_write()?;
        w.replace(page(), 0, &tuple(format!("price {n}").as_bytes()))?;
        w.commit()?;
    }
    println!("  the writer committed: price 102 to price 111, one commit each");
    let new = e.begin_read();
    println!("  a new snapshot opens at commit {}", new.seq());
    let chain = e.mvcc().chain(page(), &Name::Slot(0));
    println!(
        "  slot 0's chain: {} versions (replaced at commits {})",
        chain.len(),
        chain
            .iter()
            .map(|(s, _)| s.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let freed = e.mvcc().prune();
    let chain = e.mvcc().chain(page(), &Name::Slot(0));
    println!(
        "  the pruner freed {} versions ({} bytes); the chain keeps {}: the one the old snapshot reads",
        freed.versions,
        freed.bytes,
        chain.len()
    );
    let (o, n) = (old.rows(page())?, new.rows(page())?);
    print_rows("old snapshot", &o);
    print_rows("new snapshot", &n);
    check(
        freed.versions == 9
            && chain.len() == 1
            && body_of(&o, 0) == "price 101"
            && body_of(&n, 0) == "price 111",
        "the versions between the two snapshots are gone, and both still read correctly",
    )?;
    drop((old, new));
    print_store(&e);
    e.close()?;
    Ok(())
}

fn body_of(rows: &[Row], slot: u32) -> String {
    rows.iter()
        .find(|r| r.slot == slot)
        .map(|r| body(&r.tuple))
        .unwrap_or_default()
}

const HELP: &str = "commands:
  begin                 begin the write transaction
  insert <text>         insert a row (formats the page first if needed)
  replace <slot> <text> replace a row
  big <slot> <kib>      replace a row with <kib> KiB of text; replacing or deleting a row
                        of over 32 KiB later keeps a page copy instead of row undo
  delete <slot>         delete a row
  commit | rollback     end the write transaction
  snap                  open a snapshot of the latest commit
  read [<n>]            the rows a new reader sees, or snapshot <n>
  row <n> <slot>        one row of snapshot <n>
  drop <n>              end snapshot <n>
  stats                 the version store's numbers
  chain <slot>          the versions of a slot, oldest first
  prune                 run the pruner now (it also runs when a chain passes 8 versions)
  help | quit";

fn snap<'a, 'e>(snaps: &'a [Option<ReadTxn<'e>>], n: &str) -> Result<&'a ReadTxn<'e>> {
    let n: usize = n.parse()?;
    Ok(snaps
        .get(n)
        .and_then(Option::as_ref)
        .ok_or("no such snapshot")?)
}

fn shell(dir: &Path) -> Result<()> {
    let engine = open(
        dir,
        EngineOptions {
            mvcc: MvccOptions {
                prune_every: Duration::from_secs(3600),
                ..MvccOptions::default()
            },
            ..options()
        },
    )?;
    let mut writer: Option<WriteTxn<'_>> = None;
    let mut snaps: Vec<Option<ReadTxn<'_>>> = Vec::new();
    println!("{HELP}");
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let (cmd, rest) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
        println!("{DIM}> {}{RESET}", line.trim());
        if cmd == "quit" {
            break;
        }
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
                "insert" | "replace" | "big" | "delete" => {
                    let w = writer.as_mut().ok_or("no write transaction: begin first")?;
                    match cmd {
                        "insert" => {
                            if w.page(page())?.is_none() {
                                w.format(page())?;
                            }
                            let slot = w.insert(page(), &tuple(rest.as_bytes()))?;
                            println!("  inserted into slot {slot}");
                        }
                        "replace" | "big" => {
                            let (slot, t) = rest.split_once(' ').ok_or("<slot> <text or KiB>")?;
                            let text = if cmd == "big" {
                                "b".repeat(t.parse::<usize>()? * 1024)
                            } else {
                                t.to_string()
                            };
                            w.replace(page(), slot.parse()?, &tuple(text.as_bytes()))?;
                        }
                        _ => w.delete(page(), rest.parse()?)?,
                    }
                    print_rows("the writer sees", &w.rows(page())?);
                }
                "commit" => {
                    let c = writer.take().ok_or("no write transaction")?.commit()?;
                    println!("  committed transaction {}", c.txn);
                    print_store(&engine);
                }
                "rollback" => {
                    writer.take().ok_or("no write transaction")?.rollback()?;
                    println!("  rolled back");
                }
                "snap" => {
                    let s = engine.begin_read();
                    println!("  snapshot {} opened at commit {}", snaps.len(), s.seq());
                    snaps.push(Some(s));
                }
                "read" if rest.is_empty() => {
                    print_rows("a new reader sees", &engine.begin_read().rows(page())?)
                }
                "read" => print_rows(
                    &format!("snapshot {rest} sees"),
                    &snap(&snaps, rest)?.rows(page())?,
                ),
                "row" => {
                    let (n, slot) = rest.split_once(' ').ok_or("row <n> <slot>")?;
                    let t = snap(&snaps, n)?.row(page(), slot.parse()?)?;
                    println!(
                        "  snapshot {n}, slot {slot}: {}",
                        t.map_or("(no row)".to_string(), |t| body(&t))
                    );
                }
                "drop" => {
                    let n: usize = rest.parse()?;
                    snaps
                        .get_mut(n)
                        .and_then(Option::take)
                        .ok_or("no such snapshot")?;
                    println!("  snapshot {n} ended");
                    print_store(&engine);
                }
                "stats" => print_store(&engine),
                "chain" => {
                    for (seq, before) in engine.mvcc().chain(page(), &Name::Slot(rest.parse()?)) {
                        println!(
                            "  replaced at commit {seq}: {}",
                            before.map_or("(no row)".to_string(), |t| body(&t))
                        );
                    }
                }
                "prune" => {
                    let f = engine.mvcc().prune();
                    println!(
                        "  the pruner freed {} versions ({} bytes)",
                        f.versions, f.bytes
                    );
                }
                _ => return Err(format!("unknown command {cmd:?}; try help").into()),
            }
            Ok(())
        })();
        if let Err(e) = result {
            println!("  {RED}error: {e}{RESET}");
        }
    }
    drop(writer);
    drop(snaps);
    engine.close()?;
    Ok(())
}
