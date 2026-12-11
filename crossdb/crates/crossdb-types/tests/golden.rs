//! The golden files of `row-record/1` and `row-key/1` (rule 14). The cases below are the source of the files; the
//! committed files must equal what the encoders produce for them, and every vector must check both ways.
//!
//! The files are written once, when a format version is created: `CROSSDB_TYPES_WRITE_GOLDEN=1 cargo test -p
//! crossdb-types --test golden`. Formats are forever (rule 14): after a version ships, its files never change, so
//! a failure here means the encoder changed, not the file.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_prims::xxhash::xxh64;
use crossdb_types::key::{self, KeyColumn};
use crossdb_types::record;
use crossdb_types::ty::Type;
use crossdb_types::value::parse_element;
use crossdb_types::vectors::{self, KeyVector, RowVector};

/// (name, schema version, columns as `<type> | <element text>`).
const ROWS: &[(&str, u32, &[&str])] = &[
    ("empty", 0, &[]),
    (
        "all-null",
        1,
        &["INT32 | NULL", "TEXT | NULL", "UUID | NULL"],
    ),
    ("booleans", 2, &["BOOLEAN | false", "BOOLEAN | true"]),
    (
        "signed-ints",
        3,
        &[
            "INT8 | -128",
            "INT16 | -2",
            "INT32 | 2147483647",
            "INT64 | -9223372036854775808",
            "INT128 | -1",
            "INT256 | -57896044618658097711785492504343953926634992332820282019728792003956564819968",
        ],
    ),
    (
        "unsigned-ints",
        3,
        &[
            "UINT8 | 255",
            "UINT16 | 65535",
            "UINT32 | 1",
            "UINT64 | 18446744073709551615",
            "UINT128 | 340282366920938463463374607431768211455",
            "UINT256 | 1",
        ],
    ),
    (
        "decimals",
        4,
        &[
            "DECIMAL(10, 2) | -12.50",
            "DECIMAL(38, 0) | 99999999999999999999999999999999999999",
            "DECIMAL(38, 38) | 0.00000000000000000000000000000000000001",
            "DECIMAL(5, 1) | NULL",
        ],
    ),
    (
        "floats",
        5,
        &[
            "FLOAT16 | 65504",
            "FLOAT32 | -0",
            "FLOAT64 | 0.1",
            "FLOAT128 | 1e+4932",
            "FLOAT256 | -Infinity",
            "FLOAT64 | NaN",
        ],
    ),
    (
        "float-subnormals",
        5,
        &["FLOAT16 | 6e-8", "FLOAT64 | 5e-324", "FLOAT128 | 6e-4966"],
    ),
    (
        "text-and-binary",
        6,
        &[
            "TEXT | ''",
            "TEXT | 'héllo, it''s'",
            "BINARY | '\\x00ff'",
            "TEXT | NULL",
            "BINARY | '\\x'",
        ],
    ),
    (
        "times",
        7,
        &[
            "DATE | '0001-01-01'",
            "DATE | '9999-12-31'",
            "TIME | '23:59:59.9999999'",
            "TIMESTAMP | '2026-12-09 10:00:00.5'",
            "INTERVAL YEAR TO MONTH | '-1-2'",
            "INTERVAL DAY TO SECOND | '-3 04:05:06.5'",
        ],
    ),
    (
        "time-zones",
        7,
        &[
            "TIME WITH TIME ZONE | '10:00:00-14:00'",
            "TIMESTAMP WITH TIME ZONE | '2026-12-09 10:00:00+05:45'",
            "TIMESTAMP WITH TIME ZONE | '0001-01-01 14:00:00+14:00'",
        ],
    ),
    (
        "uuid",
        8,
        &["UUID | '017f22e2-79b0-7cc3-98c4-dc0c0c07398f'"],
    ),
    (
        "json-and-document",
        9,
        &[
            "JSON | '{\"b\": 1, \"a\": [true, null]}'",
            "DOCUMENT | '{\"a\":[true,null],\"b\":1.5e-7,\"c\":\"x\"}'",
        ],
    ),
    (
        "hierarchy",
        10,
        &[
            "HIERARCHY | '/'",
            "HIERARCHY | '/1/4.1/'",
            "HIERARCHY | '/-1/2.-3/'",
        ],
    ),
    (
        "graph",
        11,
        &[
            "NODE | NODE(1, 7, \\x01800004)",
            "EDGE | EDGE(18446744073709551615, 4294967295, \\x)",
            "PATH | PATH[NODE(1, 7, \\x01), EDGE(1, 9, \\x02), NODE(1, 7, \\x03)]",
        ],
    ),
    (
        "arrays",
        12,
        &[
            "INT32 ARRAY | ARRAY[1, NULL, -3]",
            "TEXT ARRAY | ARRAY['a', NULL, '']",
            "INT64 ARRAY | ARRAY[]",
            "INT8 ARRAY | ARRAY[NULL, NULL]",
            "INT32 ARRAY ARRAY | ARRAY[ARRAY[1], NULL, ARRAY[]]",
        ],
    ),
    (
        "multiset",
        12,
        &[
            "INT32 MULTISET | MULTISET[NULL, -1, 2, 2]",
            "TEXT MULTISET | MULTISET['a', 'b']",
        ],
    ),
    (
        "row",
        13,
        &[
            "ROW(a INT8, b TEXT, c DECIMAL(4, 2)) | ROW(1, NULL, 12.34)",
            "ROW(x ROW(y INT64)) | ROW(ROW(NULL))",
        ],
    ),
    (
        "record-and-any",
        14,
        &[
            "RECORD | RECORD{a: INT32 1, b: TEXT 'x', c: DATE '2026-12-09'}",
            "RECORD | RECORD{}",
            "ANY | DECIMAL(5, 1) 1.5",
            "ANY | TEXT ARRAY ARRAY['a']",
            "ANY | NULL",
        ],
    ),
    (
        "mixed-alignment",
        15,
        &[
            "BOOLEAN | true",
            "INT64 | 1",
            "UINT8 | 2",
            "INT128 | 3",
            "INT16 | 4",
            "TEXT | 'v'",
            "INT256 | 5",
            "INT32 | 6",
            "BINARY | '\\x07'",
        ],
    ),
];

/// (name, columns as `<ASC|DESC> <NULLS FIRST|NULLS LAST> <type> | <element text>`).
const KEYS: &[(&str, &[&str])] = &[
    (
        "null-first-and-last",
        &[
            "ASC NULLS FIRST INT32 | NULL",
            "ASC NULLS LAST INT32 | NULL",
        ],
    ),
    (
        "desc",
        &[
            "DESC NULLS FIRST INT32 | 5",
            "DESC NULLS LAST TEXT | 'a'",
            "DESC NULLS FIRST INT32 | NULL",
        ],
    ),
    (
        "integers",
        &[
            "ASC NULLS FIRST INT8 | -128",
            "ASC NULLS FIRST INT64 | -1",
            "ASC NULLS FIRST UINT32 | 7",
            "ASC NULLS FIRST INT256 | 1",
            "ASC NULLS FIRST UINT256 | 1",
        ],
    ),
    (
        "decimals",
        &[
            "ASC NULLS FIRST DECIMAL(10, 2) | 0.00",
            "ASC NULLS FIRST DECIMAL(10, 2) | 1.50",
            "ASC NULLS FIRST DECIMAL(10, 2) | -1.50",
            "ASC NULLS FIRST DECIMAL(38, 0) | 12345678901234567890",
            "ASC NULLS FIRST DECIMAL(38, 38) | 0.00000000000000000000000000000000000001",
        ],
    ),
    (
        "floats",
        &[
            "ASC NULLS FIRST FLOAT64 | -0",
            "ASC NULLS FIRST FLOAT64 | NaN",
            "ASC NULLS FIRST FLOAT64 | -Infinity",
            "ASC NULLS FIRST FLOAT16 | 1",
            "ASC NULLS FIRST FLOAT256 | -1",
        ],
    ),
    (
        "text-escapes",
        &[
            "ASC NULLS FIRST TEXT | ''",
            "ASC NULLS FIRST TEXT | 'a'",
            "ASC NULLS FIRST BINARY | '\\x00ff00'",
            "ASC NULLS FIRST TEXT | 'é'",
        ],
    ),
    (
        "times",
        &[
            "ASC NULLS FIRST DATE | '2026-12-09'",
            "ASC NULLS FIRST TIMESTAMP | '2026-12-09 10:00:00'",
            "ASC NULLS FIRST TIMESTAMP WITH TIME ZONE | '2026-12-09 11:00:00+01:00'",
            "ASC NULLS FIRST TIME WITH TIME ZONE | '00:30:00+01:00'",
            "ASC NULLS FIRST INTERVAL YEAR TO MONTH | '-0-1'",
            "ASC NULLS FIRST INTERVAL DAY TO SECOND | '1 00:00:00'",
        ],
    ),
    (
        "uuid-and-hierarchy",
        &[
            "ASC NULLS FIRST UUID | '017f22e2-79b0-7cc3-98c4-dc0c0c07398f'",
            "ASC NULLS FIRST HIERARCHY | '/'",
            "ASC NULLS FIRST HIERARCHY | '/1/4.1/'",
        ],
    ),
    (
        "graph",
        &[
            "ASC NULLS FIRST NODE | NODE(1, 7, \\x0100)",
            "ASC NULLS FIRST PATH | PATH[NODE(1, 7, \\x01), EDGE(1, 9, \\x), NODE(1, 7, \\x02)]",
        ],
    ),
    (
        "composites",
        &[
            "ASC NULLS FIRST INT32 ARRAY | ARRAY[1, NULL]",
            "ASC NULLS FIRST TEXT MULTISET | MULTISET['b', NULL, 'a']",
            "ASC NULLS FIRST ROW(a INT32, b TEXT) | ROW(NULL, 'x')",
            "ASC NULLS FIRST RECORD | RECORD{a: INT32 1}",
            "ASC NULLS FIRST ANY | INT64 0",
        ],
    ),
];

const ROWS_HEADER: &str = "# row-record/1 golden vectors (DB 23, JAM-750; wiki CrossDB-Storage-Format, \"row-record/1\").\n\
# Written once by crates/crossdb-types/tests/golden.rs; never edited (rule 14). Format: crossdb_types::vectors.\n";
const KEYS_HEADER: &str = "# row-key/1 golden vectors (DB 23, JAM-750; wiki CrossDB-Storage-Format, \"row-key/1\").\n\
# Written once by crates/crossdb-types/tests/golden.rs; never edited (rule 14). Format: crossdb_types::vectors.\n";

fn split(s: &str) -> (Type, Option<crossdb_types::value::Value>) {
    let (t, v) = s.split_once(" | ").unwrap();
    let ty = Type::parse(t).unwrap();
    let v = parse_element(&ty, v).unwrap_or_else(|e| panic!("{s}: {e}"));
    (ty, v)
}

fn rows() -> Vec<RowVector> {
    ROWS.iter()
        .map(|(name, version, cols)| {
            let columns: Vec<_> = cols.iter().map(|c| split(c)).collect();
            let types: Vec<Type> = columns.iter().map(|(t, _)| t.clone()).collect();
            let values: Vec<_> = columns.iter().map(|(_, v)| v.clone()).collect();
            let bytes =
                record::encode(&types, &values, *version).unwrap_or_else(|e| panic!("{name}: {e}"));
            RowVector {
                name: (*name).to_owned(),
                schema_version: *version,
                columns,
                bytes,
            }
        })
        .collect()
}

fn keys() -> Vec<KeyVector> {
    KEYS.iter()
        .map(|(name, cols)| {
            let columns: Vec<_> = cols
                .iter()
                .map(|c| {
                    let descending = c.starts_with("DESC ");
                    let rest = c.split_once(' ').unwrap().1;
                    let nulls_last = rest.starts_with("NULLS LAST ");
                    let rest = rest
                        .strip_prefix("NULLS LAST ")
                        .or_else(|| rest.strip_prefix("NULLS FIRST "))
                        .unwrap();
                    let (ty, v) = split(rest);
                    (
                        KeyColumn {
                            ty,
                            descending,
                            nulls_last,
                            collation: None,
                        },
                        v,
                    )
                })
                .collect();
            let cs: Vec<KeyColumn> = columns.iter().map(|(c, _)| c.clone()).collect();
            let values: Vec<_> = columns.iter().map(|(_, v)| v.clone()).collect();
            let bytes = key::encode(&cs, &values).unwrap_or_else(|e| panic!("{name}: {e}"));
            KeyVector {
                name: (*name).to_owned(),
                columns,
                bytes,
            }
        })
        .collect()
}

fn dir(format: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("golden")
        .join(format)
        .join("v1")
}

fn write_once(format: &str, file: &str, text: &str) {
    let d = dir(format);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join(file), text).unwrap();
    let digests = format!(
        "{file} len={} xxh64={:016x}\n",
        text.len(),
        xxh64(text.as_bytes(), 0)
    );
    std::fs::write(d.join("DIGESTS"), digests).unwrap();
}

#[test]
fn row_record_golden_file() {
    let text = vectors::write_rows(ROWS_HEADER, &rows());
    if std::env::var_os("CROSSDB_TYPES_WRITE_GOLDEN").is_some() {
        write_once("row-record", "rows.txt", &text);
    }
    let committed = std::fs::read_to_string(dir("row-record").join("rows.txt")).unwrap();
    assert_eq!(
        committed, text,
        "the row-record/1 encoder no longer produces the golden file"
    );
    let parsed = vectors::parse_rows(&committed).unwrap();
    assert_eq!(parsed.len(), ROWS.len());
    for r in &parsed {
        vectors::check_row(r).unwrap();
    }
}

#[test]
fn row_key_golden_file() {
    let text = vectors::write_keys(KEYS_HEADER, &keys());
    if std::env::var_os("CROSSDB_TYPES_WRITE_GOLDEN").is_some() {
        write_once("row-key", "keys.txt", &text);
    }
    let committed = std::fs::read_to_string(dir("row-key").join("keys.txt")).unwrap();
    assert_eq!(
        committed, text,
        "the row-key/1 encoder no longer produces the golden file"
    );
    let parsed = vectors::parse_keys(&committed).unwrap();
    assert_eq!(parsed.len(), KEYS.len());
    for k in &parsed {
        vectors::check_key(k).unwrap();
    }
}
