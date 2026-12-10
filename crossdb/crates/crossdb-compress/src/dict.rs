//! Dictionary coding: the distinct values are stored once, in ascending order, and each value is replaced by its
//! code, the index of the value in that dictionary (BtrBlocks, SIGMOD 2023, §2.2 "Dictionary"). Because the
//! dictionary is sorted, codes compare as their values do, so a range predicate can run on the codes (the
//! "Ordered Dictionary Encoding" of HyPer's Data Blocks that BtrBlocks' §7 describes).
//!
//! The codes are a child column that the chooser codes again (bit-packing at least, in `bit_width(len - 1)` bits).

use crate::bit_width;
use crate::block::{
    Codec, Data, DecodeError, NodeIn, Out, Problem, ValueType, fixed_bits, key, node, unkey,
};
use crate::choose::Ctx;

/// The `dict/1` node of `data`: the dictionary (ascending) and `u16` codes as children.
pub(crate) fn encode_node(data: &Data, depth: u8, ctx: &mut Ctx) -> Option<Vec<u8>> {
    let (dictionary, codes) = match data {
        Data::Fixed { ty, bits } => {
            let d = encode(&bits.iter().map(|&b| key(*ty, b)).collect::<Vec<_>>());
            let values = d.values.iter().map(|&k| unkey(*ty, k)).collect();
            (
                Data::Fixed {
                    ty: *ty,
                    bits: values,
                },
                d.codes,
            )
        }
        Data::Bytes(s) => {
            let d = encode(s);
            (Data::Bytes(d.values), d.codes)
        }
    };
    let codes = Data::Fixed {
        ty: ValueType::U16,
        bits: codes.into_iter().map(u64::from).collect(),
    };
    let children = [
        ctx.child(&dictionary, depth + 1),
        ctx.child(&codes, depth + 1),
    ];
    Some(node(
        Codec::Dict,
        data.ty(),
        depth,
        data.len(),
        Out::default(),
        &children,
    ))
}

/// Reads a `dict/1` node.
pub(crate) fn decode_node(n: &mut NodeIn) -> Result<Data, DecodeError> {
    let dictionary = n.child(n.ty, None, "dict dictionary")?;
    let len = dictionary.len();
    if len == 0 || len > crate::block::MAX_VALUES {
        return Err(n.err(
            "dict dictionary",
            Problem::OutOfRange {
                value: len as u64,
                min: 1,
                max: crate::block::MAX_VALUES as u64,
            },
        ));
    }
    let ascending = match &dictionary {
        Data::Fixed { ty, bits } => bits
            .windows(2)
            .position(|w| key(*ty, w[0]) >= key(*ty, w[1])),
        Data::Bytes(s) => s.windows(2).position(|w| w[0] >= w[1]),
    };
    if let Some(i) = ascending {
        return Err(n.err(
            "dict dictionary",
            Problem::NotAscending {
                index: i as u64 + 1,
            },
        ));
    }
    let codes = n.child(ValueType::U16, Some(n.count), "dict codes")?;
    let codes = fixed_bits(&codes);
    if let Some(&c) = codes.iter().find(|&&c| c >= len as u64) {
        return Err(n.err(
            "dict codes",
            Problem::OutOfRange {
                value: c,
                min: 0,
                max: len as u64 - 1,
            },
        ));
    }
    Ok(match dictionary {
        Data::Fixed { ty, bits } => Data::Fixed {
            ty,
            bits: codes.iter().map(|&c| bits[c as usize]).collect(),
        },
        Data::Bytes(s) => {
            n.check_size(
                codes.iter().map(|&c| s[c as usize].len() as u64 + 4).sum(),
                "dict codes",
            )?;
            Data::Bytes(codes.iter().map(|&c| s[c as usize].clone()).collect())
        }
    })
}

/// A dictionary-coded column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dict<T> {
    /// The distinct values, ascending.
    pub values: Vec<T>,
    /// One code per value: its index in `values`.
    pub codes: Vec<u32>,
}

impl<T> Dict<T> {
    /// The bit width of the codes.
    pub fn code_width(&self) -> u32 {
        bit_width(self.values.len().saturating_sub(1) as u64)
    }
}

/// Codes `values`. A column has at most 2^32 distinct values per block (a block holds far fewer values).
pub fn encode<T: Ord + Clone>(values: &[T]) -> Dict<T> {
    let mut distinct = values.to_vec();
    distinct.sort_unstable();
    distinct.dedup();
    let codes = values
        .iter()
        .map(|v| {
            distinct
                .binary_search(v)
                .expect("every value is in the dictionary") as u32
        })
        .collect();
    Dict {
        values: distinct,
        codes,
    }
}

/// The values of `d`. Every code must be below `d.values.len()`; the byte decoder checks that before this runs.
pub fn decode<T: Clone>(d: &Dict<T>) -> Vec<T> {
    d.codes
        .iter()
        .map(|&c| d.values[c as usize].clone())
        .collect()
}

/// Value `i` of `d`, or `None` past the end.
pub fn get<T>(d: &Dict<T>, i: usize) -> Option<&T> {
    d.codes.get(i).and_then(|&c| d.values.get(c as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_follow_the_sorted_dictionary() {
        let d = encode(&[30u64, 10, 30, 20, 10]);
        assert_eq!(d.values, vec![10, 20, 30]);
        assert_eq!(d.codes, vec![2, 0, 2, 1, 0]);
        assert_eq!(d.code_width(), 2);
        assert_eq!(decode(&d), vec![30, 10, 30, 20, 10]);
        assert_eq!(get(&d, 3), Some(&20));
        assert_eq!(get(&d, 5), None);
    }

    #[test]
    fn strings_round_trip_and_codes_keep_order() {
        let column: Vec<Vec<u8>> = ["Ohio", "Iowa", "Ohio", "", "Utah"]
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        let d = encode(&column);
        assert_eq!(decode(&d), column);
        for (a, b) in column.iter().zip(&d.codes) {
            for (c, e) in column.iter().zip(&d.codes) {
                assert_eq!(a.cmp(c), b.cmp(e));
            }
        }
    }

    #[test]
    fn one_value_needs_zero_bits_and_empty_is_empty() {
        assert_eq!(encode(&[4u8; 9]).code_width(), 0);
        let e = encode::<u8>(&[]);
        assert!(e.values.is_empty() && e.codes.is_empty());
        assert_eq!(e.code_width(), 0);
    }
}
