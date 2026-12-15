//! `crossdb-btree-demo [--work <dir>]`: the DB 18 visual demo of the B+tree (JAM-745, decision 269), five scenes on
//! one data directory under `<dir>`. The table is `orders(id INT64 PRIMARY KEY, ref TEXT, customer TEXT,
//! status TEXT, total INT64)`, in a primary B+tree clustered by `id`, with 4 KiB nodes (size class 12) so the trees
//! grow several levels.
//!
//! 1. **Splits and tree shape.** 20,000 orders are inserted in random order, 2,000 per commit; the tree's height,
//!    leaves, inner nodes, average leaf fill and split count are printed as it grows, then every node is checked.
//! 2. **Secondary indexes and range scans.** A unique index on `ref` refuses a repeated reference with
//!    `UniqueViolation` and changes nothing; a non-unique index on `customer` that includes `total` answers from its
//!    leaves; a filtered index holds only the open orders. Range scans run forward and backward over the primary key
//!    and over an index.
//! 3. **Sorted bulk load.** The same index on `total` is built twice: offline, one entry at a time, and by the online
//!    build, which sorts the entries and bulk-loads the tree bottom-up at `FILLFACTOR` 90 (decision 29). The entries
//!    are the same; the bulk-loaded tree has fewer, fuller leaves.
//! 4. **Online build.** An index on `status` is built while another thread keeps committing updates, inserts and
//!    deletes. The build loads its snapshot in chunks, replays the log in catch-up rounds, then takes the writer for
//!    a short final round (decision 25). It ends identical to an offline build at the same commit.
//! 5. **Rollback, crash and recovery.** A transaction that splits many leaves is rolled back, and the tree's shape is
//!    as before. Then 500 orders are committed and the engine is dropped without closing (a crash). The database
//!    reopens, recovery replays the log, every tree passes its check and the last commit is there. A full scan of
//!    the cold tree then reads ahead through the buffer pool's prefetch (decision 30).
//!
//! B+tree events (`btree.*`) are printed as their key=value lines as they happen.
//!
//! For trying it by hand: `shell <dir>` reads commands from standard input (`help` lists them): writes in their own
//! transaction or in an open one, point reads, range scans, index lookups, the trees' shapes and counters, a check
//! of every node, and a crash.
#![forbid(unsafe_code)]

use std::io::BufRead;
use std::ops::Bound;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crossdb_access::{BulkOptions, IndexStats, ObjectDirectory, ObjectKind, Pages, index_stats};
use crossdb_diag::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::{Event, EventSink};
use crossdb_table::{
    ColumnDef, Direction, Index, IndexDef, IndexEntry, KeyPart, OnlineBuild, OnlineOptions, Row,
    RowFilter, Table, TableDef, TableStore,
};
use crossdb_txn::{Engine, EngineOptions, WriteTxn};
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

const USAGE: &str = "usage: crossdb-btree-demo [--work <dir>] | shell <dir>";

/// The orders scene 1 inserts.
const ORDERS: i64 = 20_000;

/// The statuses, in the order [`order`] picks them.
const STATUSES: [&str; 4] = ["open", "shipped", "invoiced", "paid"];

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match a[..] {
        [] => demo(Path::new("btree-demo")),
        ["--work", dir] => demo(Path::new(dir)),
        ["shell", dir] => shell(Path::new(dir)),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            eprintln!("{RED}a check failed{RESET}");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("{RED}error: {error}{RESET}");
            ExitCode::FAILURE
        }
    }
}

/// Prints B+tree events as their key=value lines.
struct Events;

impl EventSink for Events {
    fn emit(&self, event: &Event) {
        if event.name().starts_with("btree.") {
            println!("   {YELLOW}{}{RESET}", event.kv_line());
        }
    }
}

/// 64 KiB log segments, the smallest, so the log turns over during the demo.
fn options() -> EngineOptions {
    EngineOptions {
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE,
            ..WalOptions::default()
        },
        ..EngineOptions::default()
    }
}

fn open(dir: &Path) -> Result<Engine> {
    std::fs::create_dir_all(dir)?;
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), Arc::new(Events))?;
    Ok(Engine::open(storage, None, options())?)
}

fn heading(s: &str) {
    println!("\n{BOLD}{CYAN}{s}{RESET}");
}

fn note(s: &str) {
    println!("   {DIM}{s}{RESET}");
}

fn check(ok: bool, what: &str) -> bool {
    if ok {
        println!("   {GREEN}OK{RESET}   {what}");
    } else {
        println!("   {RED}FAIL{RESET} {what}");
    }
    ok
}

/// SplitMix64: the demo's deterministic numbers, so every run prints the same.
fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = mix(self.0);
        self.0 % n
    }
}

fn orders_def() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("ref", Type::Text),
            ColumnDef::new("customer", Type::Text),
            ColumnDef::new("status", Type::Text),
            ColumnDef::new("total", Type::Int64),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

fn index(key: usize, unique: bool, include: Vec<usize>) -> IndexDef {
    IndexDef {
        key: vec![KeyPart::asc(key)],
        unique,
        include,
        node_class: 12,
        filter: None,
        path: None,
    }
}

/// `UNIQUE (ref)`.
fn by_ref() -> IndexDef {
    index(1, true, vec![])
}

/// `(customer) INCLUDE (total)`.
fn by_customer() -> IndexDef {
    index(2, false, vec![4])
}

/// The filtered index's predicate, `status = 'open'`. The table layer knows a filter only through [`RowFilter`];
/// CrossQL's filtered indexes give it `crossdb-exec`'s evaluator of the predicate's IR (decision 196).
struct OpenOnly;

impl RowFilter for OpenOnly {
    fn matches(&self, row: &[Option<Value>]) -> std::result::Result<bool, crossdb_diag::Error> {
        Ok(matches!(&row[3], Some(Value::Text(s)) if s == "open"))
    }

    fn describe(&self) -> String {
        "status = 'open'".into()
    }
}

/// `(customer) WHERE status = 'open'`.
fn open_by_customer() -> IndexDef {
    IndexDef {
        filter: Some(Arc::new(OpenOnly)),
        ..index(2, false, vec![])
    }
}

/// `(total)`, scene 3's index.
fn by_total() -> IndexDef {
    index(4, false, vec![])
}

/// `(status) INCLUDE (total)`, scene 4's index.
fn by_status() -> IndexDef {
    index(3, false, vec![4])
}

fn int(v: i64) -> Option<Value> {
    Some(Value::Int64(v))
}

fn text(s: &str) -> Option<Value> {
    Some(Value::Text(s.into()))
}

/// Order `id`: reference `PO-<id>`, one of 200 customers, a status and a total, all from `id`.
fn order(id: i64) -> Vec<Option<Value>> {
    let h = mix(id as u64);
    vec![
        int(id),
        text(&format!("PO-{id:06}")),
        text(&format!("C{:03}", h % 200)),
        text(STATUSES[((h >> 8) % 4) as usize]),
        int(((h >> 16) % 100_000) as i64),
    ]
}

fn id_of(r: &Row) -> i64 {
    match r.values[0] {
        Some(Value::Int64(v)) => v,
        _ => -1,
    }
}

fn cell(v: &Option<Value>) -> String {
    match v {
        None => "NULL".into(),
        Some(Value::Int64(n)) => n.to_string(),
        Some(Value::Text(s)) => s.clone(),
        Some(other) => format!("{other:?}"),
    }
}

fn row_line(r: &Row) -> String {
    r.values.iter().map(cell).collect::<Vec<_>>().join(" | ")
}

/// Object `id`'s shape and counters as `p` sees it.
fn stats<P: Pages>(p: &P, id: u64) -> Result<IndexStats> {
    Ok(index_stats(p, id)?.ok_or("no such object")?)
}

fn shape_line(s: &IndexStats) -> String {
    format!(
        "height {}, {} leaves, {} inner, {} entries, leaf fill {:.0}%, {} splits",
        s.shape.height,
        s.shape.leaves,
        s.shape.inner,
        s.shape.entries,
        s.leaf_fill_percent(),
        s.ops.splits
    )
}

/// Every tree of `t`: shape, fences, separators, and the primary rows' Locator entries.
fn check_all<P: Pages>(p: &P, t: &Table) -> Result<()> {
    t.tree().check(p)?;
    for i in t.indexes() {
        i.tree().check(p)?;
    }
    Ok(())
}

fn all_rows<P: Pages>(p: &P, t: &Table) -> Result<Vec<Row>> {
    let mut out = Vec::new();
    for r in t.scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)? {
        out.push(r?);
    }
    Ok(out)
}

fn entries<P: Pages>(p: &P, i: &impl Index) -> Result<Vec<IndexEntry>> {
    let mut out = Vec::new();
    for e in i.scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)? {
        out.push(e?);
    }
    Ok(out)
}

fn demo(work: &Path) -> Result<bool> {
    let dir = work.join("orders");
    let _ = std::fs::remove_dir_all(&dir);
    println!("{BOLD}CrossDB DB 18: the B+tree{RESET}");
    note(&format!("data directory: {}", dir.display()));
    let engine = open(&dir)?;
    let mut ok = true;
    let mut t = scene_splits(&engine, &mut ok)?;
    scene_indexes(&engine, &mut t, &mut ok)?;
    scene_bulk(&engine, &mut t, &mut ok)?;
    scene_online(&engine, &mut t, &mut ok)?;
    scene_recovery(engine, &dir, &t, &mut ok)?;
    println!();
    Ok(ok)
}

fn scene_splits(engine: &Engine, ok: &mut bool) -> Result<Table> {
    heading("1. Splits and tree shape: 20,000 orders in random order, 4 KiB nodes");
    let t = {
        let mut w = engine.begin_write()?;
        let t = Table::create(&mut w, orders_def(), vec![])?;
        w.commit()?;
        t
    };
    let mut ids: Vec<i64> = (1..=ORDERS).collect();
    let mut rng = Rng(18);
    for i in (1..ids.len()).rev() {
        ids.swap(i, rng.below(i as u64 + 1) as usize);
    }
    for (n, chunk) in ids.chunks(2_000).enumerate() {
        let mut w = engine.begin_write()?;
        for &id in chunk {
            t.insert(&mut w, &order(id))?;
        }
        w.commit()?;
        if n % 2 == 1 {
            let r = engine.begin_read();
            let s = stats(&r.pages()?, t.id())?;
            println!("   {:>6} orders: {}", (n + 1) * 2_000, shape_line(&s));
        }
    }
    let r = engine.begin_read();
    let p = r.pages()?;
    let s = stats(&p, t.id())?;
    *ok &= check(
        s.shape.entries == ORDERS as u64 && s.shape.height >= 3,
        &format!(
            "{} rows in a tree of height {}: splits grew it from one root leaf",
            s.shape.entries, s.shape.height
        ),
    );
    let checked = check_all(&p, &t);
    *ok &= check(
        checked.is_ok(),
        "every node checked: key order, fences, separators, sibling links and each row's Locator entry",
    );
    Ok(t)
}

fn scene_indexes(engine: &Engine, t: &mut Table, ok: &mut bool) -> Result<()> {
    heading("2. Secondary indexes and range scans");
    {
        let mut w = engine.begin_write()?;
        t.add_index(&mut w, by_ref())?;
        t.add_index(&mut w, by_customer())?;
        t.add_index(&mut w, open_by_customer())?;
        w.commit()?;
    }
    let names = [
        "UNIQUE (ref)",
        "(customer) INCLUDE (total)",
        "(customer) WHERE status = 'open'",
    ];
    {
        let r = engine.begin_read();
        let p = r.pages()?;
        for (i, name) in names.iter().enumerate() {
            let s = stats(&p, t.index(i).ok_or("no index")?.id())?;
            println!("   {BOLD}{name:<34}{RESET} {}", shape_line(&s));
        }
    }

    println!("\n   {BOLD}a repeated reference{RESET}");
    let before = {
        let r = engine.begin_read();
        stats(&r.pages()?, t.id())?.shape.entries
    };
    let mut repeat = order(ORDERS + 1);
    repeat[1] = text("PO-000007");
    let refused = {
        let mut w = engine.begin_write()?;
        let e = t.insert(&mut w, &repeat).err();
        w.rollback()?;
        e
    };
    match &refused {
        Some(e) => println!(
            "   insert of order {} with ref PO-000007: {:?} (SQLSTATE {})",
            ORDERS + 1,
            e.code(),
            e.code().sqlstate()
        ),
        None => println!("   insert of a repeated ref was accepted"),
    }
    let after = {
        let r = engine.begin_read();
        stats(&r.pages()?, t.id())?.shape.entries
    };
    *ok &= check(
        refused.map(|e| e.code()) == Some(crossdb_diag::Code::UniqueViolation) && before == after,
        "refused with UniqueViolation before anything changed: the table still has 20,000 rows",
    );

    let r = engine.begin_read();
    let p = r.pages()?;
    println!("\n   {BOLD}customer C017, answered from the INCLUDE index's leaves{RESET}");
    let found = t.index(1).ok_or("no index")?.get(&p, &[text("C017")])?;
    let totals: Vec<String> = found.iter().take(6).map(|e| cell(&e.include[0])).collect();
    println!(
        "   {} orders; the first totals in key order (then UID): {} ...",
        found.len(),
        totals.join(", ")
    );
    let mut same = true;
    for e in &found {
        let row = t.get(&p, e.uid)?.ok_or("an index entry's UID has no row")?;
        same &= row.values[2] == text("C017") && row.values[4] == e.include[0];
    }
    *ok &= check(
        same && !found.is_empty(),
        "every entry's UID finds its row through the Locator, with the same customer and total",
    );

    println!("\n   {BOLD}the filtered index{RESET}");
    let open_rows = all_rows(&p, t)?
        .iter()
        .filter(|r| r.values[3] == text("open"))
        .count();
    let filtered = entries(&p, t.index(2).ok_or("no index")?)?.len();
    println!("   {open_rows} open orders in the table; {filtered} entries in the filtered index");
    *ok &= check(
        open_rows == filtered,
        "the filtered index holds exactly the rows its predicate matches",
    );

    println!("\n   {BOLD}range scans{RESET}");
    let lo = [int(100)];
    let hi = [int(105)];
    let fwd: Vec<i64> = t
        .scan(
            &p,
            Bound::Included(&lo),
            Bound::Included(&hi),
            Direction::Forward,
        )?
        .collect::<std::result::Result<Vec<Row>, _>>()?
        .iter()
        .map(id_of)
        .collect();
    let back: Vec<i64> = t
        .scan(
            &p,
            Bound::Included(&lo),
            Bound::Included(&hi),
            Direction::Backward,
        )?
        .collect::<std::result::Result<Vec<Row>, _>>()?
        .iter()
        .map(id_of)
        .collect();
    println!("   id 100 to 105 forward:  {fwd:?}");
    println!("   id 100 to 105 backward: {back:?}");
    let c = [text("C010")];
    let last: Vec<String> = t
        .index(1)
        .ok_or("no index")?
        .scan(
            &p,
            Bound::Included(&c),
            Bound::Included(&c),
            Direction::Backward,
        )?
        .take(4)
        .collect::<std::result::Result<Vec<IndexEntry>, _>>()?
        .iter()
        .map(|e| format!("uid {} total {}", e.uid, cell(&e.include[0])))
        .collect();
    println!("   customer C010, backward: {} ...", last.join("; "));
    let mut rev = back.clone();
    rev.reverse();
    *ok &= check(
        fwd == (100..=105).collect::<Vec<_>>() && rev == fwd,
        "a backward scan returns the forward scan's rows in reverse order",
    );
    Ok(())
}

fn scene_bulk(engine: &Engine, t: &mut Table, ok: &mut bool) -> Result<()> {
    heading(
        "3. Sorted bulk load: (total) built one entry at a time, then bulk-loaded at FILLFACTOR 90",
    );
    let (offline, offline_entries) = {
        let mut w = engine.begin_write()?;
        let mut copy = t.clone();
        let i = copy.add_index(&mut w, by_total())?;
        let p = w.pages();
        let idx = copy.index(i).ok_or("no index")?;
        let s = stats(&p, idx.id())?;
        let e = entries(&p, idx)?;
        w.rollback()?;
        (s, e)
    };
    println!(
        "   {BOLD}one entry at a time{RESET}  {}",
        shape_line(&offline)
    );
    note("(rolled back: it was built only to compare)");
    let options = OnlineOptions {
        fill: BulkOptions { fill_percent: 90 },
        ..OnlineOptions::default()
    };
    let i = t.add_index_online(engine, by_total(), options)?;
    let r = engine.begin_read();
    let p = r.pages()?;
    let idx = t.index(i).ok_or("no index")?;
    let bulk = stats(&p, idx.id())?;
    println!("   {BOLD}bulk-loaded{RESET}          {}", shape_line(&bulk));
    *ok &= check(
        entries(&p, idx)? == offline_entries,
        &format!(
            "the same {} entries, in the same order",
            offline_entries.len()
        ),
    );
    *ok &= check(
        bulk.shape.leaves < offline.shape.leaves
            && bulk.ops.splits == 0
            && bulk.leaf_fill_percent() > offline.leaf_fill_percent(),
        &format!(
            "{} leaves instead of {}, with no splits: leaves are written bottom-up, 90% full as stored",
            bulk.shape.leaves, offline.shape.leaves
        ),
    );
    Ok(())
}

/// One writer commit: 15 orders get a new status and total, 3 are inserted and 2 deleted.
fn churn(engine: &Engine, t: &Table, rng: &mut Rng, next: &mut i64) -> Result<()> {
    let mut w = engine.begin_write()?;
    for _ in 0..15 {
        let id = 1 + rng.below(ORDERS as u64) as i64;
        if let Some(r) = t.get_by_key(&w.pages(), &[int(id)])? {
            let mut v = r.values.clone();
            v[3] = text(STATUSES[rng.below(4) as usize]);
            v[4] = int(rng.below(100_000) as i64);
            t.update(&mut w, r.uid, &v)?;
        }
    }
    for _ in 0..3 {
        t.insert(&mut w, &order(*next))?;
        *next += 1;
    }
    for _ in 0..2 {
        let id = 1 + rng.below(ORDERS as u64) as i64;
        if let Some(r) = t.get_by_key(&w.pages(), &[int(id)])? {
            t.delete(&mut w, r.uid)?;
        }
    }
    w.commit()?;
    Ok(())
}

fn scene_online(engine: &Engine, t: &mut Table, ok: &mut bool) -> Result<()> {
    heading("4. Online build: (status) INCLUDE (total) while another thread writes");
    let stop = AtomicBool::new(false);
    let commits = AtomicU32::new(0);
    let mut built = t.clone();
    let writer_table = t.clone();
    let position = std::thread::scope(|s| -> Result<usize> {
        let writer = s.spawn(|| -> std::result::Result<(), String> {
            let mut rng = Rng(745);
            let mut next = 100_000;
            while !stop.load(Ordering::Acquire) || commits.load(Ordering::Relaxed) < 20 {
                churn(engine, &writer_table, &mut rng, &mut next).map_err(|e| e.to_string())?;
                commits.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        });
        let result = (|| -> Result<usize> {
            let options = OnlineOptions {
                chunk_entries: 4_000,
                ..OnlineOptions::default()
            };
            let mut b = OnlineBuild::start(engine, t, by_status(), options)?;
            println!(
                "   started at a pinned snapshot; the log is held from its LSN (writer commits so far: {})",
                commits.load(Ordering::Relaxed)
            );
            let mut chunks = 1;
            while !b.load_chunk()? {
                chunks += 1;
            }
            println!(
                "   loaded the snapshot in {chunks} chunks (writer commits so far: {})",
                commits.load(Ordering::Relaxed)
            );
            for _ in 0..3 {
                let changed = b.catch_up()?;
                println!(
                    "   catch-up round {}: replayed the log over {changed} changed leaves (writer commits so far: {})",
                    b.rounds(),
                    commits.load(Ordering::Relaxed)
                );
            }
            stop.store(true, Ordering::Release);
            Ok(b.finish(&mut built)?)
        })();
        stop.store(true, Ordering::Release);
        writer.join().map_err(|_| "the writer thread panicked")??;
        result
    })?;
    println!(
        "   final round under the writer: the index is ready ({} writer commits during the build)",
        commits.load(Ordering::Relaxed)
    );
    *t = built;
    let mut w = engine.begin_write()?;
    let mut offline = t.clone();
    let i = offline.add_index(&mut w, by_status())?;
    let p = w.pages();
    let online_entries = entries(&p, t.index(position).ok_or("no index")?)?;
    let offline_entries = entries(&p, offline.index(i).ok_or("no index")?)?;
    let online_shape = stats(&p, t.index(position).ok_or("no index")?.id())?;
    w.rollback()?;
    println!("   {}", shape_line(&online_shape));
    *ok &= check(
        commits.load(Ordering::Relaxed) >= 20,
        "the other thread committed while the build ran",
    );
    *ok &= check(
        online_entries == offline_entries,
        &format!(
            "identical to an offline build at the same commit: {} entries, same keys, UIDs and INCLUDE values",
            online_entries.len()
        ),
    );
    Ok(())
}

fn index_defs() -> Vec<IndexDef> {
    vec![
        by_ref(),
        by_customer(),
        open_by_customer(),
        by_total(),
        by_status(),
    ]
}

fn scene_recovery(engine: Engine, dir: &Path, t: &Table, ok: &mut bool) -> Result<()> {
    heading("5. A rolled-back split, a crash and recovery");
    let before = {
        let r = engine.begin_read();
        stats(&r.pages()?, t.id())?
    };
    println!("   committed:          {}", shape_line(&before));
    {
        let mut w = engine.begin_write()?;
        for id in 30_001..=33_000 {
            t.insert(&mut w, &order(id))?;
        }
        let inside = stats(&w.pages(), t.id())?;
        println!("   inside the writer:  {}", shape_line(&inside));
        w.rollback()?;
    }
    let after = {
        let r = engine.begin_read();
        stats(&r.pages()?, t.id())?
    };
    println!("   after the rollback: {}", shape_line(&after));
    *ok &= check(
        after.shape == before.shape,
        "the rollback undid the splits with the rows: the same shape as before",
    );

    {
        let mut w = engine.begin_write()?;
        for id in 30_001..=30_500 {
            t.insert(&mut w, &order(id))?;
        }
        w.commit()?;
    }
    let rows_before = {
        let r = engine.begin_read();
        all_rows(&r.pages()?, t)?.len()
    };
    println!(
        "   committed orders 30001 to 30500; {rows_before} rows. Now a crash: the engine is dropped unclosed."
    );
    let (tid, iids): (u64, Vec<u64>) = (t.id(), t.indexes().iter().map(|i| i.id()).collect());
    drop(engine);
    let engine = open(dir)?;
    let reopen = |engine: &Engine| -> Result<Table> {
        let r = engine.begin_read();
        let t = Table::open(
            &r.pages()?,
            tid,
            orders_def(),
            iids.iter().copied().zip(index_defs()).collect(),
        )?;
        Ok(t)
    };
    {
        let t = reopen(&engine)?;
        let r = engine.begin_read();
        let p = r.pages()?;
        let checked = check_all(&p, &t);
        *ok &= check(
            checked.is_ok(),
            "reopened: recovery replayed the log, and every tree passes its check",
        );
        let last = t.get_by_key(&p, &[int(30_500)])?;
        let rows = all_rows(&p, &t)?.len();
        *ok &= check(
            last.as_ref().map(|r| r.values.clone()) == Some(order(30_500)) && rows == rows_before,
            &format!("the last commit is there: order 30500, and all {rows} rows"),
        );
    }
    // Recovery left the pages it replayed in memory: close cleanly and reopen, so the scan starts cold.
    engine.close()?;
    let engine = open(dir)?;
    let t = reopen(&engine)?;
    let cold = engine.pool().stats();
    let r = engine.begin_read();
    let n = all_rows(&r.pages()?, &t)?.len();
    let warm = engine.pool().stats();
    println!(
        "   reopened cold, then a full scan: {n} rows; {} pages read from disk, {} queued for prefetch, {} of them used",
        warm.misses - cold.misses,
        warm.prefetch_issued - cold.prefetch_issued,
        warm.prefetch_used - cold.prefetch_used
    );
    *ok &= check(
        warm.prefetch_used > cold.prefetch_used,
        "the scan read leaves ahead of itself through the buffer pool's prefetch (up to 8 in flight)",
    );
    drop(r);
    engine.close()?;
    Ok(())
}

const HELP: &str = "commands:
  fill <n>                          insert n orders after the largest id
  put <id> <customer> <status> <total>
                                    insert order id, or replace it (ref PO-<id>)
  del <id>                          delete order id
  get <id>                          read order id by its primary key
  scan <low> <high> [desc]          orders with ids from low to high, forward or backward
  customer <c>                      the (customer) INCLUDE (total) index's entries for customer c
  begin | commit | rollback         an explicit write transaction; otherwise each write commits on its own
  stats                             each tree's shape and counters, and the buffer pool's prefetch counters
  check                             check every node of every tree
  crash                             drop the engine without closing it, then reopen (recovery replays the log)
  help | quit";

enum End {
    Quit,
    Crash,
}

/// The shell's table: the first primary tree in the object directory and its two indexes, created the first time.
fn shell_table(engine: &Engine) -> Result<Table> {
    let defs = [by_ref(), by_customer()];
    {
        let r = engine.begin_read();
        let p = r.pages()?;
        let objects = ObjectDirectory::list(&p)?;
        if let Some((tid, _)) = objects.iter().find(|(_, o)| o.kind == ObjectKind::Primary) {
            let iids = objects
                .iter()
                .filter(|(id, o)| o.kind == ObjectKind::Secondary && id > tid)
                .map(|(id, _)| *id);
            return Ok(Table::open(
                &p,
                *tid,
                orders_def(),
                iids.zip(defs).collect(),
            )?);
        }
    }
    let mut w = engine.begin_write()?;
    let t = Table::create(&mut w, orders_def(), defs.to_vec())?;
    w.commit()?;
    Ok(t)
}

fn shell(dir: &Path) -> Result<bool> {
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    println!("{HELP}");
    loop {
        let engine = open(dir)?;
        let t = shell_table(&engine)?;
        match session(&engine, &t, &mut lines)? {
            End::Quit => {
                engine.close()?;
                return Ok(true);
            }
            End::Crash => {
                drop(engine);
                println!("  crashed: the engine was dropped without closing; reopening");
            }
        }
    }
}

fn write(
    engine: &Engine,
    writer: &mut Option<WriteTxn<'_>>,
    f: impl FnOnce(&mut WriteTxn<'_>) -> Result<()>,
) -> Result<()> {
    match writer {
        Some(w) => f(w),
        None => {
            let mut w = engine.begin_write()?;
            f(&mut w)?;
            w.commit()?;
            Ok(())
        }
    }
}

fn print_stats<P: Pages>(p: &P, t: &Table, what: &str) -> Result<()> {
    println!("  {what}:");
    println!(
        "  primary (id)                {}",
        shape_line(&stats(p, t.id())?)
    );
    for (name, i) in ["UNIQUE (ref)", "(customer) INCLUDE (total)"]
        .iter()
        .zip(t.indexes())
    {
        println!("  {name:<27} {}", shape_line(&stats(p, i.id())?));
    }
    Ok(())
}

fn session(
    engine: &Engine,
    t: &Table,
    lines: &mut impl Iterator<Item = std::io::Result<String>>,
) -> Result<End> {
    let mut writer: Option<WriteTxn<'_>> = None;
    for line in lines {
        let line = line?;
        let words: Vec<&str> = line.split_whitespace().collect();
        println!("{DIM}> {}{RESET}", line.trim());
        let result: Result<Option<End>> = (|| {
            match words[..] {
                [] => {}
                ["quit"] => return Ok(Some(End::Quit)),
                ["help"] => println!("{HELP}"),
                ["crash"] => {
                    if writer.is_some() {
                        return Err("a write transaction is open: commit or roll back first".into());
                    }
                    return Ok(Some(End::Crash));
                }
                ["begin"] => {
                    if writer.is_some() {
                        return Err("a write transaction is already open".into());
                    }
                    writer = Some(engine.begin_write()?);
                    println!("  began a write transaction");
                }
                ["commit"] => {
                    let c = writer.take().ok_or("no write transaction")?.commit()?;
                    println!(
                        "  committed transaction {} ({} pages published)",
                        c.txn, c.pages
                    );
                }
                ["rollback"] => {
                    writer.take().ok_or("no write transaction")?.rollback()?;
                    println!("  rolled back");
                }
                ["fill", n] => {
                    let n: i64 = n.parse()?;
                    write(engine, &mut writer, |w| {
                        let last = t
                            .scan(
                                &w.pages(),
                                Bound::Unbounded,
                                Bound::Unbounded,
                                Direction::Backward,
                            )?
                            .next()
                            .transpose()?
                            .map_or(0, |r| id_of(&r));
                        for id in last + 1..=last + n {
                            t.insert(w, &order(id))?;
                        }
                        println!("  inserted orders {} to {}", last + 1, last + n);
                        Ok(())
                    })?;
                }
                ["put", id, customer, status, total] => {
                    let id: i64 = id.parse()?;
                    let values = vec![
                        int(id),
                        text(&format!("PO-{id:06}")),
                        text(customer),
                        text(status),
                        int(total.parse()?),
                    ];
                    write(engine, &mut writer, |w| {
                        match t.get_by_key(&w.pages(), &[int(id)])? {
                            Some(r) => {
                                t.update(w, r.uid, &values)?;
                                println!("  replaced order {id} (uid {})", r.uid);
                            }
                            None => {
                                let uid = t.insert(w, &values)?;
                                println!("  inserted order {id} (uid {uid})");
                            }
                        }
                        Ok(())
                    })?;
                }
                ["del", id] => {
                    let id: i64 = id.parse()?;
                    write(engine, &mut writer, |w| {
                        let r = t
                            .get_by_key(&w.pages(), &[int(id)])?
                            .ok_or("no such order")?;
                        t.delete(w, r.uid)?;
                        println!("  deleted order {id}");
                        Ok(())
                    })?;
                }
                ["get", id] => {
                    let key = [int(id.parse()?)];
                    let found = match writer.as_mut() {
                        Some(w) => t.get_by_key(&w.pages(), &key)?,
                        None => t.get_by_key(&engine.begin_read().pages()?, &key)?,
                    };
                    match found {
                        Some(r) => println!("  uid {}: {}", r.uid, row_line(&r)),
                        None => println!("  no order {id}"),
                    }
                }
                ["scan", lo, hi, ref rest @ ..] => {
                    let dir = match rest {
                        [] => Direction::Forward,
                        ["desc"] => Direction::Backward,
                        _ => return Err("scan <low> <high> [desc]".into()),
                    };
                    let (lo, hi) = ([int(lo.parse()?)], [int(hi.parse()?)]);
                    let rows: Vec<Row> = match writer.as_mut() {
                        Some(w) => t
                            .scan(&w.pages(), Bound::Included(&lo), Bound::Included(&hi), dir)?
                            .collect::<std::result::Result<_, _>>()?,
                        None => {
                            let r = engine.begin_read();
                            t.scan(&r.pages()?, Bound::Included(&lo), Bound::Included(&hi), dir)?
                                .collect::<std::result::Result<_, _>>()?
                        }
                    };
                    for r in rows.iter().take(20) {
                        println!("  {}", row_line(r));
                    }
                    println!("  {} rows", rows.len());
                }
                ["customer", c] => {
                    let r = engine.begin_read();
                    let p = r.pages()?;
                    let found = t.index(1).ok_or("no index")?.get(&p, &[text(c)])?;
                    for e in found.iter().take(20) {
                        println!("  uid {} total {}", e.uid, cell(&e.include[0]));
                    }
                    println!("  {} entries", found.len());
                }
                ["stats"] => {
                    match writer.as_mut() {
                        Some(w) => print_stats(&w.pages(), t, "the writer sees")?,
                        None => print_stats(&engine.begin_read().pages()?, t, "committed")?,
                    }
                    let s = engine.pool().stats();
                    println!(
                        "  buffer pool: {} hits, {} misses; prefetch {} issued, {} used, {} unused",
                        s.hits, s.misses, s.prefetch_issued, s.prefetch_used, s.prefetch_unused
                    );
                }
                ["check"] => {
                    let r = engine.begin_read();
                    check_all(&r.pages()?, t)?;
                    println!("  {GREEN}every tree passes its check{RESET}");
                }
                _ => return Err(format!("unknown command {line:?}; try help").into()),
            }
            Ok(None)
        })();
        match result {
            Ok(Some(end)) => {
                if let Some(w) = writer.take() {
                    w.rollback()?;
                }
                return Ok(end);
            }
            Ok(None) => {}
            Err(e) => println!("  {RED}error: {e}{RESET}"),
        }
    }
    if let Some(w) = writer.take() {
        w.rollback()?;
    }
    Ok(End::Quit)
}
