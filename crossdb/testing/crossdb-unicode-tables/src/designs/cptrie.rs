//! The proven design: our own from-scratch implementation of ICU's CodePointTrie layout (ICU's `ucptrie.h` and the
//! design notes at <https://unicode-org.github.io/icu/design/struct/utrie>), in its two variants:
//!
//! - **fast:** every BMP code point (U+0000 to U+FFFF) is one index load plus one data load,
//!   `data[index[c >> 6] + (c & 63)]`;
//! - **small:** only U+0000 to U+0FFF takes that path.
//!
//! Every other code point below `high_start` goes through three index levels: `c >> 14`, then `(c >> 9) & 31`, then
//! `(c >> 4) & 31`, into 16-entry data blocks. Code points at or above `high_start` all have the same value, the
//! value of U+10FFFF, so they need no table at all. The shift constants are ICU's.
//!
//! Differences from ICU: index entries are 32-bit (ICU's are 16-bit, with an 18-bit form for large data), and the
//! builder deduplicates and overlaps data blocks but does not overlap index blocks. Both make our tables somewhat
//! larger than ICU's; ICU's own builder output is measured as a rival.

use super::{Design, Elem, Table, compact_blocks, elements};
use std::collections::HashMap;

const FAST_SHIFT: u32 = 6;
const FAST_MASK: u32 = (1 << FAST_SHIFT) - 1;
const SHIFT_1: u32 = 14;
const SHIFT_2: u32 = 9;
const SHIFT_3: u32 = 4;
const INDEX_2_MASK: u32 = (1 << (SHIFT_1 - SHIFT_2)) - 1;
const INDEX_3_MASK: u32 = (1 << (SHIFT_2 - SHIFT_3)) - 1;
const SMALL_DATA_MASK: u32 = (1 << SHIFT_3) - 1;
const CP_PER_INDEX_2_ENTRY: u32 = 1 << SHIFT_2;

pub struct CpTrieFast;
pub struct CpTrieSmall;

pub struct CpTrie<T, const FAST_LIMIT: u32> {
    index: Vec<u32>,
    data: Vec<T>,
    /// Where `index` holds entry `c >> 14` = 0 of index-1 (it may be negative for the fast variant: index-1 starts
    /// at `c >> 14` = 4 there, after the BMP).
    i1_base: u32,
    high_start: u32,
    high_value: u32,
}

impl Design for CpTrieFast {
    const NAME: &'static str = "CodePointTrie fast (proven)";
    type Table<T: Elem> = CpTrie<T, 0x1_0000>;
    fn build<T: Elem>(values: &[u32]) -> Self::Table<T> {
        CpTrie::build(values)
    }
}

impl Design for CpTrieSmall {
    const NAME: &'static str = "CodePointTrie small (proven)";
    type Table<T: Elem> = CpTrie<T, 0x1000>;
    fn build<T: Elem>(values: &[u32]) -> Self::Table<T> {
        CpTrie::build(values)
    }
}

/// Deduplicates fixed-length blocks into one array, returning each block's position.
struct Blocks {
    out: Vec<u32>,
    seen: HashMap<Vec<u32>, u32>,
}

impl Blocks {
    fn new() -> Blocks {
        Blocks {
            out: Vec::new(),
            seen: HashMap::new(),
        }
    }
    fn add(&mut self, block: Vec<u32>) -> u32 {
        if let Some(&p) = self.seen.get(&block) {
            return p;
        }
        let p = self.out.len() as u32;
        self.out.extend_from_slice(&block);
        self.seen.insert(block, p);
        p
    }
}

impl<T: Elem, const FAST_LIMIT: u32> CpTrie<T, FAST_LIMIT> {
    fn build(values: &[u32]) -> Self {
        assert_eq!(values.len(), crate::props::CODE_POINTS);
        let high_value = values[0x10FFFF];
        let last = (0..values.len())
            .rev()
            .find(|&c| values[c] != high_value)
            .map_or(0, |c| c as u32 + 1);
        let high_start = last.next_multiple_of(CP_PER_INDEX_2_ENTRY).max(FAST_LIMIT);

        // The fast part: 64-entry blocks for U+0000 to FAST_LIMIT - 1.
        let fast_values: Vec<T> = elements(&values[..FAST_LIMIT as usize], 64);
        let (mut data, fast_offsets) = compact_blocks(&fast_values, 64);

        // The small part: 16-entry data blocks, found anywhere in the data so far, or appended.
        let mut windows: HashMap<Vec<T>, u32> = HashMap::new();
        for (i, w) in data.windows(16).enumerate() {
            windows.entry(w.to_vec()).or_insert(i as u32);
        }
        // Index-1 covers c >> 14 from 0 (small) or from 4 (fast: the BMP is all fast).
        let first_i1 = if FAST_LIMIT == 0x1_0000 { 4 } else { 0 };
        let end = high_start.next_multiple_of(1 << SHIFT_1);
        let mut index3 = Blocks::new();
        let mut index2 = Blocks::new();
        let mut i1_entries = Vec::new();
        for chunk1 in (first_i1 << SHIFT_1..end).step_by(1 << SHIFT_1) {
            let mut i2_block = Vec::with_capacity(32);
            for chunk2 in (chunk1..chunk1 + (1 << SHIFT_1)).step_by(1 << SHIFT_2) {
                let mut i3_block = Vec::with_capacity(32);
                for start in (chunk2..chunk2 + (1 << SHIFT_2)).step_by(1 << SHIFT_3) {
                    let block: Vec<T> = (start..start + 16)
                        .map(|c| T::from_u32(values.get(c as usize).copied().unwrap_or(high_value)))
                        .collect();
                    let offset = match windows.get(&block) {
                        Some(&o) => o,
                        None => {
                            let o = data.len() as u32;
                            data.extend_from_slice(&block);
                            let from = data.len().saturating_sub(31);
                            for i in from..=data.len() - 16 {
                                windows.entry(data[i..i + 16].to_vec()).or_insert(i as u32);
                            }
                            o
                        }
                    };
                    i3_block.push(offset);
                }
                i2_block.push(index3.add(i3_block));
            }
            i1_entries.push(index2.add(i2_block));
        }

        // Layout: [fast index][index-1][index-2 blocks][index-3 blocks].
        let fast_len = fast_offsets.len() as u32;
        let i2_at = fast_len + i1_entries.len() as u32;
        let i3_at = i2_at + index2.out.len() as u32;
        let mut index = fast_offsets;
        index.extend(i1_entries.iter().map(|&p| i2_at + p));
        index.extend(index2.out.iter().map(|&p| i3_at + p));
        index.extend(index3.out);
        CpTrie {
            index,
            data,
            i1_base: fast_len - first_i1,
            high_start,
            high_value,
        }
    }

    #[inline(always)]
    fn small_index(&self, c: u32) -> usize {
        let i1 = (self.i1_base + (c >> SHIFT_1)) as usize;
        let i2 = (self.index[i1] + ((c >> SHIFT_2) & INDEX_2_MASK)) as usize;
        let i3 = (self.index[i2] + ((c >> SHIFT_3) & INDEX_3_MASK)) as usize;
        (self.index[i3] + (c & SMALL_DATA_MASK)) as usize
    }
}

impl<T: Elem, const FAST_LIMIT: u32> Table for CpTrie<T, FAST_LIMIT> {
    #[inline(always)]
    fn get(&self, c: u32) -> u32 {
        if c < FAST_LIMIT {
            self.data[(self.index[(c >> FAST_SHIFT) as usize] + (c & FAST_MASK)) as usize].to_u32()
        } else if c < self.high_start {
            self.data[self.small_index(c)].to_u32()
        } else {
            self.high_value
        }
    }

    fn bytes(&self) -> usize {
        self.index.len() * 4 + self.data.len() * size_of::<T>()
    }
}
