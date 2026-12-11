//! UTS 10's conformance tests (section "Conformance Tests", `CollationTest_*.txt`) and CLDR's root versions
//! (`CollationTest_CLDR_*.txt`, UTS 35 Part 5, "Root Data Files"), from the pinned data in `crossdb/data/`.
//!
//! Each line is a string, and the lines are in collation order: the sort key of a line is not less than the
//! previous line's. The collations use strength identical, so the keys end with the identical level (the NFD code
//! points, UTS 10 S3.10), which breaks ties as the files' order assumes.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::path::PathBuf;

use crossdb_unicode::collation::Collation;

fn data(rel: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../data")
        .join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn run(rel: &str, name: &str) {
    let collation = Collation::resolve(name).unwrap();
    let text = data(rel);
    let mut prev: Option<(Vec<u32>, Vec<u8>, usize)> = None;
    let mut failures = Vec::new();
    let mut lines = 0;
    for (n, line) in text.lines().enumerate() {
        let body = line.split(';').next().unwrap_or("").trim();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        lines += 1;
        let cps: Vec<u32> = body
            .split_whitespace()
            .map(|h| u32::from_str_radix(h, 16).unwrap())
            .collect();
        let key = collation.sort_key_of_code_points(&cps);
        if let Some((_, pkey, pn)) = &prev {
            let order = pkey.cmp(&key);
            if order == Ordering::Greater {
                failures.push(format!(
                    "line {} > line {}:\n  {}\n  {pkey:02X?}\n  {}\n  {key:02X?}",
                    pn + 1,
                    n + 1,
                    text.lines().nth(*pn).unwrap_or(""),
                    line
                ));
            }
        }
        prev = Some((cps, key, n));
    }
    assert!(lines > 100_000, "{rel}: only {lines} lines");
    assert!(
        failures.is_empty(),
        "{rel} with {name}: {} of {lines} lines out of order; first:\n{}",
        failures.len(),
        failures
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn ducet_non_ignorable() {
    run(
        "unicode/18.0.0/uca/CollationTest_NON_IGNORABLE.txt",
        "und-u-co-ducet-ks-identic",
    );
}

#[test]
fn ducet_shifted() {
    run(
        "unicode/18.0.0/uca/CollationTest_SHIFTED.txt",
        "und-u-co-ducet-ka-shifted-ks-identic",
    );
}

#[test]
fn cldr_root_non_ignorable() {
    run(
        "cldr/49/common/uca/CollationTest_CLDR_NON_IGNORABLE.txt",
        "und-u-ks-identic",
    );
}

#[test]
fn cldr_root_shifted() {
    run(
        "cldr/49/common/uca/CollationTest_CLDR_SHIFTED.txt",
        "und-u-ka-shifted-ks-identic",
    );
}
