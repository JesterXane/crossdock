//! Run-length coding, in two forms the chooser picks between:
//!
//! - **Classic RLE** ([`encode`]): each run of equal values becomes a run value and a run length (BtrBlocks,
//!   SIGMOD 2023, §2.2 "RLE"). The run values and lengths are child columns that the chooser codes again.
//! - **FastLanes-RLE** ([`encode_fl`]): per vector of 1024 values, the run values (which may repeat) and an **index
//!   vector** that starts at 0 and grows by one where a new run starts. The index vector is 8-bit when the vector
//!   has at most 256 runs and 16-bit otherwise, and is delta coded in the Unified Transposed Layout ([`crate::delta`]),
//!   so its deltas are 0 or 1 (Afroozeh and Boncz, PVLDB 16(9), 2023, §2.4 "FastLanes-RLE" and Figure 7).
//!
//! Both expose the runs view: the run values and where each run ends.

use crate::VECTOR;
use crate::delta::{self, Delta};

/// A classic run-length-coded column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runs<T> {
    /// The value of each run. Neighbouring runs have different values.
    pub values: Vec<T>,
    /// The length of each run, at least 1.
    pub lengths: Vec<u32>,
}

impl<T> Runs<T> {
    /// The exclusive end position of each run.
    pub fn ends(&self) -> Vec<u64> {
        let mut end = 0u64;
        self.lengths
            .iter()
            .map(|&l| {
                end += u64::from(l);
                end
            })
            .collect()
    }

    /// The average run length, as BtrBlocks' chooser uses it (§3.1).
    pub fn average_length(&self) -> f64 {
        let n: u64 = self.lengths.iter().map(|&l| u64::from(l)).sum();
        if self.lengths.is_empty() {
            0.0
        } else {
            n as f64 / self.lengths.len() as f64
        }
    }
}

/// Codes `values` as runs. A run is at most `u32::MAX` values long; a longer one is split.
pub fn encode<T: PartialEq + Clone>(values: &[T]) -> Runs<T> {
    let mut runs = Runs {
        values: Vec::new(),
        lengths: Vec::new(),
    };
    for v in values {
        match (runs.values.last(), runs.lengths.last_mut()) {
            (Some(last), Some(len)) if last == v && *len < u32::MAX => *len += 1,
            _ => {
                runs.values.push(v.clone());
                runs.lengths.push(1);
            }
        }
    }
    runs
}

/// The values of `r`.
pub fn decode<T: Clone>(r: &Runs<T>) -> Vec<T> {
    let mut out = Vec::new();
    for (v, &l) in r.values.iter().zip(&r.lengths) {
        out.extend(std::iter::repeat_n(v.clone(), l as usize));
    }
    out
}

/// Value `i` of `r`, given the run ends of [`Runs::ends`], or `None` past the end.
pub fn get<'a, T>(r: &'a Runs<T>, ends: &[u64], i: u64) -> Option<&'a T> {
    let run = ends.partition_point(|&e| e <= i);
    r.values.get(run)
}

/// A FastLanes-RLE-coded column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlRle<T> {
    /// The number of values.
    pub count: usize,
    /// The run values of every vector, one vector after another.
    pub run_values: Vec<T>,
    /// The number of runs in each vector.
    pub runs: Vec<u32>,
    /// Each vector's index vector, delta coded at 8 bits (at most 256 runs) or 16 bits.
    pub index: Vec<Delta>,
}

/// The index width FastLanes-RLE uses for a vector with `runs` runs: 8 bits up to 256 runs, 16 bits above.
pub const fn index_bits(runs: usize) -> u32 {
    if runs <= 256 { 8 } else { 16 }
}

/// Codes `values` in FastLanes-RLE.
pub fn encode_fl<T: PartialEq + Clone>(values: &[T]) -> FlRle<T> {
    let mut out = FlRle {
        count: values.len(),
        run_values: Vec::new(),
        runs: Vec::new(),
        index: Vec::new(),
    };
    for chunk in values.chunks(VECTOR) {
        let mut idx = Vec::with_capacity(chunk.len());
        let start = out.run_values.len();
        for (i, v) in chunk.iter().enumerate() {
            if i == 0 || chunk[i - 1] != *v {
                out.run_values.push(v.clone());
            }
            idx.push((out.run_values.len() - start - 1) as u64);
        }
        let runs = out.run_values.len() - start;
        out.runs.push(runs as u32);
        out.index.push(delta::encode(&idx, index_bits(runs)));
    }
    out
}

/// The values of `f`.
pub fn decode_fl<T: Clone>(f: &FlRle<T>) -> Vec<T> {
    let mut out = Vec::with_capacity(f.count);
    let mut start = 0usize;
    for (runs, index) in f.runs.iter().zip(&f.index) {
        for i in delta::decode(index) {
            out.push(f.run_values[start + i as usize].clone());
        }
        start += *runs as usize;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_runs_round_trip() {
        let values = [5u64, 5, 5, 7, 7, 5, 9];
        let r = encode(&values);
        assert_eq!(r.values, vec![5, 7, 5, 9]);
        assert_eq!(r.lengths, vec![3, 2, 1, 1]);
        assert_eq!(r.ends(), vec![3, 5, 6, 7]);
        assert_eq!(decode(&r), values);
        let ends = r.ends();
        for (i, v) in values.iter().enumerate() {
            assert_eq!(get(&r, &ends, i as u64), Some(v));
        }
        assert_eq!(get(&r, &ends, 7), None);
        assert!((r.average_length() - 7.0 / 4.0).abs() < 1e-12);
        assert_eq!(encode::<u8>(&[]).values.len(), 0);
    }

    #[test]
    fn fastlanes_rle_index_deltas_are_zero_or_one() {
        let values: Vec<u64> = (0..3000u64).map(|i| (i / 7) % 5).collect();
        let f = encode_fl(&values);
        assert_eq!(f.runs.len(), 3);
        for d in &f.index {
            assert!(d.deltas.iter().all(|&x| x <= 1));
        }
        assert_eq!(decode_fl(&f), values);
    }

    #[test]
    fn many_short_runs_use_16_bit_indexes() {
        let values: Vec<u32> = (0..2500u32).collect();
        let f = encode_fl(&values);
        assert_eq!(f.index[0].bits, 16);
        assert_eq!(decode_fl(&f), values);
        let few = encode_fl(&vec![1u8; 1500]);
        assert_eq!(few.index[0].bits, 8);
        assert_eq!(few.runs, vec![1, 1]);
        assert_eq!(decode_fl(&few), vec![1u8; 1500]);
    }
}
