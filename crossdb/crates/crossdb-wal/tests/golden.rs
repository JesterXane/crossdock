//! Golden files of `wal-segment/1` and `wal-control/1` (rule 14): every later reader must decode them to the examples
//! in [`crossdb_wal::golden`], and the writer must still write them byte for byte. To regenerate after an intentional
//! change of the *writer* (never of v1's bytes), run
//! `cargo test -p crossdb-wal --test golden -- --ignored write_golden_files` and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_prims::xxhash::xxh64;
use crossdb_wal::format::RecordBody;
use crossdb_wal::golden::{
    build_control, build_segments, control_examples, segments_example, summarize_control,
    summarize_segments,
};

fn dir(format: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("golden")
        .join(format)
        .join("v1")
}

fn read_segments() -> Vec<(String, Vec<u8>)> {
    let e = segments_example();
    build_segments(&e)
        .into_iter()
        .map(|(name, _)| {
            let bytes = std::fs::read(dir("wal-segment").join(&name)).unwrap();
            (name, bytes)
        })
        .collect()
}

#[test]
fn version_1_golden_files_decode_exactly_and_the_writer_still_writes_them() {
    let e = segments_example();
    let files = read_segments();
    assert_eq!(files.len(), 2);
    assert_eq!(summarize_segments(&files).unwrap(), e);
    assert_eq!(build_segments(&e), files);
    for (name, c) in control_examples() {
        let bytes = std::fs::read(dir("wal-control").join(name)).unwrap();
        assert_eq!(summarize_control(&bytes).unwrap(), c, "{name}");
        assert_eq!(build_control(&c), bytes, "{name}");
    }
}

#[test]
fn the_segment_example_covers_every_record_kind_and_row_operation_and_spans_two_segments() {
    let e = segments_example();
    let records: Vec<_> = e.batches.iter().flatten().collect();
    let mut kinds: Vec<_> = records.iter().map(|r| r.body.kind_name()).collect();
    kinds.sort();
    kinds.dedup();
    assert_eq!(kinds, ["abort", "change", "clr", "commit"]);
    let mut ops: Vec<_> = records
        .iter()
        .filter_map(|r| r.body.change())
        .map(|c| c.op.name())
        .collect();
    ops.sort();
    ops.dedup();
    assert_eq!(ops, ["delete", "format", "insert", "replace"]);
    let spanning = &e.batches[2][0];
    assert!(spanning.lsn < e.segment_size && spanning.lsn + spanning.len > e.segment_size);
    assert!(
        records
            .iter()
            .any(|r| matches!(r.body, RecordBody::Clr { undo_next: 0, .. }))
    );
}

#[test]
fn a_flipped_byte_in_the_second_segment_is_named_with_its_file_and_offset() {
    let mut files = read_segments();
    // The last batch starts at LSN 69632: byte 4096 of the second segment's log bytes, file offset 8192.
    files[1].1[8192 + 60] ^= 1; // the commit record's transaction ID
    let err = summarize_segments(&files).unwrap_err();
    assert_eq!(err.file, "crossdb.wal.0000000000010000");
    assert_eq!(err.offset, 8192);
    assert_eq!(err.error.field, "batch checksum");
}

#[test]
#[ignore = "regenerates the golden files; run by hand only"]
fn write_golden_files() {
    let write = |format: &str, files: Vec<(String, Vec<u8>)>| {
        let d = dir(format);
        std::fs::create_dir_all(&d).unwrap();
        let mut digests = String::new();
        for (name, bytes) in &files {
            std::fs::write(d.join(name), bytes).unwrap();
            digests.push_str(&format!(
                "{name} len={} xxh64={:016x}\n",
                bytes.len(),
                xxh64(bytes, 0)
            ));
        }
        std::fs::write(d.join("DIGESTS"), digests).unwrap();
    };
    write("wal-segment", build_segments(&segments_example()));
    write(
        "wal-control",
        control_examples()
            .into_iter()
            .map(|(name, c)| (name.to_string(), build_control(&c)))
            .collect(),
    );
}
