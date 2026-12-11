//! `crossdb-page-demo [--work <dir>]`: the DB 13 visual demo (JAM-740).
//!
//! 1. Round trip: `ROW` pages of 64 KiB, 1 MiB and 64 MiB are written through the doublewrite file, the store is
//!    closed and reopened, and each page reads back with its tuples.
//! 2. Quarantine: one bit of a 1 MiB page is flipped on disk, with no copy of it in the doublewrite file. The read is
//!    refused with the page, the offset and both checksums, and the page is quarantined: the next read and a write
//!    are refused without touching it, until it is released.
//! 3. A misdirected write: page 16:0's bytes are copied over page 16:1. The read detects it and repairs 16:1 from
//!    the doublewrite file on the spot.
//! 4. A torn write: a new version of a page reaches the doublewrite file, but only half of it reaches its place, as
//!    a crash would leave it. On reopen, recovery restores it from the doublewrite file.
//! 5. The page metrics: pages allocated and pages written, per size class.
//!
//! Every page event (`page.*`) is printed as its key=value line as it happens.
//!
//! The pages carry LSNs 1 to 5 as version numbers. DB 16's WAL rule refuses such pages in a store with no
//! write-ahead log, so the demo opens its store with [`StandInLog`], an in-memory stand-in that only records how far
//! it was asked to flush (DB 16, approved by the user on 2026-12-10).
//!
//! For trying it by hand: `write <dir> <class> <index> <text>` writes a one-tuple page, `read <dir> <class> <index>`
//! reads one, `flip <dir> <class> <index> <byte>` flips a bit of one on disk, `tear <dir> <class> <index> <text>`
//! writes a new version of one torn in half, and `release <dir> <class> <index> <reason>` releases a quarantined
//! one. Each opens the directory (running recovery) and says what recovery did.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crossdb_diag::Telemetry;
use crossdb_diag::metrics::MetricValue;
use crossdb_diag::telemetry::Config;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::{
    LogFlush, PageError, PageId, PageStore, Recovery, RowPage, data_file, doublewrite,
};
use crossdb_sys::events::{Event, EventSink};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

const USAGE: &str = "usage: crossdb-page-demo [--work <dir>] | write <dir> <class> <index> <text> | read <dir> <class> <index> | flip <dir> <class> <index> <byte> | tear <dir> <class> <index> <text> | release <dir> <class> <index> <reason>";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match a[..] {
        [] => demo(Path::new("page-demo")),
        ["--work", dir] => demo(Path::new(dir)),
        ["write", dir, class, index, text] => {
            id(class, index).and_then(|id| by_hand_write(Path::new(dir), id, text, false))
        }
        ["tear", dir, class, index, text] => {
            id(class, index).and_then(|id| by_hand_write(Path::new(dir), id, text, true))
        }
        ["read", dir, class, index] => {
            id(class, index).and_then(|id| by_hand_read(Path::new(dir), id))
        }
        ["release", dir, class, index, reason] => id(class, index).and_then(|id| {
            let (store, recovery) = open(Path::new(dir))?;
            show_recovery(&recovery);
            store.release(id, reason)?;
            println!("released {id}");
            Ok(())
        }),
        ["flip", dir, class, index, byte] => id(class, index).and_then(|id| {
            let byte: u64 = byte.parse()?;
            flip(Path::new(dir), id, byte)?;
            println!("flipped bit 4 of byte {byte} of page {id} on disk");
            Ok(())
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

fn id(class: &str, index: &str) -> Result<PageId> {
    let class: u8 = class.parse()?;
    let index: u64 = index.parse()?;
    PageId::new(class, index)
        .ok_or_else(|| format!("no page {class}:{index}: classes are 12 to 31").into())
}

/// Prints each page event as its key=value line; the directory's other events (the self-test's) are not shown.
struct PageEvents;

impl EventSink for PageEvents {
    fn emit(&self, event: &Event) {
        if event.name().starts_with("page.") {
            println!("  {YELLOW}{}{RESET}", event.kv_line());
        }
    }
}

/// A stand-in for the write-ahead log, in memory: it writes nothing and only records how far it was asked to flush,
/// so the store's WAL rule lets this demo's pages (LSNs 1 to 5) through. DB 16's `crossdb-wal-demo` uses the real log.
#[derive(Default)]
struct StandInLog {
    flushed: AtomicU64,
}

impl LogFlush for StandInLog {
    fn flushed_lsn(&self) -> u64 {
        self.flushed.load(Ordering::Relaxed)
    }

    fn flush_past(&self, lsn: u64) -> std::result::Result<(), crossdb_diag::Error> {
        self.flushed.fetch_max(lsn + 1, Ordering::Relaxed);
        Ok(())
    }
}

fn open(dir: &Path) -> Result<(PageStore, Recovery)> {
    open_with(dir, None)
}

fn open_with(dir: &Path, telemetry: Option<&Arc<Telemetry>>) -> Result<(PageStore, Recovery)> {
    std::fs::create_dir_all(dir)?;
    let storage = Storage::open(
        dir,
        StorageOptions::new(Mode::Embedded),
        Arc::new(PageEvents),
    )?;
    let log: Arc<dyn LogFlush> = Arc::new(StandInLog::default());
    Ok(PageStore::open(storage, telemetry, Some(log))?)
}

fn show_recovery(r: &Recovery) {
    let repaired: Vec<String> = r.repaired.iter().map(ToString::to_string).collect();
    println!(
        "  {DIM}recovery: {} batch(es) in the doublewrite ring, {} page(s) intact, repaired: [{}]{RESET}",
        r.batches,
        r.intact,
        repaired.join(", ")
    );
}

fn row_page(id: PageId, lsn: u64, tuples: &[&[u8]]) -> Vec<u8> {
    let mut p = RowPage::init(vec![0u8; id.size()], id, lsn);
    for t in tuples {
        p.insert(t, 0).expect("the demo's tuples fit");
    }
    p.seal();
    p.into_inner()
}

fn size(bytes: usize) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{} MiB", b >> 20),
        b => format!("{} KiB", b >> 10),
    }
}

/// Reads a page and prints its tuples, or the refusal.
fn show_read(store: &PageStore, id: PageId) -> std::result::Result<Vec<String>, PageError> {
    let shown = store.read(id).and_then(|bytes| {
        let page = RowPage::open(&bytes[..], id, id.offset().unwrap_or(0))?;
        Ok(page
            .tuples()
            .map(|(_, t)| String::from_utf8_lossy(t.body).into_owned())
            .collect::<Vec<_>>())
    });
    match &shown {
        Ok(tuples) => println!(
            "  {GREEN}read {id}{RESET} ({}): lsn {}, tuples {:?}",
            size(id.size()),
            store
                .read(id)
                .map(|b| RowPage::trusted(b).header().lsn)
                .unwrap_or(0),
            tuples
        ),
        Err(e) => println!("  {RED}refused{RESET}: {e}"),
    }
    shown
}

fn flip(dir: &Path, id: PageId, byte: u64) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let at = id.offset().ok_or("page index too large")? + byte;
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(data_file::file_name(id.class())))?;
    let mut b = [0u8; 1];
    f.seek(SeekFrom::Start(at))?;
    f.read_exact(&mut b)?;
    b[0] ^= 0x10;
    f.seek(SeekFrom::Start(at))?;
    f.write_all(&b)?;
    f.sync_all()?;
    Ok(())
}

fn step(n: u32, title: &str) {
    println!("\n{BOLD}{CYAN}{n}. {title}{RESET}");
}

fn demo(work: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(work);
    println!(
        "{BOLD}CrossDB DB 13: variable-size pages, checked on every read, repaired or quarantined{RESET}"
    );
    println!("{DIM}data directory: {}{RESET}", work.display());
    println!(
        "{DIM}write-ahead log: an in-memory stand-in (the page LSNs are version numbers here; DB 16 has the real log){RESET}"
    );

    step(
        1,
        "Pages of 64 KiB, 1 MiB and 64 MiB round trip through the doublewrite file",
    );
    let ids = [
        PageId::new(16, 0).ok_or("id")?,
        PageId::new(16, 1).ok_or("id")?,
        PageId::new(20, 0).ok_or("id")?,
        PageId::new(26, 0).ok_or("id")?,
    ];
    let first = |id: &PageId| {
        let text = format!("order {} on page {id}", id.index() + 1000);
        row_page(*id, 1, &[text.as_bytes(), b"status shipped"])
    };
    {
        let (store, recovery) = open(work)?;
        show_recovery(&recovery);
        let pages: Vec<Vec<u8>> = ids.iter().map(first).collect();
        let refs: Vec<&[u8]> = pages.iter().map(|p| &p[..]).collect();
        store.write(&refs)?;
        for id in &ids {
            println!(
                "  wrote {id} ({}) at offset {} of {}",
                size(id.size()),
                id.offset().unwrap_or(0),
                data_file::file_name(id.class())
            );
        }
    }
    println!("  {DIM}closed and reopened{RESET}");
    {
        let (store, recovery) = open(work)?;
        show_recovery(&recovery);
        for id in &ids {
            show_read(&store, *id)?;
        }
    }

    step(
        2,
        "A flipped byte with no copy to repair it from: the 1 MiB page is refused and quarantined",
    );
    // Without the doublewrite file, there is no copy of the page to restore it from.
    std::fs::remove_file(work.join(doublewrite::FILE_NAME))?;
    let big = ids[2];
    flip(work, big, 500_000)?;
    println!("  deleted crossdb.dwb, then flipped bit 4 of byte 500000 of page {big} on disk");
    {
        let (store, _) = open(work)?;
        if show_read(&store, big).is_ok() {
            return Err("the flipped byte was not detected".into());
        }
        println!("  {DIM}read it again: the quarantine log answers, the disk is not read{RESET}");
        if !matches!(show_read(&store, big), Err(PageError::Quarantined { .. })) {
            return Err("the page was not quarantined".into());
        }
        let fixed = row_page(big, 2, &[b"rewritten"]);
        match store.write(&[&fixed]) {
            Err(PageError::Quarantined { .. }) => {
                println!("  {RED}write refused{RESET}: page {big} is quarantined")
            }
            _ => return Err("a write to a quarantined page was not refused".into()),
        }
        store.release(big, "operator: rewriting the page")?;
        println!("  released {big}");
        store.write(&[&fixed])?;
        println!("  rewrote {big}");
        show_read(&store, big)?;
    }

    step(
        3,
        "A misdirected write: page 16:0's bytes land where page 16:1 belongs, and the read repairs it",
    );
    let (a, b) = (ids[0], ids[1]);
    {
        // Put 16:0 and 16:1 back in the doublewrite file (step 2 deleted it).
        let (store, _) = open(work)?;
        store.write(&[&first(&a), &first(&b)])?;
        println!("  rewrote {a} and {b}: the doublewrite file holds a copy of each");
    }
    {
        let path = work.join(data_file::file_name(16));
        let mut bytes = std::fs::read(&path)?;
        let (ao, bo, len) = (
            a.offset().unwrap_or(0) as usize,
            b.offset().unwrap_or(0) as usize,
            a.size(),
        );
        let page_a = bytes[ao..ao + len].to_vec();
        bytes[bo..bo + len].copy_from_slice(&page_a);
        std::fs::write(&path, bytes)?;
        println!("  copied the bytes of {a} over {b}; the page's checksum still matches its bytes");
    }
    {
        let (store, _) = open(work)?;
        show_read(&store, b)?;
    }

    step(
        4,
        "A torn write is repaired from the doublewrite file when the directory reopens",
    );
    let torn = ids[0];
    {
        let (store, _) = open(work)?;
        let new = row_page(torn, 4, &[b"order 1000, version 2", b"status invoiced"]);
        store.write_torn(&[&new], torn.size() / 2)?;
        println!(
            "  wrote version 2 of {torn}: the doublewrite batch is durable, but only the first half reached its place (the crash)"
        );
    }
    println!("  {DIM}reopened: recovery runs before any page is read{RESET}");
    {
        let (store, recovery) = open(work)?;
        show_recovery(&recovery);
        if recovery.repaired != vec![torn] {
            return Err("recovery did not repair the torn page".into());
        }
        show_read(&store, torn)?;
    }

    step(
        5,
        "Page metrics: pages each data file holds, and pages written, per size class",
    );
    {
        let telemetry = Arc::new(Telemetry::new(Config::default()));
        let (store, _) = open_with(work, Some(&telemetry))?;
        store.write(&[&row_page(b, 5, &[b"order 1001, version 2"])])?;
        println!("  {DIM}opened with a telemetry hub and wrote {b} once{RESET}");
        for p in telemetry.metrics().snapshot(telemetry.now()).points {
            if !p.descriptor.name.starts_with("crossdb.page.") {
                continue;
            }
            let class = p
                .attributes
                .iter()
                .map(|f| format!("{}={}", f.key, f.value))
                .collect::<Vec<_>>();
            let value = match p.value {
                MetricValue::Counter(n) => n.to_string(),
                MetricValue::Gauge(n) => n.to_string(),
                _ => continue,
            };
            println!("  {} {{{}}} = {value}", p.descriptor.name, class.join(","));
        }
    }
    println!("\n{BOLD}{GREEN}done{RESET}");
    let _ = std::fs::remove_dir_all(work);
    Ok(())
}

fn by_hand_write(dir: &Path, id: PageId, text: &str, tear: bool) -> Result<()> {
    let (store, recovery) = open(dir)?;
    show_recovery(&recovery);
    let lsn = store
        .read(id)
        .map(|b| RowPage::trusted(b).header().lsn + 1)
        .unwrap_or(1);
    let page = row_page(id, lsn, &[text.as_bytes()]);
    if tear {
        store.write_torn(&[&page], id.size() / 2)?;
        println!("wrote {id} (lsn {lsn}) torn in half, as a crash would leave it");
        println!(
            "run `read` to reopen the directory: recovery repairs it from the doublewrite file"
        );
    } else {
        store.write(&[&page])?;
        println!("wrote {id} (lsn {lsn})");
    }
    Ok(())
}

fn by_hand_read(dir: &Path, id: PageId) -> Result<()> {
    let (store, recovery) = open(dir)?;
    show_recovery(&recovery);
    show_read(&store, id)?;
    Ok(())
}
