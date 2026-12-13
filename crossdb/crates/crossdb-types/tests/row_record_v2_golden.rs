//! The golden file of `row-record/2` (rule 14; DB 18 decisions 188 and 191). The cases below are the source of the
//! file. The committed file must equal what the encoder produces for them, and each record must decode back to its
//! case's values, reading overflow values from the chains the file lists.
//!
//! The file is written once, when the format version is created: `CROSSDB_TYPES_WRITE_GOLDEN=1 cargo test -p
//! crossdb-types --test row_record_v2_golden`. Formats are forever (rule 14).
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use crossdb_prims::xxhash::xxh64;
use crossdb_types::error::DecodeError;
use crossdb_types::record::{self, Overflowed};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

/// (name, schema version, inline limit, columns as `<type> | <element text>`).
const ROWS: &[(&str, u32, usize, &[&str])] = &[
    (
        "inline-document-and-json",
        1,
        4096,
        &[
            "INT64 | 42",
            "DOCUMENT | {\"sku\": \"A1\", \"qty\": 2}",
            "JSON | { \"raw\" : [1, 2] }",
        ],
    ),
    (
        "null-document",
        1,
        4096,
        &["DOCUMENT | NULL", "JSON | NULL", "TEXT | x"],
    ),
    (
        "overflow",
        2,
        32,
        &[
            "INT32 | 1",
            "DOCUMENT | {\"lines\": [\"0123456789\", \"0123456789\", \"0123456789\"]}",
            "JSON | [\"a long payload kept verbatim as received\"]",
        ],
    ),
    (
        "unchanged-types",
        3,
        4096,
        &[
            "BOOLEAN | true",
            "TEXT | héllo",
            "INT64 ARRAY | ARRAY[1, NULL, 3]",
        ],
    ),
];

const HEADER: &str = "# row-record/2 golden vectors (DB 18, JAM-745; wiki CrossDB-Storage-Format, \"row-record/2\").\n# Written once by crates/crossdb-types/tests/row_record_v2_golden.rs; never edited (rule 14).\n";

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

fn case(cols: &[&str]) -> (Vec<Type>, Vec<Option<Value>>) {
    cols.iter()
        .map(|c| {
            let (t, v) = c.split_once(" | ").unwrap();
            let t = Type::parse(t).unwrap();
            let v = (v != "NULL").then(|| Value::parse(&t, v).unwrap());
            (t, v)
        })
        .unzip()
}

/// The text of the file, with each overflow chain numbered from 1000 in write order.
fn text() -> String {
    let mut out = HEADER.to_string();
    let mut next = 1000u64;
    for (name, schema, limit, cols) in ROWS {
        let (types, values) = case(cols);
        let mut chains = Vec::new();
        let bytes = record::encode_stored(&types, &values, *schema, *limit, &mut |b| {
            next += 1;
            chains.push((next, b.to_vec()));
            Ok(next)
        })
        .unwrap();
        let _ = writeln!(out, "\nrow {name}");
        for c in *cols {
            let _ = writeln!(out, "column {c}");
        }
        let _ = writeln!(out, "schema-version {schema}\ninline-limit {limit}");
        for (id, b) in &chains {
            let _ = writeln!(out, "chain {id} {}", hex(b));
        }
        let _ = writeln!(out, "bytes {}", hex(&bytes));
    }
    out
}

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden/row-record/v2")
}

#[test]
fn row_record_v2_golden_file() {
    let text = text();
    if std::env::var_os("CROSSDB_TYPES_WRITE_GOLDEN").is_some() {
        let d = dir();
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("rows.txt"), &text).unwrap();
        std::fs::write(
            d.join("DIGESTS"),
            format!(
                "rows.txt len={} xxh64={:016x}\n",
                text.len(),
                xxh64(text.as_bytes(), 0)
            ),
        )
        .unwrap();
    }
    let committed = std::fs::read_to_string(dir().join("rows.txt")).unwrap();
    assert_eq!(
        committed, text,
        "the row-record/2 encoder no longer produces the golden file"
    );
    // Decode each record from the file alone.
    let mut seen = 0;
    let mut cols: Vec<String> = Vec::new();
    let mut limit = 0usize;
    let mut schema = 0u32;
    let mut chains: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    for line in committed.lines() {
        if line.starts_with("row ") {
            cols.clear();
            chains.clear();
        } else if let Some(c) = line.strip_prefix("column ") {
            cols.push(c.to_string());
        } else if let Some(v) = line.strip_prefix("schema-version ") {
            schema = v.parse().unwrap();
        } else if let Some(v) = line.strip_prefix("inline-limit ") {
            limit = v.parse().unwrap();
        } else if let Some(c) = line.strip_prefix("chain ") {
            let (id, b) = c.split_once(' ').unwrap();
            chains.insert(id.parse().unwrap(), unhex(b));
        } else if let Some(b) = line.strip_prefix("bytes ") {
            let refs: Vec<&str> = cols.iter().map(String::as_str).collect();
            let (types, values) = case(&refs);
            let got = record::decode_stored(&types, &unhex(b), limit, &mut |o: Overflowed| {
                chains
                    .get(&o.first)
                    .cloned()
                    .ok_or_else(|| DecodeError::new(0, "overflow", "no such chain"))
            })
            .unwrap();
            assert_eq!(got, (schema, values));
            seen += 1;
        }
    }
    assert_eq!(seen, ROWS.len());
}
