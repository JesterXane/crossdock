//! The golden file of `doc-binary/1` (rule 14; DB 18 decisions 43 and 190). The cases below are the source of the
//! file; the committed file must equal what the encoder produces for them, and every vector must check both ways.
//!
//! The file is written once, when the format version is created: `CROSSDB_TYPES_WRITE_GOLDEN=1 cargo test -p
//! crossdb-types --test doc_binary_golden`. Formats are forever (rule 14): after a version ships, its files never
//! change, so a failure here means the encoder changed, not the file.
#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::path::PathBuf;

use crossdb_prims::xxhash::xxh64;
use crossdb_types::docbin;
use crossdb_types::document::Document;

/// (name, JSON text).
const DOCS: &[(&str, &str)] = &[
    ("null", "null"),
    ("false", "false"),
    ("true", "true"),
    ("zero", "-0.0e5"),
    ("number", "-12.50e3"),
    (
        "long-number",
        "123456789012345678901234567890.000000000000000000001",
    ),
    ("string", "\"h\\u00e9llo \\ud83d\\ude00\""),
    ("empty-string", "\"\""),
    ("empty-array", "[]"),
    ("empty-object", "{}"),
    ("array", "[1, \"two\", null, [true, false]]"),
    (
        "object",
        "{\"b\": 1, \"a\": 2, \"\": 0, \"abcd\": \"x\", \"abcde\": [true], \"abce\": {}}",
    ),
    (
        "order",
        "{\"id\": 7, \"lines\": [{\"sku\": \"A1\", \"qty\": 2}, {\"sku\": \"B2\", \"qty\": 10}], \"partner\": \"P-001\"}",
    ),
    ("repeated-name", "{\"a\": 1, \"a\": 2}"),
];

const HEADER: &str = "# doc-binary/1 golden vectors (DB 18, JAM-745; wiki CrossDB-Storage-Format, \"doc-binary/1\").\n# Written once by crates/crossdb-types/tests/doc_binary_golden.rs; never edited (rule 14).\n";

fn hex(b: &[u8]) -> String {
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn text() -> String {
    let mut out = HEADER.to_string();
    for (name, json) in DOCS {
        let doc = Document::parse(json).unwrap();
        let _ = write!(
            out,
            "\ndoc {name}\njson {}\nbytes {}\n",
            doc.to_text(),
            hex(&docbin::encode(&doc))
        );
    }
    out
}

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden/doc-binary/v1")
}

#[test]
fn doc_binary_golden_file() {
    let text = text();
    if std::env::var_os("CROSSDB_TYPES_WRITE_GOLDEN").is_some() {
        let d = dir();
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("docs.txt"), &text).unwrap();
        std::fs::write(
            d.join("DIGESTS"),
            format!(
                "docs.txt len={} xxh64={:016x}\n",
                text.len(),
                xxh64(text.as_bytes(), 0)
            ),
        )
        .unwrap();
    }
    let committed = std::fs::read_to_string(dir().join("docs.txt")).unwrap();
    assert_eq!(
        committed, text,
        "the doc-binary/1 encoder no longer produces the golden file"
    );
    let mut seen = 0;
    let mut json = None;
    for line in committed.lines() {
        if let Some(j) = line.strip_prefix("json ") {
            json = Some(Document::parse(j).unwrap());
        } else if let Some(b) = line.strip_prefix("bytes ") {
            let image = unhex(b);
            let want = json.take().expect("json before bytes");
            assert_eq!(docbin::decode(&image, 0).unwrap(), want);
            assert_eq!(docbin::encode(&want), image);
            seen += 1;
        }
    }
    assert_eq!(seen, DOCS.len());
}
