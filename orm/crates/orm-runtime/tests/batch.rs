//! `BatchRef::check` (decision 20): a batch that doesn't fit its row type is refused before any getter reads it, and
//! a valid batch from `MemBatch` reads back what was pushed.

#![forbid(unsafe_code)]

use orm_runtime::mem::MemBatch;
use orm_runtime::types::{Uuid, Value};
use orm_runtime::{BatchRef, ColumnData, ColumnRef, Kind, Views};

/// An inline view: length, then up to 12 bytes.
fn inline(bytes: &[u8]) -> [u8; 16] {
    assert!(bytes.len() <= 12);
    let mut v = [0u8; 16];
    v[..4].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    v[4..4 + bytes.len()].copy_from_slice(bytes);
    v
}

/// An out-of-line view: length, a 4-byte prefix, the buffer index and the offset.
fn outline(len: u32, prefix: &[u8; 4], buffer: u32, offset: u32) -> [u8; 16] {
    let mut v = [0u8; 16];
    v[..4].copy_from_slice(&len.to_le_bytes());
    v[4..8].copy_from_slice(prefix);
    v[8..12].copy_from_slice(&buffer.to_le_bytes());
    v[12..].copy_from_slice(&offset.to_le_bytes());
    v
}

fn text_batch<'b>(
    views: &'b [[u8; 16]],
    buffers: &[&'b [u8]],
    validity: &'b [u64],
) -> BatchRef<'b> {
    BatchRef {
        columns: vec![ColumnRef {
            data: ColumnData::Views(Views {
                views,
                buffers: buffers.to_vec(),
            }),
            validity,
        }],
        elements: &[],
        sel: None,
        len: views.len(),
    }
}

fn refusal(b: &BatchRef<'_>, kinds: &[Kind]) -> String {
    b.check(kinds).expect_err("the batch is refused").0
}

#[test]
fn a_valid_text_column_passes_inline_and_out_of_line() {
    let buffer = b"a string longer than twelve bytes";
    let views = [inline(b"short"), outline(33, b"a st", 0, 0)];
    let b = text_batch(&views, &[buffer], &[0b11]);
    b.check(&[Kind::Text]).unwrap();
    assert_eq!(b.text(0, 0), "short");
    assert_eq!(b.text(0, 1), "a string longer than twelve bytes");
}

#[test]
fn the_column_count_must_match() {
    let views = [inline(b"x")];
    let b = text_batch(&views, &[], &[1]);
    assert!(refusal(&b, &[Kind::Text, Kind::Text]).contains("1 column(s), the row type reads 2"));
}

#[test]
fn the_kind_must_match() {
    let views = [inline(b"x")];
    let b = text_batch(&views, &[], &[1]);
    assert!(refusal(&b, &[Kind::Int64]).contains("isn't held as a INT64 column"));
}

#[test]
fn text_must_be_utf8() {
    let views = [inline(&[0xff, 0xfe])];
    let b = text_batch(&views, &[], &[1]);
    assert!(refusal(&b, &[Kind::Text]).contains("aren't UTF-8"));
    // The same bytes are a valid BINARY value.
    b.check(&[Kind::Binary]).unwrap();
}

#[test]
fn a_view_must_stay_inside_its_buffers() {
    let buffer = b"0123456789abcdef";
    for view in [
        outline(16, b"0123", 1, 0),
        outline(16, b"0123", 0, 4),
        outline(16, b"XXXX", 0, 0),
    ] {
        let views = [view];
        let b = text_batch(&views, &[buffer], &[1]);
        assert!(refusal(&b, &[Kind::Binary]).contains("a view outside its buffers"));
    }
}

#[test]
fn null_and_unselected_cells_are_not_read() {
    let views = [inline(&[0xff]), inline(b"ok"), inline(&[0xff])];
    let mut b = text_batch(&views, &[], &[0b110]);
    let sel = [1u32];
    b.sel = Some(&sel);
    b.check(&[Kind::Text]).unwrap();
}

#[test]
fn the_selection_vector_must_be_ascending_and_in_range() {
    let views = [inline(b"a"), inline(b"b")];
    for sel in [&[1u32, 0][..], &[0, 0], &[2]] {
        let mut b = text_batch(&views, &[], &[0b11]);
        b.sel = Some(sel);
        assert!(refusal(&b, &[Kind::Text]).contains("the selection vector"));
    }
}

#[test]
fn lengths_must_match_the_row_count() {
    let views = [inline(b"a"), inline(b"b")];
    let mut b = text_batch(&views, &[], &[0b11]);
    b.len = 3;
    assert!(refusal(&b, &[Kind::Text]).contains("has 2 value(s) for 3 rows"));
    let mut b = text_batch(&views, &[], &[0b11, 0]);
    b.len = 2;
    assert!(refusal(&b, &[Kind::Text]).contains("validity word(s)"));
}

#[test]
fn dates_and_encoded_values_must_be_valid() {
    let days = [i32::MAX];
    let b = BatchRef {
        columns: vec![ColumnRef {
            data: ColumnData::Date(&days),
            validity: &[1],
        }],
        elements: &[],
        sel: None,
        len: 1,
    };
    assert!(refusal(&b, &[Kind::Date]).starts_with("column 0, row 0:"));
    let views = [inline(&[0x01])];
    let b = text_batch(&views, &[], &[1]);
    assert!(refusal(&b, &[Kind::decimal(18, 2)]).starts_with("column 0, row 0:"));
}

#[test]
fn an_element_index_must_be_in_the_table() {
    let indexes = [3u32];
    let b = BatchRef {
        columns: vec![ColumnRef {
            data: ColumnData::Elements(&indexes),
            validity: &[1],
        }],
        elements: &[],
        sel: None,
        len: 1,
    };
    assert!(refusal(&b, &[Kind::Node]).contains("element 3 of a table of 0"));
}

#[test]
fn a_mem_batch_reads_back_every_kind_it_holds() {
    let kinds = [Kind::Int32, Kind::Text, Kind::decimal(9, 3), Kind::Uuid];
    let parse = |k: Kind, t: &str| Some(Value::parse(&k.ty(), t).unwrap());
    let mut m = MemBatch::new(&kinds);
    m.push(&[
        parse(kinds[0], "7"),
        Some(Value::Text(
            "seventy-seven characters? no, just more than twelve".into(),
        )),
        parse(kinds[2], "1.250"),
        parse(kinds[3], "0190a1b2-0000-7000-8000-000000000001"),
    ])
    .push(&[None, None, None, None]);
    let b = m.as_ref();
    b.check(&kinds).unwrap();
    assert_eq!(b.i32_at(0, 0), 7);
    assert_eq!(
        b.text(1, 0),
        "seventy-seven characters? no, just more than twelve"
    );
    assert_eq!(b.decimal_at(2, 0, 9, 3).coefficient(), 1250);
    assert_eq!(
        b.uuid_at(3, 0),
        Uuid::parse("0190a1b2-0000-7000-8000-000000000001").unwrap()
    );
    assert!((0..4).all(|c| b.is_null(c, 1)));
}
