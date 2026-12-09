//! Frequency coding as BtrBlocks adapts it (Kuschewski et al., SIGMOD 2023, §2.2 "Frequency"): for a column with
//! one dominant value, store "(1) the top value, (2) a bitmap marking which values are the top value and (3) the
//! exception values which are not the top value". The exceptions are a child column the chooser codes again.
//!
//! The top value is the most frequent one; among equally frequent values, the smallest.

use std::collections::HashMap;
use std::hash::Hash;

/// A frequency-coded column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frequency<T> {
    /// The number of values.
    pub count: usize,
    /// The most frequent value.
    pub top: T,
    /// Bit `i` (bit `i % 64` of word `i / 64`) is set where value `i` is the top value.
    pub is_top: Vec<u64>,
    /// The other values, in column order.
    pub exceptions: Vec<T>,
}

/// Codes `values`, or `None` for an empty column.
pub fn encode<T: Ord + Hash + Clone>(values: &[T]) -> Option<Frequency<T>> {
    let mut counts: HashMap<&T, usize> = HashMap::new();
    for v in values {
        *counts.entry(v).or_default() += 1;
    }
    let top = counts
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
        .map(|(v, _)| (*v).clone())?;
    let mut is_top = vec![0u64; values.len().div_ceil(64)];
    let mut exceptions = Vec::new();
    for (i, v) in values.iter().enumerate() {
        if *v == top {
            is_top[i / 64] |= 1 << (i % 64);
        } else {
            exceptions.push(v.clone());
        }
    }
    Some(Frequency {
        count: values.len(),
        top,
        is_top,
        exceptions,
    })
}

/// The values of `f`.
pub fn decode<T: Clone>(f: &Frequency<T>) -> Vec<T> {
    let mut exceptions = f.exceptions.iter();
    (0..f.count)
        .map(|i| {
            if f.is_top[i / 64] >> (i % 64) & 1 == 1 {
                f.top.clone()
            } else {
                exceptions
                    .next()
                    .expect("one exception per clear bit")
                    .clone()
            }
        })
        .collect()
}

/// Value `i` of `f`, or `None` past the end. An exception's index is the number of clear bits before it.
pub fn get<T>(f: &Frequency<T>, i: usize) -> Option<&T> {
    if i >= f.count {
        return None;
    }
    let (word, bit) = (i / 64, i % 64);
    if f.is_top[word] >> bit & 1 == 1 {
        return Some(&f.top);
    }
    let tops_before: u32 = f.is_top[..word].iter().map(|w| w.count_ones()).sum::<u32>()
        + (f.is_top[word] & ((1u64 << bit) - 1)).count_ones();
    f.exceptions.get(i - tops_before as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dominant_value_round_trips() {
        let values: Vec<u64> = (0..1000u64)
            .map(|i| if i % 37 == 0 { i } else { 42 })
            .collect();
        let f = encode(&values).unwrap();
        assert_eq!(f.top, 42);
        assert_eq!(f.exceptions.len(), 28); // 0, 37, ..., 999
        assert_eq!(decode(&f), values);
        for (i, v) in values.iter().enumerate() {
            assert_eq!(get(&f, i), Some(v), "{i}");
        }
        assert_eq!(get(&f, 1000), None);
    }

    #[test]
    fn ties_pick_the_smallest_and_empty_is_none() {
        assert_eq!(encode(&[3u8, 1, 3, 1]).unwrap().top, 1);
        assert!(encode::<u8>(&[]).is_none());
        let s: Vec<Vec<u8>> = vec![b"a".to_vec(), b"b".to_vec(), b"b".to_vec()];
        assert_eq!(decode(&encode(&s).unwrap()), s);
    }
}
