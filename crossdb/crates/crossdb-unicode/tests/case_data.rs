//! Checks case folding and the context-free case mappings against the UCD files directly, for every code point
//! they list: `CaseFolding.txt` (status C, F, S, T) and the simple mappings of `UnicodeData.txt`.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_unicode::case::{self, CaseLanguage, FoldMode, FoldOptions};

fn ucd(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/unicode")
        .join(crossdb_unicode::UNICODE_VERSION)
        .join("ucd")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "reading {}: {e} (LFS files need `git lfs pull`)",
            path.display()
        )
    })
}

fn chars(field: &str) -> String {
    field
        .split_whitespace()
        .map(|h| char::from_u32(u32::from_str_radix(h, 16).unwrap()).unwrap())
        .collect()
}

#[test]
fn case_folding_txt() {
    let full = FoldOptions {
        mode: FoldMode::Full,
        turkic: false,
    };
    let simple = FoldOptions {
        mode: FoldMode::Simple,
        turkic: false,
    };
    let turkic = FoldOptions {
        mode: FoldMode::Full,
        turkic: true,
    };
    let text = ucd("CaseFolding.txt");
    let mut checked = 0;
    let mut has_f = std::collections::HashSet::new();
    for line in text.lines() {
        let f: Vec<&str> = line
            .split('#')
            .next()
            .unwrap()
            .split(';')
            .map(str::trim)
            .collect();
        if f.len() >= 3 && f[1] == "F" {
            has_f.insert(f[0].to_string());
        }
    }
    for line in text.lines() {
        let f: Vec<&str> = line
            .split('#')
            .next()
            .unwrap()
            .split(';')
            .map(str::trim)
            .collect();
        if f.len() < 3 {
            continue;
        }
        let source = chars(f[0]);
        let mapping = chars(f[2]);
        match f[1] {
            "C" => {
                assert_eq!(
                    case::fold(&source, simple),
                    mapping,
                    "simple fold of {}",
                    f[0]
                );
                if !has_f.contains(f[0]) {
                    assert_eq!(case::fold(&source, full), mapping, "full fold of {}", f[0]);
                }
            }
            "F" => assert_eq!(case::fold(&source, full), mapping, "full fold of {}", f[0]),
            "S" => assert_eq!(
                case::fold(&source, simple),
                mapping,
                "simple fold of {}",
                f[0]
            ),
            "T" => assert_eq!(
                case::fold(&source, turkic),
                mapping,
                "Turkic fold of {}",
                f[0]
            ),
            other => panic!("unknown status {other}"),
        }
        checked += 1;
    }
    assert!(checked > 1400, "only {checked} CaseFolding.txt lines");
}

#[test]
fn simple_mappings_of_unicode_data() {
    let special = ucd("SpecialCasing.txt");
    let special_codes: std::collections::HashSet<String> = special
        .lines()
        .filter_map(|l| {
            let body = l.split('#').next().unwrap().trim();
            (!body.is_empty()).then(|| body.split(';').next().unwrap().trim().to_string())
        })
        .collect();
    let mut checked = 0;
    for line in ucd("UnicodeData.txt").lines() {
        let f: Vec<&str> = line.split(';').collect();
        // Characters in SpecialCasing.txt have full mappings that replace the simple ones.
        if special_codes.contains(f[0]) || f[1].ends_with("First>") || f[1].ends_with("Last>") {
            continue;
        }
        let c = chars(f[0]);
        let or_self = |field: &str| {
            if field.is_empty() {
                c.clone()
            } else {
                chars(field)
            }
        };
        let d = CaseLanguage::Default;
        assert_eq!(
            case::to_uppercase(&c, d),
            or_self(f[12]),
            "upper of {}",
            f[0]
        );
        assert_eq!(
            case::to_lowercase(&c, d),
            or_self(f[13]),
            "lower of {}",
            f[0]
        );
        // An empty titlecase field means the uppercase mapping (UAX 44, section 5.3).
        let title = if f[14].is_empty() {
            or_self(f[12])
        } else {
            chars(f[14])
        };
        // to_titlecase titlecases the first cased character of a word; a non-cased character is left as is.
        let first = c.chars().next().unwrap();
        if crossdb_unicode::generated::props::CASED
            .iter()
            .any(|&(lo, hi)| (lo..=hi).contains(&(first as u32)))
        {
            assert_eq!(case::to_titlecase(&c, d), title, "title of {}", f[0]);
        }
        checked += 1;
    }
    assert!(checked > 30_000, "only {checked} UnicodeData.txt lines");
}
