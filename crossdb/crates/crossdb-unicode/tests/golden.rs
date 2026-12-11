//! Golden files of the `uca-sortkey/1` format (rule 14; wiki CrossDB-Sort-Key-Format, "Golden files").
//!
//! `golden/uca-sortkey/v1/` holds one file per collation tested. Each data line is a text, as its code points in hex
//! separated by spaces, then `;`, then its sort key in hex. The test rebuilds every key and fails on any difference.
//! `CROSSDB_UNICODE_WRITE_GOLDEN=1` rewrites the files and `DIGESTS`; that is done once, when the format is created.

#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_prims::xxhash::xxh64;
use crossdb_unicode::collation::Collation;

/// The collations, with the file each is written to.
const COLLATIONS: &[(&str, &str)] = &[
    ("und", "und.txt"),
    (
        "und-u-co-ducet-ka-shifted-ks-identic",
        "ducet-shifted-identical.txt",
    ),
    ("und-u-ks-level1-kc", "und-primary-caselevel.txt"),
    ("und-u-kf-upper", "und-upper-first.txt"),
    ("und-u-kn", "und-numeric.txt"),
    ("sv", "sv.txt"),
    ("de-u-co-phonebk", "de-phonebook.txt"),
    ("cs", "cs.txt"),
    ("da", "da.txt"),
    ("tr", "tr.txt"),
    ("Latin1_General_CI_AS", "sql-ci-as.txt"),
    ("Latin1_General_CS_AI", "sql-cs-ai.txt"),
    ("Latin1_General_CS_AS_KS_WS_VSS", "sql-cs-as-ks-ws-vss.txt"),
];

/// Texts that exercise each part of the format: every level, contractions, expansions, implicit weights, numbers,
/// case, width, kana, variation selectors, long common runs and U+FFFE.
const TEXTS: &[&str] = &[
    "",
    "a",
    "A",
    "ab",
    "Résumé",
    "resume",
    "co-op",
    "coop",
    "ch",
    "CH",
    "Ch",
    "chata",
    "\u{E4}",
    "a\u{308}",
    "Mueller",
    "M\u{FC}ller",
    "\u{E5}ngstr\u{F6}m",
    "aa",
    "Aa",
    "\u{131}",
    "I\u{307}",
    "\u{FF21}",
    "\u{3042}",
    "\u{30A2}",
    "\u{4E00}",
    "\u{20000}",
    "\u{17000}",
    "\u{E0000}",
    "\u{845B}\u{E0100}",
    "A-21",
    "A-123",
    "007",
    "a\u{FFFE}b",
    "\u{FFFF}",
    "\u{FFFD}",
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\u{301}",
    "\u{1D15E}",
    "\u{2F00}",
    "x\u{323}\u{307}",
];

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("golden")
        .join("uca-sortkey")
        .join("v1")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn file_text(name: &str) -> String {
    let c = Collation::resolve(name).unwrap();
    let mut out = format!(
        "# uca-sortkey/1 golden file: collation {name} (wiki CrossDB-Sort-Key-Format).\n\
         # <code points in hex>;<sort key in hex>\n"
    );
    for t in TEXTS {
        let cps: Vec<String> = t.chars().map(|ch| format!("{:04X}", ch as u32)).collect();
        let key = c.sort_key(t).unwrap();
        out.push_str(&format!("{};{}\n", cps.join(" "), hex(&key)));
    }
    out
}

#[test]
fn uca_sortkey_golden_files() {
    let d = dir();
    if std::env::var_os("CROSSDB_UNICODE_WRITE_GOLDEN").is_some() {
        std::fs::create_dir_all(&d).unwrap();
        let mut digests = String::new();
        for &(name, file) in COLLATIONS {
            let text = file_text(name);
            std::fs::write(d.join(file), &text).unwrap();
            digests.push_str(&format!(
                "{file} len={} xxh64={:016x}\n",
                text.len(),
                xxh64(text.as_bytes(), 0)
            ));
        }
        std::fs::write(d.join("DIGESTS"), digests).unwrap();
    }
    for &(name, file) in COLLATIONS {
        let committed = std::fs::read_to_string(d.join(file)).unwrap();
        assert_eq!(
            committed,
            file_text(name),
            "uca-sortkey/1 no longer produces {file}"
        );
        for line in committed.lines().filter(|l| !l.starts_with('#')) {
            let key = line.split_once(';').unwrap().1;
            assert!(
                !key.as_bytes().chunks(2).any(|b| b == b"00"),
                "{file}: a zero byte in {line}"
            );
        }
    }
}
