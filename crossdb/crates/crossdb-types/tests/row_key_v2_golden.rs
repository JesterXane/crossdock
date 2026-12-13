//! The golden file of `row-key/2` (rule 14; DB 18 decision 209): an `ANY` value of type `DECIMAL` is written without
//! its precision and scale, so `DECIMAL`s of every precision and scale sort by value in one group. The cases below
//! are the source of the file. The committed file must equal what the encoder produces for them, and each key must
//! decode to values with the same key.
//!
//! The file is written once, when the format version is created: `CROSSDB_TYPES_WRITE_GOLDEN=1 cargo test -p
//! crossdb-types --test row_key_v2_golden`. Formats are forever (rule 14).
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_prims::xxhash::xxh64;
use crossdb_types::key::{self, KeyColumn};
use crossdb_types::num::Decimal;
use crossdb_types::ty::Type;
use crossdb_types::value::{AnyValue, Value, parse_element};
use crossdb_types::vectors::{self, KeyVector};

/// (name, columns as `<direction> <nulls> <type> | <element text>`).
const KEYS: &[(&str, &[&str])] = &[
    (
        "any-decimals",
        &[
            "ASC NULLS FIRST ANY | DECIMAL(10, 2) 1.50",
            "ASC NULLS FIRST ANY | DECIMAL(38, 0) 0",
            "ASC NULLS FIRST ANY | DECIMAL(5, 3) -12.125",
            "ASC NULLS FIRST ANY | DECIMAL(38, 38) 0.00000000000000000000000000000000000001",
        ],
    ),
    (
        "any-decimal-desc",
        &["DESC NULLS FIRST ANY | DECIMAL(38, 1) 2.5"],
    ),
    (
        "any-other-types",
        &[
            "ASC NULLS FIRST ANY | INT64 0",
            "ASC NULLS FIRST ANY | TEXT 'a'",
            "ASC NULLS FIRST ANY | BOOLEAN true",
            "ASC NULLS FIRST ANY | NULL",
        ],
    ),
    ("decimal-column", &["ASC NULLS FIRST DECIMAL(10, 2) | 1.50"]),
];

const HEADER: &str = "# row-key/2 golden vectors (DB 18, JAM-745; wiki CrossDB-Storage-Format, \"row-key/2\").\n\
# Written once by crates/crossdb-types/tests/row_key_v2_golden.rs; never edited (rule 14). Format: crossdb_types::vectors.\n";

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
                    let (t, v) = rest.split_once(" | ").unwrap();
                    let ty = Type::parse(t).unwrap();
                    let v = parse_element(&ty, v).unwrap_or_else(|e| panic!("{c}: {e}"));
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

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden/row-key/v2")
}

#[test]
fn row_key_v2_golden_file() {
    let text = vectors::write_keys(HEADER, &keys());
    if std::env::var_os("CROSSDB_TYPES_WRITE_GOLDEN").is_some() {
        let d = dir();
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("keys.txt"), &text).unwrap();
        std::fs::write(
            d.join("DIGESTS"),
            format!(
                "keys.txt len={} xxh64={:016x}\n",
                text.len(),
                xxh64(text.as_bytes(), 0)
            ),
        )
        .unwrap();
    }
    let committed = std::fs::read_to_string(dir().join("keys.txt")).unwrap();
    assert_eq!(
        committed, text,
        "the row-key/2 encoder no longer produces the golden file"
    );
    let parsed = vectors::parse_keys(&committed).unwrap();
    assert_eq!(parsed.len(), KEYS.len());
    for k in &parsed {
        vectors::check_key(k).unwrap();
    }
}

fn any_decimal(text: &str, precision: u8) -> Option<Value> {
    let d = Decimal::parse(text).unwrap();
    Some(Value::Any(
        AnyValue::new(
            Type::Decimal {
                precision,
                scale: d.scale(),
            },
            Value::Decimal(d),
        )
        .unwrap(),
    ))
}

fn any_key(v: Option<Value>) -> Vec<u8> {
    let col = KeyColumn {
        ty: Type::Any,
        descending: false,
        nulls_last: false,
        collation: None,
    };
    key::encode(&[col], &[v]).unwrap()
}

#[test]
fn any_decimals_of_every_scale_sort_by_value() {
    let ordered = [
        ("-100", 3),
        ("-1.5", 2),
        ("0", 1),
        ("0.001", 3),
        ("1.5", 2),
        ("2", 1),
        ("10.25", 4),
        ("12345678901234567890", 38),
    ];
    let keys: Vec<Vec<u8>> = ordered
        .iter()
        .map(|(t, p)| any_decimal(t, *p))
        .map(any_key)
        .collect();
    for w in keys.windows(2) {
        assert!(w[0] < w[1]);
    }
    // 1.0 and 1 are one key, whatever their types, as in a DECIMAL column.
    assert_eq!(
        any_key(any_decimal("1.0", 10)),
        any_key(any_decimal("1", 38))
    );
    // The key decodes to DECIMAL(38, s) at the fewest decimal places.
    let col = KeyColumn {
        ty: Type::Any,
        descending: false,
        nulls_last: false,
        collation: None,
    };
    let back = key::decode(&[col], &any_key(any_decimal("12.500", 6))).unwrap();
    match &back[0] {
        Some(Value::Any(a)) => {
            assert_eq!(
                a.ty,
                Type::Decimal {
                    precision: 38,
                    scale: 1
                }
            );
            assert_eq!(*a.value, Value::Decimal(Decimal::parse("12.5").unwrap()));
        }
        other => panic!("decoded {other:?}"),
    }
}

#[test]
fn a_row_key_1_any_decimal_still_decodes() {
    // row-key/1 wrote the full descriptor (0E, precision, scale), escaped, then the value.
    let mut v1 = vec![0x01, 0x0E, 10, 2, 0x00, 0x01];
    let decimal = KeyColumn {
        ty: Type::Decimal {
            precision: 10,
            scale: 2,
        },
        descending: false,
        nulls_last: false,
        collation: None,
    };
    let value = Value::Decimal(Decimal::parse("1.50").unwrap());
    v1.extend(&key::encode(&[decimal], &[Some(value)]).unwrap()[1..]);
    let col = KeyColumn {
        ty: Type::Any,
        descending: false,
        nulls_last: false,
        collation: None,
    };
    let back = key::decode(&[col], &v1).unwrap();
    match &back[0] {
        Some(Value::Any(a)) => {
            assert_eq!(
                a.ty,
                Type::Decimal {
                    precision: 10,
                    scale: 2
                }
            );
            assert_eq!(*a.value, Value::Decimal(Decimal::parse("1.50").unwrap()));
        }
        other => panic!("decoded {other:?}"),
    }
}
