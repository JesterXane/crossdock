//! Candidate 2: one combined record per code point. A single tuned multi-stage table maps each code point to the
//! ID of its record, and the deduplicated records hold all ten properties, packed into 12 bytes. One lookup then
//! serves segmentation, case, normalization and collation together, at the cost of a wider ID table and a record
//! read.
//!
//! Record layout (three `u32` words):
//! - word 0: the DUCET value;
//! - word 1: case (bits 0-15), decomposition (bits 16-31);
//! - word 2: gcb (bits 0-4), wb (5-9), sb (10-13), incb (14-15), extpict (16), quick_check (17-22),
//!   ccc (23-30).

use super::{Design, MultiStage, PROPERTY_NAMES, Table};
use crate::props::Property;
use std::collections::HashMap;

/// The record design, built for all ten properties at once.
pub struct Record {
    ids: <MultiStage as Design>::Table<u32>,
    records: Vec<[u32; 3]>,
}

/// (word, shift, bits) of each property, in [`PROPERTY_NAMES`] order.
const FIELDS: [(usize, u32, u32); 10] = [
    (2, 0, 5),   // gcb
    (2, 5, 5),   // wb
    (2, 10, 4),  // sb
    (2, 14, 2),  // incb
    (2, 16, 1),  // extpict
    (1, 0, 16),  // case
    (2, 23, 8),  // ccc
    (1, 16, 16), // decomposition
    (2, 17, 6),  // quick_check
    (0, 0, 32),  // ducet
];

impl Record {
    pub const NAME: &'static str = "combined record";

    pub fn build(props: &[Property]) -> Record {
        let names: Vec<&str> = props.iter().map(|p| p.name).collect();
        assert_eq!(names, PROPERTY_NAMES, "property order");
        let mut records: Vec<[u32; 3]> = Vec::new();
        let mut seen: HashMap<[u32; 3], u32> = HashMap::new();
        let mut ids = Vec::with_capacity(crate::props::CODE_POINTS);
        for c in 0..crate::props::CODE_POINTS {
            let mut r = [0u32; 3];
            for (p, &(word, shift, bits)) in props.iter().zip(&FIELDS) {
                let v = p.values[c];
                assert!(
                    bits == 32 || v < 1 << bits,
                    "{}: value {v} of U+{c:04X} needs more than {bits} bits",
                    p.name
                );
                r[word] |= v << shift;
            }
            let next = records.len() as u32;
            let id = *seen.entry(r).or_insert_with(|| {
                records.push(r);
                next
            });
            ids.push(id);
        }
        Record {
            ids: MultiStage::build(&ids),
            records,
        }
    }

    pub fn records(&self) -> usize {
        self.records.len()
    }

    pub fn bytes(&self) -> usize {
        self.ids.bytes() + self.records.len() * 12
    }

    #[inline(always)]
    fn record(&self, c: u32) -> &[u32; 3] {
        &self.records[self.ids.get(c) as usize]
    }

    #[inline(always)]
    fn field(r: &[u32; 3], i: usize) -> u32 {
        let (word, shift, bits) = FIELDS[i];
        if bits == 32 {
            r[word]
        } else {
            (r[word] >> shift) & ((1 << bits) - 1)
        }
    }

    #[inline(always)]
    fn sum(r: &[u32; 3]) -> u64 {
        (0..10).map(|i| u64::from(Self::field(r, i))).sum()
    }

    /// The wrapping sum of all ten values of every code point of `cps` (the same result as
    /// [`super::Combined::fold_cps`]).
    #[inline(never)]
    pub fn fold_cps(&self, cps: &[u32]) -> u64 {
        cps.iter()
            .fold(0u64, |a, &c| a.wrapping_add(Self::sum(self.record(c))))
    }

    #[inline(never)]
    pub fn fold_text(&self, text: &str) -> u64 {
        text.chars().fold(0u64, |a, c| {
            a.wrapping_add(Self::sum(self.record(c as u32)))
        })
    }

    /// Property `I` (in [`PROPERTY_NAMES`] order) of the record design, as a [`Table`]. `I` is a constant, so each
    /// property's field extraction compiles to fixed shifts, as a dedicated table's would.
    pub fn property<const I: usize>(&self) -> RecordTable<'_, I> {
        const { assert!(I < 10) };
        RecordTable { record: self }
    }
}

/// One property read through the record design: the ID lookup, then the record's field.
pub struct RecordTable<'a, const I: usize> {
    record: &'a Record,
}

impl<const I: usize> Table for RecordTable<'_, I> {
    #[inline(always)]
    fn get(&self, c: u32) -> u32 {
        Record::field(self.record.record(c), I)
    }

    fn bytes(&self) -> usize {
        self.record.bytes()
    }
}
