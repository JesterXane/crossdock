//! The `crossdb-plan/1` rows and their text form (wiki CrossDB-Plan-Format).

#![forbid(unsafe_code)]

mod common;

use crossdb_opt::{PlanRow, read_rows, write_rows};

#[test]
fn rows_are_numbered_in_pre_order_with_their_parents() {
    let text = common::explain(
        "CREATE TABLE a (id BIGINT PRIMARY KEY, k TEXT NOT NULL); CREATE INDEX a_k ON a (k);
         CREATE TABLE b (id BIGINT PRIMARY KEY, a_id BIGINT NOT NULL REFERENCES a (id));
         CREATE INDEX b_a ON b (a_id);",
        "EXPLAIN FROM a |> JOIN b ON b.a_id = a.id |> WHERE a.k = 'x' |> SELECT b.id",
    );
    let rows = read_rows(&text).unwrap();
    let shape: Vec<(i32, Option<i32>, &str)> = rows
        .iter()
        .map(|r| (r.node, r.parent, r.operator.as_str()))
        .collect();
    assert_eq!(
        shape,
        [
            (1, None, "Project"),
            (2, Some(1), "Filter"),
            (3, Some(2), "IndexNestedLoopJoin"),
            (4, Some(3), "Scan"),
            (5, Some(3), "Scan"),
        ]
    );
    assert_eq!(rows[4].index.as_deref(), Some("b_a"));
    assert_eq!(rows[4].predicate.as_deref(), Some("eq(b.a_id, a.id)"));
    assert!(
        rows.iter()
            .all(|r| r.estimate_rows.is_none() && r.actual_rows.is_none())
    );
    assert_eq!(write_rows(&rows), text);
}

#[test]
fn every_field_round_trips_with_escapes_and_nulls() {
    let rows = vec![PlanRow {
        node: 1,
        parent: None,
        operator: "Scan".into(),
        object: Some("s.t".into()),
        access: Some("full-scan".into()),
        index: None,
        seek_columns: None,
        predicate: Some("a\tb\nc\\d\re".into()),
        scan_check: Some("exempt".into()),
        exemption: Some("p: a reason".into()),
        estimate_rows: Some(-3),
        actual_rows: Some(i64::MAX),
    }];
    let text = write_rows(&rows);
    assert!(text.contains("a\\tb\\nc\\\\d\\re"), "{text}");
    assert_eq!(read_rows(&text).unwrap(), rows);
}

#[test]
fn the_reader_rejects_what_the_format_forbids() {
    let header = crossdb_opt::rows::COLUMNS.join("\t");
    let row = |fields: &str| format!("{header}\n{fields}\n");
    let good = "1\t\\N\tScan\tt\tfull-scan\t\\N\t\\N\t\\N\trefused\t\\N\t\\N\t\\N";
    assert!(read_rows(&row(good)).is_ok());
    for (text, want) in [
        ("node\tparent\n".to_owned(), "header"),
        (row("1\t\\N\tScan"), "3 fields"),
        (row(&good.replace("refused", "maybe")), "isn't a scan check"),
        (row(&good.replace("full-scan", "seek")), "isn't an access"),
        (row(&good.replacen("1", "01", 1)), "canonical"),
        (row(&good.replacen("1", "99999999999", 1)), "doesn't fit"),
        (row(&good.replace("\tt\t", "\tt\\x\t")), "unknown escape"),
        (
            row(&good.replacen("\\N", "a\\N", 1)),
            "only valid as a whole field",
        ),
        (
            row(&good.replace("\tScan\t", "\t\\N\t")),
            "operator is never null",
        ),
        (row(good).replace('\n', "\r\n"), "CR"),
        (row(good).trim_end().to_owned(), "no LF"),
    ] {
        let e = read_rows(&text).unwrap_err();
        assert!(e.message.contains(want), "{want}: {e}");
    }
}
