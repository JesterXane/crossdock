//! `crossdb-diag quarantine release` takes DB 17a's data-directory lock first (user decision, 2026-12-09): while a
//! `Storage` holds the directory the release is refused with `DirectoryInUse`, and `list` still reads. Once the
//! holder is gone the release goes through.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use crossdb_diag::Code;
use crossdb_diag_store::quarantine::{self, QuarantineLog};
use crossdb_io::{Mode, Storage, StorageOptions};

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "crossdb-diag-release-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn tool(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_crossdb-diag"))
        .args(args)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn quarantine_page_2(dir: &Path) {
    let mut log = QuarantineLog::open(dir, None).unwrap();
    log.quarantine(
        "crossdb.data.0",
        2,
        Code::PageChecksumMismatch,
        "checksum",
        1,
    )
    .unwrap();
}

#[test]
fn release_is_refused_while_the_directory_is_held_and_works_after() {
    let dir = scratch("held");
    quarantine_page_2(&dir);
    let d = dir.to_str().unwrap();

    let held = Storage::open(
        &dir,
        StorageOptions::new(Mode::Server),
        Arc::new(crossdb_sys::events::NoopSink),
    )
    .unwrap();
    let (code, _, err) = tool(&[
        "quarantine",
        "release",
        d,
        "crossdb.data.0",
        "2",
        "repaired",
    ]);
    assert_eq!(code, 1, "{err}");
    assert!(err.starts_with("DirectoryInUse (55006)"), "{err}");
    // Listing only reads, so it works while the engine holds the directory.
    let (code, out, err) = tool(&["quarantine", "list", d]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("quarantined=1"), "{out}");
    drop(held);

    let (code, out, err) = tool(&[
        "quarantine",
        "release",
        d,
        "crossdb.data.0",
        "2",
        "repaired",
    ]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("released file=crossdb.data.0 unit=2"),
        "{out}"
    );
    assert!(quarantine::list(&dir).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn list_does_not_cut_a_torn_tail() {
    let dir = scratch("torn");
    quarantine_page_2(&dir);
    let path = dir.join(quarantine::FILE_NAME);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend_from_slice(&[0xAB; 20]);
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(quarantine::list(&dir).unwrap().len(), 1);
    assert_eq!(
        std::fs::read(&path).unwrap().len(),
        bytes.len(),
        "list wrote to the log"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_directory_without_a_log_has_nothing_quarantined() {
    let dir = scratch("empty");
    assert!(quarantine::list(&dir).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
