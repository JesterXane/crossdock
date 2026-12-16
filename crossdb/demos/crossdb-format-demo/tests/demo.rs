//! The three parts of the DB 10 demo behave as the demo says.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_format_demo::{EDITED, broken_decoder, corpus, edited_golden_file};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn part_1_every_format_passes_and_is_counted() {
    let (outcomes, stats) = corpus(&root());
    assert_eq!(outcomes.len(), 51); // 14 at DB 10, then lock-holder/1 (DB 17a), crossql-corpus/1 (DB 167), row-record/1 and row-key/1 (DB 23), quarantine-log/1 and otlp-file/1 (DB 11), page-row/1, data-file/1 and doublewrite/1 (DB 13), uca-sortkey/1 (DB 24), wal-segment/1 and wal-control/1 (DB 16), wal-segment/2 and wal-control/2 (DB 17), spill/1 (DB 14), crossdb-ir-text/1 (DB 37), version-record/1 (DB 28), page-btree/1, page-alloc/1, wal-segment/3, page-locator/1, page-anchor/1, version-record/2, lz4-block/1, doc-binary/1, row-record/2, page-doc/1, row-key/2 and page-csr/1 (DB 18), crossdb-plan/1 (DB 46), crossql-corpus/2 and c-abi/1 (DB 27), crossdb-ir-text/2 and exec-spill/1 (DB 41), crossdb-plan/2 (DB 42), crossdb-plan/3 (DB 18), crossdb-plan/4 (JAM-1057)
    assert!(outcomes.iter().all(|o| o.result.is_ok()), "{outcomes:#?}");
    let seq = stats
        .iter()
        .find(|s| s.format == "seq-pack" && s.version == 1)
        .unwrap();
    assert!(seq.reads >= 1);
}

#[test]
fn part_2_names_file_offset_and_field() {
    let e = broken_decoder(&root()).unwrap_err();
    assert_eq!(
        e.file,
        "crates/crossdb-prims/golden/seq-pack/v1/seq-pack.bin"
    );
    assert_eq!(e.field, "run W=5 value 7");
}

#[test]
fn part_3_the_gate_rejects_the_edit_and_leaves_the_checkout_alone() {
    let before = std::fs::read(root().join(EDITED)).unwrap();
    let edit = edited_golden_file(&root()).unwrap();
    assert_eq!((edit.offset, edit.old, edit.new), (19, b'f', b'e'));
    assert!(!edit.report.is_clean());
    let text: Vec<String> = edit.report.findings.iter().map(|f| f.to_string()).collect();
    assert!(
        text.iter()
            .any(|f| f.contains("a committed golden file was changed")),
        "{text:#?}"
    );
    assert_eq!(std::fs::read(root().join(EDITED)).unwrap(), before);
}
