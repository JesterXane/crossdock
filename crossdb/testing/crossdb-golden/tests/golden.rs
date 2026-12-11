//! The golden corpus of every registered format version (rule 14; DB 10, JAM-737).
#![forbid(unsafe_code)]

use crossdb_golden::{
    GOLDEN, check_all, check_seq_pack_with, check_zigzag_with, registry, workspace_root,
};
use crossdb_prims::format::{CURRENT_EPOCH, EPOCHS, FORMATS, writable_version};

#[test]
fn every_registered_format_version_decodes_its_golden_files() {
    let outcomes = check_all(&workspace_root());
    assert_eq!(outcomes.len(), GOLDEN.len());
    let failures: Vec<String> = outcomes
        .iter()
        .filter_map(|o| o.result.as_ref().err().map(|e| format!("{}: {e}", o.name)))
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn the_rust_format_table_matches_the_registry() {
    let registered = registry(&workspace_root());
    // One entry per format: a format with several versions has several lines, not always adjacent.
    let mut ids: Vec<&str> = registered.iter().map(|r| r.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    let mut known: Vec<&str> = FORMATS.to_vec();
    known.sort_unstable();
    assert_eq!(
        known, ids,
        "crossdb-prims::format::FORMATS and formats.txt"
    );
    assert_eq!(EPOCHS.last().map(|e| e.number), Some(CURRENT_EPOCH));
    for r in &registered {
        let writable = writable_version(CURRENT_EPOCH, &r.id);
        assert!(
            writable.is_some_and(|v| u32::from(v) >= r.version),
            "{}/{} is not writable in epoch {CURRENT_EPOCH}",
            r.id,
            r.version
        );
    }
}

/// An incompatible decoder change fails with the file, the byte offset and the field.
#[test]
fn a_broken_seq_pack_decoder_names_file_offset_and_field() {
    fn off_by_one(
        bytes: &[u8],
        width: u32,
        out: &mut [u64],
    ) -> Result<(), crossdb_prims::bitpack::PackError> {
        crossdb_prims::bitpack::seq::unpack(bytes, width, out)?;
        if width == 5 {
            out[7] ^= 1; // flips the low bit of value 7 of the W=5 run
        }
        Ok(())
    }
    let dir = workspace_root().join("crates/crossdb-prims/golden/seq-pack/v1");
    let e = check_seq_pack_with(&dir, off_by_one).unwrap_err();
    assert_eq!(
        e.file,
        "crates/crossdb-prims/golden/seq-pack/v1/seq-pack.bin"
    );
    assert_eq!(e.field, "run W=5 value 7");
    let run_start: usize = (0..5)
        .map(|w| crossdb_prims::bitpack::seq::packed_len(1000, w))
        .sum();
    assert_eq!(e.offset, (run_start + 7 * 5 / 8) as u64);
    assert!(
        e.to_string().starts_with(&format!(
            "{}: offset {} (run W=5 value 7): ",
            e.file, e.offset
        )),
        "{e}"
    );
}

#[test]
fn a_broken_zigzag_decoder_names_file_offset_and_field() {
    fn wrong(u: u64) -> i64 {
        if u == 3 {
            2
        } else {
            crossdb_prims::varint::zigzag_decode(u)
        }
    }
    let dir = workspace_root().join("crates/crossdb-prims/golden/zigzag/v1");
    let e = check_zigzag_with(&dir, wrong).unwrap_err();
    assert_eq!(e.file, "crates/crossdb-prims/golden/zigzag/v1/zigzag.txt");
    assert_eq!(e.field, "value -2");
    let text = std::fs::read_to_string(dir.join("zigzag.txt")).unwrap();
    let line_start = text.find("\n-2 ").unwrap() + 1;
    assert_eq!(e.offset, line_start as u64);
}

#[test]
fn a_changed_golden_file_fails_its_digest() {
    let src = workspace_root().join("crates/crossdb-prims/golden/zigzag/v1");
    let dir = std::env::temp_dir().join(format!("crossdb-golden-digest-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for f in ["zigzag.txt", "DIGESTS"] {
        std::fs::copy(src.join(f), dir.join(f)).unwrap();
    }
    let mut bytes = std::fs::read(dir.join("zigzag.txt")).unwrap();
    bytes[0] ^= 1;
    std::fs::write(dir.join("zigzag.txt"), bytes).unwrap();
    let e = crossdb_golden::check_digests(&dir).unwrap_err();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(e.field, "zigzag.txt");
    assert!(e.message.contains("DIGESTS says"), "{e}");
}

/// Why `DIGESTS` uses XXH64 (wiki: CrossDB-Storage-Format, "Golden files"): a block that ends with its own CRC32C
/// (little-endian) leaves the CRC register in the same state whatever its contents, so a whole-file CRC32C over such
/// blocks is the same for every file of the same block lengths. XXH64 tells them apart.
#[test]
fn a_whole_file_crc32c_cannot_see_changes_to_self_checksummed_blocks() {
    let block = |seed: u8| {
        let mut b: Vec<u8> = (0..60u8)
            .map(|i| i.wrapping_mul(31).wrapping_add(seed))
            .collect();
        let crc = crossdb_prims::crc32c::crc32c(&b);
        b.extend_from_slice(&crc.to_le_bytes());
        b
    };
    let file = |a: u8, b: u8| [block(a), block(b)].concat();
    let (one, two) = (file(1, 2), file(7, 9));
    assert_ne!(one, two);
    assert_eq!(
        crossdb_prims::crc32c::crc32c(&one),
        crossdb_prims::crc32c::crc32c(&two)
    );
    assert_ne!(
        crossdb_prims::xxhash::xxh64(&one, 0),
        crossdb_prims::xxhash::xxh64(&two, 0)
    );
}
