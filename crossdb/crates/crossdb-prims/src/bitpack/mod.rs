//! Bit-packed integer layouts, as defined on the wiki page CrossDB-Storage-Format:
//!
//! - [`fastlanes`]: `fastlanes-pack/1`, the 1024-bit interleaved layout of FastLanes (Afroozeh and Boncz, PVLDB
//!   16(9), 2023), byte for byte the layout of the authors' own kernels, and `fastlanes-transpose/1`, its Unified
//!   Transposed Layout;
//! - [`seq`]: `seq-pack/1`, values one after another, least significant bit first (the bit order of Parquet's
//!   RLE/bit-packing hybrid).
//!
//! Packing checks that every value fits its width. Unpacking runs on the best [`crate::simd::Tier`] the CPU has.

pub mod fastlanes;
pub mod seq;

/// Why packing or unpacking was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackError {
    /// The bit width is above the value type's width (or above 64).
    WidthTooLarge { width: u32, max: u32 },
    /// A value has a bit set at or above the width.
    ValueTooWide { index: usize },
    /// A buffer has the wrong number of elements.
    WrongLength { expected: usize, actual: usize },
    /// A FastLanes vector has more than 1024 values.
    TooManyValues { count: usize },
    /// A padding value of a partial FastLanes vector, or a padding bit of a sequential run, is not zero.
    NonZeroPadding { index: usize },
}

impl std::fmt::Display for PackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PackError::WidthTooLarge { width, max } => {
                write!(f, "bit width {width} is above {max}")
            }
            PackError::ValueTooWide { index } => {
                write!(f, "value {index} does not fit the bit width")
            }
            PackError::WrongLength { expected, actual } => {
                write!(f, "expected {expected} elements, got {actual}")
            }
            PackError::TooManyValues { count } => {
                write!(f, "{count} values do not fit one 1024-value vector")
            }
            PackError::NonZeroPadding { index } => write!(f, "padding at {index} is not zero"),
        }
    }
}

impl std::error::Error for PackError {}
