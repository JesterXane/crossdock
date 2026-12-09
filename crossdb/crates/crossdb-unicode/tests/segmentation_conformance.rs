//! UAX 29 conformance: every line of the Unicode 18.0.0 `GraphemeBreakTest.txt`, `WordBreakTest.txt` and
//! `SentenceBreakTest.txt` (crossdb/data/unicode/18.0.0/ucd/auxiliary/).
//!
//! Each test line lists code points separated by `÷` (a boundary) or `×` (no boundary), from the start to the end of
//! the text. The test passes when our boundaries equal the `÷` positions exactly.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_unicode::segment;

fn data(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/unicode")
        .join(crossdb_unicode::UNICODE_VERSION)
        .join("ucd/auxiliary")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

/// Runs one test file; returns the number of lines checked.
fn run(name: &str, boundaries: fn(&str) -> Vec<usize>) -> usize {
    let text = data(name);
    let mut checked = 0;
    let mut failures = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let body = line.split('#').next().unwrap_or("").trim();
        if body.is_empty() {
            continue;
        }
        let mut s = String::new();
        let mut expected = Vec::new();
        for token in body.split_whitespace() {
            match token {
                "÷" => expected.push(s.len()),
                "×" => {}
                hex => {
                    let cp = u32::from_str_radix(hex, 16)
                        .unwrap_or_else(|e| panic!("{name}:{}: {hex}: {e}", n + 1));
                    s.push(
                        char::from_u32(cp)
                            .unwrap_or_else(|| panic!("{name}:{}: {hex} is not a scalar", n + 1)),
                    );
                }
            }
        }
        let actual = boundaries(&s);
        if actual != expected {
            failures.push(format!(
                "{name}:{}: {body}\n    expected {expected:?}, got {actual:?}",
                n + 1
            ));
        }
        checked += 1;
    }
    assert!(
        failures.is_empty(),
        "{} of {checked} lines fail:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(checked > 0, "{name} has no test lines");
    checked
}

#[test]
fn grapheme_break_test() {
    let n = run("GraphemeBreakTest.txt", segment::grapheme_boundaries);
    println!("GraphemeBreakTest.txt: {n} lines pass");
}

#[test]
fn word_break_test() {
    let n = run("WordBreakTest.txt", segment::word_boundaries);
    println!("WordBreakTest.txt: {n} lines pass");
}

#[test]
fn sentence_break_test() {
    let n = run("SentenceBreakTest.txt", segment::sentence_boundaries);
    println!("SentenceBreakTest.txt: {n} lines pass");
}
