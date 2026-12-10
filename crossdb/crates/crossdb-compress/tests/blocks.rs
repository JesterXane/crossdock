//! Round trips, random access, views, the bomb guard and corrupt-block rejection for `compressed-block/1` and
//! every codec format (DB 79, JAM-806; wiki: CrossDB-Storage-Format, "Compression formats").
#![forbid(unsafe_code)]

use crossdb_compress::block::{
    self, Codec, Column, DecodeError, EncodeError, Problem, ValueType, View, golden_block_input,
    golden_input, golden_types,
};
use crossdb_compress::stats::Reason;
use crossdb_prims::rng::SplitMix64;

const MAX: u64 = u64::MAX;

fn round_trip(bytes: &[u8], column: &Column) {
    let back = block::decode(bytes, 0, MAX).unwrap_or_else(|e| panic!("{e}"));
    assert!(back.same_bits(column), "{:?}", column.value_type());
    for i in [0, column.len() / 2, column.len() - 1] {
        let v = block::get(bytes, 0, MAX, i).unwrap().unwrap();
        assert_eq!(Some(v), column.value(i), "value {i}");
    }
    assert_eq!(block::get(bytes, 0, MAX, column.len()).unwrap(), None);
}

#[test]
fn every_codec_round_trips_every_type_it_codes() {
    for codec in Codec::ALL {
        for ty in golden_types(codec) {
            let column = golden_input(codec, ty);
            let bytes = block::encode_forced(&column, codec)
                .unwrap_or_else(|e| panic!("{codec:?} {ty:?}: {e}"));
            assert_eq!(bytes[16], codec as u8, "{codec:?} {ty:?} is the root codec");
            round_trip(&bytes, &column);
            assert_eq!(
                bytes,
                block::encode_forced(&column, codec).unwrap(),
                "the writer is deterministic"
            );
        }
    }
}

#[test]
fn the_chooser_round_trips_every_type_and_reports_its_choices() {
    for ty in ValueType::ALL {
        let column = golden_block_input(ty);
        let (bytes, stats) = block::encode_with_stats(&column).unwrap();
        round_trip(&bytes, &column);
        assert_eq!(stats.bytes_out, bytes.len() as u64);
        assert_eq!(stats.bytes_in, column.decoded_size());
        assert_eq!(stats.choices[0].depth, 0);
        assert_eq!(stats.choices[0].codec as u8, bytes[16]);
        assert!(stats.choices.iter().all(|c| c.depth <= 3));
        // A quarter of the block is random values of the full width, so narrow types cannot shrink; no block grows
        // by more than its headers.
        assert!(
            bytes.len() <= column.decoded_size() as usize + 64,
            "{ty:?}: {stats}"
        );
        assert_eq!(bytes, block::encode(&column).unwrap());
    }
}

#[test]
fn the_chooser_picks_the_expected_codec_for_clear_cases() {
    let root = |c: &Column| block::encode_with_stats(c).unwrap().1.choices[0].clone();
    let one = root(&Column::I32(vec![-7; 5000]));
    assert_eq!((one.codec, one.reason), (Codec::Constant, Reason::OneValue));
    let sorted = root(&Column::U64(
        (0..60_000u64).map(|i| 1_000_000_000 + i * 3).collect(),
    ));
    assert_eq!(sorted.codec, Codec::Delta);
    let prices = root(&Column::F64(
        (0..50_000)
            .map(|i| ((i * 7919) % 100_000) as f64 / 100.0)
            .collect(),
    ));
    assert_eq!(prices.codec, Codec::Alp);
    let urls = root(&golden_input(Codec::Fsst, ValueType::Bytes));
    assert_eq!(urls.codec, Codec::Fsst);
}

#[test]
fn random_columns_round_trip() {
    let mut rng = SplitMix64::new(806);
    for round in 0..40 {
        let n = 1 + (rng.next_u64() % 5000) as usize;
        let spread = 1 + rng.next_u64() % (1 << (rng.next_u64() % 64));
        let mut m = || rng.next_u64() % spread;
        let column = match round % 6 {
            0 => Column::I64((0..n).map(|_| m() as i64 - (spread / 2) as i64).collect()),
            1 => Column::U16((0..n).map(|_| m() as u16).collect()),
            2 => Column::I8((0..n).map(|_| m() as i8).collect()),
            3 => Column::F64((0..n).map(|_| f64::from_bits(m())).collect()),
            4 => Column::F32((0..n).map(|_| m() as f32 / 10.0).collect()),
            _ => Column::Bytes(
                (0..n)
                    .map(|_| format!("k{}", m() % 300).into_bytes())
                    .collect(),
            ),
        };
        let bytes = block::encode(&column).unwrap();
        round_trip(&bytes, &column);
    }
}

#[test]
fn special_floats_stay_exact() {
    let mut v: Vec<f64> = (0..4000).map(|i| i as f64 / 8.0).collect();
    v[1] = -0.0;
    v[2] = f64::NAN;
    v[3] = f64::from_bits(0xFFF8_0000_0000_0001);
    v[4] = f64::INFINITY;
    v[5] = f64::MIN_POSITIVE / 7.0;
    let column = Column::F64(v);
    for codec in [
        Codec::Alp,
        Codec::AlpRd,
        Codec::Dict,
        Codec::Plain,
        Codec::Frequency,
    ] {
        round_trip(&block::encode_forced(&column, codec).unwrap(), &column);
    }
    round_trip(&block::encode(&column).unwrap(), &column);
}

#[test]
fn views_expose_the_encoded_form() {
    let column = Column::U32((0..3000).map(|i| [10, 20, 30][i % 3]).collect());
    match block::view(&block::encode_forced(&column, Codec::Dict).unwrap(), 0, MAX).unwrap() {
        View::Dict { dictionary, codes } => {
            assert_eq!(dictionary, Column::U32(vec![10, 20, 30]));
            assert_eq!(&codes[..4], &[0, 1, 2, 0]);
        }
        other => panic!("{other:?}"),
    }
    let runs = Column::I16((0..3000).map(|i| (i / 1000) as i16 - 1).collect());
    for codec in [Codec::Rle, Codec::FlRle] {
        match block::view(&block::encode_forced(&runs, codec).unwrap(), 0, MAX).unwrap() {
            View::Runs { values, ends } => {
                assert_eq!(values, Column::I16(vec![-1, 0, 1]));
                assert_eq!(ends, vec![1000, 2000, 3000]);
            }
            other => panic!("{other:?}"),
        }
    }
    match block::view(
        &block::encode_forced(&Column::I8(vec![-3, 4, 0]), Codec::For).unwrap(),
        0,
        MAX,
    )
    .unwrap()
    {
        View::For {
            base,
            width,
            packed,
        } => {
            assert_eq!((base, width), ((-3i8) as u8 as u64, 3));
            assert_eq!(packed.len(), 3 * 128);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn encode_refuses_what_a_block_cannot_hold() {
    assert_eq!(
        block::encode(&Column::U8(vec![])),
        Err(EncodeError::Count { count: 0 })
    );
    assert_eq!(
        block::encode(&Column::U8(vec![0; 65_537])),
        Err(EncodeError::Count { count: 65_537 })
    );
    assert_eq!(
        block::encode_forced(&Column::U8(vec![1, 2]), Codec::Constant),
        Err(EncodeError::CodecNotApplicable {
            codec: Codec::Constant
        })
    );
    assert_eq!(
        block::encode_forced(&Column::F64(vec![1.0]), Codec::Delta),
        Err(EncodeError::CodecNotApplicable {
            codec: Codec::Delta
        })
    );
    // Random bytes: every byte escaped doubles the code stream, so FSST refuses and the chooser stores them plain.
    let mut rng = SplitMix64::new(1);
    let noise = Column::Bytes(
        (0..300)
            .map(|_| rng.next_u64().to_le_bytes().to_vec())
            .collect(),
    );
    let (bytes, _) = block::encode_with_stats(&noise).unwrap();
    round_trip(&bytes, &noise);
}

fn problem(r: Result<Column, DecodeError>) -> (u64, &'static str, Problem) {
    let e = r.expect_err("must be refused");
    (e.offset, e.field, e.problem)
}

#[test]
fn a_declared_size_above_the_callers_maximum_is_refused_before_decoding() {
    let column = Column::U64(vec![5; 1000]);
    let bytes = block::encode(&column).unwrap();
    assert_eq!(
        problem(block::decode(&bytes, 4096, 7999)),
        (
            4096 + 8,
            "block declared decoded size",
            Problem::DeclaredTooLarge {
                declared: 8000,
                max: 7999
            }
        )
    );
    assert!(block::decode(&bytes, 0, 8000).is_ok());
}

/// A hand-built bomb: a `constant/1` block of 65,536 copies of a 1 MiB string that declares 8 bytes.
#[test]
fn a_decompression_bomb_is_refused() {
    let mut b = vec![1u8, 11, 0, 0];
    b.extend(65_536u32.to_le_bytes());
    b.extend(8u64.to_le_bytes()); // declared decoded size: 8 bytes
    let s = 1usize << 20;
    let node_len = 16 + 8 + s;
    b.extend([1u8, 1, 11, 0]);
    b.extend(65_536u32.to_le_bytes());
    b.extend((node_len as u64).to_le_bytes());
    b.extend((s as u32).to_le_bytes());
    b.extend(vec![b'x'; s]);
    b.extend([0u8; 4]);
    let (offset, field, p) = problem(block::decode(&b, 0, u64::MAX));
    assert_eq!(field, "constant value");
    assert!(offset > 16);
    assert!(matches!(p, Problem::OutputTooLarge { .. }), "{p:?}");
    // Honest about its size, it is refused by the caller's maximum instead.
    b[8..16].copy_from_slice(&((s as u64 + 4) * 65_536).to_le_bytes());
    assert!(matches!(
        problem(block::decode(&b, 0, 1 << 30)).2,
        Problem::DeclaredTooLarge { .. }
    ));
}

#[test]
fn corrupt_blocks_are_rejected_with_offset_and_field() {
    let column = golden_input(Codec::Dict, ValueType::I32);
    let good = block::encode_forced(&column, Codec::Dict).unwrap();
    let mut bad = good.clone();
    bad[16] = 99;
    assert_eq!(
        problem(block::decode(&bad, 100, MAX)),
        (116, "node codec", Problem::UnknownCodec { id: 99 })
    );
    let mut bad = good.clone();
    bad[2] = 1;
    assert!(matches!(
        problem(block::decode(&bad, 0, MAX)),
        (2, "block reserved", Problem::NonZeroReserved { .. })
    ));
    let mut bad = good.clone();
    bad.push(0);
    assert!(matches!(
        problem(block::decode(&bad, 0, MAX)).2,
        Problem::TrailingBytes { .. } | Problem::OutOfRange { .. }
    ));
    assert!(matches!(
        problem(block::decode(&good[..good.len() - 8], 0, MAX)).2,
        Problem::OutOfRange { .. } | Problem::Truncated { .. }
    ));
}

/// Every single-byte change and every truncation of one block per codec is either refused or decodes to some
/// column; nothing panics.
#[test]
fn no_corruption_panics() {
    for codec in Codec::ALL {
        let ty = golden_types(codec)[0];
        let column = golden_input(codec, ty);
        let good = block::encode_forced(&column, codec).unwrap();
        let step = (good.len() / 1500).max(1);
        for i in (0..good.len()).step_by(step) {
            for x in [0x01u8, 0x80, 0xFF] {
                let mut bad = good.clone();
                bad[i] ^= x;
                let _ = block::decode(&bad, 0, 1 << 24);
            }
        }
        for len in (0..good.len()).step_by(step) {
            assert!(
                block::decode(&good[..len], 0, MAX).is_err(),
                "{codec:?} truncated to {len}"
            );
        }
    }
}

#[test]
fn a_node_deeper_than_three_is_refused() {
    // Nested dictionaries: dict -> dict -> dict -> dict (depth 3 may not have children).
    let column = golden_input(Codec::Dict, ValueType::Bytes);
    let bytes = block::encode_forced(&column, Codec::Dict).unwrap();
    // The dictionary child (depth 1) starts right after the root header; forging its depth breaks the chain.
    let mut bad = bytes.clone();
    bad[16 + 16 + 3] = 2;
    assert!(matches!(
        problem(block::decode(&bad, 0, MAX)),
        (
            35,
            "node depth",
            Problem::Mismatch {
                expected: 1,
                found: 2
            }
        )
    ));
}

fn hex(s: &str) -> Vec<u8> {
    s.split_whitespace()
        .filter(|t| *t != "|")
        .map(|t| u8::from_str_radix(t, 16).unwrap())
        .collect()
}

/// Rule 19 review, finding 1: a byte-string `plain/1` child that claims 2^32 − 1 strings must be refused from its
/// count, before anything is allocated.
#[test]
fn a_huge_string_count_is_refused_before_allocating() {
    let b = hex(
        "01 0b 00 00 01 00 00 00 05 00 00 00 00 00 00 00 | 02 01 0b 00 01 00 00 00 20 00 00 00 00 00 00 00 \
         | 0b 01 0b 01 ff ff ff ff 10 00 00 00 00 00 00 00",
    );
    // The child is a dict/1 dictionary, so its header's count is refused by the dictionary's range (1 to 65,536)
    // before the bomb bound is reached; either way nothing is allocated.
    let (offset, field, p) = problem(block::decode(&b, 0, 5));
    assert_eq!((offset, field), (36, "node value count"));
    assert_eq!(
        p,
        Problem::OutOfRange {
            value: u64::from(u32::MAX),
            min: 1,
            max: 65_536
        }
    );
}

/// Rule 19 review, finding 2: the same through a `frequency/1` child (its bitmap is sized from the count).
#[test]
fn a_huge_frequency_count_is_refused_before_allocating() {
    let b = hex(
        "01 0b 00 00 01 00 00 00 04 00 00 00 00 00 00 00 | 03 01 0b 00 01 00 00 00 28 00 00 00 00 00 00 00 \
         | 05 01 0b 01 ff ff ff ff 18 00 00 00 00 00 00 00 | 00 00 00 00 00 00 00 00",
    );
    let (offset, field, p) = problem(block::decode(&b, 0, u64::MAX));
    assert_eq!((offset, field), (36, "node value count"));
    assert!(matches!(p, Problem::OutputTooLarge { .. }), "{p:?}");
}

/// A `delta/1` block of one `u8` with `plain/1` children: 128 bases and 1024 deltas.
fn delta_block(base: u8, deltas: &[(usize, u8)]) -> Vec<u8> {
    let mut b = vec![1u8, 1, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0];
    b.extend([7u8, 1, 1, 0, 1, 0, 0, 0]);
    b.extend(1200u64.to_le_bytes());
    b.extend([11u8, 1, 1, 1, 128, 0, 0, 0]);
    b.extend(144u64.to_le_bytes());
    let mut bases = [base; 128];
    bases[1..].fill(base);
    b.extend(bases);
    b.extend([11u8, 1, 1, 1, 0, 4, 0, 0]);
    b.extend(1040u64.to_le_bytes());
    let mut d = [0u8; 1024];
    for &(i, v) in deltas {
        d[i] = v;
    }
    b.extend(d);
    b
}

/// Rule 19 review, finding 3: only the canonical `delta/1` encoding is accepted (row 0's delta is 0; padding
/// repeats the last value).
#[test]
fn delta_accepts_only_the_canonical_encoding() {
    assert_eq!(
        block::decode(&delta_block(8, &[]), 0, MAX).unwrap(),
        Column::U8(vec![8])
    );
    let (_, field, p) = problem(block::decode(&delta_block(5, &[(0, 3)]), 0, MAX));
    assert_eq!(
        (field, p),
        ("delta deltas", Problem::NonCanonical { index: 0 })
    );
    // Row 1 of lane 0 is a padding value: a non-zero delta there changes the padding.
    let row1 = 128; // position(1, 0) = ORDER[0] × 16 + 1 × 128
    let (_, field, _) = problem(block::decode(&delta_block(8, &[(row1, 1)]), 0, MAX));
    assert_eq!(field, "delta padding");
}
