//! `crossdb-mvcc-demo [--work <dir>]`: the DB 28 visual demo (JAM-755), five scenes, each on its own data directory
//! under `<dir>`. Since DB 18 (decisions 91 and 96) the rows are orders in a table, `orders(id INT64 PRIMARY KEY,
//! status TEXT NOT NULL)`, all in one 64 KiB B+tree leaf, and row undo names each entry by its whole key
//! (decision 93).
//!
//! 1. **Snapshots at several commits.** Three snapshots open between commits that ship, cancel and place orders;
//!    each still reads its own rows, from row undo, while a new reader sees the latest commit.
//! 2. **The version store grows to its size alert.** A long report holds a snapshot while the writer keeps
//!    revising orders; the row undo grows until it passes 25% of the buffer budget, and `txn.version_store_large`
//!    fires once. When the report ends, the store is empty again.
//! 3. **The age limit.** A snapshot older than the limit (500 ms here; 15 minutes by default) fails with
//!    `SnapshotTooOld` (SQLSTATE 72000), and its versions are released at once.
//! 4. **GC reclaims what no snapshot reads.** As the oldest snapshot ends, the versions only it read are freed
//!    inline; when the last ends, nothing is left.
//! 5. **The hybrid and the pruner.** A small change keeps row undo; a change of over half the leaf keeps a page
//!    copy. Then ten commits change one order between an old and a new snapshot: its chain holds ten versions, nine
//!    of which no snapshot reads, and the pruner removes them (`mvcc.pruned`).
//!
//! Transaction and version store events (`txn.*`, `mvcc.*`) are printed as their key=value lines as they happen.
//!
//! For trying it by hand: `shell <dir>` reads commands from standard input (`help` lists them): write transactions
//! on orders by id, snapshots, reads of every order or of one, the version store's numbers and chains, and the
//! pruner.
#![forbid(unsafe_code)]

use std::io::BufRead;
use std::ops::Bound;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use crossdb_access::Pages;
use crossdb_buffer::BufferOptions;
use crossdb_diag::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::PageId;
use crossdb_sys::events::{Event, EventSink};
use crossdb_table::{ColumnDef, Direction, KeyPart, Table, TableDef, TableStore};
use crossdb_txn::{Engine, EngineOptions, MvccOptions, Name, ReadTxn, WriteTxn};
use crossdb_types::key::{self, KeyColumn};
use crossdb_types::record;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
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

/// The leaf that holds every order: the demo's tables stay small, so the root is a leaf.
fn leaf(t: &Table) -> PageId {
    t.tree().root()
}

/// Order `id`'s whole key in the primary B+tree (`row-key/1`): the name of its versions (decision 93).
fn key_of(id: i64) -> Result<Vec<u8>> {
    let column = KeyColumn {
        ty: Type::Int64,
        descending: false,
        nulls_last: false,
        collation: None,
    };
    Ok(key::encode(&[column], &[Some(Value::Int64(id))])?)
}

fn order(id: i64, status: &str) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(id)), Some(Value::Text(status.into()))]
}

/// A status as shown: long ones are cut short, with their length.
fn short(s: &str) -> String {
    if s.len() > 24 {
        format!("{}... ({} bytes)", &s[..16], s.len())
    } else {
        s.to_string()
    }
}

/// `id: status` from a row's values.
fn show(values: &[Option<Value>]) -> Result<String> {
    match values {
        [Some(Value::Int64(id)), Some(Value::Text(s))] => Ok(format!("{id}: {}", short(s))),
        _ => Err("an order row is not (INT64, TEXT)".into()),
    }
}

/// A version's before-image as shown: the entry's value is the row's UID, then its `record/1` bytes.
fn before(value: &Option<Vec<u8>>) -> Result<String> {
    match value {
        None => Ok("(no order)".into()),
        Some(v) if v.len() >= 8 => show(&record::decode(&[Type::Int64, Type::Text], &v[8..])?.1),
        Some(_) => Err("a before-image is shorter than a UID".into()),
    }
}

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

/// Every order in `p`'s view, as `id: status`.
fn rows_in<P: Pages>(t: &Table, p: &P) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for r in t.scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)? {
        out.push(show(&r?.values)?);
    }
    Ok(out)
}

fn rows(t: &Table, r: &ReadTxn<'_>) -> Result<Vec<String>> {
    rows_in(t, &r.pages()?)
}

/// Order `id` in `r`'s snapshot, as `id: status`.
fn one(t: &Table, r: &ReadTxn<'_>, id: i64) -> Result<Option<String>> {
    match t.get_by_key(&r.pages()?, &[Some(Value::Int64(id))])? {
        Some(row) => Ok(Some(show(&row.values)?)),
        None => Ok(None),
    }
}

fn print_rows(who: &str, rows: &[String]) {
    let shown = if rows.is_empty() {
        "(no orders)".to_string()
    } else {
        rows.join(" | ")
    };
    println!("  {CYAN}{who:<22}{RESET} {shown}");
}

/// The version store's numbers and the page cache's versions of the orders leaf.
fn print_store(engine: &Engine, t: &Table) {
    let s = engine.mvcc().stats();
    println!(
        "  {DIM}version store: {} row versions, {} bytes of row undo, {} bytes of page copies, longest chain {}; \
         leaf versions {}{RESET}",
        s.versions,
        s.undo_bytes,
        s.copy_bytes,
        s.longest_chain,
        engine.cache().versions(leaf(t))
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

/// Creates the table and inserts `rows` as `(id, status)`, committed.
fn seed(engine: &Engine, rows: &[(i64, &str)]) -> Result<Table> {
    let t = table(engine)?;
    let what = match rows.len() {
        1 => "1 order placed".to_string(),
        n => format!("{n} orders placed"),
    };
    commit(engine, &what, |w| {
        for (id, status) in rows {
            t.insert(w, &order(*id, status))?;
        }
        Ok(())
    })?;
    Ok(t)
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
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
    let t = seed(&e, &[(1001, "placed"), (1002, "placed"), (1003, "placed")])?;
    let a = e.begin_read();
    println!("  snapshot A opens at commit {}", a.seq());
    commit(&e, "order 1001 shipped", |w| set(&t, w, 1001, "shipped"))?;
    let b = e.begin_read();
    println!("  snapshot B opens at commit {}", b.seq());
    commit(&e, "order 1002 cancelled, order 1004 placed", |w| {
        remove(&t, w, 1002)?;
        t.insert(w, &order(1004, "placed"))?;
        Ok(())
    })?;
    let c = e.begin_read();
    println!("  snapshot C opens at commit {}", c.seq());
    commit(&e, "order 1003 shipped", |w| set(&t, w, 1003, "shipped"))?;
    let (ra, rb, rc) = (rows(&t, &a)?, rows(&t, &b)?, rows(&t, &c)?);
    let now = rows(&t, &e.begin_read())?;
    print_rows("snapshot A", &ra);
    print_rows("snapshot B", &rb);
    print_rows("snapshot C", &rc);
    print_rows("a new reader", &now);
    print_store(&e, &t);
    check(
        ra == strings(&["1001: placed", "1002: placed", "1003: placed"])
            && rb == strings(&["1001: shipped", "1002: placed", "1003: placed"])
            && rc == strings(&["1001: shipped", "1003: placed", "1004: placed"])
            && now == strings(&["1001: shipped", "1003: shipped", "1004: placed"]),
        "each snapshot reads the rows of its own commit",
    )?;
    check(
        e.cache().versions(leaf(&t)) == 1 && e.mvcc().stats().versions == 4,
        "small changes keep row undo: one leaf version, four row versions (one per order changed)",
    )?;
    let single = one(&t, &a, 1002)?;
    println!(
        "  snapshot A reads order 1002 alone: {}",
        single.as_deref().unwrap_or("(none)")
    );
    check(
        single.as_deref() == Some("1002: placed"),
        "a single order reads the same",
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
    let first: Vec<(i64, String)> = (1001..1021)
        .map(|id| (id, format!("placed {line}")))
        .collect();
    let t = seed(
        &e,
        &first
            .iter()
            .map(|(id, s)| (*id, s.as_str()))
            .collect::<Vec<_>>(),
    )?;
    let report = e.begin_read();
    println!(
        "  a long report opens a snapshot at commit {}",
        report.seq()
    );
    let mut round = 0;
    while e.mvcc().stats().undo_bytes <= e.mvcc().options().alert_bytes {
        round += 1;
        let mut w = e.begin_write()?;
        for id in 1001..1021 {
            set(&t, &mut w, id, &format!("revised v{round} {line}"))?;
        }
        w.commit()?;
        println!(
            "  commit {round}: 20 orders revised; row undo {} bytes",
            e.mvcc().stats().undo_bytes
        );
        if round > 50 {
            return Err("the store never reached the alert".into());
        }
    }
    let r = rows(&t, &report)?;
    check(
        r.len() == 20 && r.iter().all(|row| row.contains(": placed xxxx")),
        "the report still reads every order as it was",
    )?;
    drop(report);
    println!("  the report ends");
    print_store(&e, &t);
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
    let t = seed(&e, &[(2001, "placed")])?;
    let idle = e.begin_read();
    println!("  a snapshot opens; the age limit is 500 ms");
    commit(&e, "order 2001 shipped", |w| set(&t, w, 2001, "shipped"))?;
    print_store(&e, &t);
    std::thread::sleep(Duration::from_millis(600));
    println!("  600 ms later, the snapshot reads");
    match idle.pages() {
        Ok(_) => return Err("the old snapshot still read".into()),
        Err(err) => println!(
            "  {RED}{err}{RESET} (code {:?}, SQLSTATE {}, transient: {})",
            err.code(),
            err.code().sqlstate(),
            err.code().transient()
        ),
    }
    print_store(&e, &t);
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
    let t = seed(&e, &[(3001, "placed"), (3002, "placed")])?;
    let mut snaps = Vec::new();
    for status in ["picked", "packed", "shipped"] {
        snaps.push(e.begin_read());
        commit(&e, &format!("order 3001 {status}"), |w| {
            set(&t, w, 3001, status)
        })?;
    }
    print_store(&e, &t);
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
    // Four orders of 9 KiB: replacing all four in one commit changes over half the 64 KiB leaf.
    let big = format!("gift note {}", "g".repeat(9 * 1024));
    let t = seed(
        &e,
        &[
            (1001, "placed"),
            (1002, &big),
            (1003, &big),
            (1004, &big),
            (1005, &big),
        ],
    )?;
    let s1 = e.begin_read();
    commit(&e, "order 1001 picked (a few bytes changed)", |w| {
        set(&t, w, 1001, "picked")
    })?;
    print_store(&e, &t);
    check(
        e.cache().versions(leaf(&t)) == 1 && e.cache().row_undo_commits(leaf(&t)) == 1,
        "a small change keeps row undo",
    )?;
    let s2 = e.begin_read();
    commit(
        &e,
        "orders 1002 to 1005 replaced, 36 KiB (over half the 64 KiB leaf)",
        |w| {
            for id in 1002..=1005 {
                set(&t, w, id, "placed")?;
            }
            Ok(())
        },
    )?;
    print_store(&e, &t);
    check(
        e.cache().versions(leaf(&t)) == 2,
        "a change over half the leaf keeps a page copy",
    )?;
    let long = short(&big);
    let (r1, r2) = (rows(&t, &s1)?, rows(&t, &s2)?);
    check(
        r1.first().map(String::as_str) == Some("1001: placed")
            && r2.first().map(String::as_str) == Some("1001: picked")
            && r1[1..].iter().chain(&r2[1..]).all(|r| r.ends_with(&long)),
        "both snapshots read their rows, from row undo and from the copy",
    )?;
    drop((s1, s2));
    let old = e.begin_read();
    println!("  an old snapshot opens at commit {}", old.seq());
    for n in 1..=10 {
        let mut w = e.begin_write()?;
        set(&t, &mut w, 1001, &format!("revision {n}"))?;
        w.commit()?;
    }
    println!("  the writer committed: order 1001 revision 1 to revision 10, one commit each");
    let new = e.begin_read();
    println!("  a new snapshot opens at commit {}", new.seq());
    let name = Name::Key(key_of(1001)?);
    let chain = e.mvcc().chain(leaf(&t), &name);
    println!(
        "  order 1001's chain: {} versions (changed at commits {})",
        chain.len(),
        chain
            .iter()
            .map(|(s, _)| s.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let freed = e.mvcc().prune();
    let chain = e.mvcc().chain(leaf(&t), &name);
    println!(
        "  the pruner freed {} versions ({} bytes); the chain keeps {}: the one the old snapshot reads",
        freed.versions,
        freed.bytes,
        chain.len()
    );
    let (o, n) = (one(&t, &old, 1001)?, one(&t, &new, 1001)?);
    println!(
        "  {CYAN}{:<22}{RESET} {}",
        "old snapshot",
        o.as_deref().unwrap_or("(none)")
    );
    println!(
        "  {CYAN}{:<22}{RESET} {}",
        "new snapshot",
        n.as_deref().unwrap_or("(none)")
    );
    check(
        freed.versions == 9
            && chain.len() == 1
            && o.as_deref() == Some("1001: picked")
            && n.as_deref() == Some("1001: revision 10"),
        "the versions between the two snapshots are gone, and both still read correctly",
    )?;
    drop((old, new));
    print_store(&e, &t);
    e.close()?;
    Ok(())
}

const HELP: &str = "commands:
  begin                 begin the write transaction
  insert <id> <status>  place an order
  replace <id> <status> change an order's status
  big <id> <kib>        set an order's status to <kib> KiB of text (at most 10); changing more than
                        32 KiB of the leaf in one commit keeps a page copy instead of row undo
  delete <id>           delete an order
  commit | rollback     end the write transaction
  snap                  open a snapshot of the latest commit
  read [<n>]            the orders a new reader sees, or snapshot <n>
  row <n> <id>          one order in snapshot <n>
  drop <n>              end snapshot <n>
  stats                 the version store's numbers
  chain <id>            the versions of an order, oldest first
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
    let t = table(&engine)?;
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
                    let (id, arg) = rest.split_once(' ').unwrap_or((rest, ""));
                    let id: i64 = id.parse()?;
                    match cmd {
                        "insert" => {
                            t.insert(w, &order(id, arg))?;
                        }
                        "replace" => set(&t, w, id, arg)?,
                        "big" => set(&t, w, id, &"b".repeat(arg.parse::<usize>()? * 1024))?,
                        _ => remove(&t, w, id)?,
                    }
                    print_rows("the writer sees", &rows_in(&t, &w.pages())?);
                }
                "commit" => {
                    let c = writer.take().ok_or("no write transaction")?.commit()?;
                    println!("  committed transaction {}", c.txn);
                    print_store(&engine, &t);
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
                    print_rows("a new reader sees", &rows(&t, &engine.begin_read())?)
                }
                "read" => print_rows(
                    &format!("snapshot {rest} sees"),
                    &rows(&t, snap(&snaps, rest)?)?,
                ),
                "row" => {
                    let (n, id) = rest.split_once(' ').ok_or("row <n> <id>")?;
                    let found = one(&t, snap(&snaps, n)?, id.parse()?)?;
                    println!(
                        "  snapshot {n} reads {}",
                        found.unwrap_or_else(|| format!("no order {id}"))
                    );
                }
                "drop" => {
                    let n: usize = rest.parse()?;
                    snaps
                        .get_mut(n)
                        .and_then(Option::take)
                        .ok_or("no such snapshot")?;
                    println!("  snapshot {n} ended");
                    print_store(&engine, &t);
                }
                "stats" => print_store(&engine, &t),
                "chain" => {
                    let name = Name::Key(key_of(rest.parse()?)?);
                    for (seq, value) in engine.mvcc().chain(leaf(&t), &name) {
                        println!("  changed at commit {seq}: before, {}", before(&value)?);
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
