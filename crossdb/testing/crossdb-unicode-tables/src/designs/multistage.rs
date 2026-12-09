//! Candidate 1: multi-stage tables tuned per property (the classic layout of the Unicode Standard, section 5.1,
//! "Data Structures for Character Conversion"), with an ASCII fast path and a high cutoff.
//!
//! The builder tries every two-stage shift from 4 to 10 and every three-stage pair of shifts, and keeps the
//! smallest table. Code points at or above `high_start` all have U+10FFFF's value, and U+0000 to U+007F are read
//! from their own 128-entry array.
//!
//! Also here, **conjecture A (not verified)**, the block cache: text comes in runs of one script, so consecutive
//! code points often fall in the same block. The cache keeps the last block's stage-1 result and skips the stage-1
//! load while the block stays the same. It is falsified if its hit rate on the mixed corpus is under about 80%, or
//! if it is not faster than the same table without it.

use super::{Design, Elem, Table, compact_blocks, elements};
use std::collections::HashMap;

pub struct MultiStage;
pub struct BlockCached;

enum Stages {
    Two {
        shift: u32,
        stage1: Vec<u32>,
    },
    Three {
        shift1: u32,
        shift2: u32,
        stage1: Vec<u32>,
        stage2: Vec<u32>,
    },
}

pub struct MultiStageTable<T> {
    ascii: [T; 128],
    stages: Stages,
    data: Vec<T>,
    high_start: u32,
    high_value: u32,
}

impl Design for MultiStage {
    const NAME: &'static str = "multi-stage tuned";
    type Table<T: Elem> = MultiStageTable<T>;
    fn build<T: Elem>(values: &[u32]) -> MultiStageTable<T> {
        MultiStageTable::build(values, false)
    }
}

/// The two-stage table with the smallest size, whose lookups go through the block cache.
pub struct BlockCachedTable<T>(MultiStageTable<T>);

impl Design for BlockCached {
    const NAME: &'static str = "block cache (conjecture A)";
    type Table<T: Elem> = BlockCachedTable<T>;
    fn build<T: Elem>(values: &[u32]) -> BlockCachedTable<T> {
        BlockCachedTable(MultiStageTable::build(values, true))
    }
}

fn bytes_of<T>(stages: &Stages, data: &[T]) -> usize {
    let index = match stages {
        Stages::Two { stage1, .. } => stage1.len(),
        Stages::Three { stage1, stage2, .. } => stage1.len() + stage2.len(),
    };
    128 * size_of::<T>() + index * 4 + size_of_val(data)
}

impl<T: Elem> MultiStageTable<T> {
    fn build(values: &[u32], two_stage_only: bool) -> Self {
        let high_value = values[0x10FFFF];
        let high_start = (0..values.len())
            .rev()
            .find(|&c| values[c] != high_value)
            .map_or(0, |c| c as u32 + 1)
            .max(128);
        let mut best: Option<(Stages, Vec<T>)> = None;
        let mut consider = |stages: Stages, data: Vec<T>| {
            let better = best
                .as_ref()
                .is_none_or(|(s, d)| bytes_of(&stages, &data) < bytes_of(s, d));
            if better {
                best = Some((stages, data));
            }
        };
        for shift in 4..=10 {
            let end = high_start.next_multiple_of(1 << shift) as usize;
            let v: Vec<T> = elements(&padded(values, end, high_value), 1 << shift);
            let (data, stage1) = compact_blocks(&v, 1 << shift);
            consider(Stages::Two { shift, stage1 }, data);
        }
        if !two_stage_only {
            for shift2 in 3..=8 {
                for shift1 in shift2 + 3..=shift2 + 8 {
                    let end = high_start.next_multiple_of(1 << shift1) as usize;
                    let v: Vec<T> = elements(&padded(values, end, high_value), 1 << shift2);
                    let (data, offsets) = compact_blocks(&v, 1 << shift2);
                    let per = 1usize << (shift1 - shift2);
                    let mut stage2 = Vec::new();
                    let mut seen: HashMap<&[u32], u32> = HashMap::new();
                    let mut stage1 = Vec::new();
                    for block in offsets.chunks_exact(per) {
                        let p = *seen.entry(block).or_insert_with(|| {
                            let p = stage2.len() as u32;
                            stage2.extend_from_slice(block);
                            p
                        });
                        stage1.push(p);
                    }
                    consider(
                        Stages::Three {
                            shift1,
                            shift2,
                            stage1,
                            stage2,
                        },
                        data,
                    );
                }
            }
        }
        let (stages, data) = best.expect("at least one shape");
        let mut ascii = [T::default(); 128];
        for (c, a) in ascii.iter_mut().enumerate() {
            *a = T::from_u32(values[c]);
        }
        MultiStageTable {
            ascii,
            stages,
            data,
            high_start,
            high_value,
        }
    }

    /// The chosen shape, for the report: `"2-stage shift 7"` or `"3-stage shifts 11/5"`.
    pub fn shape(&self) -> String {
        match self.stages {
            Stages::Two { shift, .. } => format!("2-stage shift {shift}"),
            Stages::Three { shift1, shift2, .. } => format!("3-stage shifts {shift1}/{shift2}"),
        }
    }
}

/// The values from 0 to `end`, with `high` past U+10FFFF.
fn padded(values: &[u32], end: usize, high: u32) -> Vec<u32> {
    let mut v = values[..end.min(values.len())].to_vec();
    v.resize(end, high);
    v
}

impl<T: Elem> Table for MultiStageTable<T> {
    #[inline(always)]
    fn get(&self, c: u32) -> u32 {
        if c < 128 {
            return self.ascii[c as usize].to_u32();
        }
        if c >= self.high_start {
            return self.high_value;
        }
        match &self.stages {
            Stages::Two { shift, stage1 } => {
                let block = stage1[(c >> shift) as usize];
                self.data[(block + (c & ((1 << shift) - 1))) as usize].to_u32()
            }
            Stages::Three {
                shift1,
                shift2,
                stage1,
                stage2,
            } => {
                let s2 = stage1[(c >> shift1) as usize]
                    + ((c >> shift2) & ((1 << (shift1 - shift2)) - 1));
                let block = stage2[s2 as usize];
                self.data[(block + (c & ((1 << shift2) - 1))) as usize].to_u32()
            }
        }
    }

    fn bytes(&self) -> usize {
        bytes_of(&self.stages, &self.data)
    }
}

impl<T: Elem> BlockCachedTable<T> {
    fn parts(&self) -> (u32, &[u32]) {
        match &self.0.stages {
            Stages::Two { shift, stage1 } => (*shift, stage1),
            Stages::Three { .. } => unreachable!("the block cache is built two-stage only"),
        }
    }

    #[inline(always)]
    fn cached(&self, c: u32, key: &mut u32, base: &mut u32, shift: u32, stage1: &[u32]) -> u32 {
        if c < 128 {
            return self.0.ascii[c as usize].to_u32();
        }
        if c >= self.0.high_start {
            return self.0.high_value;
        }
        let k = c >> shift;
        if k != *key {
            *key = k;
            *base = stage1[k as usize];
        }
        self.0.data[(*base + (c & ((1 << shift) - 1))) as usize].to_u32()
    }

    /// The share of non-ASCII, below-`high_start` code points of `cps` whose block equals the previous one's.
    pub fn hit_rate(&self, cps: &[u32]) -> f64 {
        let (shift, _) = self.parts();
        let (mut hits, mut total, mut key) = (0u64, 0u64, u32::MAX);
        for &c in cps {
            if c < 128 || c >= self.0.high_start {
                continue;
            }
            total += 1;
            if c >> shift == key {
                hits += 1;
            }
            key = c >> shift;
        }
        if total == 0 {
            1.0
        } else {
            hits as f64 / total as f64
        }
    }

    pub fn shape(&self) -> String {
        self.0.shape()
    }
}

impl<T: Elem> Table for BlockCachedTable<T> {
    #[inline(always)]
    fn get(&self, c: u32) -> u32 {
        self.0.get(c)
    }

    fn bytes(&self) -> usize {
        self.0.bytes()
    }

    fn fold_cps(&self, cps: &[u32]) -> u64 {
        let (shift, stage1) = self.parts();
        let (mut key, mut base) = (u32::MAX, 0);
        cps.iter().fold(0u64, |a, &c| {
            a.wrapping_add(u64::from(
                self.cached(c, &mut key, &mut base, shift, stage1),
            ))
        })
    }

    fn fold_text(&self, text: &str) -> u64 {
        let (shift, stage1) = self.parts();
        let (mut key, mut base) = (u32::MAX, 0);
        text.chars().fold(0u64, |a, c| {
            a.wrapping_add(u64::from(
                self.cached(c as u32, &mut key, &mut base, shift, stage1),
            ))
        })
    }
}
