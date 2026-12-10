//! `PageStore` against a real data directory: round trips per size class, a flipped byte, a misdirected write, a
//! torn write repaired from the doublewrite file, and the ring wrapping and growing.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::data_file;
use crossdb_page::doublewrite;
use crossdb_page::row::Tuple;
use crossdb_page::{PageError, PageId, PageStore, Recovery, RowPage};
use crossdb_sys::events::NoopSink;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-page-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(dir: &Path) -> (PageStore, Recovery) {
    let storage =
        Storage::open(dir, StorageOptions::new(Mode::Embedded), Arc::new(NoopSink)).unwrap();
    PageStore::open(storage).unwrap()
}

fn row_page(id: PageId, lsn: u64, body: &[u8]) -> Vec<u8> {
    let mut p = RowPage::init(vec![0u8; id.size()], id, lsn);
    p.insert(body, 0).unwrap();
    p.seal();
    p.into_inner()
}

fn first_body(store: &PageStore, id: PageId) -> Vec<u8> {
    let bytes = store.read(id).unwrap();
    let p = RowPage::open(&bytes[..], id, id.offset().unwrap()).unwrap();
    let Tuple { body, .. } = p.get(0).unwrap();
    body.to_vec()
}

#[test]
fn pages_of_every_mvp_class_round_trip_across_a_reopen() {
    let dir = scratch("roundtrip");
    let ids = [
        PageId::new(16, 0).unwrap(),
        PageId::new(16, 3).unwrap(),
        PageId::new(20, 1).unwrap(),
        PageId::new(26, 0).unwrap(),
    ];
    let pages: Vec<Vec<u8>> = ids
        .iter()
        .map(|id| row_page(*id, 1, format!("page {id}").as_bytes()))
        .collect();
    {
        let (store, recovery) = open(&dir);
        assert_eq!(recovery, Recovery::default());
        let refs: Vec<&[u8]> = pages.iter().map(|p| &p[..]).collect();
        store.write(&refs).unwrap();
        for (id, page) in ids.iter().zip(&pages) {
            assert_eq!(&store.read(*id).unwrap(), page);
        }
    }
    let (store, recovery) = open(&dir);
    // The batch is still in the ring, and every page in it is intact in place.
    assert_eq!(recovery.batches, 1);
    assert_eq!(recovery.intact, 4);
    assert!(recovery.repaired.is_empty());
    for id in ids {
        assert_eq!(first_body(&store, id), format!("page {id}").into_bytes());
    }
    let never = PageId::new(16, 1).unwrap();
    assert!(matches!(store.read(never), Err(PageError::NeverWritten { page }) if page == never));
    let past_end = PageId::new(16, 99).unwrap();
    assert!(matches!(
        store.read(past_end),
        Err(PageError::NeverWritten { .. })
    ));
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn poke(dir: &Path, id: PageId, at: u64, f: impl FnOnce(&mut [u8])) {
    let path = dir.join(data_file::file_name(id.class()));
    let mut bytes = std::fs::read(&path).unwrap();
    let from = (id.offset().unwrap() + at) as usize;
    f(&mut bytes[from..]);
    std::fs::write(&path, bytes).unwrap();
}

#[test]
fn a_flipped_byte_is_refused_with_the_page_and_both_checksums() {
    let dir = scratch("flip");
    let id = PageId::new(16, 2).unwrap();
    {
        let (store, _) = open(&dir);
        store.write(&[&row_page(id, 5, b"balance 100")]).unwrap();
    }
    // Without the doublewrite file, recovery has no copy to restore, so the read shows detection alone.
    std::fs::remove_file(dir.join(doublewrite::FILE_NAME)).unwrap();
    poke(&dir, id, 40_000, |b| b[0] ^= 0x10);
    let (store, recovery) = open(&dir);
    assert_eq!(recovery, Recovery::default());
    let err = store.read(id).unwrap_err();
    let text = err.to_string();
    match err {
        PageError::Format {
            page: Some(page),
            error,
        } => {
            assert_eq!(page, id);
            assert_eq!(error.field, "checksum");
            assert_eq!(error.offset, id.offset().unwrap());
        }
        other => panic!("{other:?}"),
    }
    assert!(text.starts_with("page 16:2: offset "), "{text}");
    assert!(text.contains("checksum is 0x"), "{text}");
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_page_written_to_the_wrong_place_is_misdirected() {
    let dir = scratch("misdirected");
    let a = PageId::new(16, 0).unwrap();
    let b = PageId::new(16, 1).unwrap();
    {
        let (store, _) = open(&dir);
        store
            .write(&[&row_page(a, 1, b"a"), &row_page(b, 1, b"b")])
            .unwrap();
    }
    std::fs::remove_file(dir.join(doublewrite::FILE_NAME)).unwrap();
    // Copy page a's bytes over page b, as a misdirected write would.
    let path = dir.join(data_file::file_name(16));
    let mut bytes = std::fs::read(&path).unwrap();
    let (ao, bo, size) = (
        a.offset().unwrap() as usize,
        b.offset().unwrap() as usize,
        a.size(),
    );
    let page_a = bytes[ao..ao + size].to_vec();
    bytes[bo..bo + size].copy_from_slice(&page_a);
    std::fs::write(&path, bytes).unwrap();
    let (store, _) = open(&dir);
    match store.read(b) {
        Err(PageError::Misdirected { expected, found }) => {
            assert_eq!((expected, found), (b, a.raw()));
        }
        other => panic!("{other:?}"),
    }
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_torn_in_place_write_is_repaired_from_the_doublewrite_file() {
    let dir = scratch("torn");
    let id = PageId::new(16, 4).unwrap();
    let old = row_page(id, 1, b"old version");
    let new = row_page(id, 2, b"new version");
    {
        let (store, _) = open(&dir);
        store.write(&[&old]).unwrap();
        // The crash: the batch is durable, but only the first half of the page reached its place.
        store.write_torn(&[&new], id.size() / 2).unwrap();
        assert!(store.read(id).is_err());
    }
    let (store, recovery) = open(&dir);
    assert_eq!(recovery.repaired, vec![id]);
    assert_eq!(recovery.batches, 2);
    assert_eq!(first_body(&store, id), b"new version");
    // Writes go on after recovery: the next batch follows the last one in the ring.
    let next = row_page(id, 3, b"third");
    store.write(&[&next]).unwrap();
    drop(store);
    let (store, recovery) = open(&dir);
    assert_eq!(recovery.batches, 3);
    assert!(recovery.repaired.is_empty());
    assert_eq!(first_body(&store, id), b"third");
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_ring_wraps_and_grows() {
    let dir = scratch("ring");
    // Two 32 MiB batches do not both fit in the 64 MiB ring: the second wraps to its start.
    let a = PageId::new(25, 0).unwrap();
    let b = PageId::new(25, 1).unwrap();
    {
        let (store, _) = open(&dir);
        store.write(&[&row_page(a, 1, b"a")]).unwrap();
        store.write(&[&row_page(b, 1, b"b")]).unwrap();
    }
    {
        let (store, recovery) = open(&dir);
        assert_eq!(recovery.batches, 1, "the wrapped batch overwrote the first");
        assert_eq!(recovery.intact, 1);
        assert_eq!(first_body(&store, a), b"a");
        assert_eq!(first_body(&store, b), b"b");
        // A 64 MiB page makes a batch bigger than the ring: it grows first.
        let big = PageId::new(26, 0).unwrap();
        store.write(&[&row_page(big, 1, b"big")]).unwrap();
    }
    let header = std::fs::read(dir.join(doublewrite::FILE_NAME)).unwrap();
    assert_eq!(
        doublewrite::decode_header(&header[..4096]).unwrap(),
        (64 << 20) + 4096
    );
    let (store, recovery) = open(&dir);
    assert_eq!(recovery.intact, 1);
    assert_eq!(first_body(&store, PageId::new(26, 0).unwrap()), b"big");
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn files_left_by_a_crash_during_creation_are_ignored() {
    let dir = scratch("creation");
    // A crash after `<name>.new` was written but before the rename: the real files do not exist yet.
    std::fs::write(dir.join("crossdb.dwb.new"), b"torn").unwrap();
    std::fs::write(dir.join("crossdb.data.16.new"), b"torn").unwrap();
    let id = PageId::new(16, 0).unwrap();
    {
        let (store, recovery) = open(&dir);
        assert_eq!(recovery, Recovery::default());
        store
            .write(&[&row_page(id, 1, b"after the crash")])
            .unwrap();
    }
    let (store, _) = open(&dir);
    assert_eq!(first_body(&store, id), b"after the crash");
    assert!(!dir.join("crossdb.dwb.new").exists());
    assert!(!dir.join("crossdb.data.16.new").exists());
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn concurrent_writers_that_wrap_the_ring_leave_every_page_readable() {
    let dir = scratch("concurrent");
    // 4 MiB pages: about 15 batches fit in the 64 MiB ring, and 4 writers write 40, so the ring wraps while other
    // writers' pages are in flight.
    let (store, _) = open(&dir);
    std::thread::scope(|s| {
        for t in 0..4u64 {
            let store = &store;
            s.spawn(move || {
                for round in 0..10u64 {
                    let id = PageId::new(22, t).unwrap();
                    let text = format!("writer {t} round {round}");
                    store
                        .write(&[&row_page(id, round + 1, text.as_bytes())])
                        .unwrap();
                }
            });
        }
    });
    drop(store);
    let (store, recovery) = open(&dir);
    assert!(recovery.repaired.is_empty());
    for t in 0..4u64 {
        let id = PageId::new(22, t).unwrap();
        assert_eq!(
            first_body(&store, id),
            format!("writer {t} round 9").into_bytes()
        );
    }
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}
