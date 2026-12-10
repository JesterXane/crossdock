//! Tests that call the real OS. They run on every CI leg (x86_64 and aarch64 Linux, x86_64 Windows) and are skipped
//! under Miri, which cannot call foreign functions.
#![cfg(not(miri))]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_sys::fault::{self, Op, Rule};
use crossdb_sys::fs::FsKind;
use crossdb_sys::{
    AlignedBuf, Create, DirectFile, FileIo, Mapping, OpenOptions, SharedFileMapping, WindowsIo,
    random_bytes, sync_dir,
};

/// A fresh directory under Cargo's target `tmp` directory, which is on the build machine's disk (not tmpfs).
fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-sys-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The alignment the OS reports, or 4096 when it reports none.
fn alignment(file: &DirectFile) -> usize {
    let hint = file.alignment_hint().unwrap();
    let offset = hint.offset.unwrap_or(4096) as usize;
    let memory = hint.memory.unwrap_or(4096) as usize;
    offset.max(memory).max(512)
}

fn modes() -> Vec<WindowsIo> {
    if cfg!(windows) {
        vec![WindowsIo::Synchronous, WindowsIo::Overlapped]
    } else {
        vec![WindowsIo::Synchronous]
    }
}

#[test]
fn a_direct_round_trip_survives_flush_and_reopen() {
    for mode in modes() {
        let dir = scratch("round-trip");
        let path = dir.join("data");
        let options = OpenOptions::read_write()
            .create(Create::New)
            .direct(true)
            .windows_io(mode);
        let file = DirectFile::open(&path, &options).unwrap();
        let align = alignment(&file);
        let mut page = AlignedBuf::zeroed(4 * align, align).unwrap();
        random_bytes(&mut page).unwrap();
        file.allocate(0, page.len() as u64).unwrap();
        assert_eq!(file.len().unwrap(), page.len() as u64);
        file.write_all_at(&page, 0).unwrap();
        file.sync_data().unwrap();
        file.sync_all().unwrap();
        sync_dir(&dir).unwrap();
        drop(file);

        let file =
            DirectFile::open(&path, &OpenOptions::read().direct(true).windows_io(mode)).unwrap();
        let mut back = AlignedBuf::zeroed(page.len(), align).unwrap();
        file.read_exact_at(&mut back, 0).unwrap();
        assert_eq!(&back[..], &page[..], "{mode:?}");
        // Reading at the end of the file returns 0 bytes, on both platforms and both Windows modes.
        assert_eq!(
            file.read_at(&mut back, page.len() as u64).unwrap(),
            0,
            "{mode:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn a_misaligned_direct_transfer_is_rejected() {
    for mode in modes() {
        let dir = scratch("misaligned");
        let path = dir.join("data");
        let file = DirectFile::open(
            &path,
            &OpenOptions::read_write()
                .create(Create::New)
                .direct(true)
                .windows_io(mode),
        )
        .unwrap();
        let align = alignment(&file);
        let page = AlignedBuf::zeroed(2 * align, align).unwrap();
        file.write_all_at(&page, 0).unwrap();
        // An offset that is not a multiple of the sector size: Linux `O_DIRECT` returns EINVAL (22), Windows
        // `FILE_FLAG_NO_BUFFERING` returns ERROR_INVALID_PARAMETER (87).
        let mut small = AlignedBuf::zeroed(align, align).unwrap();
        let error = file.read_at(&mut small, 1).unwrap_err();
        let expected = if cfg!(windows) { 87 } else { 22 };
        assert_eq!(error.raw_os_error(), Some(expected), "{mode:?}: {error}");
        drop(file);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn the_build_directory_is_local_and_aligned() {
    let dir = scratch("fs-info");
    let file = DirectFile::open(
        &dir.join("f"),
        &OpenOptions::read_write().create(Create::New),
    )
    .unwrap();
    let fs = file.fs_info().unwrap();
    assert!(!fs.is_remote(), "{fs:?}");
    assert!(!fs.volatile, "{fs:?}");
    if cfg!(windows) {
        assert!(matches!(fs.kind, FsKind::Ntfs | FsKind::Refs), "{fs:?}");
    } else {
        assert!(fs.magic.is_some());
    }
    let hint = file.alignment_hint().unwrap();
    for value in [
        hint.memory,
        hint.offset,
        hint.logical_sector,
        hint.physical_sector,
    ]
    .into_iter()
    .flatten()
    {
        assert!(value.is_power_of_two(), "{hint:?}");
    }
    eprintln!("fs={fs:?} hint={hint:?}");
    drop(file);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_reported_size_matches_std() {
    let dir = scratch("len");
    let path = dir.join("f");
    let file = DirectFile::open(&path, &OpenOptions::read_write().create(Create::New)).unwrap();
    file.write_all_at(b"twelve bytes", 0).unwrap();
    file.set_len(5000).unwrap();
    assert_eq!(file.len().unwrap(), 5000);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 5000);
    file.set_len(3).unwrap();
    let mut buf = [0u8; 3];
    file.read_exact_at(&mut buf, 0).unwrap();
    assert_eq!(&buf, b"twe");
    drop(file);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn create_modes_behave_like_their_names() {
    let dir = scratch("create");
    let path = dir.join("f");
    assert!(DirectFile::open(&path, &OpenOptions::read()).is_err());
    let file = DirectFile::open(&path, &OpenOptions::read_write().create(Create::New)).unwrap();
    file.write_all_at(b"abc", 0).unwrap();
    drop(file);
    assert_eq!(
        DirectFile::open(&path, &OpenOptions::read_write().create(Create::New))
            .err()
            .unwrap()
            .kind(),
        std::io::ErrorKind::AlreadyExists
    );
    let file = DirectFile::open(&path, &OpenOptions::read_write()).unwrap();
    assert_eq!(file.len().unwrap(), 3);
    drop(file);
    let file =
        DirectFile::open(&path, &OpenOptions::read_write().create(Create::Truncate)).unwrap();
    assert_eq!(file.len().unwrap(), 0);
    drop(file);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn write_through_files_round_trip() {
    let dir = scratch("write-through");
    let path = dir.join("f");
    let file = DirectFile::open(
        &path,
        &OpenOptions::read_write()
            .create(Create::New)
            .write_through(true),
    )
    .unwrap();
    file.write_all_at(b"durable on return", 0).unwrap();
    let mut buf = [0u8; 17];
    file.read_exact_at(&mut buf, 0).unwrap();
    assert_eq!(&buf, b"durable on return");
    drop(file);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn random_bytes_are_not_constant() {
    let mut a = [0u8; 64];
    let mut b = [0u8; 64];
    random_bytes(&mut a).unwrap();
    random_bytes(&mut b).unwrap();
    // The chance of two equal 512-bit draws, or of a draw of all zeros, is 2^-512.
    assert_ne!(a, b);
    assert_ne!(a, [0u8; 64]);
}

#[test]
fn an_anonymous_mapping_is_zeroed_page_aligned_and_writable() {
    let mut map = Mapping::anonymous(1 << 20).unwrap();
    assert_eq!(map.as_ptr() as usize % 4096, 0);
    assert!(map.iter().all(|&b| b == 0));
    map[12345] = 7;
    assert_eq!(map[12345], 7);
    #[cfg(target_os = "linux")]
    {
        map.advise(crossdb_sys::Advice::Sequential).unwrap();
        let read_only = map.make_read_only().unwrap();
        assert_eq!(read_only[12345], 7);
        let mut map = read_only.make_writable().unwrap();
        map[0] = 1;
        assert_eq!(map[0], 1);
    }
}

#[test]
fn a_shared_file_mapping_is_seen_by_every_mapping_of_the_file_and_kept_in_the_file() {
    use std::sync::atomic::Ordering::SeqCst;
    let dir = scratch("shared");
    let path = dir.join("shared");
    assert!(SharedFileMapping::open(&path, 0).is_err());
    assert!(SharedFileMapping::open(&path, 12).is_err());

    let a = SharedFileMapping::open(&path, 64 * 1024).unwrap();
    let b = SharedFileMapping::open(&path, 64 * 1024).unwrap();
    assert_eq!(a.len(), 64 * 1024);
    assert_eq!(a.words().len(), 8 * 1024);
    assert!(a.words().iter().all(|w| w.load(SeqCst) == 0));
    a.words()[0].store(0xDEAD_BEEF, SeqCst);
    a.words()[8191].store(u64::MAX, SeqCst);
    // Two mappings of one file share their pages.
    assert_eq!(b.words()[0].load(SeqCst), 0xDEAD_BEEF);
    b.words()[1].fetch_add(5, SeqCst);
    assert_eq!(a.words()[1].load(SeqCst), 5);
    drop(a);
    drop(b);

    // The stores reached the file: read it back with plain file I/O.
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes.len(), 64 * 1024);
    assert_eq!(
        u64::from_ne_bytes(bytes[0..8].try_into().unwrap()),
        0xDEAD_BEEF
    );
    assert_eq!(u64::from_ne_bytes(bytes[8..16].try_into().unwrap()), 5);
    assert_eq!(
        u64::from_ne_bytes(bytes[65528..].try_into().unwrap()),
        u64::MAX
    );

    // Reopening keeps the contents, and a shorter mapping does not truncate the file.
    let c = SharedFileMapping::open(&path, 8).unwrap();
    assert_eq!(c.words()[0].load(SeqCst), 0xDEAD_BEEF);
    drop(c);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 64 * 1024);
}

#[test]
fn the_feature_hook_fails_real_calls_under_its_prefix_only() {
    let dir = scratch("hook");
    let path = dir.join("f");
    let file = DirectFile::open(&path, &OpenOptions::read_write().create(Create::New)).unwrap();
    let guard = fault::inject(Rule::always(Op::SyncData).under(&dir));
    let result = file.sync_data();
    if fault::hook_compiled() {
        let error = result.unwrap_err();
        assert!(fault::is_injected(&error), "{error}");
    } else {
        result.unwrap();
    }
    drop(guard);
    file.sync_data().unwrap();
    drop(file);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_directory_can_be_flushed() {
    let dir = scratch("sync-dir");
    std::fs::write(dir.join("entry"), b"x").unwrap();
    sync_dir(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}
