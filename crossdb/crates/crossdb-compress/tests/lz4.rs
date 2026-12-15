//! `lz4-block/1` (wiki: CrossDB-Storage-Format, "LZ4 blocks"; DB 18 decisions 130 to 133): golden files, round trips,
//! the strict decoder's refusals, and the reference `lz4` command-line tool in both directions. To write missing golden
//! files after an intentional encoder change, run
//! `cargo test -p crossdb-compress --test lz4 -- --ignored write_golden_files`, then
//! `cargo run -p crossdb-policy -- formats --write-digests`, and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_compress::lz4::{compress, decompress, max_compressed_len};

/// A deterministic pseudo-random sequence (xorshift64*), so failures repeat.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

/// The golden inputs.
fn examples() -> Vec<(&'static str, Vec<u8>)> {
    let text = "Orders come in from trading partners, the warehouse picks and ships them, invoices go out \
                and payments come back. "
        .repeat(40)
        .into_bytes();
    let mut leaf = vec![0u8; 16_384];
    let n = 400usize;
    for e in 0..n {
        // Slot: the entry's offset and a 4-byte key head.
        let at = 16_384 - (e + 1) * 24;
        leaf[136 + e * 8..136 + e * 8 + 2].copy_from_slice(&(at as u16).to_le_bytes());
        let key = [
            &[0x02u8][..],
            &((1_000_000 + e as i64) as u64 ^ (1 << 63)).to_be_bytes(),
        ]
        .concat();
        leaf[136 + e * 8 + 4..136 + e * 8 + 8].copy_from_slice(&key[1..5]);
        leaf[at..at + 9].copy_from_slice(&key);
        leaf[at + 16..at + 24].copy_from_slice(&(7_000 + e as u64).to_le_bytes());
    }
    vec![
        ("empty", Vec::new()),
        ("short", b"crossdock".to_vec()),
        ("run", vec![b'z'; 1_000]),
        ("text", text),
        ("leaf", leaf),
        ("random", Rng(0x5eed).bytes(1_024)),
    ]
}

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/lz4-block/v1")
}

#[test]
fn golden_blocks_decode_to_their_inputs_and_the_encoder_still_writes_them() {
    for (name, input) in examples() {
        let raw = std::fs::read(dir().join(format!("{name}.raw"))).unwrap();
        let block = std::fs::read(dir().join(format!("{name}.lz4"))).unwrap();
        assert_eq!(raw, input, "{name}.raw");
        assert_eq!(decompress(&block, raw.len()).unwrap(), raw, "{name}");
        assert_eq!(compress(&raw), block, "{name}");
    }
}

#[test]
#[ignore = "writes missing golden files; run by hand only"]
fn write_golden_files() {
    std::fs::create_dir_all(dir()).unwrap();
    for (name, input) in examples() {
        for (file, bytes) in [
            (format!("{name}.raw"), input.clone()),
            (format!("{name}.lz4"), compress(&input)),
        ] {
            let path = dir().join(file);
            if !path.exists() {
                std::fs::write(path, bytes).unwrap();
            }
        }
    }
}

#[test]
fn round_trips_from_incompressible_to_highly_repetitive() {
    let mut rng = Rng(42);
    for case in 0..400 {
        let len = (rng.next() % 20_000) as usize;
        // An alphabet from 1 to 256 symbols, sometimes with long copies, covers every kind of block.
        let alphabet = 1 + (rng.next() % 256) as u8 as usize;
        let mut input: Vec<u8> = (0..len)
            .map(|_| (rng.next() % alphabet as u64) as u8)
            .collect();
        if case % 3 == 0 && len > 100 {
            for _ in 0..10 {
                let from = (rng.next() as usize) % (len / 2);
                let to = from + (rng.next() as usize) % (len - from);
                let n = ((rng.next() as usize) % 300).min(len - to);
                let copy = input[from..from + n.min(len - from)].to_vec();
                input[to..to + copy.len().min(len - to)]
                    .copy_from_slice(&copy[..copy.len().min(len - to)]);
            }
        }
        let block = compress(&input);
        assert!(block.len() <= max_compressed_len(len), "case {case}");
        assert_eq!(decompress(&block, len).unwrap(), input, "case {case}");
    }
    // A long repeat compresses to a few bytes.
    let block = compress(&vec![7u8; 100_000]);
    assert!(block.len() < 500, "{}", block.len());
}

#[test]
fn the_strict_decoder_refuses_damaged_blocks_and_broken_end_conditions() {
    let input = b"abcdefgh abcdefgh abcdefgh abcdefgh!".to_vec();
    let block = compress(&input);
    assert!(block.len() < input.len());
    let refused = |b: &[u8], expected: usize, what: &str| {
        let e = decompress(b, expected).expect_err(what);
        assert!(e.to_string().starts_with("lz4-block/1 at byte "), "{e}");
        e
    };
    // Wrong expected sizes, truncation and trailing bytes.
    refused(&block, input.len() - 1, "too short a size");
    refused(&block, input.len() + 1, "too long a size");
    for cut in 0..block.len() {
        refused(&block[..cut], input.len(), "truncated");
    }
    let mut long = block.clone();
    long.push(0);
    refused(&long, input.len(), "trailing byte");
    // Offset 0, and an offset before the start of the output.
    let zero = [0x14, b'a', 0x00, 0x00, 0x50, b'a', b'a', b'a', b'a', b'a'];
    assert!(refused(&zero, 10, "offset 0").what.contains("offset of 0"));
    let far = [0x14, b'a', 0x02, 0x00, 0x50, b'a', b'a', b'a', b'a', b'a'];
    refused(&far, 10, "offset too far");
    // Hand-made blocks that decode in bounds but break the end conditions: the last sequence has 4 literals, then
    // the last match starts 11 bytes before the end.
    let mut few = vec![0x10, b'x', 0x01, 0x00, 0x40];
    few.extend_from_slice(b"yyyy");
    assert_eq!(few.len(), 9);
    assert!(
        refused(&few, 9, "4 last literals")
            .what
            .contains("at least 5")
    );
    let mut late = vec![0x20, b'x', b'y', 0x02, 0x00];
    late.push(0x50);
    late.extend_from_slice(b"12345");
    // 2 literals + 4-byte match (starts at 2) + 5 literals = 11 bytes: the match starts 9 bytes before the end.
    assert!(refused(&late, 11, "late match").what.contains("12 bytes"));
    // The same bytes with 12 trailing literals instead pass.
    let mut ok = vec![0x20, b'x', b'y', 0x02, 0x00, 0xC0];
    ok.extend_from_slice(b"123456789012");
    assert_eq!(decompress(&ok, 18).unwrap(), b"xyxyxy123456789012");
    // A length extension that runs off the end.
    refused(&[0xF0, 255, 255], 600, "length runs off");
}

// The reference `lz4` tool (decision 132). It reads and writes LZ4 frames (lz4/lz4 `doc/lz4_Frame_format.md`), so
// the blocks are wrapped in a minimal frame here: magic 0x184D2204, FLG 0x60 (version 01, independent blocks, no
// checksums), BD 0x70 (4 MiB blocks), the header checksum byte, one block, and the end mark.

/// XXH32 (Cyan4973/xxHash `doc/xxhash_spec.md`), for the frame header's checksum byte only.
fn xxh32(input: &[u8], seed: u32) -> u32 {
    const P1: u32 = 0x9E37_79B1;
    const P2: u32 = 0x85EB_CA77;
    const P3: u32 = 0xC2B2_AE3D;
    const P4: u32 = 0x27D4_EB2F;
    const P5: u32 = 0x1656_67B1;
    let lane = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().unwrap());
    let round = |acc: u32, v: u32| {
        acc.wrapping_add(v.wrapping_mul(P2))
            .rotate_left(13)
            .wrapping_mul(P1)
    };
    let mut rest = input;
    let mut acc = if input.len() >= 16 {
        let mut a = [
            seed.wrapping_add(P1).wrapping_add(P2),
            seed.wrapping_add(P2),
            seed,
            seed.wrapping_sub(P1),
        ];
        while rest.len() >= 16 {
            for (k, a) in a.iter_mut().enumerate() {
                *a = round(*a, lane(&rest[k * 4..]));
            }
            rest = &rest[16..];
        }
        a[0].rotate_left(1)
            .wrapping_add(a[1].rotate_left(7))
            .wrapping_add(a[2].rotate_left(12))
            .wrapping_add(a[3].rotate_left(18))
    } else {
        seed.wrapping_add(P5)
    };
    acc = acc.wrapping_add(input.len() as u32);
    while rest.len() >= 4 {
        acc = acc
            .wrapping_add(lane(rest).wrapping_mul(P3))
            .rotate_left(17)
            .wrapping_mul(P4);
        rest = &rest[4..];
    }
    for &b in rest {
        acc = acc
            .wrapping_add(u32::from(b).wrapping_mul(P5))
            .rotate_left(11)
            .wrapping_mul(P1);
    }
    acc ^= acc >> 15;
    acc = acc.wrapping_mul(P2);
    acc ^= acc >> 13;
    acc = acc.wrapping_mul(P3);
    acc ^ (acc >> 16)
}

#[test]
fn xxh32_matches_the_specifications_reference_values() {
    // The xxHash project's sanity values: XXH32 of the empty input with seed 0 and with seed 0x9E3779B1.
    assert_eq!(xxh32(b"", 0), 0x02CC_5D05);
    assert_eq!(xxh32(b"", 0x9E37_79B1), 0x36B7_8AE7);
}

fn frame(block: &[u8]) -> Vec<u8> {
    let descriptor = [0x60u8, 0x70];
    let mut f = 0x184D_2204u32.to_le_bytes().to_vec();
    f.extend_from_slice(&descriptor);
    f.push((xxh32(&descriptor, 0) >> 8) as u8);
    f.extend_from_slice(&(block.len() as u32).to_le_bytes());
    f.extend_from_slice(block);
    f.extend_from_slice(&0u32.to_le_bytes());
    f
}

/// The blocks of a frame `lz4` wrote, each with whether it is stored uncompressed.
fn blocks(frame: &[u8]) -> Vec<(bool, Vec<u8>)> {
    assert_eq!(frame[..4], 0x184D_2204u32.to_le_bytes());
    let flg = frame[4];
    assert_eq!(flg >> 6, 1, "frame version");
    assert_eq!(flg & 0x20, 0x20, "independent blocks");
    let mut i = 6 + if flg & 0x08 != 0 { 8 } else { 0 } + if flg & 0x01 != 0 { 4 } else { 0 };
    i += 1; // the header checksum
    let mut out = Vec::new();
    loop {
        let size = u32::from_le_bytes(frame[i..i + 4].try_into().unwrap());
        i += 4;
        if size == 0 {
            return out;
        }
        let len = (size & 0x7FFF_FFFF) as usize;
        out.push((size & 0x8000_0000 != 0, frame[i..i + len].to_vec()));
        i += len;
        if flg & 0x10 != 0 {
            i += 4;
        }
    }
}

/// Whether the reference lz4 tool is on the PATH. CI sets `CROSSDB_REQUIRE_LZ4=1` where it installs the tool, so a
/// missing tool fails there instead of skipping.
fn lz4_tool() -> bool {
    let found = Command::new("lz4")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !found && std::env::var_os("CROSSDB_REQUIRE_LZ4").is_some_and(|v| v == "1") {
        panic!("CROSSDB_REQUIRE_LZ4=1 but the lz4 command-line tool is not on the PATH");
    }
    found
}

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-lz4-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&p);
    p
}

fn reference_inputs() -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = examples()
        .into_iter()
        .map(|(n, b)| (n.to_string(), b))
        .collect();
    let mut rng = Rng(9);
    for k in 0..20 {
        let len = (rng.next() % 60_000) as usize;
        let alphabet = 1 + rng.next() % 64;
        v.push((
            format!("mixed{k}"),
            (0..len).map(|_| (rng.next() % alphabet) as u8).collect(),
        ));
    }
    v
}

#[test]
fn the_reference_lz4_tool_decodes_our_blocks() {
    if !lz4_tool() {
        eprintln!("skipped: the lz4 command-line tool is not installed (CI installs it on Linux)");
        return;
    }
    for (name, input) in reference_inputs() {
        let inp = scratch(&format!("{name}.lz4"));
        let out = scratch(&format!("{name}.out"));
        std::fs::write(&inp, frame(&compress(&input))).unwrap();
        let st = Command::new("lz4")
            .args(["-d", "-q", "-f"])
            .arg(&inp)
            .arg(&out)
            .status()
            .unwrap();
        assert!(st.success(), "{name}");
        assert_eq!(std::fs::read(&out).unwrap(), input, "{name}");
    }
}

#[test]
fn we_decode_the_reference_lz4_tools_blocks() {
    if !lz4_tool() {
        eprintln!("skipped: the lz4 command-line tool is not installed (CI installs it on Linux)");
        return;
    }
    // 64 KiB blocks (-B4): each block but the last decodes to 65,536 bytes.
    const BLOCK: usize = 65_536;
    for (name, input) in reference_inputs() {
        for level in ["-1", "-9"] {
            let inp = scratch(&format!("{name}.raw"));
            let out = scratch(&format!("{name}.lz4"));
            std::fs::write(&inp, &input).unwrap();
            let st = Command::new("lz4")
                .args(["-q", "-f", "-B4", "--no-frame-crc", level])
                .arg(&inp)
                .arg(&out)
                .status()
                .unwrap();
            assert!(st.success(), "{name}");
            let mut got = Vec::new();
            let bs = blocks(&std::fs::read(&out).unwrap());
            for (k, (stored, b)) in bs.iter().enumerate() {
                if *stored {
                    got.extend_from_slice(b);
                } else {
                    let want = if k + 1 == bs.len() {
                        input.len() - k * BLOCK
                    } else {
                        BLOCK
                    };
                    got.extend(
                        decompress(b, want).unwrap_or_else(|e| panic!("{name} {level}: {e}")),
                    );
                }
            }
            assert_eq!(got, input, "{name} {level}");
        }
    }
}
