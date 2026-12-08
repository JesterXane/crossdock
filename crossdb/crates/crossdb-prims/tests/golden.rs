//! Rule 14 for `seq-pack/1` (DB 4, JAM-731). `golden/seq-pack/v1/seq-pack.bin` holds 65 runs, one per width 0 to 64,
//! each of 1000 values: value `j` of width `w` is output `j` of SplitMix64 seeded with `w`, masked to `w` bits
//! (wiki: CrossDB-Storage-Format). Every tier must unpack each run to those values, and the packer must reproduce
//! the file byte for byte.
//!
//! The file is written only when it is missing and `CROSSDB_WRITE_GOLDEN=1` is set; an existing file is never
//! overwritten. The FastLanes golden files are checked by the unit tests in `src/bitpack/fastlanes.rs`.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_prims::bitpack::seq;
use crossdb_prims::simd::Tier;

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden/seq-pack/v1/seq-pack.bin")
}

fn golden() -> Vec<u8> {
    let path = path();
    if !path.exists() {
        assert!(
            std::env::var("CROSSDB_WRITE_GOLDEN").as_deref() == Ok("1"),
            "{} is missing; run with CROSSDB_WRITE_GOLDEN=1 to create it",
            path.display()
        );
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, seq::golden_file()).unwrap();
    }
    std::fs::read(&path).unwrap()
}

#[test]
#[cfg_attr(miri, ignore = "Miri cannot read files")]
fn version_1_golden_runs_unpack_on_every_tier_and_are_reproduced() {
    let bytes = golden();
    let total: usize = (0..=64).map(|w| seq::packed_len(1000, w)).sum();
    assert_eq!(
        bytes.len(),
        total,
        "the file is the 65 runs and nothing else"
    );
    let mut at = 0;
    for width in 0..=64u32 {
        let run = &bytes[at..at + seq::packed_len(1000, width)];
        at += run.len();
        let want = seq::golden_values(width);
        for tier in Tier::available() {
            let mut out = vec![0u64; 1000];
            seq::unpack_with(tier, run, width, &mut out)
                .unwrap()
                .unwrap();
            assert_eq!(out, want, "width {width} tier {tier}");
        }
    }
    assert!(
        bytes == seq::golden_file(),
        "the packer no longer reproduces the version 1 golden file"
    );
}

/// The values of the `zigzag/1` golden file, in order (wiki: CrossDB-Storage-Format, "zigzag/1").
fn zigzag_values() -> Vec<i64> {
    let mut v: Vec<i64> = (-64..=64).collect();
    for k in 1..=62u32 {
        let p = 1i64 << k;
        v.extend([p - 1, p, -p, -p - 1]);
    }
    v.extend([i64::MAX, i64::MIN]);
    v
}

fn zigzag_file() -> String {
    zigzag_values()
        .into_iter()
        .map(|n| format!("{n} {:016x}\n", crossdb_prims::varint::zigzag_encode(n)))
        .collect()
}

/// Rule 14 for `zigzag/1` (DB 10, JAM-737): every line's value encodes to its hex and decodes back, and the
/// encoder reproduces the file byte for byte.
#[test]
#[cfg_attr(miri, ignore = "Miri cannot read files")]
fn version_1_zigzag_golden_file_decodes_and_is_reproduced() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden/zigzag/v1/zigzag.txt");
    if !path.exists() {
        assert!(
            std::env::var("CROSSDB_WRITE_GOLDEN").as_deref() == Ok("1"),
            "{} is missing; run with CROSSDB_WRITE_GOLDEN=1 to create it",
            path.display()
        );
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, zigzag_file()).unwrap();
    }
    let text = std::fs::read_to_string(&path).unwrap();
    for (i, line) in text.lines().enumerate() {
        let (n, u) = line.split_once(' ').expect("`<n> <u>`");
        let n: i64 = n.parse().unwrap();
        let u = u64::from_str_radix(u, 16).unwrap();
        assert_eq!(crossdb_prims::varint::zigzag_encode(n), u, "line {}", i + 1);
        assert_eq!(crossdb_prims::varint::zigzag_decode(u), n, "line {}", i + 1);
    }
    assert!(
        text == zigzag_file(),
        "the encoder no longer reproduces the zigzag/1 golden file"
    );
}
