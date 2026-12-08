//! Golden files of probe-journal format version 1 (rule 14): every later version of the reader must recover them
//! exactly as below. To regenerate after an intentional change of the *writer* (never of v1's bytes), run
//! `cargo test -p crossdb-probe --test golden -- --ignored write_golden_files` and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_probe::{Journal, RECORD_SIZE, RECORDS_START, encode_record, payload};
use crossdb_sys::{Create, DirectFile, FileIo, OpenOptions};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("golden")
        .join("probe-journal")
        .join("v1")
}

/// Recovery works on a copy, because it truncates torn tails in place.
fn recover_copy(name: &str) -> crossdb_probe::Recovery {
    let copy = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-probe-golden-{}-{name}",
        std::process::id()
    ));
    std::fs::copy(golden_dir().join(name), &copy).unwrap();
    let file = DirectFile::open(&copy, &OpenOptions::read_write()).unwrap();
    let (_, recovery) = Journal::recover(file).unwrap();
    std::fs::remove_file(&copy).unwrap();
    recovery
}

#[test]
fn version_1_golden_files_recover_exactly() {
    let empty = recover_copy("empty.journal");
    assert_eq!(
        (empty.records.len(), empty.generation, empty.truncated_bytes),
        (0, 0, 0)
    );

    let three = recover_copy("three-records.journal");
    assert_eq!(three.generation, 2);
    assert_eq!(three.truncated_bytes, 0);
    assert_eq!(three.records.len(), 3);
    for (i, record) in three.records.iter().enumerate() {
        assert_eq!(record.seq, i as u64);
        assert_eq!(record.payload, payload(i as u64));
    }

    let torn = recover_copy("torn-tail.journal");
    assert_eq!(torn.records.len(), 3);
    assert_eq!(torn.truncated_bytes, RECORD_SIZE + 20);
}

#[test]
#[ignore = "regenerates the golden files; run by hand only"]
fn write_golden_files() {
    let dir = golden_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let open = |name: &str| {
        DirectFile::open(
            &dir.join(name),
            &OpenOptions::read_write().create(Create::Truncate),
        )
        .unwrap()
    };

    Journal::create(open("empty.journal")).unwrap();

    let mut journal = Journal::create(open("three-records.journal")).unwrap();
    journal.append(&[payload(0), payload(1)]).unwrap();
    journal.append(&[payload(2)]).unwrap();

    let mut journal = Journal::create(open("torn-tail.journal")).unwrap();
    journal.append(&[payload(0), payload(1)]).unwrap();
    journal.append(&[payload(2)]).unwrap();
    let file = journal.into_inner();
    let end = RECORDS_START + 3 * RECORD_SIZE;
    file.write_all_at(&encode_record(3, &payload(3)), end)
        .unwrap();
    file.write_all_at(&[0xEE; 20], end + RECORD_SIZE).unwrap();
    file.sync_data().unwrap();
}
