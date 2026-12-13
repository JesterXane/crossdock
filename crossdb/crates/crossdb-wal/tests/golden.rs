//! Golden files of `wal-segment/1` to `/3` and `wal-control/1` and `/2` (rule 14): every later reader must decode them to the examples
//! in [`crossdb_wal::golden`], and the writer must still write them byte for byte. To regenerate after an intentional
//! change of the *writer* (never of a committed version's bytes), run
//! `cargo test -p crossdb-wal --test golden -- --ignored write_golden_files` and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_prims::xxhash::xxh64;
use crossdb_wal::format::{Control, RecordBody};
use crossdb_wal::golden::{
    SegmentsExample, build_control, build_segments, control_examples, control_examples_v2,
    segments_example, segments_example_v2, segments_example_v3, summarize_control,
    summarize_segments,
};

fn dir(format: &str, version: u16) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("golden")
        .join(format)
        .join(format!("v{version}"))
}

fn example(version: u16) -> SegmentsExample {
    match version {
        1 => segments_example(),
        2 => segments_example_v2(),
        _ => segments_example_v3(),
    }
}

fn controls(version: u16) -> Vec<(&'static str, Control)> {
    if version == 1 {
        control_examples()
    } else {
        control_examples_v2()
    }
}

fn read_segments(version: u16) -> Vec<(String, Vec<u8>)> {
    build_segments(&example(version))
        .into_iter()
        .map(|(name, _)| {
            let bytes = std::fs::read(dir("wal-segment", version).join(&name)).unwrap();
            (name, bytes)
        })
        .collect()
}

#[test]
fn every_version_s_golden_files_decode_exactly_and_the_writer_still_writes_them() {
    for version in [1, 2, 3] {
        let e = example(version);
        let files = read_segments(version);
        assert_eq!(files.len(), 2);
        assert_eq!(summarize_segments(&files).unwrap(), e, "v{version}");
        assert_eq!(build_segments(&e), files, "v{version}");
        if version == 3 {
            // `wal-control` has no version 3.
            continue;
        }
        for (name, c) in controls(version) {
            let bytes = std::fs::read(dir("wal-control", version).join(name)).unwrap();
            assert_eq!(summarize_control(&bytes).unwrap(), c, "v{version} {name}");
            assert_eq!(build_control(&c, version), bytes, "v{version} {name}");
        }
    }
}

#[test]
fn the_version_2_example_holds_both_checkpoints_and_the_control_file_names_the_second() {
    let e = segments_example_v2();
    let checkpoints: Vec<_> = e
        .batches
        .iter()
        .flatten()
        .filter_map(|r| match &r.body {
            RecordBody::Checkpoint(c) => Some((r.lsn, c)),
            _ => None,
        })
        .collect();
    assert_eq!(checkpoints.len(), 2);
    assert!(checkpoints[0].1.txns.is_empty() && checkpoints[0].1.pages.is_empty());
    let (lsn, c) = checkpoints[1];
    assert_eq!(c.txns.len(), 2);
    assert_ne!(
        c.txns[0].undo_next, c.txns[0].last_lsn,
        "one is rolling back"
    );
    assert_eq!(c.pages.len(), 2);
    assert_eq!(control_examples_v2()[1].1.checkpoint, lsn);
    let spanning = &e.batches[2][0];
    assert!(spanning.lsn < e.segment_size && spanning.lsn + spanning.len > e.segment_size);
}

#[test]
fn a_version_1_segment_s_header_rejects_a_checkpoint_record() {
    // The v2 example's bytes under a v1 header: the checkpoint record at the end of batch 1 is refused.
    let mut e = segments_example_v2();
    e.version = 1;
    let err = summarize_segments(&build_segments(&e)).unwrap_err();
    assert_eq!(err.error.field, "record kind");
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
fn the_version_3_example_covers_every_btree_and_alloc_operation_in_records_and_a_clr() {
    let e = segments_example_v3();
    let v2: Vec<_> = segments_example_v2().batches.concat();
    let all: Vec<_> = e.batches.concat();
    assert_eq!(
        &all[..v2.len()],
        &v2[..],
        "version 2's records come first, unchanged"
    );
    let btree: Vec<_> = all[v2.len()..]
        .iter()
        .filter_map(|r| r.body.change())
        .filter(|c| c.op.page_type() == 7)
        .map(|c| c.op.name())
        .collect();
    assert_eq!(
        btree,
        [
            "format",
            "insert",
            "insert",
            "replace",
            "delete",
            "rewrite",
            "rewrite",
            "append delta",
            "append delta",
            "remove delta"
        ]
    );
    let alloc: Vec<_> = all[v2.len()..]
        .iter()
        .filter_map(|r| r.body.change())
        .filter(|c| c.op.page_type() == 10)
        .map(|c| (c.op.name(), c.slot))
        .collect();
    assert_eq!(alloc, [("format", 0), ("set", 1), ("set", 2), ("clear", 2)]);
    assert!(matches!(
        all.last().map(|r| &r.body),
        Some(RecordBody::Commit)
    ));
}

/// A `BTREE` change in a version 2 segment is refused: the version 3 files, relabelled as version 2, do not decode.
#[test]
fn a_btree_change_in_a_version_2_segment_is_refused() {
    let mut e = segments_example_v3();
    e.version = 2;
    let files = build_segments(&e);
    let err = summarize_segments(&files).unwrap_err();
    assert_eq!(err.error.field, "page type");
}

#[test]
fn a_flipped_byte_in_the_second_segment_is_named_with_its_file_and_offset() {
    let mut files = read_segments(1);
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
    let write = |format: &str, version: u16, files: Vec<(String, Vec<u8>)>| {
        let d = dir(format, version);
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
    // Versions 1 and 2 are committed and never rewritten: only a missing version 3 is written here.
    if !dir("wal-segment", 3).exists() {
        write("wal-segment", 3, build_segments(&segments_example_v3()));
    }
}
