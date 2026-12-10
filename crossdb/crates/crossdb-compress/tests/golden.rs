//! Golden files of the twelve compression formats (rule 14; wiki: CrossDB-Storage-Format, "Compression formats",
//! "Golden files"). Each `golden/<id>/v1/<type>.bin` must decode to its seeded input, and the encoder must
//! reproduce it byte for byte. crossdb-golden runs the same check for every registered format.
//!
//! Files and `DIGESTS` are written only when missing and `CROSSDB_WRITE_GOLDEN=1` is set; an existing file is never
//! overwritten.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_compress::block::{self, FORMATS, golden_blocks};

#[test]
#[cfg_attr(miri, ignore = "Miri cannot read files")]
fn every_golden_block_decodes_to_its_input_and_is_reproduced() {
    let write = std::env::var("CROSSDB_WRITE_GOLDEN").as_deref() == Ok("1");
    for id in FORMATS {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("golden/{id}/v1"));
        let blocks = golden_blocks(id).unwrap();
        let digests = dir.join("DIGESTS");
        if !digests.exists() {
            assert!(
                write,
                "{} is missing; run with CROSSDB_WRITE_GOLDEN=1 to create it",
                digests.display()
            );
            std::fs::create_dir_all(&dir).unwrap();
            let mut text = String::new();
            for b in &blocks {
                let path = dir.join(&b.file);
                assert!(
                    !path.exists(),
                    "{} exists without a DIGESTS line",
                    path.display()
                );
                std::fs::write(&path, &b.bytes).unwrap();
                text += &format!(
                    "{} len={} xxh64={:016x}\n",
                    b.file,
                    b.bytes.len(),
                    crossdb_prims::xxhash::xxh64(&b.bytes, 0)
                );
            }
            std::fs::write(&digests, text).unwrap();
        }
        for b in blocks {
            let bytes = std::fs::read(dir.join(&b.file)).unwrap();
            let back = block::decode(&bytes, 0, u64::MAX)
                .unwrap_or_else(|e| panic!("{id}/{}: {e}", b.file));
            assert!(
                back.same_bits(&b.input),
                "{id}/{} decodes to its input",
                b.file
            );
            assert!(
                bytes == b.bytes,
                "the encoder no longer reproduces {id}/{}",
                b.file
            );
        }
    }
}
