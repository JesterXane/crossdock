//! UAX 15 conformance: every line of the Unicode 18.0.0 `NormalizationTest.txt` (crossdb/data/unicode/18.0.0/ucd/).
//!
//! Each line has five columns c1..c5. The file's header states the invariants checked here:
//! - NFC: c2 == toNFC(c1) == toNFC(c2) == toNFC(c3), and c4 == toNFC(c4) == toNFC(c5);
//! - NFD: c3 == toNFD(c1) == toNFD(c2) == toNFD(c3), and c5 == toNFD(c4) == toNFD(c5);
//! - NFKC: c4 == toNFKC(c1) == ... == toNFKC(c5);
//! - NFKD: c5 == toNFKD(c1) == ... == toNFKD(c5);
//! - every code point X that is not in column 1 of part 1 is unchanged by all four forms.
#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::path::PathBuf;

use crossdb_unicode::normalize::{Form, normalize};

fn data() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/unicode")
        .join(crossdb_unicode::UNICODE_VERSION)
        .join("ucd/NormalizationTest.txt");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

fn field(s: &str) -> String {
    s.split_whitespace()
        .map(|h| char::from_u32(u32::from_str_radix(h, 16).expect("hex")).expect("scalar"))
        .collect()
}

#[test]
fn every_line_of_normalization_test() {
    let text = data();
    let mut part = "";
    let mut part1: HashSet<u32> = HashSet::new();
    let mut lines = 0;
    let mut failures = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let body = line.split('#').next().unwrap_or("").trim();
        if body.is_empty() {
            continue;
        }
        if let Some(p) = body.strip_prefix('@') {
            part = if p.starts_with("Part1") { "1" } else { "" };
            continue;
        }
        let c: Vec<String> = body.split(';').take(5).map(field).collect();
        assert_eq!(c.len(), 5, "line {}", n + 1);
        if part == "1" {
            part1.insert(c[0].chars().next().expect("one code point") as u32);
        }
        let checks: [(Form, usize, &[usize]); 6] = [
            (Form::Nfc, 1, &[0, 1, 2]),
            (Form::Nfc, 3, &[3, 4]),
            (Form::Nfd, 2, &[0, 1, 2]),
            (Form::Nfd, 4, &[3, 4]),
            (Form::Nfkc, 3, &[0, 1, 2, 3, 4]),
            (Form::Nfkd, 4, &[0, 1, 2, 3, 4]),
        ];
        for (form, want, from) in checks {
            for &i in from {
                if normalize(&c[i], form) != c[want] {
                    failures.push(format!(
                        "line {}: {form:?}(c{}) != c{}",
                        n + 1,
                        i + 1,
                        want + 1
                    ));
                }
            }
        }
        lines += 1;
    }
    for cp in (0..=0x10FFFF).filter(|cp| !part1.contains(cp)) {
        let Some(c) = char::from_u32(cp) else {
            continue;
        };
        let s = c.to_string();
        for form in [Form::Nfc, Form::Nfd, Form::Nfkc, Form::Nfkd] {
            if normalize(&s, form) != s {
                failures.push(format!(
                    "U+{cp:04X} is not in part 1 but {form:?} changes it"
                ));
            }
        }
    }
    assert!(lines > 18_000, "only {lines} lines read");
    assert!(
        failures.is_empty(),
        "{} failures, first: {:?}",
        failures.len(),
        &failures[..failures.len().min(10)]
    );
}
