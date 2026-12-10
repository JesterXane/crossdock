//! Constant coding: every value of the column is the same, so only that value and the count are kept. BtrBlocks
//! calls it "One Value" (Kuschewski et al., "BtrBlocks: Efficient Columnar Compression for Data Lakes", SIGMOD
//! 2023, Figure 3).

use crate::block::{Codec, Data, DecodeError, NodeIn, Out, Value1, node, write_value};

/// The value every element of `values` equals, or `None` if `values` is empty or holds two different values.
pub fn detect<T: PartialEq + Clone>(values: &[T]) -> Option<T> {
    let first = values.first()?;
    values.iter().all(|v| v == first).then(|| first.clone())
}

/// The `constant/1` node of `data`, or `None` unless every value is the same.
pub(crate) fn encode_node(data: &Data, depth: u8) -> Option<Vec<u8>> {
    let same = match data {
        Data::Fixed { bits, .. } => detect(bits).is_some(),
        Data::Bytes(s) => detect(s).is_some(),
    };
    if !same {
        return None;
    }
    let mut p = Out::default();
    write_value(&mut p, data, 0);
    Some(node(Codec::Constant, data.ty(), depth, data.len(), p, &[]))
}

/// Reads a `constant/1` node.
pub(crate) fn decode_node(n: &mut NodeIn) -> Result<Data, DecodeError> {
    match n.value("constant value")? {
        Value1::Fixed(v) => Ok(Data::fixed(n.ty, decode(&v, n.count))),
        Value1::Bytes(s) => {
            n.check_size(
                (s.len() as u64 + 4).saturating_mul(n.count as u64),
                "constant value",
            )?;
            Ok(Data::Bytes(decode(&s, n.count)))
        }
    }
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
