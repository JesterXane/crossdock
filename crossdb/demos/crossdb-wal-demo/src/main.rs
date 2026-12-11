//! `crossdb-wal-demo [--work <dir>]`: the DB 16 visual demo (JAM-743).
//!
//! 1. Group commit: eight threads commit 25 transactions each, durably. Every commit returns only once its record
//!    is flushed, and one flush covers many commits: the demo prints the commits, the flushes and the group sizes.
//! 2. The WAL rule: a record is appended but not flushed; writing a page that carries its LSN flushes the log first.
//! 3. A relaxed commit returns at once, before its record is flushed; the timer flushes it within 200 ms.
//! 4. A torn tail: the last batch is damaged on disk, as a crash in the middle of its write would leave it. On
//!    reopen the log is cut before it, and new commits are written where the cut was.
//! 5. A retention hold keeps every segment from its LSN, past the blocking limit (a warning), until it is released;
//!    then the segments behind the scan start are recycled.
//! 6. The WAL metrics after another round of group commit.
//!
//! The demo's log uses 64 KiB segments, the smallest size, so the steps cross segments quickly (CrossDB's default is
//! 64 MiB), and step 5 sets the blocking limit to 2 segments (the default is 16). Every WAL event (`wal.*`) is
//! printed as its key=value line as it happens.
//!
//! For trying it by hand: `commit <dir> <text> [relaxed]` logs an insert of `text` and commits it, `dump <dir>`
//! prints every record kept, `tear <dir>` damages the last record on disk, `hold <dir> <name>` sets a hold at the
//! scan start and `release <dir> <name>` releases it. Each opens the log (running its open-time scan) and says what
//! the scan found.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossdb_diag::Telemetry;
use crossdb_diag::metrics::MetricValue;
use crossdb_diag::telemetry::Config;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::{LogFlush, PageId, PageStore, RowPage};
use crossdb_sys::events::{Event, EventSink};
use crossdb_wal::format::{self, MIN_SEGMENT_SIZE, SEGMENT_DATA_AT};
use crossdb_wal::wal::DIR;
use crossdb_wal::{Durability, PageChange, PageOp, Record, RecordBody, RowOp, Wal, WalOptions};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

const SEG: u64 = MIN_SEGMENT_SIZE;

const USAGE: &str = "usage: crossdb-wal-demo [--work <dir>] | commit <dir> <text> [relaxed] | dump <dir> | tear <dir> | hold <dir> <name> | release <dir> <name>";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match a[..] {
        [] => demo(Path::new("wal-demo")),
        ["--work", dir] => demo(Path::new(dir)),
        ["commit", dir, text] => by_hand_commit(Path::new(dir), text, Durability::Durable),
        ["commit", dir, text, "relaxed"] => {
            by_hand_commit(Path::new(dir), text, Durability::Relaxed)
        }
        ["dump", dir] => by_hand_dump(Path::new(dir)),
        ["tear", dir] => by_hand_tear(Path::new(dir)),
        ["hold", dir, name] => (|| {
            let wal = open(Path::new(dir), None, options())?;
            let lsn = wal.scan_start();
            wal.set_hold(name, lsn)?;
            println!("hold {name} set at LSN {lsn}");
            Ok(())
        })(),
        ["release", dir, name] => (|| {
            let wal = open(Path::new(dir), None, options())?;
            wal.release_hold(name)?;
            println!("hold {name} released");
            Ok(())
        })(),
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

/// Prints each WAL event as its key=value line; the directory's other events (the self-test's) are not shown.
struct WalEvents;

impl EventSink for WalEvents {
    fn emit(&self, event: &Event) {
        if event.name().starts_with("wal.") {
            println!("  {YELLOW}{}{RESET}", event.kv_line());
        }
    }
}

fn options() -> WalOptions {
    WalOptions {
        segment_size: SEG,
        ..WalOptions::default()
    }
}

fn storage(dir: &Path) -> Result<Storage> {
    std::fs::create_dir_all(dir)?;
    Ok(Storage::open(
        dir,
        StorageOptions::new(Mode::Embedded),
        Arc::new(WalEvents),
    )?)
}

/// Opens the log and prints what the open-time scan found.
fn open(dir: &Path, telemetry: Option<&Arc<Telemetry>>, options: WalOptions) -> Result<Wal> {
    open_in(storage(dir)?, telemetry, options)
}

fn open_in(
    storage: Storage,
    telemetry: Option<&Arc<Telemetry>>,
    options: WalOptions,
) -> Result<Wal> {
    let wal = Wal::open(storage, telemetry, options)?;
    let o = wal.opened();
    if o.created {
        println!(
            "  {DIM}opened: created a new log (segments of {} KiB){RESET}",
            wal.segment_size() >> 10
        );
    } else {
        println!(
            "  {DIM}opened: scan start {}, {} batch(es) read, end of log {}{RESET}",
            o.scan_start, o.batches, o.end
        );
    }
    if let Some(cut) = &o.cut {
        // The first batch not accepted is the end of the log: a torn write, or the old bytes of a recycled
        // segment, whose LSNs and checksum chain cannot match.
        println!(
            "  {DIM}end of log at LSN {}: the bytes there are not the next batch ({}: {}); the rest of its segment was zeroed{RESET}",
            o.end, cut.field, cut.problem
        );
    }
    Ok(wal)
}

fn tuple(body: &[u8]) -> Vec<u8> {
    let mut t = vec![0u8; 8 + body.len()];
    t[2] = 1;
    t[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
    t[8..].copy_from_slice(body);
    t
}

fn insert(index: u64, slot: u32, body: &[u8]) -> Result<RecordBody> {
    Ok(RecordBody::Change(PageChange {
        page: PageId::new(16, index).ok_or("page index too large")?,
        slot,
        op: RowOp::Insert { new: tuple(body) }.into(),
    }))
}

fn show(r: &Record) -> String {
    let what = match &r.body {
        RecordBody::Change(c) | RecordBody::Clr { change: c, .. } => {
            let text = match &c.op {
                PageOp::Row(RowOp::Insert { new } | RowOp::Replace { new, .. }) => {
                    format!(" {:?}", String::from_utf8_lossy(&new[8..]))
                }
                _ => String::new(),
            };
            format!(
                "{} {} page {} slot {}{text}",
                r.body.kind_name(),
                c.op.name(),
                c.page,
                c.slot
            )
        }
        other => other.kind_name().to_string(),
    };
    format!(
        "LSN {:>6}  txn {:>4}  prev {:>6}  {what}",
        r.lsn, r.txn, r.prev_lsn
    )
}

fn metrics(telemetry: &Telemetry) {
    for p in telemetry.metrics().snapshot(telemetry.now()).points {
        if !p.descriptor.name.starts_with("crossdb.wal.") {
            continue;
        }
        let attrs = p
            .attributes
            .iter()
            .map(|f| format!("{}={}", f.key, f.value))
            .collect::<Vec<_>>();
        let attrs = if attrs.is_empty() {
            String::new()
        } else {
            format!(" {{{}}}", attrs.join(","))
        };
        let value = match &p.value {
            MetricValue::Counter(n) => n.to_string(),
            MetricValue::Gauge(n) => n.to_string(),
            MetricValue::Histogram(h) if h.count > 0 => format!(
                "count {}, mean {:.1} {}",
                h.count,
                h.sum as f64 / h.count as f64,
                p.descriptor.unit
            ),
            MetricValue::Histogram(_) => "count 0".to_string(),
            _ => continue,
        };
        println!("  {}{attrs} = {value}", p.descriptor.name);
    }
}

fn counter(telemetry: &Telemetry, name: &str) -> u64 {
    telemetry
        .metrics()
        .snapshot(telemetry.now())
        .points
        .iter()
        .filter(|p| p.descriptor.name == name)
        .map(|p| match p.value {
            MetricValue::Counter(n) => n,
            _ => 0,
        })
        .sum()
}

/// Eight threads commit `per_thread` durable transactions each, numbered from `first_txn`.
fn group_commit(wal: &Arc<Wal>, first_txn: u64, per_thread: u64) -> Result<()> {
    let threads: Vec<_> = (0..8u64)
        .map(|t| {
            let wal = Arc::clone(wal);
            std::thread::spawn(move || -> std::result::Result<(), String> {
                for i in 0..per_thread {
                    let txn = first_txn + t * per_thread + i;
                    let body = insert(t, i as u32, format!("order {txn}").as_bytes())
                        .map_err(|e| e.to_string())?;
                    let a = wal.append(txn, 0, &body).map_err(|e| e.to_string())?.lsn;
                    let c = wal
                        .commit(txn, a, Durability::Durable)
                        .map_err(|e| e.to_string())?;
                    if wal.flushed_lsn() <= c {
                        return Err(format!("commit {txn} returned before it was flushed"));
                    }
                }
                Ok(())
            })
        })
        .collect();
    for t in threads {
        t.join().map_err(|_| "a committing thread panicked")??;
    }
    Ok(())
}

fn step(n: u32, title: &str) {
    println!("\n{BOLD}{CYAN}{n}. {title}{RESET}");
}

fn segment_path(dir: &Path, lsn: u64, size: u64) -> std::path::PathBuf {
    dir.join(DIR).join(format::segment_name(lsn - lsn % size))
}

/// Flips a byte of the log on disk at `lsn`.
fn damage(dir: &Path, lsn: u64, size: u64) -> Result<()> {
    let path = segment_path(dir, lsn, size);
    let mut bytes = std::fs::read(&path)?;
    let at = (SEGMENT_DATA_AT + lsn % size) as usize;
    bytes[at] ^= 0xff;
    std::fs::write(&path, bytes)?;
    Ok(())
}

fn demo(work: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(work);
    println!("{BOLD}CrossDB DB 16: a write-ahead log with group commit{RESET}");
    println!("{DIM}data directory: {}{RESET}", work.display());

    step(
        1,
        "Group commit: eight threads, 25 durable commits each, one log",
    );
    {
        let telemetry = Arc::new(Telemetry::new(Config::default()));
        let wal = Arc::new(open(work, Some(&telemetry), options())?);
        group_commit(&wal, 1, 25)?;
        let commits = counter(&telemetry, "crossdb.wal.commits");
        let flushes = counter(&telemetry, "crossdb.wal.flushes");
        println!(
            "  {GREEN}{commits} commits{RESET}, each returned after its record was flushed, in {GREEN}{flushes} flushes{RESET}"
        );
        println!(
            "  flushed LSN {}; segments: {}",
            wal.flushed_lsn(),
            wal.segments().join(", ")
        );
    }

    step(
        2,
        "The WAL rule: a page is written only after the log is flushed past its LSN",
    );
    {
        let storage = storage(work)?;
        let wal = Arc::new(open_in(storage.clone(), None, options())?);
        let log: Arc<dyn LogFlush> = wal.clone();
        let (pages, _) = PageStore::open(storage, None, Some(log))?;
        let id = PageId::new(16, 100).ok_or("id")?;
        let lsn = wal.append(1000, 0, &insert(100, 0, b"order 1000")?)?.lsn;
        println!(
            "  appended txn 1000's insert at LSN {lsn}; flushed LSN {} (not yet durable)",
            wal.flushed_lsn()
        );
        let mut page = RowPage::init(vec![0u8; id.size()], id, lsn);
        page.insert(b"order 1000", 0)
            .map_err(|_| "the demo's tuple fits")?;
        page.seal();
        pages.write(&[page.bytes()])?;
        let flushed = wal.flushed_lsn();
        if flushed <= lsn {
            return Err("the page was written before its record was flushed".into());
        }
        println!(
            "  wrote page {id} with page LSN {lsn}: {GREEN}the store flushed the log first{RESET}, flushed LSN {flushed}"
        );
        wal.commit(1000, lsn, Durability::Durable)?;
    }

    step(
        3,
        "A relaxed commit returns at once; the timer flushes it within 200 ms",
    );
    {
        let wal = open(work, None, options())?;
        let started = Instant::now();
        let lsn = wal.commit(1001, 0, Durability::Relaxed)?;
        let returned = started.elapsed();
        if wal.flushed_lsn() > lsn {
            println!("  {DIM}(the record was flushed before it could be shown waiting){RESET}");
        } else {
            println!(
                "  commit at LSN {lsn} returned in {} µs; flushed LSN {} (not yet durable)",
                returned.as_micros(),
                wal.flushed_lsn()
            );
        }
        while wal.flushed_lsn() <= lsn {
            if started.elapsed() > Duration::from_secs(5) {
                return Err("the relaxed commit was never flushed".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        println!(
            "  {GREEN}the timer flushed it{RESET} about {} ms later; flushed LSN {}",
            started.elapsed().as_millis(),
            wal.flushed_lsn()
        );
    }

    step(
        4,
        "A torn tail: the last batch is damaged on disk, and the reopen cuts the log before it",
    );
    {
        let (kept, torn) = {
            let wal = open(work, None, options())?;
            let a = wal
                .append(1002, 0, &insert(101, 0, b"order 1002, kept")?)?
                .lsn;
            let kept = wal.commit(1002, a, Durability::Durable)?;
            let b = wal
                .append(1003, 0, &insert(101, 1, b"order 1003, torn")?)?
                .lsn;
            wal.commit(1003, b, Durability::Durable)?;
            (kept, b)
        };
        damage(work, torn + 20, SEG)?;
        println!(
            "  committed txns 1002 and 1003, then damaged txn 1003's record (LSN {torn}) on disk, as a crash in the middle of its write would leave it"
        );
        let wal = open(work, None, options())?;
        let end = wal.opened().end;
        match &wal.opened().cut {
            Some(cut) if end > kept && end <= torn => println!(
                "  {RED}torn tail cut{RESET} at LSN {end}: {} ({})",
                cut.field, cut.problem
            ),
            _ => return Err("the torn tail was not cut".into()),
        }
        println!("  txn 1002's commit (LSN {kept}) is kept; txn 1003 is gone");
        let a = wal.append(1004, 0, &insert(101, 1, b"order 1004")?)?.lsn;
        let c = wal.commit(1004, a, Durability::Durable)?;
        println!("  {GREEN}txn 1004 is written where the cut was{RESET}: LSN {a} to {c}");
    }

    step(
        5,
        "A retention hold keeps the log's segments until it is released",
    );
    {
        let held = WalOptions {
            hold_blocking_segments: 2,
            ..options()
        };
        let wal = Arc::new(open(work, None, held)?);
        let from = wal.scan_start();
        wal.set_hold("demo.reader", from)?;
        let first = wal.segments().len();
        group_commit(&wal, 2000, 120)?;
        let kept = wal.segments();
        println!(
            "  {} segments before, {} while the hold keeps everything from LSN {from}",
            first,
            kept.len()
        );
        println!(
            "  the scan start moved to {}; oldest kept: {}",
            wal.scan_start(),
            kept[0]
        );
        wal.release_hold("demo.reader")?;
        let after = wal.segments();
        println!(
            "  {GREEN}released{RESET}: {} segments left, oldest {}",
            after.len(),
            after[0]
        );
        if after.len() >= kept.len() {
            return Err("no segment was recycled after the release".into());
        }
    }

    step(
        6,
        "WAL metrics: commits by durability, flushes, bytes, group sizes",
    );
    {
        let telemetry = Arc::new(Telemetry::new(Config::default()));
        let wal = Arc::new(open(work, Some(&telemetry), options())?);
        group_commit(&wal, 5000, 25)?;
        wal.commit(6000, 0, Durability::Relaxed)?;
        wal.flush_past(wal.next_lsn() - 1)?;
        println!(
            "  {DIM}reopened with a telemetry hub and ran step 1 again, plus one relaxed commit{RESET}"
        );
        metrics(&telemetry);
    }
    println!("\n{BOLD}{GREEN}done{RESET}");
    let _ = std::fs::remove_dir_all(work);
    Ok(())
}

/// Every record kept, from the oldest hold or the scan start.
fn kept_records(wal: &Wal) -> Result<Vec<Record>> {
    let from = wal
        .holds()
        .iter()
        .map(|h| h.lsn)
        .chain([wal.scan_start()])
        .min()
        .unwrap_or(0);
    Ok(wal.reader(from)?.collect::<std::result::Result<_, _>>()?)
}

fn by_hand_commit(dir: &Path, text: &str, durability: Durability) -> Result<()> {
    let wal = open(dir, None, options())?;
    let records = kept_records(&wal)?;
    let txn = records.iter().map(|r| r.txn).max().unwrap_or(0) + 1;
    let a = wal.append(txn, 0, &insert(txn, 0, text.as_bytes())?)?.lsn;
    let c = wal.commit(txn, a, durability)?;
    println!(
        "txn {txn}: insert at LSN {a}, commit ({}) at LSN {c}; flushed LSN {}",
        durability.label(),
        wal.flushed_lsn()
    );
    Ok(())
}

fn by_hand_dump(dir: &Path) -> Result<()> {
    let wal = open(dir, None, options())?;
    for h in wal.holds() {
        println!("hold {} at LSN {}", h.name, h.lsn);
    }
    println!("segments: {}", wal.segments().join(", "));
    for r in kept_records(&wal)? {
        println!("{}", show(&r));
    }
    Ok(())
}

fn by_hand_tear(dir: &Path) -> Result<()> {
    let (last, size) = {
        let wal = open(dir, None, options())?;
        let last = kept_records(&wal)?
            .pop()
            .ok_or("the log has no record to damage")?;
        (last, wal.segment_size())
    };
    damage(dir, last.lsn + 20, size)?;
    println!(
        "damaged the last record (LSN {}, txn {}) on disk; run `dump` to see the reopen cut it",
        last.lsn, last.txn
    );
    Ok(())
}
