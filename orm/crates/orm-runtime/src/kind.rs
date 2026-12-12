//! The column kinds generated code reads: one per schema type (wiki ORM-Schema-Format, "Types"), with how DB 41
//! holds it in a batch (wiki ORM-Rust-Output, "Type mapping").

use crossdb_types::ty::Type;

use crate::batch::ColumnData;

/// A schema type, as a generated row type declares it in a `const`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Boolean,
    Int8,
    Int16,
    Int32,
    Int64,
    Int128,
    Int256,
    UInt8,
    UInt16,
    UInt32,
    UInt64,
    UInt128,
    UInt256,
    Decimal { precision: u8, scale: u8 },
    Float16,
    Float32,
    Float64,
    Float128,
    Float256,
    Text,
    Binary,
    Date,
    Time,
    TimeTz,
    Timestamp,
    TimestampTz,
    IntervalYm,
    IntervalDs,
    Uuid,
    Json,
    Document,
    Hierarchy,
    Node,
    Edge,
}

impl Kind {
    /// `Kind::Decimal`, as a call so generated code stays on one line.
    pub const fn decimal(precision: u8, scale: u8) -> Kind {
        Kind::Decimal { precision, scale }
    }

    /// The kind of a DB 23 type, or `None` for a type a schema column can't have (`ARRAY`, `ROW`, `PATH`, …).
    pub fn of(ty: &Type) -> Option<Kind> {
        Some(match ty {
            Type::Boolean => Kind::Boolean,
            Type::Int8 => Kind::Int8,
            Type::Int16 => Kind::Int16,
            Type::Int32 => Kind::Int32,
            Type::Int64 => Kind::Int64,
            Type::Int128 => Kind::Int128,
            Type::Int256 => Kind::Int256,
            Type::UInt8 => Kind::UInt8,
            Type::UInt16 => Kind::UInt16,
            Type::UInt32 => Kind::UInt32,
            Type::UInt64 => Kind::UInt64,
            Type::UInt128 => Kind::UInt128,
            Type::UInt256 => Kind::UInt256,
            Type::Decimal { precision, scale } => Kind::Decimal {
                precision: *precision,
                scale: *scale,
            },
            Type::Float16 => Kind::Float16,
            Type::Float32 => Kind::Float32,
            Type::Float64 => Kind::Float64,
            Type::Float128 => Kind::Float128,
            Type::Float256 => Kind::Float256,
            Type::Text => Kind::Text,
            Type::Binary => Kind::Binary,
            Type::Date => Kind::Date,
            Type::Time => Kind::Time,
            Type::TimeTz => Kind::TimeTz,
            Type::Timestamp => Kind::Timestamp,
            Type::TimestampTz => Kind::TimestampTz,
            Type::IntervalYm => Kind::IntervalYm,
            Type::IntervalDs => Kind::IntervalDs,
            Type::Uuid => Kind::Uuid,
            Type::Json => Kind::Json,
            Type::Document => Kind::Document,
            Type::Hierarchy => Kind::Hierarchy,
            Type::Node => Kind::Node,
            Type::Edge => Kind::Edge,
            _ => return None,
        })
    }

    /// The DB 23 type.
    pub fn ty(&self) -> Type {
        match *self {
            Kind::Boolean => Type::Boolean,
            Kind::Int8 => Type::Int8,
            Kind::Int16 => Type::Int16,
            Kind::Int32 => Type::Int32,
            Kind::Int64 => Type::Int64,
            Kind::Int128 => Type::Int128,
            Kind::Int256 => Type::Int256,
            Kind::UInt8 => Type::UInt8,
            Kind::UInt16 => Type::UInt16,
            Kind::UInt32 => Type::UInt32,
            Kind::UInt64 => Type::UInt64,
            Kind::UInt128 => Type::UInt128,
            Kind::UInt256 => Type::UInt256,
            Kind::Decimal { precision, scale } => Type::Decimal { precision, scale },
            Kind::Float16 => Type::Float16,
            Kind::Float32 => Type::Float32,
            Kind::Float64 => Type::Float64,
            Kind::Float128 => Type::Float128,
            Kind::Float256 => Type::Float256,
            Kind::Text => Type::Text,
            Kind::Binary => Type::Binary,
            Kind::Date => Type::Date,
            Kind::Time => Type::Time,
            Kind::TimeTz => Type::TimeTz,
            Kind::Timestamp => Type::Timestamp,
            Kind::TimestampTz => Type::TimestampTz,
            Kind::IntervalYm => Type::IntervalYm,
            Kind::IntervalDs => Type::IntervalDs,
            Kind::Uuid => Type::Uuid,
            Kind::Json => Type::Json,
            Kind::Document => Type::Document,
            Kind::Hierarchy => Type::Hierarchy,
            Kind::Node => Type::Node,
            Kind::Edge => Type::Edge,
        }
    }

    /// The type's CrossQL name.
    pub fn name(&self) -> String {
        self.ty().name()
    }

    /// Whether DB 41 holds this kind as `row-key/1` value bytes behind a view (its decision 26).
    pub fn is_encoded(&self) -> bool {
        matches!(
            self,
            Kind::Int128
                | Kind::Int256
                | Kind::UInt128
                | Kind::UInt256
                | Kind::Decimal { .. }
                | Kind::Float128
                | Kind::Float256
                | Kind::Json
                | Kind::Document
                | Kind::Hierarchy
        )
    }

    /// Whether `data` is how DB 41 holds this kind.
    pub fn fits(&self, data: &ColumnData<'_>) -> bool {
        use ColumnData as D;
        match self {
            Kind::Boolean => matches!(data, D::Bool(_)),
            Kind::Int8 => matches!(data, D::I8(_)),
            Kind::Int16 => matches!(data, D::I16(_)),
            Kind::Int32 => matches!(data, D::I32(_)),
            Kind::Int64 => matches!(data, D::I64(_)),
            Kind::UInt8 => matches!(data, D::U8(_)),
            Kind::UInt16 => matches!(data, D::U16(_)),
            Kind::UInt32 => matches!(data, D::U32(_)),
            Kind::UInt64 => matches!(data, D::U64(_)),
            Kind::Float16 => matches!(data, D::F16(_)),
            Kind::Float32 => matches!(data, D::F32(_)),
            Kind::Float64 => matches!(data, D::F64(_)),
            Kind::Date => matches!(data, D::Date(_)),
            Kind::Time => matches!(data, D::Time(_)),
            Kind::TimeTz => matches!(data, D::TimeTz(..)),
            Kind::Timestamp => matches!(data, D::Timestamp(_)),
            Kind::TimestampTz => matches!(data, D::TimestampTz(..)),
            Kind::IntervalYm => matches!(data, D::IntervalYm(_)),
            Kind::IntervalDs => matches!(data, D::IntervalDs(_)),
            Kind::Uuid => matches!(data, D::Uuid(_)),
            Kind::Node | Kind::Edge => matches!(data, D::Elements(_)),
            Kind::Text | Kind::Binary => matches!(data, D::Views(_)),
            _ => self.is_encoded() && matches!(data, D::Views(_)),
        }
    }
}
