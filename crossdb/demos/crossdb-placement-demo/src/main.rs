//! `crossdb-placement-demo [--work <dir>]`: the DB 18 visual demo of the predictive co-access tree (JAM-745, decision
//! 270), four scenes, each on its own data directory under `<dir>`. The data is order to cash: `orders(id, customer)`,
//! `lines(order_id, line_no, sku, qty)` and `shipments(order_id, carrier)`, with 4 KiB nodes.
//!
//! 1. **One placement group.** The three tables are built twice: as separate tables, each in its own primary B+tree
//!    clustered by its primary key, and as one placement group, where each line and shipment is placed beside its
//!    order (decision 142). Lines and shipments arrive after their orders, as they do in a business. Reading an
//!    order's family by UID then takes about three leaves with separate tables, and one in the group.
//! 2. **The tracker and graph bisection.** Pairs of orders far apart in the tree are read together. The co-access
//!    tracker samples the reads, counts the leaf pairs and each record's drift (decision 36). Re-placing the group's
//!    regions by multilevel bisection over parent links and the tracked pairs (decisions 37 and 275 to 277) brings
//!    every pair into one leaf; every row is still found by key.
//! 3. **Forecasts, the scheduler and the journal.** Commits insert at a table's right edge. Holt's forecasts per leaf
//!    (decision 38) say how soon the edge leaf fills; the scheduler pre-splits it (decision 39), the decision journal
//!    records the job with its forecast numbers and emits a `crossdb.decisions` event (decision 40), and the job is
//!    undone by its ID. Switched off, the scheduler runs nothing.
//! 4. **Cold leaves.** The scheduler's sweep compresses runs of cold leaves with LZ4 (decision 41). Inserts into a
//!    compressed leaf go to its change buffer (decision 42) and read back at once; when the buffer is forecast to
//!    fill, the scheduler merges it and compresses the leaf again.
//!
//! For trying it by hand: `shell <dir>` builds the placement group in `<dir>/placement-shell` (made afresh each time)
//! and reads commands from standard input (`help` lists them).
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::io::BufRead;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crossdb_access::{Locator, Notes, TraceSink, index_stats, leaf_info};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::PageId;
use crossdb_sys::events::{Event, EventSink};
use crossdb_table::{
    ColumnDef, Entry, ForecastOptions, Forecaster, Job, JobKind, KeyPart, PlaceOptions,
    PlacementGroup, PlacementParent, ScheduleOptions, Scheduler, Table, TableDef, TableStore,
    Target, Tracker, TrackerOptions, UndoOutcome,
};
use crossdb_txn::{Engine, EngineOptions};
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

const USAGE: &str = "usage: crossdb-placement-demo [--work <dir>] | shell <dir>";

/// The orders scenes 1 and 2 build.
const ORDERS: i64 = 600;

/// Lines per order.
const LINES: i64 = 4;

/// The pairs of orders scene 2 reads together, and how often.
const PAIRS: i64 = 40;
const TIMES: usize = 8;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match a[..] {
        [] => demo(Path::new("placement-demo")),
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

/// Whether [`Events`] prints the journal's `crossdb.decisions` events.
static SHOW_DECISIONS: AtomicBool = AtomicBool::new(false);

struct Events;

impl EventSink for Events {
    fn emit(&self, event: &Event) {
        if event.name() == "crossdb.decisions" && SHOW_DECISIONS.load(Ordering::Relaxed) {
            println!("   {YELLOW}{}{RESET}", event.kv_line());
        }
    }
}

fn open(dir: &Path) -> Result<Arc<Engine>> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir)?;
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), Arc::new(Events))?;
    let options = EngineOptions {
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE * 4,
            ..WalOptions::default()
        },
        ..EngineOptions::default()
    };
    Ok(Arc::new(Engine::open(storage, None, options)?))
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

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Traces every transaction: keeps the last one's notes (the leaves it read), and hands them to the tracker while
/// one is attached.
#[derive(Default)]
struct Probe {
    tracker: Mutex<Option<Arc<Tracker>>>,
    last: Mutex<Notes>,
}

impl TraceSink for Probe {
    fn sample(&self) -> bool {
        true
    }

    fn finish(&self, notes: Notes) {
        if let Some(t) = lock(&self.tracker).as_ref() {
            t.add(&notes);
        }
        *lock(&self.last) = notes;
    }
}

impl Probe {
    /// The distinct leaves one read transaction running `f` reached.
    fn leaves(
        &self,
        engine: &Engine,
        f: impl FnOnce(&dyn Fn(&Table, u64) -> Result<()>) -> Result<()>,
    ) -> Result<usize> {
        {
            let r = engine.begin_read();
            let p = r.pages()?;
            let get = |t: &Table, uid: u64| -> Result<()> {
                t.get(&p, uid)?.ok_or("a UID has no row")?;
                Ok(())
            };
            f(&get)?;
        }
        Ok(lock(&self.last)
            .leaves
            .iter()
            .collect::<BTreeSet<_>>()
            .len())
    }
}

fn int(v: i64) -> Option<Value> {
    Some(Value::Int64(v))
}

fn text(s: &str) -> Option<Value> {
    Some(Value::Text(s.into()))
}

fn def(columns: Vec<ColumnDef>, key: &[usize]) -> TableDef {
    TableDef {
        columns,
        primary_key: key.iter().map(|&c| KeyPart::asc(c)).collect(),
        schema_version: 1,
        node_class: 12,
    }
}

fn orders_def() -> TableDef {
    def(
        vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("customer", Type::Text),
        ],
        &[0],
    )
}

fn lines_def() -> TableDef {
    def(
        vec![
            ColumnDef::new("order_id", Type::Int64),
            ColumnDef::new("line_no", Type::Int64),
            ColumnDef::new("sku", Type::Text),
            ColumnDef::new("qty", Type::Int64),
        ],
        &[0, 1],
    )
}

fn ships_def() -> TableDef {
    def(
        vec![
            ColumnDef::new("order_id", Type::Int64),
            ColumnDef::new("carrier", Type::Text),
        ],
        &[0],
    )
}

/// The three tables, separate or in one placement group.
struct Shop {
    group: Option<PlacementGroup>,
    orders: Table,
    lines: Table,
    ships: Table,
}

/// One order's records: the order's UID, its lines' and its shipment's.
#[derive(Clone)]
struct Family {
    order: u64,
    lines: Vec<u64>,
    ship: u64,
}

fn build(engine: &Engine, placed: bool) -> Result<Shop> {
    let mut w = engine.begin_write()?;
    let shop = if placed {
        let group = PlacementGroup::create(&mut w, 12)?;
        let orders = Table::create_placed(&mut w, &group, orders_def(), vec![], None)?;
        let under = |t: &Table| {
            Some(PlacementParent {
                table: t.id(),
                columns: vec![0],
            })
        };
        let lines = Table::create_placed(&mut w, &group, lines_def(), vec![], under(&orders))?;
        let ships = Table::create_placed(&mut w, &group, ships_def(), vec![], under(&orders))?;
        Shop {
            group: Some(group),
            orders,
            lines,
            ships,
        }
    } else {
        Shop {
            group: None,
            orders: Table::create(&mut w, orders_def(), vec![])?,
            lines: Table::create(&mut w, lines_def(), vec![])?,
            ships: Table::create(&mut w, ships_def(), vec![])?,
        }
    };
    w.commit()?;
    Ok(shop)
}

/// Orders `first..first + n`; then each round of lines, one per order, in its own commit; then the shipments.
fn fill(engine: &Engine, shop: &Shop, first: i64, n: i64) -> Result<Vec<Family>> {
    let ids = first..first + n;
    let mut fams = Vec::new();
    let mut w = engine.begin_write()?;
    for id in ids.clone() {
        let order = shop
            .orders
            .insert(&mut w, &[int(id), text(&format!("customer {}", id % 50))])?;
        fams.push(Family {
            order,
            lines: Vec::new(),
            ship: 0,
        });
    }
    w.commit()?;
    for line in 1..=LINES {
        let mut w = engine.begin_write()?;
        for (f, id) in fams.iter_mut().zip(ids.clone()) {
            let sku = format!("SKU-{:04}", (id * 7 + line * 13) % 1000);
            f.lines.push(
                shop.lines
                    .insert(&mut w, &[int(id), int(line), text(&sku), int(line * 2)])?,
            );
        }
        w.commit()?;
    }
    let mut w = engine.begin_write()?;
    for (f, id) in fams.iter_mut().zip(ids) {
        f.ship = shop.ships.insert(
            &mut w,
            &[int(id), text(["road", "rail", "air"][(id % 3) as usize])],
        )?;
    }
    w.commit()?;
    Ok(fams)
}

/// The distinct leaves reading `families` by UID in one transaction reaches.
fn family_leaves(
    engine: &Engine,
    probe: &Probe,
    shop: &Shop,
    families: &[&Family],
) -> Result<usize> {
    probe.leaves(engine, |get| {
        for f in families {
            get(&shop.orders, f.order)?;
            for &l in &f.lines {
                get(&shop.lines, l)?;
            }
            get(&shop.ships, f.ship)?;
        }
        Ok(())
    })
}

/// How many families take 1, 2, 3 and more leaves, and the mean.
fn histogram(
    engine: &Engine,
    probe: &Probe,
    shop: &Shop,
    fams: &[Family],
) -> Result<([usize; 4], f64)> {
    let mut h = [0usize; 4];
    let mut sum = 0;
    for f in fams {
        let n = family_leaves(engine, probe, shop, &[f])?;
        h[n.clamp(1, 4) - 1] += 1;
        sum += n;
    }
    Ok((h, sum as f64 / fams.len() as f64))
}

fn histogram_line(h: [usize; 4], mean: f64) -> String {
    format!(
        "{} in 1 leaf, {} in 2, {} in 3, {} in 4 or more; {mean:.2} leaves on average",
        h[0], h[1], h[2], h[3]
    )
}

fn demo(work: &Path) -> Result<bool> {
    println!("{BOLD}CrossDB DB 18: the predictive co-access tree{RESET}");
    note(&format!("data directories under {}", work.display()));
    let mut ok = true;
    let (engine, probe, shop, fams) = scene_group(work, &mut ok)?;
    scene_replace(&engine, &probe, &shop, &fams, &mut ok)?;
    drop(shop);
    engine.set_trace_sink(None);
    drop(engine);
    scene_schedule(work, &mut ok)?;
    scene_cold(work, &mut ok)?;
    println!();
    Ok(ok)
}

/// Scene 1's group, kept for scene 2: the engine, its trace probe, the tables and each order's records.
type Placed = (Arc<Engine>, Arc<Probe>, Shop, Vec<Family>);

fn scene_group(work: &Path, ok: &mut bool) -> Result<Placed> {
    heading(
        "1. One placement group: orders, their lines and shipments, as separate tables and as one group",
    );
    note("600 orders; then 4 rounds of lines, one line per order per commit; then the shipments");
    let engine = open(&work.join("group"))?;
    let probe = Arc::new(Probe::default());
    engine.set_trace_sink(Some(probe.clone()));
    let separate = build(&engine, false)?;
    let sep_fams = fill(&engine, &separate, 1, ORDERS)?;
    let shop = build(&engine, true)?;
    let fams = fill(&engine, &shop, 1, ORDERS)?;
    let (hs, ms) = histogram(&engine, &probe, &separate, &sep_fams)?;
    let (hg, mg) = histogram(&engine, &probe, &shop, &fams)?;
    println!("   reading one order, its 4 lines and its shipment by UID:");
    println!(
        "   {BOLD}separate tables{RESET}  {}",
        histogram_line(hs, ms)
    );
    println!(
        "   {BOLD}placement group{RESET}  {}",
        histogram_line(hg, mg)
    );
    {
        let r = engine.begin_read();
        let p = r.pages()?;
        let group = shop.group.as_ref().ok_or("no group")?;
        let s = group.tree().tree().check(&p)?;
        println!(
            "   the group's co-access tree: height {}, {} leaves, {} records of 3 tables",
            s.height, s.leaves, s.entries
        );
        *ok &= check(
            s.entries == (ORDERS * (LINES + 2)) as u64,
            "the tree checks, with every order, line and shipment",
        );
        let found = (1..=ORDERS).all(|id| {
            matches!(
                shop.lines.get_by_key(&p, &[int(id), int(LINES)]),
                Ok(Some(_))
            )
        });
        *ok &= check(
            found,
            "every line is still found by its primary key, through the hidden key index",
        );
    }
    *ok &= check(
        mg < ms && hg[0] > hs[0],
        &format!("a family takes {mg:.2} leaves in the group against {ms:.2} in separate tables"),
    );
    Ok((engine, probe, shop, fams))
}

/// Scene 2's pairs of orders: 7i and 7i + 300 for i = 1 to [`PAIRS`]. Every seventh order, so a leaf of about six
/// families holds about one that is read with another leaf: the tracker counts leaf pairs, not record pairs, and
/// joins every drifting record of one leaf to every drifting record of the other.
fn pairs() -> impl Iterator<Item = (usize, usize)> {
    (1..=PAIRS as usize).map(|i| (7 * i, 7 * i + 300))
}

fn pair_leaves(engine: &Engine, probe: &Probe, shop: &Shop, fams: &[Family]) -> Result<Vec<usize>> {
    pairs()
        .map(|(a, b)| family_leaves(engine, probe, shop, &[&fams[a - 1], &fams[b - 1]]))
        .collect()
}

fn scene_replace(
    engine: &Arc<Engine>,
    probe: &Probe,
    shop: &Shop,
    fams: &[Family],
    ok: &mut bool,
) -> Result<()> {
    heading(
        "2. The tracker and graph bisection: orders read together, then their regions re-placed",
    );
    let group = shop.group.as_ref().ok_or("no group")?;
    let before = pair_leaves(engine, probe, shop, fams)?;
    let one = |v: &[usize]| v.iter().filter(|&&n| n == 1).count();
    println!(
        "   orders 7i and 7i + 300 (i = 1 to {PAIRS}), each with its family, read together: {} of {PAIRS} pairs in one leaf",
        one(&before)
    );
    let options = PlaceOptions {
        seed: 7,
        ..PlaceOptions::default()
    };
    let tracker = Arc::new(Tracker::new(TrackerOptions {
        sample_every: 1,
        capacity: 4096,
        age_every: 0,
    }));
    *lock(&probe.tracker) = Some(tracker.clone());
    for _ in 0..TIMES {
        pair_leaves(engine, probe, shop, fams)?;
    }
    *lock(&probe.tracker) = None;
    let pairs = tracker.pairs();
    let drifting = tracker
        .records()
        .iter()
        .filter(|r| r.with_other > 0)
        .count();
    println!(
        "   the tracker sampled {} transactions: {} leaf pairs counted (top count {}), {} records read with another leaf",
        tracker.sampled(),
        pairs.len(),
        pairs.first().map_or(0, |p| p.count),
        drifting
    );
    println!(
        "   drift of order 7: {:.2} (the share of its sampled reads that came with records of another leaf)",
        tracker.drift(fams[6].order)
    );
    let (mut start, mut regions, mut moved, mut pair_edges, mut parent_edges) = (0, 0, 0, 0, 0);
    loop {
        let r = group.replace_region(engine, Some(&tracker), start, options)?;
        regions += 1;
        moved += r.records.len();
        pair_edges += r.pair_edges;
        parent_edges += r.parent_edges;
        match r.next {
            Some(n) => start = n,
            None => break,
        }
    }
    println!(
        "   re-placed {regions} regions: {moved} records ordered by bisection over {parent_edges} parent links and {pair_edges} tracked pair edges"
    );
    let after = pair_leaves(engine, probe, shop, fams)?;
    println!(
        "   the same pairs now: {} of {PAIRS} in one leaf",
        one(&after)
    );
    let (h, mean) = histogram(engine, probe, shop, fams)?;
    println!("   one family alone: {}", histogram_line(h, mean));
    let r = engine.begin_read();
    let p = r.pages()?;
    let s = group.tree().tree().check(&p)?;
    let all = (1..=ORDERS).all(|id| {
        matches!(shop.orders.get_by_key(&p, &[int(id)]), Ok(Some(_)))
            && matches!(shop.ships.get_by_key(&p, &[int(id)]), Ok(Some(_)))
    });
    *ok &= check(
        one(&after) > one(&before) && one(&after) * 10 >= PAIRS as usize * 9,
        &format!(
            "{} of {PAIRS} pairs read together now share a leaf, against {} before",
            one(&after),
            one(&before)
        ),
    );
    *ok &= check(
        all && s.entries == (ORDERS * (LINES + 2)) as u64,
        "the tree checks and every row is still found by key: only coordinates and Locator entries changed",
    );
    Ok(())
}

/// `events(id INT64 PRIMARY KEY, pad TEXT)`: rows of about 100 bytes.
fn events_def() -> TableDef {
    def(
        vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("pad", Type::Text),
        ],
        &[0],
    )
}

fn event_row(id: i64) -> Vec<Option<Value>> {
    vec![int(id), text(&format!("{id:08} {}", "p".repeat(80)))]
}

fn insert_events(engine: &Engine, t: &Table, ids: impl IntoIterator<Item = i64>) -> Result<()> {
    let mut w = engine.begin_write()?;
    for id in ids {
        t.insert(&mut w, &event_row(id))?;
    }
    w.commit()?;
    Ok(())
}

fn leaf_count(engine: &Engine, t: &Table) -> Result<usize> {
    let r = engine.begin_read();
    Ok(t.tree().leaves_from(&r.pages()?, None, usize::MAX)?.0.len())
}

fn entry_line(e: &Entry) -> String {
    format!(
        "#{} {} ({}): {} pages, urgency {}, rate {:.0}, error {:.0}{}{}",
        e.id,
        e.kind.label(),
        e.reason,
        e.pages.len(),
        if e.urgency.is_finite() {
            format!("{:.2} periods", e.urgency)
        } else {
            "low".into()
        },
        e.rate,
        e.error,
        e.undoes.map_or(String::new(), |u| format!(", undoes #{u}")),
        if e.undone { ", undone" } else { "" }
    )
}

fn job_line(j: &Job) -> String {
    let what = match j.target {
        Target::Leaf { leaf, .. } => format!("leaf {}", leaf.raw()),
        Target::Region { uid, .. } => format!("the region of record {uid}"),
        Target::Csr { lo, hi, .. } => format!("sources {lo} to {hi}"),
        Target::Sweep => "the cold-leaf sweep".into(),
    };
    let urgency = if j.urgency.is_finite() {
        format!("due in {:.2} periods", j.urgency)
    } else {
        "low priority".into()
    };
    format!("{:?} of {what}, {urgency}, rate {:.0}", j.kind, j.rate)
}

fn scene_schedule(work: &Path, ok: &mut bool) -> Result<()> {
    heading("3. Forecasts, the scheduler and the decision journal");
    let engine = open(&work.join("schedule"))?;
    let t = {
        let mut w = engine.begin_write()?;
        let t = Table::create(&mut w, events_def(), vec![])?;
        w.commit()?;
        t
    };
    let f = Arc::new(Forecaster::new(ForecastOptions {
        period_commits: 5,
        ..ForecastOptions::default()
    }));
    engine.set_write_sink(Some(f.clone()));
    let mut id = 0;
    for _ in 0..15 {
        insert_events(&engine, &t, id..id + 3)?;
        id += 3;
    }
    println!(
        "   15 commits of 3 rows at the table's right edge: {} forecast periods of 5 commits",
        f.periods()
    );
    {
        let r = engine.begin_read();
        let p = r.pages()?;
        for (leaf, lf) in f.leaves() {
            // A leaf the inserts split away is forecast too, but no longer fills.
            let Some(to_full) = f.periods_to_full(&p, leaf)? else {
                continue;
            };
            println!(
                "   leaf {}: {:.1} inserts and {:.0} net bytes a period forecast; full in {to_full:.1} periods",
                leaf.raw(),
                lf.inserts.forecast(),
                lf.net_bytes.forecast(),
            );
        }
    }
    let s = Scheduler::new(engine.clone(), f.clone(), None, ScheduleOptions::default());
    let jobs = s.plan()?;
    for j in &jobs {
        println!("   planned: {}", job_line(j));
    }
    let job = jobs
        .iter()
        .find(|j| j.kind == JobKind::Presplit)
        .ok_or("no pre-split is due")?;
    let before = leaf_count(&engine, &t)?;
    SHOW_DECISIONS.store(true, Ordering::Relaxed);
    let done = s.run(job)?;
    SHOW_DECISIONS.store(false, Ordering::Relaxed);
    let decision = done.decision.ok_or("the pre-split changed nothing")?;
    let split = leaf_count(&engine, &t)?;
    println!(
        "   ran it in its own system transaction (commit LSN {}): {} leaves became {split}",
        done.lsn.unwrap_or(0),
        before
    );
    let entry = s.journal().get(decision).ok_or("not journaled")?;
    println!("   journal {}", entry_line(&entry));
    SHOW_DECISIONS.store(true, Ordering::Relaxed);
    let undone = s.undo(decision)?;
    SHOW_DECISIONS.store(false, Ordering::Relaxed);
    let back = leaf_count(&engine, &t)?;
    println!("   undo #{decision}: {undone:?}; {back} leaves");
    for e in s.journal().entries() {
        println!("   journal {}", entry_line(&e));
    }
    let rows = {
        let r = engine.begin_read();
        let p = r.pages()?;
        t.tree().check(&p)?;
        (0..id)
            .all(|i| matches!(t.get_by_key(&p, &[int(i)]), Ok(Some(r)) if r.values == event_row(i)))
    };
    *ok &= check(
        split == before + 1 && entry.rate > 0.0 && entry.lsn == done.lsn,
        "the pre-split is journaled with its kind, pages, forecast rate and commit LSN",
    );
    *ok &= check(
        matches!(undone, UndoOutcome::Undone { .. }) && back == before && rows,
        "undone by its ID: merged back, every row intact",
    );
    s.set_enabled(false);
    let off = s.run_due()?;
    let switched = s
        .journal()
        .entries()
        .last()
        .map(|e| e.kind.label())
        .unwrap_or("");
    println!(
        "   switched off: run_due ran {} jobs; the last journal entry is {switched}",
        off.len()
    );
    *ok &= check(
        off.is_empty(),
        "the engine switch turns the scheduler off, and the switch is journaled",
    );
    engine.set_write_sink(None);
    Ok(())
}

fn scene_cold(work: &Path, ok: &mut bool) -> Result<()> {
    heading("4. Cold leaves: compressed by the sweep, written through change buffers, merged");
    let engine = open(&work.join("cold"))?;
    let t = {
        let mut w = engine.begin_write()?;
        let t = Table::create(&mut w, events_def(), vec![])?;
        w.commit()?;
        t
    };
    insert_events(&engine, &t, (0..2_000).map(|i| i * 10))?;
    let shape = |e: &Engine| -> Result<String> {
        let r = e.begin_read();
        let s = index_stats(&r.pages()?, t.id())?.ok_or("no tree")?;
        Ok(format!(
            "{} leaves, {} compressed, {} KiB of nodes",
            s.shape.leaves,
            s.compressed_leaves,
            s.bytes / 1024
        ))
    };
    println!(
        "   2,000 rows, never read or written since: {}",
        shape(&engine)?
    );
    let f = Arc::new(Forecaster::new(ForecastOptions {
        period_commits: 2,
        ..ForecastOptions::default()
    }));
    let s = Scheduler::new(
        engine.clone(),
        f.clone(),
        None,
        ScheduleOptions {
            sweep_leaves: 16,
            ..ScheduleOptions::default()
        },
    );
    let mut steps = 0;
    let mut changed = 0;
    for _ in 0..(leaf_count(&engine, &t)? / 4 + 8) {
        let sweep = s.plan()?.into_iter().last().ok_or("nothing planned")?;
        steps += 1;
        changed += usize::from(s.run(&sweep)?.changed);
    }
    let compressed = shape(&engine)?;
    println!("   {steps} sweep steps, {changed} of which compressed a run: {compressed}");
    let first = {
        let r = engine.begin_read();
        t.tree().leaves_from(&r.pages()?, None, 1)?.0[0].clone()
    };
    engine.set_write_sink(Some(f.clone()));
    insert_events(&engine, &t, [1])?;
    insert_events(&engine, &t, [2])?;
    let buffered = {
        let r = engine.begin_read();
        leaf_info(&r.pages()?, first.id)?.ok_or("no leaf")?
    };
    let read_back = {
        let r = engine.begin_read();
        let p = r.pages()?;
        [1, 2].iter().all(
            |&i| matches!(t.get_by_key(&p, &[int(i)]), Ok(Some(r)) if r.values == event_row(i)),
        )
    };
    println!(
        "   rows 1 and 2 inserted into the first leaf: compressed {}, {} bytes in its change buffer; read back at once: {}",
        buffered.compressed, buffered.deltas, read_back
    );
    *ok &= check(
        buffered.compressed && buffered.deltas > 0 && read_back,
        "writes to a compressed leaf go to its change buffer and are read through it",
    );
    note(
        "the scheduler is given a merge horizon long enough that the written leaf is due now (2 periods by default)",
    );
    let s = Scheduler::new(
        engine.clone(),
        f.clone(),
        None,
        ScheduleOptions {
            merge_periods: 1e9,
            ..ScheduleOptions::default()
        },
    );
    let job = s
        .plan()?
        .into_iter()
        .find(|j| j.kind == JobKind::MergeDeltas)
        .ok_or("no merge is due")?;
    println!("   planned: {}", job_line(&job));
    s.run(&job)?;
    let merged = {
        let r = engine.begin_read();
        leaf_info(&r.pages()?, first.id)?.ok_or("no leaf")?
    };
    println!(
        "   merged and compressed again: compressed {}, change buffer {} bytes, {} bytes of room for new deltas",
        merged.compressed, merged.deltas, merged.room
    );
    let all = {
        let r = engine.begin_read();
        let p = r.pages()?;
        t.tree().check(&p)?;
        let mut ids: Vec<i64> = (0..2_000).map(|i| i * 10).collect();
        ids.extend([1, 2]);
        ids.iter().all(
            |&i| matches!(t.get_by_key(&p, &[int(i)]), Ok(Some(r)) if r.values == event_row(i)),
        )
    };
    *ok &= check(
        merged.compressed && merged.deltas == 0 && merged.room >= 4096 / 8 && all,
        "the merge leaves the leaf compressed with an empty change buffer, and all 2,002 rows read back",
    );
    engine.set_write_sink(None);
    Ok(())
}

const HELP: &str = "commands:
  orders <n>             add n orders, each with 4 lines and a shipment, lines arriving in rounds
  family <order>         the leaves order <order>'s family is read from
  read <a> <b> [times]   read orders a and b with their families together, sampled by the tracker
  tracker                the tracker's sampled transactions, top leaf pairs and drifting records
  replace                re-place every region of the group with the tracker
  plan                   the jobs the scheduler would run now, numbered
  run <n>                run job n of the last plan
  journal                the decision journal
  undo <id>              undo journal entry id
  off | on               switch the scheduler
  help | quit";

/// Order `n`'s family, numbered from 1.
fn family(fams: &[Family], n: &str) -> Result<Family> {
    let i: usize = n.parse()?;
    Ok(fams.get(i.wrapping_sub(1)).ok_or("no such order")?.clone())
}

fn shell(dir: &Path) -> Result<bool> {
    let engine = open(&dir.join("placement-shell"))?;
    let probe = Arc::new(Probe::default());
    engine.set_trace_sink(Some(probe.clone()));
    let tracker = Arc::new(Tracker::new(TrackerOptions {
        sample_every: 1,
        capacity: 4096,
        age_every: 0,
    }));
    let f = Arc::new(Forecaster::new(ForecastOptions {
        period_commits: 5,
        ..ForecastOptions::default()
    }));
    engine.set_write_sink(Some(f.clone()));
    let shop = build(&engine, true)?;
    let group = shop.group.clone().ok_or("no group")?;
    let s = Scheduler::new(
        engine.clone(),
        f,
        Some(tracker.clone()),
        ScheduleOptions::default(),
    );
    s.add_group(group.clone());
    let mut fams: Vec<Family> = Vec::new();
    let mut plan: Vec<Job> = Vec::new();
    SHOW_DECISIONS.store(true, Ordering::Relaxed);
    println!("{HELP}");
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let words: Vec<&str> = line.split_whitespace().collect();
        println!("{DIM}> {}{RESET}", line.trim());
        let result: Result<bool> = (|| {
            match words[..] {
                [] => {}
                ["quit"] => return Ok(true),
                ["help"] => println!("{HELP}"),
                ["orders", n] => {
                    let n: i64 = n.parse()?;
                    let first = fams.len() as i64 + 1;
                    fams.extend(fill(&engine, &shop, first, n)?);
                    println!("  added orders {first} to {}", first + n - 1);
                }
                ["family", n] => {
                    let fam = family(&fams, n)?;
                    let leaves = family_leaves(&engine, &probe, &shop, &[&fam])?;
                    let r = engine.begin_read();
                    let p = r.pages()?;
                    let leaf_of = |uid: u64| -> Result<PageId> {
                        let c = Locator::get(&p, uid)?.ok_or("no Locator entry")?;
                        Ok(group.tree().region(&p, c, 1)?[0].0)
                    };
                    let mut ids: Vec<u64> = vec![leaf_of(fam.order)?.raw()];
                    for &l in &fam.lines {
                        ids.push(leaf_of(l)?.raw());
                    }
                    ids.push(leaf_of(fam.ship)?.raw());
                    println!("  order {n}, lines, shipment in leaves {ids:?}: {leaves} distinct");
                }
                ["read", a, b, ref rest @ ..] => {
                    let times: usize = rest.first().map_or(Ok(1), |t| t.parse())?;
                    let (fa, fb) = (family(&fams, a)?, family(&fams, b)?);
                    *lock(&probe.tracker) = Some(tracker.clone());
                    let mut n = 0;
                    for _ in 0..times {
                        n = family_leaves(&engine, &probe, &shop, &[&fa, &fb])?;
                    }
                    *lock(&probe.tracker) = None;
                    let how = if times == 1 {
                        "once".to_string()
                    } else {
                        format!("{times} times")
                    };
                    println!("  read orders {a} and {b} {how}: {n} distinct leaves each time");
                }
                ["tracker"] => {
                    println!("  {} transactions sampled", tracker.sampled());
                    for p in tracker.pairs().iter().take(5) {
                        println!(
                            "  leaves {} and {}: {} times",
                            p.leaves.0.raw(),
                            p.leaves.1.raw(),
                            p.count
                        );
                    }
                    let drifting = tracker
                        .records()
                        .iter()
                        .filter(|r| r.with_other > 0)
                        .count();
                    println!("  {drifting} records read with another leaf");
                }
                ["replace"] => {
                    let mut start = 0;
                    loop {
                        let r = group.replace_region(
                            &engine,
                            Some(&tracker),
                            start,
                            PlaceOptions::default(),
                        )?;
                        println!(
                            "  re-placed {} records from {} leaves ({} parent links, {} pair edges)",
                            r.records.len(),
                            r.leaves,
                            r.parent_edges,
                            r.pair_edges
                        );
                        match r.next {
                            Some(n) => start = n,
                            None => break,
                        }
                    }
                }
                ["plan"] => {
                    plan = s.plan()?;
                    for (i, j) in plan.iter().enumerate().take(10) {
                        println!("  {}: {}", i + 1, job_line(j));
                    }
                    if plan.len() > 10 {
                        println!("  and {} more", plan.len() - 10);
                    }
                    if plan.is_empty() {
                        println!("  nothing is due");
                    }
                }
                ["run", n] => {
                    let i: usize = n.parse()?;
                    let job = plan
                        .get(i.wrapping_sub(1))
                        .ok_or("no such job: plan first")?;
                    let done = s.run(job)?;
                    println!(
                        "  {:?}: changed {}, {} pages, journal entry {:?}",
                        job.kind,
                        done.changed,
                        done.pages.len(),
                        done.decision
                    );
                }
                ["journal"] => {
                    for e in s.journal().entries() {
                        println!("  {}", entry_line(&e));
                    }
                }
                ["undo", id] => println!("  {:?}", s.undo(id.parse()?)?),
                ["off"] => {
                    s.set_enabled(false);
                    println!("  the scheduler is off");
                }
                ["on"] => {
                    s.set_enabled(true);
                    println!("  the scheduler is on");
                }
                _ => return Err(format!("unknown command {line:?}; try help").into()),
            }
            Ok(false)
        })();
        match result {
            Ok(true) => break,
            Ok(false) => {}
            Err(e) => println!("  {RED}error: {e}{RESET}"),
        }
    }
    engine.set_trace_sink(None);
    engine.set_write_sink(None);
    Ok(true)
}
