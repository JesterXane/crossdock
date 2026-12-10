//! The DB 79 (JAM-806) visual demo's library: datasets cut into blocks, compression ratios, the size per codec, a
//! decompression bomb and a corrupt block.
//!
//! The datasets are fetched by `benchmarks/data/fetch.sh` (pinned commits, SHA-256s checked; licences in
//! `benchmarks/data/README.md`) and never committed, so the tests use seeded columns instead.
//!
//! Ratios only: this demo makes no speed claim (rule 20 defers performance work; JAM-1015 to JAM-1017).
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_compress::block::{self, Codec, Column, DecodeError, MAX_VALUES};
use crossdb_compress::stats::Stats;

/// The dbtext files (strings, one per line) of `benchmarks/data/vendor/dbtext/`.
pub const DBTEXT: [&str; 23] = [
    "c_name",
    "chinese",
    "city",
    "credentials",
    "email",
    "faust",
    "firstname",
    "genome",
    "hamlet",
    "hex",
    "japanese",
    "l_comment",
    "lastname",
    "location",
    "movies",
    "ps_comment",
    "street",
    "urls",
    "urls2",
    "uuid",
    "wiki",
    "wikipedia",
    "yago",
];

/// The ALP samples (little-endian doubles) of `benchmarks/data/vendor/alp/`.
pub const ALP: [&str; 5] = [
    "bitcoin_transactions_f_tw.bin",
    "city_temperature_f_tw.bin",
    "food_prices_tw.bin",
    "gov26_tw.bin",
    "nyc29_tw.bin",
];

/// `benchmarks/data/vendor/` of this checkout.
pub fn default_data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../benchmarks/data/vendor")
}

/// A dataset: its name, its size on disk and its values cut into blocks of at most 65,536.
pub struct Dataset {
    pub name: String,
    pub file_bytes: u64,
    pub blocks: Vec<Column>,
}

/// Lines of a text file (`\n`-separated; a final newline ends the last line) as byte-string blocks.
pub fn lines(name: &str, text: &[u8]) -> Dataset {
    let body = text.strip_suffix(b"\n").unwrap_or(text);
    let all: Vec<Vec<u8>> = body.split(|&b| b == b'\n').map(<[u8]>::to_vec).collect();
    Dataset {
        name: name.to_string(),
        file_bytes: text.len() as u64,
        blocks: all
            .chunks(MAX_VALUES)
            .map(|c| Column::Bytes(c.to_vec()))
            .collect(),
    }
}

/// Little-endian doubles as `f64` blocks; trailing bytes short of a double are ignored.
pub fn doubles(name: &str, bytes: &[u8]) -> Dataset {
    let all: Vec<f64> = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|&c| f64::from_le_bytes(c))
        .collect();
    Dataset {
        name: name.to_string(),
        file_bytes: bytes.len() as u64,
        blocks: all
            .chunks(MAX_VALUES)
            .map(|c| Column::F64(c.to_vec()))
            .collect(),
    }
}

/// Every dataset found under `dir` (`dbtext/` then `alp/`), in table order; missing files are skipped.
pub fn load_all(dir: &Path) -> Vec<Dataset> {
    let mut out = Vec::new();
    for name in DBTEXT {
        if let Ok(b) = std::fs::read(dir.join("dbtext").join(name)) {
            out.push(lines(&format!("dbtext/{name}"), &b));
        }
    }
    for name in ALP {
        if let Ok(b) = std::fs::read(dir.join("alp").join(name)) {
            out.push(doubles(
                &format!("alp/{}", name.trim_end_matches(".bin")),
                &b,
            ));
        }
    }
    out
}

/// A dataset compressed by the chooser.
pub struct Compressed {
    pub values: usize,
    /// The format's declared decoded size: 8 bytes per double, or the string bytes plus 4 per string.
    pub declared: u64,
    pub compressed: u64,
    pub blocks: Vec<(Vec<u8>, Stats)>,
}

impl Compressed {
    /// Declared decoded size over compressed size.
    pub fn ratio(&self) -> f64 {
        self.declared as f64 / self.compressed as f64
    }
}

/// Compresses every block of `d` with the chooser.
pub fn compress(d: &Dataset) -> Compressed {
    let blocks: Vec<(Vec<u8>, Stats)> = d
        .blocks
        .iter()
        .map(|c| block::encode_with_stats(c).expect("dataset blocks hold 1 to 65,536 values"))
        .collect();
    Compressed {
        values: d.blocks.iter().map(Column::len).sum(),
        declared: d.blocks.iter().map(Column::decoded_size).sum(),
        compressed: blocks.iter().map(|b| b.0.len() as u64).sum(),
        blocks,
    }
}

/// Decodes every block and compares it bit for bit with its input.
pub fn round_trips(d: &Dataset, c: &Compressed) -> Result<bool, DecodeError> {
    for (input, (bytes, _)) in d.blocks.iter().zip(&c.blocks) {
        let back = block::decode(bytes, 0, input.decoded_size())?;
        if !back.same_bits(input) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The total compressed size of `d` with `codec` forced at every block's root, or `None` if the codec does not
/// code some block.
pub fn forced_size(d: &Dataset, codec: Codec) -> Option<u64> {
    d.blocks
        .iter()
        .map(|c| block::encode_forced(c, codec).ok().map(|b| b.len() as u64))
        .sum()
}

/// The `chart csv` input of TermRecord (header `panel,label,group,value,low,high`): for each dataset, the size in
/// KiB with each codec forced at the root, the chooser's size, and the uncompressed (declared) size.
pub fn size_chart_csv(datasets: &[&Dataset]) -> String {
    let mut out = String::from("panel,label,group,value,low,high\n");
    let mut row = |panel: &str, label: &str, group: &str, bytes: u64| {
        let k = bytes as f64 / 1024.0;
        out += &format!("{panel},{label},{group},{k:.1},{k:.1},{k:.1}\n");
    };
    for d in datasets {
        let declared: u64 = d.blocks.iter().map(Column::decoded_size).sum();
        row(&d.name, "uncompressed", "uncompressed", declared);
        row(&d.name, "chooser", "chooser", compress(d).compressed);
        for codec in Codec::ALL {
            if let Some(size) = forced_size(d, codec) {
                row(&d.name, codec.format(), "one codec at the root", size);
            }
        }
    }
    out
}

/// A decompression bomb: a 56-byte `constant/1` block of 65,536 copies of a 16-byte string that declares a decoded
/// size of 64 bytes, but would expand to 1,310,720 bytes (16 + 4 per string).
pub fn bomb() -> Vec<u8> {
    let mut b = vec![1u8, 11, 0, 0];
    b.extend(65_536u32.to_le_bytes());
    b.extend(64u64.to_le_bytes());
    b.extend([1u8, 1, 11, 0]);
    b.extend(65_536u32.to_le_bytes());
    b.extend(40u64.to_le_bytes());
    b.extend(16u32.to_le_bytes());
    b.extend(b"BOOM-BOOM-BOOM!!");
    b.extend([0u8; 4]);
    b
}

/// `good` with one byte changed: the root node's codec ID (block byte 16) set to 200, which no codec has. Returns
/// the bytes and the changed offset.
pub fn corrupt(good: &[u8]) -> (Vec<u8>, usize) {
    let mut bad = good.to_vec();
    bad[16] = 200;
    (bad, 16)
}
