//! The lookup table designs of spike JAM-942, behind one interface.
//!
//! A [`Design`] builds a [`Table`] from one property's flat values (one per code point, [`crate::props`]). Every
//! table answers `get(code point)`, reports its size, and folds a text into a checksum, which is the benchmark's unit
//! of work. [`Combined`] holds the ten properties of the spike in one design, for the combined rate: per code point,
//! all ten values.
//!
//! Index arrays are 32-bit in every design here, so table sizes are comparable between designs. ICU's
//! CodePointTrie uses 16-bit indexes (with an 18-bit extension for large data); its true size is measured through
//! the ICU rivals, which build their tries with ICU's own builders.

mod cptrie;
mod flat;
mod multistage;
mod record;
mod simd;
mod utf8;

pub use cptrie::{CpTrieFast, CpTrieSmall};
pub use flat::Flat;
pub use multistage::{BlockCached, MultiStage};
pub use record::{Record, RecordTable};
pub use simd::SimdBatched;
pub use utf8::Utf8Driven;

use std::collections::HashMap;
use std::fmt::Debug;
use std::hash::Hash;

/// A table element: the stored value type (8, 16 or 32 bits).
/// Every element is also a `crossdb_prims` SIMD [`Element`](crossdb_prims::simd::Element), for the gathers of conjecture B.
pub trait Elem:
    crossdb_prims::simd::Element + Copy + Default + Eq + Hash + Debug + Send + Sync + 'static
{
    fn from_u32(v: u32) -> Self;
    fn to_u32(self) -> u32;
}

macro_rules! elem {
    ($t:ty) => {
        impl Elem for $t {
            #[inline(always)]
            fn from_u32(v: u32) -> Self {
                <$t>::try_from(v).expect("value wider than the table element")
            }
            #[inline(always)]
            fn to_u32(self) -> u32 {
                u32::from(self)
            }
        }
    };
}
elem!(u8);
elem!(u16);
elem!(u32);

/// One property's lookup table.
pub trait Table: Send + Sync {
    /// The value of code point `cp` (`cp` <= U+10FFFF).
    fn get(&self, cp: u32) -> u32;

    /// Bytes of table data (every array the lookup reads).
    fn bytes(&self) -> usize;

    /// The wrapping sum of the values of `cps`.
    fn fold_cps(&self, cps: &[u32]) -> u64 {
        cps.iter()
            .fold(0u64, |a, &c| a.wrapping_add(u64::from(self.get(c))))
    }

    /// The wrapping sum of the values of the code points of `text`, decoding included.
    fn fold_text(&self, text: &str) -> u64 {
        text.chars()
            .fold(0u64, |a, c| a.wrapping_add(u64::from(self.get(c as u32))))
    }
}

/// A table design.
pub trait Design {
    /// The name the report and the harness use.
    const NAME: &'static str;
    type Table<T: Elem>: Table;
    fn build<T: Elem>(values: &[u32]) -> Self::Table<T>;
}

/// Splits `values` into blocks of `len` entries, deduplicating identical blocks and overlapping each new block with
/// the tail of the data where they agree. Returns the data and each block's offset in it.
pub(crate) fn compact_blocks<T: Elem>(values: &[T], len: usize) -> (Vec<T>, Vec<u32>) {
    assert!(values.len().is_multiple_of(len));
    let mut data: Vec<T> = Vec::new();
    let mut seen: HashMap<&[T], u32> = HashMap::new();
    let mut offsets = Vec::with_capacity(values.len() / len);
    for block in values.chunks_exact(len) {
        if let Some(&o) = seen.get(block) {
            offsets.push(o);
            continue;
        }
        // The largest overlap of the data's tail with this block's start.
        let max = len.min(data.len());
        let overlap = (1..=max)
            .rev()
            .find(|&k| data[data.len() - k..] == block[..k])
            .unwrap_or(0);
        let offset = (data.len() - overlap) as u32;
        data.extend_from_slice(&block[overlap..]);
        seen.insert(block, offset);
        offsets.push(offset);
    }
    (data, offsets)
}

/// The values as elements, padded to a multiple of `len` with the default value (0). The padding stands for code
/// points past U+10FFFF, which no lookup reads.
pub(crate) fn elements<T: Elem>(values: &[u32], len: usize) -> Vec<T> {
    let mut v: Vec<T> = values.iter().map(|&x| T::from_u32(x)).collect();
    v.resize(v.len().next_multiple_of(len), T::default());
    v
}

/// The ten properties of the spike, each in its own table of design `D`.
pub struct Combined<D: Design> {
    pub gcb: D::Table<u8>,
    pub wb: D::Table<u8>,
    pub sb: D::Table<u8>,
    pub incb: D::Table<u8>,
    pub extpict: D::Table<u8>,
    pub case: D::Table<u16>,
    pub ccc: D::Table<u8>,
    pub decomposition: D::Table<u16>,
    pub quick_check: D::Table<u8>,
    pub ducet: D::Table<u32>,
}

/// The property names in [`crate::props::all`]'s order, which [`Combined::build`] expects.
pub const PROPERTY_NAMES: [&str; 10] = [
    "gcb",
    "wb",
    "sb",
    "incb",
    "extpict",
    "case",
    "ccc",
    "decomposition",
    "quick_check",
    "ducet",
];

impl<D: Design> Combined<D> {
    pub fn build(props: &[crate::props::Property]) -> Combined<D> {
        let names: Vec<&str> = props.iter().map(|p| p.name).collect();
        assert_eq!(names, PROPERTY_NAMES, "property order");
        let v = |i: usize| props[i].values.as_slice();
        Combined {
            gcb: D::build(v(0)),
            wb: D::build(v(1)),
            sb: D::build(v(2)),
            incb: D::build(v(3)),
            extpict: D::build(v(4)),
            case: D::build(v(5)),
            ccc: D::build(v(6)),
            decomposition: D::build(v(7)),
            quick_check: D::build(v(8)),
            ducet: D::build(v(9)),
        }
    }

    /// The ten tables, in [`PROPERTY_NAMES`] order.
    pub fn tables(&self) -> [&dyn Table; 10] {
        [
            &self.gcb,
            &self.wb,
            &self.sb,
            &self.incb,
            &self.extpict,
            &self.case,
            &self.ccc,
            &self.decomposition,
            &self.quick_check,
            &self.ducet,
        ]
    }

    pub fn bytes(&self) -> usize {
        self.tables().iter().map(|t| t.bytes()).sum()
    }

    /// The wrapping sum of all ten values of every code point of `cps`.
    #[inline(never)]
    pub fn fold_cps(&self, cps: &[u32]) -> u64 {
        cps.iter().fold(0u64, |a, &c| a.wrapping_add(self.all(c)))
    }

    /// The wrapping sum of all ten values of every code point of `text`, decoding included.
    #[inline(never)]
    pub fn fold_text(&self, text: &str) -> u64 {
        text.chars()
            .fold(0u64, |a, c| a.wrapping_add(self.all(c as u32)))
    }

    #[inline(always)]
    fn all(&self, c: u32) -> u64 {
        u64::from(self.gcb.get(c))
            + u64::from(self.wb.get(c))
            + u64::from(self.sb.get(c))
            + u64::from(self.incb.get(c))
            + u64::from(self.extpict.get(c))
            + u64::from(self.case.get(c))
            + u64::from(self.ccc.get(c))
            + u64::from(self.decomposition.get(c))
            + u64::from(self.quick_check.get(c))
            + u64::from(self.ducet.get(c))
    }
}
