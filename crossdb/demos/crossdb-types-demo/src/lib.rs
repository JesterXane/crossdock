//! `crossdb-types-demo`: the DB 23 visual demo (JAM-750). Each step returns its lines, so the tests can check what
//! the recording shows.
//!
//! - `crossdb-types-demo`: every step in order.
//! - `crossdb-types-demo encode <type> <value>`: a value's canonical text, its `row-record/1` bytes as a one-column
//!   row, and its `row-key/1` bytes ascending and descending, each decoded back.
//! - `crossdb-types-demo zone <zone> <local timestamp>`: a local time's instant under each gap and overlap policy.
#![forbid(unsafe_code)]

use crossdb_types::key::{self, KeyColumn};
use crossdb_types::num::{Decimal, F16, F128, Ieee, RoundingMode};
use crossdb_types::record;
use crossdb_types::time::tz::{self, LocalTimePolicy};
use crossdb_types::time::{Timestamp, TimestampTz};
use crossdb_types::ty::Type;
use crossdb_types::uuid::{SeededSource, UuidV7Generator};
use crossdb_types::value::Value;

/// Lowercase hex, bytes separated by spaces.
pub fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Step 1: type names. Each alias resolves to one canonical type and its descriptor.
pub fn type_names() -> Vec<String> {
    [
        "int",
        "BIGINT",
        "numeric(12,2)",
        "double precision",
        "FLOAT(113)",
        "varchar(20)",
        "TIMESTAMP(3) WITH TIME ZONE",
        "INTERVAL",
        "LIST<INT>",
        "ROW(a INT, b TEXT)",
    ]
    .iter()
    .map(|alias| {
        let t = Type::parse(alias).expect("a valid alias");
        format!(
            "{alias:<30} -> {:<28} descriptor {}",
            t.name(),
            hex(&t.descriptor())
        )
    })
    .collect()
}

/// Step 2: exact numbers. DECIMAL keeps its scale but compares by value; every rounding mode on 2.5 and −2.5; the
/// shortest float text at three widths.
pub fn numbers() -> Vec<String> {
    let mut out = Vec::new();
    let a = Value::Decimal(Decimal::parse("1.0").unwrap());
    let b = Value::Decimal(Decimal::parse("1.00").unwrap());
    out.push(format!(
        "DECIMAL 1.0 = 1.00: {}   (texts {} and {}; one key)",
        key::sql_eq(&a, &b).unwrap(),
        a.to_text(),
        b.to_text()
    ));
    let modes = [
        ("ToEven", RoundingMode::ToEven),
        ("AwayFromZero", RoundingMode::AwayFromZero),
        ("ToZero", RoundingMode::ToZero),
        ("ToNegativeInfinity", RoundingMode::ToNegativeInfinity),
        ("ToPositiveInfinity", RoundingMode::ToPositiveInfinity),
    ];
    for v in ["2.5", "-2.5"] {
        let d = Decimal::parse(v).unwrap();
        let line: Vec<String> = modes
            .iter()
            .map(|(n, m)| format!("{n} {}", d.rescale(0, *m).unwrap()))
            .collect();
        out.push(format!("round {v:>4}: {}", line.join(", ")));
    }
    out.push(format!(
        "0.1 as FLOAT16 {}, FLOAT64 {}, FLOAT128 {}",
        F16::parse("0.1").unwrap().to_text(),
        Ieee::to_text(0.1f64),
        F128::parse("0.1").unwrap().to_text()
    ));
    out.push(format!(
        "FLOAT128 0.1 exactly: {}",
        F128::parse("0.1").unwrap().to_hex_text()
    ));
    let big = Decimal::parse("99999999999999999999999999999999999999").unwrap();
    out.push(format!(
        "DECIMAL(38) max + 1: {}",
        big.checked_add(Decimal::parse("1").unwrap()).unwrap_err()
    ));
    out
}

/// Step 3: one row in `row-record/1`, its parts labelled.
pub fn record_layout() -> Vec<String> {
    let types = [
        Type::Int8,
        Type::Text,
        Type::Int64,
        Type::Decimal {
            precision: 10,
            scale: 2,
        },
    ];
    let values = [
        Some(Value::Int8(1)),
        Some(Value::Text("ab".into())),
        None,
        Some(Value::Decimal(Decimal::parse("12.50").unwrap())),
    ];
    let bytes = record::encode(&types, &values, 3).unwrap();
    let mut out = vec![
        "row (INT8 1, TEXT 'ab', INT64 NULL, DECIMAL(10, 2) 12.50), schema version 3:".to_owned(),
    ];
    let parts = [
        (
            0,
            8,
            "header: version 1, reserved, 4 columns, schema version 3",
        ),
        (8, 16, "null bitmap: bit 2 (the INT64) set, padded to 8"),
        (16, 24, "INT8 1, padding to the INT64's 8-byte slot"),
        (24, 32, "INT64 NULL: a zeroed slot"),
        (
            32,
            48,
            "DECIMAL coefficient 1250, i128 little-endian (the scale is the column's)",
        ),
        (48, 56, "offset array: TEXT ends at 2"),
        (56, 64, "variable part: 'ab', padded to 8"),
    ];
    for (from, to, what) in parts {
        out.push(format!("  {:<47} {what}", hex(&bytes[from..to])));
    }
    let (_, back) = record::decode(&types, &bytes).unwrap();
    let texts: Vec<String> = back
        .iter()
        .map(|v| v.as_ref().map_or("NULL".into(), Value::to_text))
        .collect();
    out.push(format!("  decoded: {}", texts.join(", ")));
    let mut damaged = bytes.clone();
    damaged[24] = 0x01;
    out.push(format!(
        "  one byte damaged (offset 24): {}",
        record::decode(&types, &damaged).unwrap_err()
    ));
    out
}

/// Step 4: values sorted by nothing but their key bytes.
pub fn key_order() -> Vec<String> {
    let cases: [(&str, &[&str]); 4] = [
        (
            "DECIMAL(10, 2)",
            &["10.00", "-1.50", "0.00", "1.05", "-10.00", "1.50"],
        ),
        (
            "FLOAT64",
            &["NaN", "1", "-Infinity", "-0", "5e-324", "Infinity", "-1"],
        ),
        ("TEXT", &["b", "a\u{0}", "", "ab", "a"]),
        (
            "TIMESTAMP WITH TIME ZONE",
            &[
                "2026-12-09 10:00:00+05:00",
                "2026-12-09 03:00:00-05:00",
                "2026-12-09 06:00:00+00:00",
            ],
        ),
    ];
    let mut out = Vec::new();
    for (ty, values) in cases {
        let t = Type::parse(ty).unwrap();
        let mut keyed: Vec<(Vec<u8>, String)> = values
            .iter()
            .map(|v| {
                let value = Value::parse(&t, v).unwrap();
                (
                    key::encode(&[KeyColumn::asc(t.clone())], &[Some(value)]).unwrap(),
                    if t == Type::Text {
                        format!("'{}'", v.escape_debug())
                    } else {
                        (*v).to_owned()
                    },
                )
            })
            .collect();
        keyed.sort();
        let sorted: Vec<String> = keyed.into_iter().map(|(_, v)| v).collect();
        out.push(format!("{ty:<25} {}", sorted.join("  <  ")));
    }
    out
}

/// Step 5: New York's 2026 spring-forward gap and fall-back overlap under each policy (tzdata `tz::release()`).
pub fn time_zones() -> Vec<String> {
    let mut out = vec![format!(
        "IANA tzdata {} compiled in; {} zone and link names",
        tz::release(),
        tz::zone_names().count()
    )];
    for line in zone_lines("America/New_York", "2026-03-08 02:30:00")
        .into_iter()
        .chain(zone_lines("America/New_York", "2026-11-01 01:30:00"))
    {
        out.push(line);
    }
    out
}

/// A local time in a zone under each policy.
pub fn zone_lines(zone: &str, local: &str) -> Vec<String> {
    let Some(z) = tz::zone(zone) else {
        return vec![format!("unknown zone {zone}")];
    };
    let local_ts = match Timestamp::parse(local) {
        Ok(t) => t,
        Err(e) => return vec![e.to_string()],
    };
    let mut out = vec![format!("{zone} {local}:")];
    for (name, p) in [
        ("Compatible", LocalTimePolicy::Compatible),
        ("Earlier", LocalTimePolicy::Earlier),
        ("Later", LocalTimePolicy::Later),
        ("Reject", LocalTimePolicy::Reject),
    ] {
        let line = match z.local_to_utc(local_ts.ticks(), p) {
            Ok(utc) => match TimestampTz::at_zone(utc, &z) {
                Ok(tz) => format!(
                    "  {name:<10} -> {}  ({})",
                    tz.to_text(),
                    z.offset_at(utc).abbreviation
                ),
                Err(e) => format!("  {name:<10} -> {e}"),
            },
            Err(e) => format!("  {name:<10} -> {e}"),
        };
        out.push(line);
    }
    out
}

/// Step 6: UUIDv7 values from a seeded source, a clock that stalls and goes back: they still increase.
pub fn uuids() -> Vec<String> {
    let mut g = UuidV7Generator::new(SeededSource::new(23, 1_765_270_800_000));
    let clock = [0i64, 0, 0, -5, 1];
    let mut prev = None;
    clock
        .iter()
        .map(|delta| {
            g.source_mut().millis = (1_765_270_800_000 + delta) as u64;
            let u = g.generate().unwrap();
            let up = prev.is_none_or(|p| u > p);
            prev = Some(u);
            format!(
                "clock {:+} ms -> {u}  {}",
                delta,
                if up { "increasing" } else { "NOT increasing" }
            )
        })
        .collect()
}

/// `encode <type> <value>`.
pub fn encode_lines(ty: &str, text: &str) -> Vec<String> {
    let t = match Type::parse(ty) {
        Ok(t) => t,
        Err(e) => return vec![e.to_string()],
    };
    let v = match Value::parse(&t, text) {
        Ok(v) => v,
        Err(e) => return vec![e.to_string()],
    };
    let mut out = vec![
        format!(
            "type      {}  (descriptor {})",
            t.name(),
            hex(&t.descriptor())
        ),
        format!("canonical {}", v.to_text()),
    ];
    let types = [t.clone()];
    let row = [Some(v.clone())];
    match record::encode(&types, &row, 0) {
        Ok(bytes) => {
            let back =
                record::decode(&types, &bytes).map(|(_, b)| b[0].as_ref().map(Value::to_text));
            out.push(format!("record    {}", hex(&bytes)));
            out.push(format!(
                "  decoded {}",
                back.map_or_else(|e| e.to_string(), |b| b.unwrap_or_default())
            ));
        }
        Err(e) => out.push(format!("record    {e}")),
    }
    for (dir, desc) in [("key asc ", false), ("key desc", true)] {
        let col = [KeyColumn {
            ty: t.clone(),
            descending: desc,
            nulls_last: false,
            collation: None,
        }];
        match key::encode(&col, &row) {
            Ok(bytes) => {
                let back = key::decode(&col, &bytes).map(|b| b[0].as_ref().map(Value::to_text));
                out.push(format!("{dir}  {}", hex(&bytes)));
                out.push(format!(
                    "  decoded {}",
                    back.map_or_else(|e| e.to_string(), |b| b.unwrap_or_default())
                ));
            }
            Err(e) => out.push(format!("{dir}  {e}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_step_shows_what_the_proof_claims() {
        assert!(type_names()[2].contains("DECIMAL(12, 2)"));
        let n = numbers();
        assert!(n[0].contains("true"));
        assert!(n[1].contains(
            "ToEven 2, AwayFromZero 3, ToZero 2, ToNegativeInfinity 2, ToPositiveInfinity 3"
        ));
        assert!(n[2].contains(
            "ToEven -2, AwayFromZero -3, ToZero -2, ToNegativeInfinity -3, ToPositiveInfinity -2"
        ));
        let r = record_layout();
        assert!(r.iter().any(|l| l.contains("decoded: 1, ab, NULL, 12.50")));
        assert!(r.last().unwrap().contains("offset 24"));
        let k = key_order();
        assert!(k[0].ends_with("-10.00  <  -1.50  <  0.00  <  1.05  <  1.50  <  10.00"));
        assert!(k[1].ends_with("-Infinity  <  -1  <  -0  <  5e-324  <  1  <  Infinity  <  NaN"));
        let z = time_zones();
        assert!(z[0].contains("2026f"));
        assert!(z.iter().any(|l| l.contains("Reject")));
        assert!(uuids().iter().all(|l| l.ends_with(" increasing")));
        let e = encode_lines("DECIMAL(10,2)", "1.5");
        assert_eq!(e[1], "canonical 1.50");
        assert!(
            encode_lines("JSON", "{}")
                .iter()
                .any(|l| l.starts_with("key asc") && l.contains("expected"))
        );
    }
}
