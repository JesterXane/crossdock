//! **Conjecture B (not verified): SIMD batches.** Lookups of a run of text are independent, so a batch of code
//! points can go through each stage together: compute every stage-1 row, gather them with the CPU's gather
//! instruction (`crossdb_prims::simd::gather`, AVX2 `vpgatherdd` or AVX-512), add the low bits, then gather the
//! data. The conjecture is that the hardware gather, and the memory-level parallelism of issuing a whole batch's
//! loads before using any of them, beat one dependent load chain per code point. It is falsified if it is not
//! faster than the same two-stage table looked up one code point at a time (the cheapest test, run in the same
//! benchmark). Confidence: low; gathers on recent Intel cores issue one load per lane, so the gain, if any, comes
//! from overlapping loads rather than fewer of them.
//!
//! The table is two-stage with 64-entry blocks over all code points below `high_start`, plus one extra block of
//! the high value that every code point at or above `high_start` is sent to, so a batch has no branches.

use super::{Combined, Design, Elem, Table, compact_blocks, elements};
use crossdb_prims::simd::gather::gather;

/// Code points per batch: the gather inputs and outputs of one batch fit in L1.
pub const BATCH: usize = 1024;

pub struct SimdBatched;

pub struct SimdTable<T> {
    stage1: Vec<u32>,
    data: Vec<T>,
    /// `high_start >> 6`: the stage-1 row of the high-value block.
    high_row: u32,
}

impl Design for SimdBatched {
    const NAME: &'static str = "SIMD batches (conjecture B)";
    type Table<T: Elem> = SimdTable<T>;
    fn build<T: Elem>(values: &[u32]) -> SimdTable<T> {
        let high_value = values[0x10FFFF];
        let high_start = (0..values.len())
            .rev()
            .find(|&c| values[c] != high_value)
            .map_or(0, |c| c as u32 + 1)
            .next_multiple_of(64);
        let mut v: Vec<u32> = values[..high_start as usize].to_vec();
        v.extend(std::iter::repeat_n(high_value, 64));
        let v: Vec<T> = elements(&v, 64);
        let (data, stage1) = compact_blocks(&v, 64);
        SimdTable {
            stage1,
            data,
            high_row: high_start >> 6,
        }
    }
}

/// Scratch buffers for one batch.
struct Scratch {
    rows: Vec<u32>,
    bases: Vec<u32>,
}

impl Scratch {
    fn new() -> Scratch {
        Scratch {
            rows: vec![0; BATCH],
            bases: vec![0; BATCH],
        }
    }
}

impl<T: Elem> SimdTable<T> {
    /// The data rows of `cps` (at most [`BATCH`]), in `s.rows`.
    #[inline(always)]
    fn data_rows(&self, cps: &[u32], s: &mut Scratch) {
        let n = cps.len();
        for (r, &c) in s.rows[..n].iter_mut().zip(cps) {
            *r = (c >> 6).min(self.high_row);
        }
        gather(&self.stage1, &s.rows[..n], &mut s.bases[..n]).expect("stage-1 rows are in range");
        for ((r, &b), &c) in s.rows[..n].iter_mut().zip(&s.bases[..n]).zip(cps) {
            // Code points sent to the high block keep any low bits: the block is 64 entries of one value.
            *r = b + (c & 63);
        }
    }

    fn fold_batch(&self, cps: &[u32], s: &mut Scratch, out: &mut [T]) -> u64 {
        let n = cps.len();
        self.data_rows(cps, s);
        gather(&self.data, &s.rows[..n], &mut out[..n]).expect("data rows are in range");
        out[..n].iter().map(|v| u64::from(v.to_u32())).sum()
    }
}

/// Decodes `text` a batch at a time, calling `f` on each batch of code points.
fn batches(text: &str, mut f: impl FnMut(&[u32])) {
    let mut buf = [0u32; BATCH];
    let mut n = 0;
    for c in text.chars() {
        buf[n] = c as u32;
        n += 1;
        if n == BATCH {
            f(&buf);
            n = 0;
        }
    }
    if n > 0 {
        f(&buf[..n]);
    }
}

impl<T: Elem> Table for SimdTable<T> {
    #[inline(always)]
    fn get(&self, c: u32) -> u32 {
        let row = (c >> 6).min(self.high_row);
        self.data[(self.stage1[row as usize] + (c & 63)) as usize].to_u32()
    }

    fn bytes(&self) -> usize {
        self.stage1.len() * 4 + size_of_val(self.data.as_slice())
    }

    fn fold_cps(&self, cps: &[u32]) -> u64 {
        let (mut s, mut out) = (Scratch::new(), vec![T::default(); BATCH]);
        cps.chunks(BATCH)
            .map(|b| self.fold_batch(b, &mut s, &mut out))
            .fold(0u64, u64::wrapping_add)
    }

    fn fold_text(&self, text: &str) -> u64 {
        let (mut s, mut out) = (Scratch::new(), vec![T::default(); BATCH]);
        let mut sum = 0u64;
        batches(text, |b| {
            sum = sum.wrapping_add(self.fold_batch(b, &mut s, &mut out))
        });
        sum
    }
}

impl Combined<SimdBatched> {
    /// One batch of code points through all ten tables.
    fn fold_one(
        &self,
        b: &[u32],
        s: &mut Scratch,
        o8: &mut [u8],
        o16: &mut [u16],
        o32: &mut [u32],
    ) -> u64 {
        let mut sum = 0u64;
        for t in [
            &self.gcb,
            &self.wb,
            &self.sb,
            &self.incb,
            &self.extpict,
            &self.ccc,
            &self.quick_check,
        ] {
            sum = sum.wrapping_add(t.fold_batch(b, s, o8));
        }
        for t in [&self.case, &self.decomposition] {
            sum = sum.wrapping_add(t.fold_batch(b, s, o16));
        }
        sum.wrapping_add(self.ducet.fold_batch(b, s, o32))
    }

    /// The combined fold over UTF-8 text a batch at a time: the text is decoded once per batch, and each of the
    /// ten tables runs its gathers over the batch.
    #[inline(never)]
    pub fn fold_batched(&self, text: &str) -> u64 {
        let mut s = Scratch::new();
        let (mut o8, mut o16, mut o32) = (vec![0u8; BATCH], vec![0u16; BATCH], vec![0u32; BATCH]);
        let mut sum = 0u64;
        batches(text, |b| {
            sum = sum.wrapping_add(self.fold_one(b, &mut s, &mut o8, &mut o16, &mut o32));
        });
        sum
    }

    /// The combined fold over decoded code points a batch at a time.
    #[inline(never)]
    pub fn fold_cps_batched(&self, cps: &[u32]) -> u64 {
        let mut s = Scratch::new();
        let (mut o8, mut o16, mut o32) = (vec![0u8; BATCH], vec![0u16; BATCH], vec![0u32; BATCH]);
        cps.chunks(BATCH)
            .map(|b| self.fold_one(b, &mut s, &mut o8, &mut o16, &mut o32))
            .fold(0u64, u64::wrapping_add)
    }
}
