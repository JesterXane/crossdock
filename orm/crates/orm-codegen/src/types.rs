//! The DB 23 → Rust type mapping (decision 5; wiki ORM-Rust-Output, "Type mapping"). Generated code names
//! `orm_runtime` as `_rt` (`use ::orm_runtime as _rt;` in each generated module): schema identifiers can't start
//! with `_`, so the alias never collides with a generated name.

use orm_runtime::Kind;

/// How a value of a Rust type is lent out by getters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lend {
    /// Returned by copy.
    Copy,
    /// `String`, lent as `&str`.
    Str,
    /// `Vec<u8>`, lent as `&[u8]`.
    Bytes,
    /// Another owned type, lent as `&T`.
    Ref,
}

/// A column or parameter kind's Rust side.
pub struct RustType {
    /// The owned type, as written in generated code.
    pub owned: &'static str,
    pub lend: Lend,
    /// The `orm_runtime::Param` variant.
    pub param: &'static str,
}

impl RustType {
    /// The type getters return, at lifetime `life` (`'b` for views; empty for an entity's `&self`).
    pub fn lent(&self, life: &str) -> String {
        let r = if life.is_empty() {
            "&".to_string()
        } else {
            format!("&{life} ")
        };
        match self.lend {
            Lend::Copy => self.owned.to_string(),
            Lend::Str => format!("{r}str"),
            Lend::Bytes => format!("{r}[u8]"),
            Lend::Ref => format!("{r}{}", self.owned),
        }
    }
}

const T: &str = "_rt::types::";

/// The Rust side of `kind`.
pub fn rust(kind: &Kind) -> RustType {
    let (owned, lend, param): (&'static str, Lend, &'static str) = match kind {
        Kind::Boolean => ("bool", Lend::Copy, "Boolean"),
        Kind::Int8 => ("i8", Lend::Copy, "Int8"),
        Kind::Int16 => ("i16", Lend::Copy, "Int16"),
        Kind::Int32 => ("i32", Lend::Copy, "Int32"),
        Kind::Int64 => ("i64", Lend::Copy, "Int64"),
        Kind::Int128 => ("i128", Lend::Copy, "Int128"),
        Kind::Int256 => ("_rt::types::I256", Lend::Copy, "Int256"),
        Kind::UInt8 => ("u8", Lend::Copy, "UInt8"),
        Kind::UInt16 => ("u16", Lend::Copy, "UInt16"),
        Kind::UInt32 => ("u32", Lend::Copy, "UInt32"),
        Kind::UInt64 => ("u64", Lend::Copy, "UInt64"),
        Kind::UInt128 => ("u128", Lend::Copy, "UInt128"),
        Kind::UInt256 => ("_rt::types::U256", Lend::Copy, "UInt256"),
        Kind::Decimal { .. } => ("_rt::types::Decimal", Lend::Copy, "Decimal"),
        Kind::Float16 => ("_rt::types::F16", Lend::Copy, "Float16"),
        Kind::Float32 => ("f32", Lend::Copy, "Float32"),
        Kind::Float64 => ("f64", Lend::Copy, "Float64"),
        Kind::Float128 => ("_rt::types::F128", Lend::Copy, "Float128"),
        Kind::Float256 => ("_rt::types::F256", Lend::Copy, "Float256"),
        Kind::Text => ("String", Lend::Str, "Text"),
        Kind::Binary => ("Vec<u8>", Lend::Bytes, "Binary"),
        Kind::Date => ("_rt::types::Date", Lend::Copy, "Date"),
        Kind::Time => ("_rt::types::Time", Lend::Copy, "Time"),
        Kind::TimeTz => ("_rt::types::TimeTz", Lend::Copy, "TimeTz"),
        Kind::Timestamp => ("_rt::types::Timestamp", Lend::Copy, "Timestamp"),
        Kind::TimestampTz => ("_rt::types::TimestampTz", Lend::Copy, "TimestampTz"),
        Kind::IntervalYm => ("_rt::types::IntervalYm", Lend::Copy, "IntervalYm"),
        Kind::IntervalDs => ("_rt::types::IntervalDs", Lend::Copy, "IntervalDs"),
        Kind::Uuid => ("_rt::types::Uuid", Lend::Copy, "Uuid"),
        Kind::Json => ("String", Lend::Str, "Json"),
        Kind::Document => ("_rt::types::Document", Lend::Ref, "Document"),
        Kind::Hierarchy => ("_rt::types::Hierarchy", Lend::Ref, "Hierarchy"),
        Kind::Node => ("_rt::types::GraphElement", Lend::Ref, "Node"),
        Kind::Edge => ("_rt::types::GraphElement", Lend::Ref, "Edge"),
    };
    debug_assert!(!owned.contains("::") || owned.starts_with(T));
    RustType { owned, lend, param }
}

/// The `BatchRef` call that reads a non-NULL cell of `kind` in column `c` of a view (`self.batch`, `self.row`).
pub fn read(kind: &Kind, c: usize) -> String {
    let at = |f: &str| format!("self.batch.{f}({c}, self.row)");
    match kind {
        Kind::Boolean => at("bool_at"),
        Kind::Int8 => at("i8_at"),
        Kind::Int16 => at("i16_at"),
        Kind::Int32 => at("i32_at"),
        Kind::Int64 => at("i64_at"),
        Kind::Int128 => at("i128_at"),
        Kind::Int256 => at("i256_at"),
        Kind::UInt8 => at("u8_at"),
        Kind::UInt16 => at("u16_at"),
        Kind::UInt32 => at("u32_at"),
        Kind::UInt64 => at("u64_at"),
        Kind::UInt128 => at("u128_at"),
        Kind::UInt256 => at("u256_at"),
        Kind::Decimal { precision, scale } => {
            format!("self.batch.decimal_at({c}, self.row, {precision}, {scale})")
        }
        Kind::Float16 => at("f16_at"),
        Kind::Float32 => at("f32_at"),
        Kind::Float64 => at("f64_at"),
        Kind::Float128 => at("f128_at"),
        Kind::Float256 => at("f256_at"),
        Kind::Text => at("text"),
        Kind::Binary => at("bytes"),
        Kind::Date => at("date_at"),
        Kind::Time => at("time_at"),
        Kind::TimeTz => at("time_tz_at"),
        Kind::Timestamp => at("timestamp_at"),
        Kind::TimestampTz => at("timestamp_tz_at"),
        Kind::IntervalYm => at("interval_ym_at"),
        Kind::IntervalDs => at("interval_ds_at"),
        Kind::Uuid => at("uuid_at"),
        Kind::Json => at("json_at"),
        Kind::Document => at("document_at"),
        Kind::Hierarchy => at("hierarchy_at"),
        Kind::Node | Kind::Edge => at("element"),
    }
}

/// The type a view getter returns for a non-NULL cell: borrowed for text, bytes and graph elements, owned for decoded
/// values (decision 15) and copies.
pub fn view_type(kind: &Kind) -> String {
    match kind {
        Kind::Text => "&'b str".to_string(),
        Kind::Binary => "&'b [u8]".to_string(),
        Kind::Node | Kind::Edge => "&'b _rt::types::GraphElement".to_string(),
        k => rust(k).owned.to_string(),
    }
}

/// The `orm_runtime::Kind` expression for `kind`.
pub fn kind_expr(kind: &Kind) -> String {
    match kind {
        Kind::Decimal { precision, scale } => {
            format!("_rt::Kind::decimal({precision}, {scale})")
        }
        k => format!("_rt::Kind::{k:?}"),
    }
}
