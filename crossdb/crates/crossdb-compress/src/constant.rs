//! Constant coding: every value of the column is the same, so only that value and the count are kept. BtrBlocks
//! calls it "One Value" (Kuschewski et al., "BtrBlocks: Efficient Columnar Compression for Data Lakes", SIGMOD
//! 2023, Figure 3).

/// The value every element of `values` equals, or `None` if `values` is empty or holds two different values.
pub fn detect<T: PartialEq + Clone>(values: &[T]) -> Option<T> {
    let first = values.first()?;
    values.iter().all(|v| v == first).then(|| first.clone())
}

/// `count` copies of `value`.
pub fn decode<T: Clone>(value: &T, count: usize) -> Vec<T> {
    vec![value.clone(); count]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_constant_column_round_trips() {
        let values = vec![7u64; 1000];
        let v = detect(&values).unwrap();
        assert_eq!(decode(&v, values.len()), values);
        let strings = vec![b"Ohio".to_vec(); 5];
        assert_eq!(detect(&strings), Some(b"Ohio".to_vec()));
    }

    #[test]
    fn mixed_or_empty_columns_are_not_constant() {
        assert_eq!(detect::<u64>(&[]), None);
        assert_eq!(detect(&[1u64, 1, 2]), None);
        assert_eq!(detect(&[f64::NAN]), None); // NaN != NaN: floats compare by bits in the callers
    }
}
