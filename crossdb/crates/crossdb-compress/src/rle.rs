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
use crate::block::{Codec, Data, DecodeError, NodeIn, Out, Problem, ValueType, fixed_bits, node};
use crate::choose::Ctx;
use crate::delta::{self, Delta};

/// Splits `data` into runs: the run values (as `data`'s type) and each run's length.
fn data_runs(data: &Data) -> (Data, Vec<u32>) {
    match data {
        Data::Fixed { ty, bits } => {
            let r = encode(bits);
            (
                Data::Fixed {
                    ty: *ty,
                    bits: r.values,
                },
                r.lengths,
            )
        }
        Data::Bytes(s) => {
            let r = encode(s);
            (Data::Bytes(r.values), r.lengths)
        }
    }
}

/// The runs view: the run values and each run's exclusive end.
pub(crate) fn encode_data_runs(data: &Data) -> (Data, Vec<u32>) {
    let (values, lengths) = data_runs(data);
    let mut end = 0u32;
    (
        values,
        lengths
            .iter()
            .map(|&l| {
                end += l;
                end
            })
            .collect(),
    )
}

/// Value `i` of `values` repeated `times` times each, into a column of `values`' type.
fn expand(
    n: &NodeIn,
    values: &Data,
    times: impl Iterator<Item = (usize, usize)> + Clone,
) -> Result<Data, DecodeError> {
    // Streamed twice (size check, then output), never collected: no per-value intermediate (working memory).
    let pairs = times;
    Ok(match values {
        Data::Fixed { ty, bits } => Data::Fixed {
            ty: *ty,
            bits: pairs
                .flat_map(|(i, k)| std::iter::repeat_n(bits[i], k))
                .collect(),
        },
        Data::Bytes(s) => {
            n.check_size(
                pairs
                    .clone()
                    .map(|(i, k)| (s[i].len() as u64 + 4).saturating_mul(k as u64))
                    .fold(0u64, u64::saturating_add),
                "run values",
            )?;
            Data::Bytes(
                pairs
                    .flat_map(|(i, k)| std::iter::repeat_n(s[i].clone(), k))
                    .collect(),
            )
        }
    })
}

/// The `rle/1` node of `data`: run values and run lengths minus one (`u16`) as children.
pub(crate) fn encode_node(data: &Data, depth: u8, ctx: &mut Ctx) -> Option<Vec<u8>> {
    let (values, lengths) = data_runs(data);
    let lengths = Data::Fixed {
        ty: ValueType::U16,
        bits: lengths.iter().map(|&l| u64::from(l) - 1).collect(),
    };
    let children = [
        ctx.child(&values, depth + 1),
        ctx.child(&lengths, depth + 1),
    ];
    Some(node(
        Codec::Rle,
        data.ty(),
        depth,
        data.len(),
        Out::default(),
        &children,
    ))
}

/// Reads an `rle/1` node.
pub(crate) fn decode_node(n: &mut NodeIn) -> Result<Data, DecodeError> {
    let values = n.child(n.ty, None, "rle run values")?;
    let lengths = n.child(ValueType::U16, Some(values.len()), "rle run lengths")?;
    let lengths = fixed_bits(&lengths);
    let total: u64 = lengths.iter().map(|&l| l + 1).sum();
    if total != n.count as u64 {
        return Err(n.err(
            "rle run lengths",
            Problem::Mismatch {
                expected: n.count as u64,
                found: total,
            },
        ));
    }
    expand(
        n,
        &values,
        lengths
            .iter()
            .enumerate()
            .map(|(i, &l)| (i, l as usize + 1)),
    )
}

/// The `fl-rle/1` node of `data`: run values, index bases and index deltas as children.
pub(crate) fn encode_fl_node(data: &Data, depth: u8, ctx: &mut Ctx) -> Option<Vec<u8>> {
    let (values, runs, index) = match data {
        Data::Fixed { ty, bits } => {
            let f = encode_fl(bits);
            (
                Data::Fixed {
                    ty: *ty,
                    bits: f.run_values,
                },
                f.runs,
                f.index,
            )
        }
        Data::Bytes(s) => {
            let f = encode_fl(s);
            (Data::Bytes(f.run_values), f.runs, f.index)
        }
    };
    let width = if runs.iter().any(|&r| r > 256) { 16 } else { 8 };
    let mut bases = Vec::new();
    let mut deltas = Vec::new();
    for d in &index {
        // Recode each vector's index at the block's width.
        let d = delta::encode(&delta::decode(d), width);
        bases.extend(d.bases);
        deltas.extend(d.deltas);
    }
    let ity = ValueType::unsigned(width);
    let mut p = Out::default();
    p.u8(width as u8).zeros(7);
    let children = [
        ctx.child(&values, depth + 1),
        ctx.child(
            &Data::Fixed {
                ty: ity,
                bits: bases,
            },
            depth + 1,
        ),
        ctx.child(
            &Data::Fixed {
                ty: ity,
                bits: deltas,
            },
            depth + 1,
        ),
    ];
    Some(node(
        Codec::FlRle,
        data.ty(),
        depth,
        data.len(),
        p,
        &children,
    ))
}

/// Reads an `fl-rle/1` node.
pub(crate) fn decode_fl_node(n: &mut NodeIn) -> Result<Data, DecodeError> {
    let at = 16;
    let width = u32::from(n.u8("fl-rle index width")?);
    if width != 8 && width != 16 {
        return Err(n.err_at(
            at,
            "fl-rle index width",
            Problem::OutOfRange {
                value: u64::from(width),
                min: 8,
                max: 16,
            },
        ));
    }
    n.reserved(7, "fl-rle reserved")?;
    let vectors = n.count.div_ceil(VECTOR);
    let lanes = delta::lanes(width);
    let ity = ValueType::unsigned(width);
    let values = n.child(n.ty, None, "fl-rle run values")?;
    let bases = n.child(ity, Some(vectors * lanes), "fl-rle index bases")?;
    let deltas = n.child(ity, Some(vectors * VECTOR), "fl-rle index deltas")?;
    let (bases, deltas) = (fixed_bits(&bases), fixed_bits(&deltas));
    let count = n.count;
    let mut runs_per_vector = Vec::with_capacity(vectors);
    // The canonical index: it starts at 0 and climbs by 0 or 1 (padding is checked by `decode_checked`).
    let index = delta::decode_checked(width, count, bases, deltas, |v, out| {
        let real = (count - v * VECTOR).min(VECTOR);
        if out[0] != 0 {
            return Err(("fl-rle index", v * VECTOR));
        }
        if let Some(i) = (1..real).find(|&i| out[i].wrapping_sub(out[i - 1]) > 1) {
            return Err(("fl-rle index", v * VECTOR + i));
        }
        runs_per_vector.push(out[real - 1] as usize + 1);
        Ok(())
    })
    .map_err(|(field, index)| {
        n.err(
            field,
            Problem::NonCanonical {
                index: index as u64,
            },
        )
    })?;
    let wide = runs_per_vector.iter().any(|&r| r > 256);
    if wide != (width == 16) {
        return Err(n.err_at(
            at,
            "fl-rle index width",
            Problem::Mismatch {
                expected: if wide { 16 } else { 8 },
                found: u64::from(width),
            },
        ));
    }
    let total: usize = runs_per_vector.iter().sum();
    if total != values.len() {
        return Err(n.err(
            "fl-rle run values",
            Problem::Mismatch {
                expected: total as u64,
                found: values.len() as u64,
            },
        ));
    }
    // Make each index absolute (a run number over all vectors), in place.
    let mut index = index;
    let mut start = 0u64;
    for (v, &runs) in runs_per_vector.iter().enumerate() {
        let real = (count - v * VECTOR).min(VECTOR);
        for i in &mut index[v * VECTOR..v * VECTOR + real] {
            *i += start;
        }
        start += runs as u64;
    }
    expand(n, &values, index.iter().map(|&i| (i as usize, 1)))
}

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
