//! The demo's parts on seeded columns (the real datasets are not in the repository).
#![forbid(unsafe_code)]

use crossdb_compress::block::{self, Problem};
use crossdb_compress_demo::{bomb, compress, corrupt, doubles, lines, round_trips, size_chart_csv};

fn urls() -> Vec<u8> {
    (0..70_000u64)
        .flat_map(|i| {
            format!(
                "https://www.example{}.org/item/{}\n",
                i % 13,
                i * 7919 % 100_000
            )
            .into_bytes()
        })
        .collect()
}

#[test]
fn part_1_and_2_the_chooser_compresses_and_round_trips() {
    let d = lines("urls", &urls());
    assert_eq!(d.blocks.len(), 2, "70,000 lines make two blocks");
    let c = compress(&d);
    assert!(c.ratio() > 1.5, "{}", c.ratio());
    assert!(round_trips(&d, &c).unwrap());
    let prices: Vec<u8> = (0..1000u64)
        .flat_map(|i| ((i * 37 % 5000) as f64 / 100.0).to_le_bytes())
        .collect();
    let d = doubles("prices", &prices);
    let c = compress(&d);
    assert!(round_trips(&d, &c).unwrap());
    assert_eq!(c.blocks[0].1.choices[0].codec, block::Codec::Alp);
}

#[test]
fn part_3_the_bomb_is_refused() {
    let b = bomb();
    assert_eq!(b.len(), 56);
    let e = block::decode(&b, 0, 1 << 20).unwrap_err();
    assert!(
        matches!(
            e.problem,
            Problem::OutputTooLarge {
                size: 1_310_720,
                ..
            }
        ),
        "{e}"
    );
}

#[test]
fn part_4_the_corrupt_block_is_rejected() {
    let d = lines("urls", &urls());
    let good = &compress(&d).blocks[0].0;
    let (bad, at) = corrupt(good);
    let e = block::decode(&bad, 4096, 1 << 30).unwrap_err();
    assert_eq!(e.offset, 4096 + at as u64);
    assert_eq!(e.problem, Problem::UnknownCodec { id: 200 });
}

#[test]
fn the_size_chart_csv_has_a_row_per_applicable_codec() {
    let d = lines("urls", &urls());
    let csv = size_chart_csv(&[&d]);
    assert!(csv.starts_with("panel,label,group,value,low,high\n"));
    assert!(csv.contains("urls,uncompressed,uncompressed,"));
    assert!(csv.contains("urls,fsst,"));
    assert!(!csv.contains("urls,alp,"), "alp/1 does not code strings");
}
