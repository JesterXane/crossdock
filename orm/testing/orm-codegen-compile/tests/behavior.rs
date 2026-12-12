//! What the generated code does, on orm-runtime's in-memory executor: entities and their dirty bits (decisions 7, 8
//! and 10), views over batches (decisions 15, 17 and 20), the query functions (decisions 6, 9 and 18) and the typed
//! handles (decision 11).

#![forbid(unsafe_code)]

use std::ops::ControlFlow;

use orm_codegen_compile::golden_queries as pim;
use orm_codegen_compile::kinds;
use orm_runtime::mem::{MemBatch, MemExecutor};
use orm_runtime::types::{Date, Uuid, Value};
use orm_runtime::{Kind, QueryError, RowKind, State};

fn parse(kind: Kind, text: &str) -> Value {
    Value::parse(&kind.ty(), text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn uuid(text: &str) -> Uuid {
    match parse(Kind::Uuid, text) {
        Value::Uuid(u) => u,
        v => panic!("{v:?}"),
    }
}

fn date(text: &str) -> Date {
    match parse(Kind::Date, text) {
        Value::Date(d) => d,
        v => panic!("{v:?}"),
    }
}

const BRAND: &str = "0190a1b2-0000-7000-8000-000000000001";
const ITEM_1: &str = "0190a1b2-0000-7000-8000-00000000000a";
const ITEM_2: &str = "0190a1b2-0000-7000-8000-00000000000b";

/// Two item rows: the second has a discontinuation date and a name longer than a view's 12 inline bytes.
fn items() -> MemBatch {
    let mut b = MemBatch::new(pim::ItemView::KINDS);
    b.push(&[
        Some(parse(Kind::Uuid, ITEM_1)),
        Some(Value::Text("SKU-1".into())),
        Some(Value::Text("Bolt".into())),
        Some(parse(Kind::Uuid, BRAND)),
        None,
    ]);
    b.push(&[
        Some(parse(Kind::Uuid, ITEM_2)),
        Some(Value::Text("SKU-2".into())),
        Some(Value::Text("Stainless hex bolt, M8 × 40".into())),
        Some(parse(Kind::Uuid, BRAND)),
        Some(parse(Kind::Date, "2026-11-30")),
    ]);
    b
}

fn loaded() -> Vec<pim::Item> {
    let mut exec = MemExecutor::new();
    exec.answer(pim::queries::ITEMS_BY_BRAND, vec![items()]);
    pim::queries::items_by_brand(&mut exec, uuid(BRAND)).unwrap()
}

#[test]
fn a_new_entity_records_no_changes() {
    let mut item = pim::Item::new(
        uuid(ITEM_1),
        "SKU-1".into(),
        "Bolt".into(),
        uuid(BRAND),
        None,
    );
    assert_eq!(item.state(), State::New);
    item.set_name("Nut".into());
    assert_eq!(item.name(), "Nut");
    assert!(!item.is_changed(pim::ItemColumn::Name));
    assert_eq!(item.changed().count(), 0);
    assert_eq!(item.original_name(), None);
}

#[test]
fn query_entities_materializes_loaded_rows() {
    let items = loaded();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].state(), State::Loaded);
    assert_eq!(items[0].id(), uuid(ITEM_1));
    assert_eq!(items[0].sku(), "SKU-1");
    assert_eq!(items[0].discontinued_on(), None);
    assert_eq!(items[1].name(), "Stainless hex bolt, M8 × 40");
    assert_eq!(items[1].discontinued_on(), Some(date("2026-11-30")));
    assert_eq!(items[0].changed().count(), 0);
}

#[test]
fn a_setter_on_a_loaded_entity_records_the_change_and_its_original() {
    let mut item = loaded().remove(0);
    item.set_name("Hex bolt".into());
    item.set_discontinued_on(Some(date("2027-01-01")));
    assert!(item.is_changed(pim::ItemColumn::Name));
    assert_eq!(
        item.changed().collect::<Vec<_>>(),
        [pim::ItemColumn::Name, pim::ItemColumn::DiscontinuedOn]
    );
    assert_eq!(item.original_name(), Some("Bolt"));
    assert_eq!(item.original_discontinued_on(), Some(None));
    // A second change keeps the first original.
    item.set_name("Carriage bolt".into());
    assert_eq!(item.original_name(), Some("Bolt"));
}

#[test]
fn setting_a_column_back_to_its_loaded_value_clears_the_change() {
    let mut item = loaded().remove(0);
    item.set_name("Hex bolt".into());
    item.set_name("Bolt".into());
    assert!(!item.is_changed(pim::ItemColumn::Name));
    assert_eq!(item.changed().count(), 0);
    assert_eq!(item.original_name(), None);
    // Setting the same value records nothing.
    item.set_sku("SKU-1".into());
    assert_eq!(item.changed().count(), 0);
}

#[test]
fn query_functions_pass_their_parameters() {
    let mut exec = MemExecutor::new();
    exec.answer(pim::queries::ITEMS_BY_BRAND, vec![items()]);
    exec.answer(pim::queries::NAMES, vec![]);
    pim::queries::items_by_brand(&mut exec, uuid(BRAND)).unwrap();
    pim::queries::names(&mut exec, "SKU-1", None).unwrap();
    pim::queries::names(&mut exec, "SKU-2", Some(date("2026-01-01"))).unwrap();
    assert_eq!(exec.calls.len(), 3);
    assert_eq!(exec.calls[0].0, pim::queries::ITEMS_BY_BRAND);
    assert!(exec.calls[0].1[0].starts_with("Uuid("));
    assert_eq!(exec.calls[1].1, ["Text(\"SKU-1\")", "Null"]);
    assert!(exec.calls[2].1[1].starts_with("Date("));
}

#[test]
fn a_view_query_lends_rows_batch_by_batch() {
    let mut first = MemBatch::new(pim::NamesRow::KINDS);
    first.push(&[
        Some(Value::Text("Bolt".into())),
        Some(Value::Text("Acme".into())),
    ]);
    let mut second = MemBatch::new(pim::NamesRow::KINDS);
    second
        .push(&[
            Some(Value::Text("skipped by the selection vector".into())),
            Some(Value::Text("-".into())),
        ])
        .push(&[
            Some(Value::Text("Stainless hex bolt, M8 × 40".into())),
            Some(Value::Text("Acme Fasteners International".into())),
        ])
        .select(&[1]);
    let mut exec = MemExecutor::new();
    exec.answer(pim::queries::NAMES, vec![first, second]);
    let rows = pim::queries::names(&mut exec, "SKU-1", None).unwrap();
    assert_eq!(rows.len(), 2);
    let mut seen = Vec::new();
    for batch in rows.batches() {
        for row in batch.rows() {
            seen.push((row.name().to_string(), row.brand().to_string()));
        }
    }
    assert_eq!(
        seen,
        [
            ("Bolt".to_string(), "Acme".to_string()),
            (
                "Stainless hex bolt, M8 × 40".to_string(),
                "Acme Fasteners International".to_string()
            ),
        ]
    );
    let first_long = rows.try_for_each(|row| {
        if row.name().len() > 12 {
            ControlFlow::Break(row.brand().to_string())
        } else {
            ControlFlow::Continue(())
        }
    });
    assert_eq!(
        first_long,
        ControlFlow::Break("Acme Fasteners International".to_string())
    );
}

#[test]
fn a_views_function_lends_entity_rows_without_materializing() {
    let mut exec = MemExecutor::new();
    exec.answer(pim::queries::ITEMS_BY_BRAND, vec![items()]);
    let rows = pim::queries::items_by_brand_views(&mut exec, uuid(BRAND)).unwrap();
    let mut dates = Vec::new();
    let flow = rows.try_for_each(|row| {
        dates.push(row.discontinued_on());
        ControlFlow::<()>::Continue(())
    });
    assert!(flow.is_continue());
    assert_eq!(dates, [None, Some(date("2026-11-30"))]);
}

#[test]
fn a_batch_of_the_wrong_shape_is_a_shape_error() {
    let mut wrong = MemBatch::new(&[Kind::Text]);
    wrong.push(&[Some(Value::Text("Bolt".into()))]);
    let mut exec = MemExecutor::new();
    exec.answer(pim::queries::ITEMS_BY_BRAND, vec![wrong]);
    let err = pim::queries::items_by_brand(&mut exec, uuid(BRAND)).unwrap_err();
    assert!(matches!(err, QueryError::Shape(_)), "{err}");
}

#[test]
fn an_executor_error_is_passed_on() {
    let mut exec = MemExecutor::new();
    let err = pim::queries::units(&mut exec, "length").unwrap_err();
    assert!(matches!(err, QueryError::Execute(_)), "{err}");
}

#[test]
fn a_data_change_returns_its_row_count() {
    let mut exec = MemExecutor::new();
    exec.answer_change(pim::queries::RENAME, 1);
    let n = pim::queries::rename(&mut exec, uuid(ITEM_1), "Hex bolt").unwrap();
    assert_eq!(n, 1);
    assert_eq!(exec.calls[0].1[1], "Text(\"Hex bolt\")");
}

#[test]
fn handles_name_the_table_columns_and_foreign_keys() {
    assert_eq!(pim::item::TABLE.name, "item");
    assert_eq!(pim::item::DISCONTINUED_ON.index, 4);
    assert_eq!(pim::item::DISCONTINUED_ON.kind, Kind::Date);
    const { assert!(pim::item::DISCONTINUED_ON.nullable) };
    assert_eq!(pim::item::NAME.qualified(), "item.name");
    assert_eq!(pim::item::FK_ITEM_BRAND_ID.to, "brand");
    assert_eq!(pim::ItemColumn::DiscontinuedOn.name(), "discontinued_on");
    assert_eq!(pim::ItemColumn::ALL.len(), 5);
}

#[test]
fn encoded_kinds_are_decoded_on_access_and_lent_as_bytes() {
    let kinds_ = kinds::SampleSummaryRow::KINDS;
    let mut b = MemBatch::new(kinds_);
    b.push(&[
        Some(Value::Text("caption".into())),
        None,
        Some(parse(kinds_[2], "12345.67")),
        Some(parse(kinds_[3], "2026-12-12 09:30:00+01:00")),
    ]);
    let mut exec = MemExecutor::new();
    exec.answer(kinds::queries::SAMPLE_SUMMARY, vec![b]);
    let rows = kinds::queries::sample_summary(&mut exec, uuid(ITEM_1)).unwrap();
    let flow = rows.try_for_each(|row| {
        assert_eq!(row.caption(), "caption");
        assert_eq!(row.remark(), None);
        assert_eq!(row.total().coefficient(), 1234567);
        assert_eq!(row.total().scale(), 2);
        assert!(!row.total_bytes().is_empty());
        assert_eq!(row.stamp_tz().offset(), 60);
        ControlFlow::<()>::Continue(())
    });
    assert!(flow.is_continue());
}
