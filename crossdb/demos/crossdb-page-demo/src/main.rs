//! `crossdb-page-demo [--work <dir>]`: the DB 13 visual demo (JAM-740).
//!
//! 1. Round trip: `ROW` pages of 64 KiB, 1 MiB and 64 MiB are written through the doublewrite file, the store is
//!    closed and reopened, and each page reads back with its tuples.
//! 2. A flipped byte: one bit of a 1 MiB page is flipped on disk. The read is refused with the page, the offset and
//!    both checksums.
//! 3. A misdirected write: page 16:0's bytes are copied over page 16:1. The read is refused: page 16:1 holds 16:0.
//! 4. A torn write: a new version of a page reaches the doublewrite file, but only half of it reaches its place, as
//!    a crash would leave it. The read is refused; on reopen, recovery restores it from the doublewrite file.
//!
//! For trying it by hand: `write <dir> <class> <index> <text>` writes a one-tuple page, `read <dir> <class> <index>`
//! reads one, `flip <dir> <class> <index> <byte>` flips a bit of one on disk, and `tear <dir> <class> <index>
//! <text>` writes a new version of one torn in half. Each opens the directory (running recovery) and says what
//! recovery did.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::{PageError, PageId, PageStore, Recovery, RowPage, data_file, doublewrite};
use crossdb_sys::events::NoopSink;

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

const USAGE: &str = "usage: crossdb-page-demo [--work <dir>] | write <dir> <class> <index> <text> | read <dir> <class> <index> | flip <dir> <class> <index> <byte> | tear <dir> <class> <index> <text>";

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

fn open(dir: &Path) -> Result<(PageStore, Recovery)> {
    std::fs::create_dir_all(dir)?;
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), Arc::new(NoopSink))?;
    Ok(PageStore::open(storage)?)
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
        "{BOLD}CrossDB DB 13: variable-size pages, checked on every read, repaired after a torn write{RESET}"
    );
    println!("{DIM}data directory: {}{RESET}", work.display());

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
    {
        let (store, recovery) = open(work)?;
        show_recovery(&recovery);
        let pages: Vec<Vec<u8>> = ids
            .iter()
            .map(|id| {
                let text = format!("order {} on page {id}", id.index() + 1000);
                row_page(*id, 1, &[text.as_bytes(), b"status shipped"])
            })
            .collect();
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
        "A flipped byte in a 1 MiB page is refused, with the page, the offset and both checksums",
    );
    // Without the doublewrite file, recovery has no copy to restore: the read shows detection alone.
    std::fs::remove_file(work.join(doublewrite::FILE_NAME))?;
    let big = ids[2];
    flip(work, big, 500_000)?;
    println!("  flipped bit 4 of byte 500000 of page {big} on disk");
    {
        let (store, _) = open(work)?;
        if show_read(&store, big).is_ok() {
            return Err("the flipped byte was not detected".into());
        }
        store.write(&[&row_page(big, 2, &[b"rewritten"])])?;
        println!("  {DIM}rewrote {big} so the next steps start clean{RESET}");
    }

    step(
        3,
        "A misdirected write: page 16:0's bytes land where page 16:1 belongs",
    );
    let (a, b) = (ids[0], ids[1]);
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
        if show_read(&store, b).is_ok() {
            return Err("the misdirected write was not detected".into());
        }
        store.write(&[&row_page(
            b,
            3,
            &[b"order 1001 on page 16:1", b"status shipped"],
        )])?;
        println!("  {DIM}rewrote {b}{RESET}");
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
        if show_read(&store, torn).is_ok() {
            return Err("the torn page was not detected".into());
        }
    }
    println!("  {DIM}reopened: recovery runs before any page is read{RESET}");
    let (store, recovery) = open(work)?;
    show_recovery(&recovery);
    if recovery.repaired != vec![torn] {
        return Err("recovery did not repair the torn page".into());
    }
    show_read(&store, torn)?;
    drop(store);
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
        println!("wrote {id} (lsn {lsn}) torn in half, as a crash would leave it:");
        let _ = show_read(&store, id);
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
