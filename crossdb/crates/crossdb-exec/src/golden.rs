//! The `exec-spill/1` golden examples (rule 14; wiki CrossDB-Storage-Format, "Executor spill files (DB 41)"): each
//! file in `golden/exec-spill/v1` holds the batches here, and every later reader must decode it to their rows.

use crossdb_types::num::{Decimal, F16};
use crossdb_types::time::{Date, IntervalDs, IntervalYm, Time, TimeTz, Timestamp, TimestampTz};
use crossdb_types::ty::Type;
use crossdb_types::uuid::Uuid;
use crossdb_types::value::{GraphElement, Value};

use crate::error::Result;
use crate::spill::encode_file;
use crate::vector::{Batch, BatchBuilder};

/// One golden file: its name, header fields, column types and batches.
#[derive(Clone, Debug)]
pub struct Example {
    pub name: &'static str,
    pub query: u64,
    pub file: u32,
    pub types: Vec<Type>,
    pub batches: Vec<Batch>,
}

impl Example {
    /// The file's bytes.
    pub fn encode(&self) -> Result<Vec<u8>> {
        encode_file(self.query, self.file, &self.types, &self.batches)
    }

    /// The live rows of every batch, in order.
    pub fn rows(&self) -> Result<Vec<Vec<Option<Value>>>> {
        let mut out = Vec::new();
        for b in &self.batches {
            out.extend(b.rows()?);
        }
        Ok(out)
    }
}

fn node(graph: u64, label: u32, key: &[u8]) -> Value {
    Value::Node(GraphElement {
        graph,
        label,
        key: key.to_vec(),
    })
}

fn mixed() -> Example {
    let types = vec![
        Type::Int32,
        Type::Text,
        Type::Decimal {
            precision: 10,
            scale: 2,
        },
        Type::TimestampTz,
        Type::Node,
        Type::Boolean,
    ];
    let mut b = BatchBuilder::new(&types);
    for i in 0..100 {
        b.push_values(&[
            Some(Value::Int32(i)),
            (i % 7 != 0).then(|| Value::Text(format!("row {i} with a longer text"))),
            Some(Value::Decimal(
                Decimal::parse(&format!("{i}.25")).expect("a decimal"),
            )),
            Some(Value::TimestampTz(
                TimestampTz::new(i64::from(i) * 10_000_000, 60).expect("a timestamp"),
            )),
            Some(node(7, 2, &[(i % 3) as u8])),
            Some(Value::Boolean(i % 2 == 0)),
        ])
        .expect("a row");
    }
    let mut batch = b.finish();
    batch.select(|r| r % 5 != 0);
    Example {
        name: "mixed.xspl",
        query: 9,
        file: 3,
        types,
        batches: vec![batch],
    }
}

/// One column of each of the 22 physical kinds.
fn all_kinds() -> Example {
    let types = vec![
        Type::Boolean,
        Type::Int8,
        Type::Int16,
        Type::Int32,
        Type::Int64,
        Type::UInt8,
        Type::UInt16,
        Type::UInt32,
        Type::UInt64,
        Type::Float16,
        Type::Float32,
        Type::Float64,
        Type::Date,
        Type::Time,
        Type::TimeTz,
        Type::Timestamp,
        Type::TimestampTz,
        Type::IntervalYm,
        Type::IntervalDs,
        Type::Uuid,
        Type::Text,
        Type::Node,
    ];
    let row = |k: i64| -> Vec<Option<Value>> {
        vec![
            Some(Value::Boolean(k % 2 == 1)),
            Some(Value::Int8(-(k as i8))),
            Some(Value::Int16(-300 * k as i16)),
            Some(Value::Int32(-70_000 * k as i32)),
            Some(Value::Int64(-5_000_000_000 * k)),
            Some(Value::UInt8(200 + k as u8)),
            Some(Value::UInt16(60_000 + k as u16)),
            Some(Value::UInt32(4_000_000_000 + k as u32)),
            Some(Value::UInt64(u64::MAX - k as u64)),
            Some(Value::Float16(F16(0x3c00 + k as u16))),
            Some(Value::Float32(1.5 * k as f32)),
            Some(Value::Float64(-2.25 * k as f64)),
            Some(Value::Date(Date::new(738_000 + k as i32).expect("a date"))),
            Some(Value::Time(Time::new(36_000_000_000 * k).expect("a time"))),
            Some(Value::TimeTz(
                TimeTz::new(36_000_000_000 * k, -300).expect("a time"),
            )),
            Some(Value::Timestamp(
                Timestamp::new(638_000_000_000_000_000 + k).expect("a timestamp"),
            )),
            Some(Value::TimestampTz(
                TimestampTz::new(638_000_000_000_000_000 + k, 330).expect("a timestamp"),
            )),
            Some(Value::IntervalYm(IntervalYm(14 * k as i32))),
            Some(Value::IntervalDs(IntervalDs(-864_000_000_000 * k))),
            Some(Value::Uuid(Uuid([k as u8; 16]))),
            Some(Value::Text(if k == 1 {
                "short".to_string()
            } else {
                format!("a text longer than twelve bytes, number {k}")
            })),
            Some(node(u64::MAX, k as u32, format!("key-{k}").as_bytes())),
        ]
    };
    let mut b = BatchBuilder::new(&types);
    b.push_values(&row(1)).expect("a row");
    b.push_values(&vec![None; types.len()]).expect("a row");
    b.push_values(&row(3)).expect("a row");
    let first = b.finish();
    b.push_values(&row(4)).expect("a row");
    let second = b.finish();
    Example {
        name: "all-kinds.xspl",
        query: u64::MAX,
        file: u32::MAX,
        types,
        batches: vec![first, second],
    }
}

/// The examples, in the order the wiki lists them.
pub fn examples() -> Vec<Example> {
    vec![
        Example {
            name: "header-only.xspl",
            query: 1,
            file: 0,
            types: vec![Type::Int64, Type::Text, Type::Boolean],
            batches: Vec::new(),
        },
        mixed(),
        all_kinds(),
    ]
}
