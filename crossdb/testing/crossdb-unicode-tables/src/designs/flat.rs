//! Limit 2 of the spike: one array indexed directly by code point (1,114,112 entries), so a lookup is one load.
//! No layout can read less per lookup; it is far too large to ship (1.1 MB per 8-bit property).

use super::{Design, Elem, Table};

pub struct Flat;

pub struct FlatTable<T> {
    values: Vec<T>,
}

impl Design for Flat {
    const NAME: &'static str = "flat (limit)";
    type Table<T: Elem> = FlatTable<T>;
    fn build<T: Elem>(values: &[u32]) -> FlatTable<T> {
        FlatTable {
            values: values.iter().map(|&v| T::from_u32(v)).collect(),
        }
    }
}

impl<T: Elem> Table for FlatTable<T> {
    #[inline(always)]
    fn get(&self, cp: u32) -> u32 {
        self.values[cp as usize].to_u32()
    }

    fn bytes(&self) -> usize {
        self.values.len() * size_of::<T>()
    }
}
