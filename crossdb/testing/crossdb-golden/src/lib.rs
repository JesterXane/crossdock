//! `crossdb-golden`: the shared golden-file harness (rule 14; DB 10, JAM-737). Specified on the wiki page
//! CrossDB-Storage-Format, section "Golden files".
//!
//! [`check_all`] walks `crossdb/formats.txt`. For every registered format version it checks the golden directory's
//! `DIGESTS` (one whole-file XXH64 line per file) and runs the format's [`Golden`] check, which decodes every golden
//! file with the format's decoder and compares the result with what the file must hold. A format version with no
//! [`Golden`] entry, or an entry with no registry line, is an error too.
//!
//! Each check takes its decoder as a parameter, so a test can run a changed decoder against the committed files: an
//! incompatible change fails with a [`GoldenError`] that names the file, the byte offset and the field.
#![forbid(unsafe_code)]

use std::fmt;
use std::hash::Hasher;
use std::path::{Path, PathBuf};

use crossdb_prims::bitpack::{fastlanes, seq};
use crossdb_prims::rng::SplitMix64;
use crossdb_prims::siphash::{SipHasher, SipHasher128};
use crossdb_prims::{crc32c, varint, xxhash};

/// A golden file that the decoder does not read as it must.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoldenError {
    /// The file, relative to the workspace root (`crossdb/`).
    pub file: String,
    /// The byte offset in the file where the first difference is.
    pub offset: u64,
    /// The field or value at that offset.
    pub field: String,
    pub message: String,
}

impl fmt::Display for GoldenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: offset {} ({}): {}",
            self.file, self.offset, self.field, self.message
        )
    }
}

impl std::error::Error for GoldenError {}

/// One registered format version's golden check: decodes every file in `dir` and returns how many it checked.
#[derive(Clone, Copy)]
pub struct Golden {
    pub id: &'static str,
    pub version: u32,
    pub check: fn(&Golden, &Path) -> Result<usize, GoldenError>,
}

/// One line of `formats.txt`, as far as the harness needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub id: String,
    pub version: u32,
    /// Relative to the workspace root.
    pub golden: String,
}

/// The workspace root (`crossdb/`).
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Reads the registry. `crossdb-policy formats` checks its syntax; this reads fields 1, 2 and 5.
pub fn registry(root: &Path) -> Vec<Registered> {
    let text = std::fs::read_to_string(root.join("formats.txt")).expect("formats.txt");
    text.lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let f: Vec<&str> = l.split(' ').collect();
            Registered {
                id: f[0].to_string(),
                version: f[1].parse().expect("version"),
                golden: f[4].to_string(),
            }
        })
        .collect()
}

fn rel(dir: &Path, name: &str) -> String {
    let root = workspace_root();
    let full = dir.join(name);
    let root = std::fs::canonicalize(root).unwrap_or_default();
    let full_c = std::fs::canonicalize(&full).unwrap_or(full.clone());
    full_c
        .strip_prefix(&root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| full.to_string_lossy().into_owned())
}

fn fail(
    dir: &Path,
    name: &str,
    offset: u64,
    field: impl Into<String>,
    message: impl Into<String>,
) -> GoldenError {
    GoldenError {
        file: rel(dir, name),
        offset,
        field: field.into(),
        message: message.into(),
    }
}

fn read(dir: &Path, name: &str) -> Result<Vec<u8>, GoldenError> {
    std::fs::read(dir.join(name))
        .map_err(|e| fail(dir, name, 0, "file", format!("cannot be read: {e}")))
}

/// The lines of a text file with each line's byte offset.
fn lines_at(bytes: &[u8]) -> Vec<(u64, &str)> {
    let mut out = Vec::new();
    let mut at = 0u64;
    for line in bytes.split(|&b| b == b'\n') {
        if let Ok(s) = std::str::from_utf8(line)
            && !s.is_empty()
        {
            out.push((at, s));
        }
        at += line.len() as u64 + 1;
    }
    out
}

/// Checks `dir/DIGESTS`: every other file in the directory has an XXH64 line that matches it.
pub fn check_digests(dir: &Path) -> Result<usize, GoldenError> {
    let digests = read(dir, "DIGESTS")?;
    let mut seen = Vec::new();
    for (at, line) in lines_at(&digests) {
        let f: Vec<&str> = line.split(' ').collect();
        let Some(hex) = f.last().and_then(|x| x.strip_prefix("xxh64=")) else {
            continue; // a format's own digest line (the runtime trace's), checked by its own test
        };
        let name = f[0];
        let len: u64 = f[f.len() - 2]
            .strip_prefix("len=")
            .and_then(|l| l.parse().ok())
            .unwrap_or(u64::MAX);
        let bytes = read(dir, name)?;
        let got = format!("{:016x}", xxhash::xxh64(&bytes, 0));
        if bytes.len() as u64 != len || got != hex {
            return Err(fail(
                dir,
                "DIGESTS",
                at,
                name,
                format!(
                    "the file is len={} xxh64={got}, DIGESTS says len={len} xxh64={hex}",
                    bytes.len()
                ),
            ));
        }
        seen.push(name.to_string());
    }
    for e in std::fs::read_dir(dir).map_err(|e| fail(dir, "", 0, "directory", e.to_string()))? {
        let name = e
            .map_err(|e| fail(dir, "", 0, "directory", e.to_string()))?
            .file_name();
        let name = name.to_string_lossy();
        if name != "DIGESTS" && !seen.iter().any(|s| s == &*name) {
            return Err(fail(
                dir,
                &name,
                0,
                "DIGESTS",
                "the file has no xxh64 line in DIGESTS",
            ));
        }
    }
    Ok(seen.len())
}

/// The first `n` bytes of the little-endian stream of SplitMix64 seeded with `n` (the shared vector file's `sm:N`).
pub fn splitmix_bytes(n: usize) -> Vec<u8> {
    let mut rng = SplitMix64::new(n as u64);
    let mut out = Vec::with_capacity(n + 8);
    while out.len() < n {
        out.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    out.truncate(n);
    out
}

/// The shared vector file `hashes-v1.txt`, lines of `algorithm` only (wiki: "Shared vector file").
fn check_vectors(g: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let name = "hashes-v1.txt";
    let bytes = read(dir, name)?;
    let algorithm = match g.id {
        "crc32c" | "xxh64" | "xxh3-64" | "xxh3-128" | "leb128" => g.id,
        other => panic!("{other} has no lines in the shared vector file"),
    };
    let mut n = 0;
    for (at, line) in lines_at(&bytes) {
        if line.starts_with('#') || !line.starts_with(&format!("{algorithm} ")) {
            continue;
        }
        let f: Vec<&str> = line.split(' ').collect();
        let bad = |msg: String| {
            fail(
                dir,
                name,
                at,
                format!("{algorithm} {}", f.get(2).unwrap_or(&"")),
                msg,
            )
        };
        if f.len() != 4 {
            return Err(bad("expected 4 fields".into()));
        }
        let seed = u64::from_str_radix(f[1], 16).map_err(|e| bad(e.to_string()))?;
        let got = if algorithm == "leb128" {
            let value = u64::from_str_radix(f[2], 16).map_err(|e| bad(e.to_string()))?;
            let mut out = Vec::new();
            varint::encode_to_vec(value, &mut out);
            let encoded = hex(&out);
            let raw = unhex(f[3]).ok_or_else(|| bad("output is not hex".into()))?;
            match varint::decode(&raw) {
                Ok((v, used)) if v == value && used == raw.len() => {}
                other => {
                    return Err(bad(format!(
                        "decoding {} gives {other:?}, not {value}",
                        f[3]
                    )));
                }
            }
            encoded
        } else {
            let len: usize = f[2]
                .strip_prefix("sm:")
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| bad("input is not sm:N".into()))?;
            let input = splitmix_bytes(len);
            match algorithm {
                "crc32c" => format!("{:08x}", crc32c::crc32c(&input)),
                "xxh64" => format!("{:016x}", xxhash::xxh64(&input, seed)),
                "xxh3-64" => format!("{:016x}", xxhash::xxh3_64(&input, seed)),
                _ => format!("{:032x}", xxhash::xxh3_128(&input, seed)),
            }
        };
        if got != f[3] {
            return Err(bad(format!(
                "the code gives {got}, the file holds {}",
                f[3]
            )));
        }
        n += 1;
    }
    if n == 0 {
        return Err(fail(dir, name, 0, algorithm, "no lines for this algorithm"));
    }
    Ok(1)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// The SipHash reference files: key `00..0f`, message `00 01 .. (n-1) mod 256`.
fn check_siphash(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let key: [u8; 16] = std::array::from_fn(|i| i as u8);
    let input: Vec<u8> = (0..1000).map(|i| i as u8).collect();
    for name in ["siphash-1-3.txt", "siphash-2-4.txt"] {
        let bytes = read(dir, name)?;
        let lines = lines_at(&bytes);
        let c13 = name == "siphash-1-3.txt";
        for &(at, line) in &lines[1..] {
            let f: Vec<&str> = line.split(' ').collect();
            let n: usize = f[1]
                .parse()
                .map_err(|_| fail(dir, name, at, f[0], "length is not a number"))?;
            let m = &input[..n];
            let got = match (f[0], c13) {
                ("out64", true) => hex(&sip64::<1, 3>(&key, m).to_le_bytes()),
                ("out64", false) => hex(&sip64::<2, 4>(&key, m).to_le_bytes()),
                ("out128", true) => hex(&sip128::<1, 3>(&key, m)),
                ("out128", false) => hex(&sip128::<2, 4>(&key, m)),
                (other, _) => return Err(fail(dir, name, at, other, "unknown line kind")),
            };
            if got != f[2] {
                return Err(fail(
                    dir,
                    name,
                    at,
                    format!("{} {n}", f[0]),
                    format!("the code gives {got}, the file holds {}", f[2]),
                ));
            }
        }
    }
    Ok(2)
}

fn sip64<const C: usize, const D: usize>(key: &[u8; 16], m: &[u8]) -> u64 {
    let mut h = SipHasher::<C, D>::new_with_key(key);
    h.write(m);
    h.finish64()
}

fn sip128<const C: usize, const D: usize>(key: &[u8; 16], m: &[u8]) -> [u8; 16] {
    let mut h = SipHasher128::<C, D>::new_with_key(key);
    h.write(m);
    h.finish128_bytes()
}

/// The values of `zigzag/1`'s golden file, in order (wiki: "zigzag/1").
pub fn zigzag_values() -> Vec<i64> {
    let mut v: Vec<i64> = (-64..=64).collect();
    for k in 1..=62u32 {
        let p = 1i64 << k;
        v.extend([p - 1, p, -p, -p - 1]);
    }
    v.extend([i64::MAX, i64::MIN]);
    v
}

/// `zigzag.txt` decoded with `decode`.
pub fn check_zigzag_with(dir: &Path, decode: fn(u64) -> i64) -> Result<usize, GoldenError> {
    let name = "zigzag.txt";
    let bytes = read(dir, name)?;
    let want = zigzag_values();
    let lines = lines_at(&bytes);
    if lines.len() != want.len() {
        return Err(fail(
            dir,
            name,
            bytes.len() as u64,
            "lines",
            format!("{} lines, the format has {}", lines.len(), want.len()),
        ));
    }
    for ((at, line), n) in lines.into_iter().zip(want) {
        let field = format!("value {n}");
        let (_, u) = line
            .split_once(' ')
            .ok_or_else(|| fail(dir, name, at, &field, "expected `<n> <u>`"))?;
        let u = u64::from_str_radix(u, 16)
            .map_err(|_| fail(dir, name, at, &field, "encoding is not hex"))?;
        if decode(u) != n {
            return Err(fail(
                dir,
                name,
                at,
                &field,
                format!("{u:016x} decodes to {}, the file holds {n}", decode(u)),
            ));
        }
    }
    Ok(1)
}

fn check_zigzag(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    check_zigzag_with(dir, varint::zigzag_decode)
}

/// The FastLanes driver's inputs: value `i` of vector (T, W) is output `i` of SplitMix64 seeded with T·1000 + W,
/// masked to W bits (`testdata/fastlanes/README.md`).
fn fastlanes_input<T: fastlanes::Word>(width: u32) -> Vec<u64> {
    let mut rng = SplitMix64::new(u64::from(T::BITS) * 1000 + u64::from(width));
    let mask = if width == 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    };
    (0..fastlanes::VECTOR)
        .map(|_| rng.next_u64() & mask)
        .collect()
}

fn check_fastlanes_type<T: fastlanes::Word>(
    dir: &Path,
    golden: &[u8],
    at: &mut usize,
) -> Result<(), GoldenError> {
    let size = (T::BITS / 8) as usize;
    for width in 0..=T::BITS {
        let len = fastlanes::packed_len::<T>(width) * size;
        let start = *at;
        let chunk = golden.get(start..start + len).ok_or_else(|| {
            fail(
                dir,
                "fastlanes-pack.bin",
                start as u64,
                format!("T={} W={width}", T::BITS),
                "file ends early",
            )
        })?;
        *at += len;
        let words: Vec<T> = chunk
            .chunks_exact(size)
            .map(|c| T::from_u64(c.iter().rev().fold(0u64, |a, &b| (a << 8) | u64::from(b))))
            .collect();
        let mut out = [T::default(); fastlanes::VECTOR];
        fastlanes::unpack(&words, width, &mut out).map_err(|e| {
            fail(
                dir,
                "fastlanes-pack.bin",
                start as u64,
                format!("T={} W={width}", T::BITS),
                format!("{e:?}"),
            )
        })?;
        let want = fastlanes_input::<T>(width);
        if let Some(i) = (0..fastlanes::VECTOR).find(|&i| out[i].to_u64() != want[i]) {
            return Err(fail(
                dir,
                "fastlanes-pack.bin",
                start as u64,
                format!("T={} W={width} value {i}", T::BITS),
                format!(
                    "decodes to {}, the vector holds {}",
                    out[i].to_u64(),
                    want[i]
                ),
            ));
        }
    }
    Ok(())
}

fn check_fastlanes_pack(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let golden = read(dir, "fastlanes-pack.bin")?;
    let mut at = 0;
    check_fastlanes_type::<u8>(dir, &golden, &mut at)?;
    check_fastlanes_type::<u16>(dir, &golden, &mut at)?;
    check_fastlanes_type::<u32>(dir, &golden, &mut at)?;
    check_fastlanes_type::<u64>(dir, &golden, &mut at)?;
    if at != golden.len() {
        return Err(fail(
            dir,
            "fastlanes-pack.bin",
            at as u64,
            "end",
            "bytes after the last vector",
        ));
    }
    Ok(1)
}

fn check_fastlanes_transpose(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let name = "fastlanes-transpose.txt";
    let bytes = read(dir, name)?;
    let input: [u32; fastlanes::VECTOR] = std::array::from_fn(|i| i as u32);
    let mut transposed = [0u32; fastlanes::VECTOR];
    fastlanes::transpose(&input, &mut transposed);
    let lines = lines_at(&bytes);
    for (&(at, line), bits) in lines.iter().zip([8, 16, 32, 64]) {
        let f: Vec<&str> = line.split(' ').collect();
        if f.len() != 2 + fastlanes::VECTOR || f[0] != "transpose" || f[1] != bits.to_string() {
            return Err(fail(
                dir,
                name,
                at,
                format!("transpose {bits}"),
                "expected `transpose <bits>` and 1024 positions",
            ));
        }
        for (k, p) in f[2..].iter().enumerate() {
            if p.parse::<u32>().ok() != Some(transposed[k]) {
                return Err(fail(
                    dir,
                    name,
                    at,
                    format!("T={bits} position {k}"),
                    format!("the file holds {p}, the code gives {}", transposed[k]),
                ));
            }
        }
    }
    if lines.len() != 4 {
        return Err(fail(
            dir,
            name,
            0,
            "lines",
            "expected 4 lines, one per type width",
        ));
    }
    Ok(1)
}

/// The signature of a `seq-pack/1` decoder: `seq::unpack`.
pub type SeqUnpack = fn(&[u8], u32, &mut [u64]) -> Result<(), crossdb_prims::bitpack::PackError>;

/// `seq-pack.bin` decoded with `unpack`.
pub fn check_seq_pack_with(dir: &Path, unpack: SeqUnpack) -> Result<usize, GoldenError> {
    let name = "seq-pack.bin";
    let bytes = read(dir, name)?;
    let mut at = 0;
    for width in 0..=64u32 {
        let len = seq::packed_len(1000, width);
        let run = bytes.get(at..at + len).ok_or_else(|| {
            fail(
                dir,
                name,
                at as u64,
                format!("run W={width}"),
                "file ends early",
            )
        })?;
        let mut out = vec![0u64; 1000];
        unpack(run, width, &mut out).map_err(|e| {
            fail(
                dir,
                name,
                at as u64,
                format!("run W={width}"),
                format!("{e:?}"),
            )
        })?;
        let want = seq::golden_values(width);
        if let Some(j) = (0..1000).find(|&j| out[j] != want[j]) {
            // Value j starts at bit j·W of its run.
            let offset = at as u64 + (j as u64 * u64::from(width)) / 8;
            return Err(fail(
                dir,
                name,
                offset,
                format!("run W={width} value {j}"),
                format!("decodes to {}, the run holds {}", out[j], want[j]),
            ));
        }
        at += len;
    }
    if at != bytes.len() {
        return Err(fail(
            dir,
            name,
            at as u64,
            "end",
            "bytes after the last run",
        ));
    }
    Ok(1)
}

fn check_seq_pack(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    check_seq_pack_with(dir, seq::unpack)
}

/// Every `.cdbtrace` decodes, and renders to its committed `.txt`.
fn check_runtime_trace(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let mut n = 0;
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| fail(dir, "", 0, "directory", e.to_string()))?
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.ends_with(".cdbtrace"))
        .collect();
    names.sort();
    for name in names {
        let bytes = read(dir, &name)?;
        let (header, records) = crossdb_rt::trace::read(&bytes)
            .map_err(|e| fail(dir, &name, 0, "trace", e.to_string()))?;
        let text = read(dir, &format!("{name}.txt"))?;
        let rendered = crossdb_rt::trace::render_text(&header, &records);
        if text != rendered.as_bytes() {
            let at = text
                .iter()
                .zip(rendered.as_bytes())
                .position(|(a, b)| a != b)
                .unwrap_or(text.len().min(rendered.len()));
            return Err(fail(
                dir,
                &format!("{name}.txt"),
                at as u64,
                "text rendering",
                "differs from the rendering of the binary trace",
            ));
        }
        n += 2;
    }
    Ok(n)
}

/// c-abi/1 (DB 27): every snapshot `crossdb-1.<minor>.abi` parses, and the current `crossdb.abi` keeps every one of
/// its declarations unchanged (wiki CrossDB-C-ABI, "Golden files and the format gate").
fn check_c_abi(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let rd = std::fs::read_dir(dir).map_err(|e| fail(dir, "", 0, "directory", e.to_string()))?;
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.ends_with(".abi"))
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(fail(dir, "", 0, "directory", "no .abi snapshots"));
    }
    let current_path = dir.join("../../../abi/crossdb.abi");
    let current_text = std::fs::read_to_string(&current_path)
        .map_err(|e| fail(dir, "crossdb.abi", 0, "current", e.to_string()))?;
    let current = crossdb_abigen::parse(&current_text)
        .map_err(|p| fail(dir, "crossdb.abi", 0, "current", format!("{p:?}")))?;
    for name in &names {
        let bytes = read(dir, name)?;
        let text = String::from_utf8(bytes)
            .map_err(|_| fail(dir, name, 0, "snapshot", "not UTF-8".to_string()))?;
        let old = crossdb_abigen::parse(&text)
            .map_err(|p| fail(dir, name, 0, "snapshot", format!("{p:?}")))?;
        let want = format!("crossdb-{}.{}.abi", old.version.major, old.version.minor);
        if *name != want {
            return Err(fail(dir, name, 0, "name", format!("declares {want}")));
        }
        let problems = crossdb_abigen::compatible(&old, &current);
        if !problems.is_empty() {
            return Err(fail(dir, name, 0, "compatibility", problems.join("; ")));
        }
    }
    Ok(names.len())
}

/// Every probe journal recovers as its name says (wiki: CrossDB-Probe-Journal-Format, "Golden files").
/// crossql-corpus/1 (DB 167) and /2 (DB 27): every `.cqc` file reads, and writes back to the same bytes.
fn check_crossql_corpus(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let rd = std::fs::read_dir(dir).map_err(|e| fail(dir, "", 0, "directory", e.to_string()))?;
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.ends_with(".cqc"))
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(fail(dir, "", 0, "directory", "no .cqc files"));
    }
    for name in &names {
        let bytes = read(dir, name)?;
        let file = crossdb_crossql_corpus::corpus::read(&bytes)
            .map_err(|e| fail(dir, name, 0, "corpus", e.to_string()))?;
        if crossdb_crossql_corpus::corpus::write(&file) != bytes {
            return Err(fail(
                dir,
                name,
                0,
                "corpus",
                "doesn't write back to the same bytes",
            ));
        }
    }
    Ok(names.len())
}

/// crossdb-ir-text/1 (DB 37): since version 2 (DB 41), every version 1 `.cxir` file reads and prints as the
/// version 2 file of the same name (decision 52).
fn check_ir_text_v1(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let rd = std::fs::read_dir(dir).map_err(|e| fail(dir, "", 0, "directory", e.to_string()))?;
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.ends_with(".cxir"))
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(fail(dir, "", 0, "directory", "no .cxir files"));
    }
    let v2 = dir.with_file_name("v2");
    for name in &names {
        let bytes = read(dir, name)?;
        let text =
            std::str::from_utf8(&bytes).map_err(|e| fail(dir, name, 0, "utf-8", e.to_string()))?;
        let ir = crossdb_ir::text::read(text)
            .map_err(|e| fail(dir, name, 0, "ir-text", e.to_string()))?;
        let out = crossdb_ir::text::write(&ir, crossdb_ir::text::WriteOptions::default());
        if read(&v2, name)? != out.as_bytes() {
            return Err(fail(
                dir,
                name,
                0,
                "ir-text",
                "doesn't print as the version 2 file of the same name",
            ));
        }
    }
    Ok(names.len())
}

/// crossdb-ir-text/2 (DB 41): every `.cxir` file reads, derives the properties its property lines state, and
/// writes back to the same bytes.
fn check_ir_text(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let rd = std::fs::read_dir(dir).map_err(|e| fail(dir, "", 0, "directory", e.to_string()))?;
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.ends_with(".cxir"))
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(fail(dir, "", 0, "directory", "no .cxir files"));
    }
    for name in &names {
        let bytes = read(dir, name)?;
        let text =
            std::str::from_utf8(&bytes).map_err(|e| fail(dir, name, 0, "utf-8", e.to_string()))?;
        crossdb_ir::text::read_canonical(text)
            .map_err(|e| fail(dir, name, 0, "ir-text", e.to_string()))?;
    }
    Ok(names.len())
}

/// crossdb-plan/1 (DB 46), /2 (DB 42), /3 (DB 18) and /4 (JAM-1057): every `.cxplan` file has its version's header
/// and markers, its rows read and write back in its version to the same bytes, and a file holds no value of a later
/// version. crossdb-opt's own golden test
/// also plans each file's statement and compares the rows.
fn check_plan(g: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let rd = std::fs::read_dir(dir).map_err(|e| fail(dir, "", 0, "directory", e.to_string()))?;
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.ends_with(".cxplan"))
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(fail(dir, "", 0, "directory", "no .cxplan files"));
    }
    for name in &names {
        let bytes = read(dir, name)?;
        let text =
            std::str::from_utf8(&bytes).map_err(|e| fail(dir, name, 0, "utf-8", e.to_string()))?;
        let header = format!("crossdb-plan {}\n-- setup\n", g.version);
        let Some(rest) = text.strip_prefix(header.as_str()) else {
            return Err(fail(
                dir,
                name,
                0,
                "header",
                format!("not `crossdb-plan {}` then `-- setup`", g.version),
            ));
        };
        let Some((_, rest)) = rest.split_once("\n-- statement\n") else {
            return Err(fail(dir, name, 0, "statement", "no `-- statement` line"));
        };
        let Some((_, rows)) = rest.split_once("\n-- rows\n") else {
            return Err(fail(dir, name, 0, "rows", "no `-- rows` line"));
        };
        let at = text.len() - rows.len();
        let read = crossdb_opt::read_rows_version(rows, g.version)
            .map_err(|e| fail(dir, name, at as u64, "rows", e.to_string()))?;
        crossdb_opt::check_version(&read, g.version)
            .map_err(|e| fail(dir, name, at as u64, "rows", e))?;
        if crossdb_opt::write_rows_version(&read, g.version) != rows {
            return Err(fail(
                dir,
                name,
                at as u64,
                "rows",
                "doesn't write back to the same bytes",
            ));
        }
    }
    Ok(names.len())
}

fn check_probe_journal(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_sys::{DirectFile, OpenOptions};
    let expect: [(&str, usize, u64); 3] = [
        ("empty.journal", 0, 0),
        ("three-records.journal", 3, 0),
        ("torn-tail.journal", 3, crossdb_probe::RECORD_SIZE + 20),
    ];
    for (name, records, truncated) in expect {
        // Recovery truncates torn tails in place, so it runs on a copy.
        let copy =
            std::env::temp_dir().join(format!("crossdb-golden-{}-{name}", std::process::id()));
        std::fs::copy(dir.join(name), &copy)
            .map_err(|e| fail(dir, name, 0, "file", e.to_string()))?;
        let file = DirectFile::open(&copy, &OpenOptions::read_write())
            .map_err(|e| fail(dir, name, 0, "file", e.to_string()))?;
        let result = crossdb_probe::Journal::recover(file);
        let _ = std::fs::remove_file(&copy);
        let (_, r) = result.map_err(|e| fail(dir, name, 0, "journal", format!("{e:?}")))?;
        if r.records.len() != records || r.truncated_bytes != truncated {
            return Err(fail(
                dir,
                name,
                crossdb_probe::RECORDS_START,
                "records",
                format!(
                    "recovers {} records and cuts {} bytes, expected {records} and {truncated}",
                    r.records.len(),
                    r.truncated_bytes
                ),
            ));
        }
        for (i, rec) in r.records.iter().enumerate() {
            if rec.seq != i as u64 || rec.payload != crossdb_probe::payload(i as u64) {
                return Err(fail(
                    dir,
                    name,
                    crossdb_probe::RECORDS_START + i as u64 * crossdb_probe::RECORD_SIZE,
                    format!("record {i}"),
                    "wrong seq or payload",
                ));
            }
        }
    }
    Ok(3)
}

/// Every quarantine log opens as the wiki says (wiki: CrossDB-Quarantine-Log-Format, "Golden files").
fn check_quarantine_log(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_diag_store::quarantine::{self, Kind};
    let expect: [(&str, usize, u64); 3] = [
        ("empty.cdbq", 0, 0),
        ("two-pages.cdbq", 3, 0),
        ("torn-tail.cdbq", 3, 20),
    ];
    for (name, records, tail) in expect {
        let bytes = read(dir, name)?;
        let c = quarantine::read(&dir.join(name), &bytes)
            .map_err(|e| fail(dir, name, 0, "file prefix", e.to_string()))?;
        if c.entries.len() != records || c.tail != tail {
            return Err(fail(
                dir,
                name,
                c.valid_len,
                "records",
                format!(
                    "reads {} records and {} tail bytes, expected {records} and {tail}",
                    c.entries.len(),
                    c.tail
                ),
            ));
        }
        if records == 3 {
            let kinds: Vec<(Kind, u64)> = c.entries.iter().map(|e| (e.kind, e.unit)).collect();
            if kinds
                != [
                    (Kind::Quarantine, 7),
                    (Kind::Quarantine, 9),
                    (Kind::Release, 7),
                ]
            {
                return Err(fail(
                    dir,
                    name,
                    32,
                    "records",
                    format!("records are {kinds:?}"),
                ));
            }
        }
    }
    Ok(3)
}

/// Every OTLP file reads as the wiki says (wiki: CrossDB-OTLP-File-Format, "Golden files").
fn check_otlp_file(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_diag_store::otlp_file::{self, Signal};
    for (name, tail) in [("three-signals.cdbotlp", 0u64), ("torn-tail.cdbotlp", 12)] {
        let bytes = read(dir, name)?;
        let c = otlp_file::read(&dir.join(name), &bytes)
            .map_err(|e| fail(dir, name, 0, "header", e.to_string()))?;
        let signals: Vec<Signal> = c.records.iter().map(|r| r.0).collect();
        if signals != [Signal::Logs, Signal::Traces, Signal::Metrics]
            || c.tail != tail
            || c.header.sequence != 1
        {
            return Err(fail(
                dir,
                name,
                otlp_file::HEADER_LEN as u64,
                "records",
                format!(
                    "reads {signals:?} with {} tail bytes, expected logs, traces, metrics and {tail}",
                    c.tail
                ),
            ));
        }
    }
    Ok(2)
}

/// The golden check of every registered format version.
/// Every bench-result file parses and writes back byte for byte (wiki: CrossDB-Bench-Result-Format).
fn check_bench_result(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_bench_format::{RunFile, example_minimal_run, example_run};
    check_text_files(dir, |name, text| {
        let parsed = RunFile::parse(text).map_err(|e| (e.to_string(), e.line))?;
        let expected = match name {
            "full.txt" => Some(example_run()),
            "minimal.txt" => Some(example_minimal_run()),
            _ => None,
        };
        if expected.is_some_and(|x| x != parsed) {
            return Err(("does not parse to its example".to_string(), 0));
        }
        Ok(parsed.write())
    })
}

/// Every lock-holder file decodes to its example record (wiki: CrossDB-Lock-Holder-Format).
fn check_lock_holder(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let examples = crossdb_io::holder::golden_examples();
    for (name, expected) in &examples {
        let bytes = read(dir, name)?;
        let record = crossdb_io::HolderRecord::decode(&bytes)
            .map_err(|e| fail(dir, name, e.offset, e.field, e.problem.to_string()))?;
        if &record != expected {
            return Err(fail(
                dir,
                name,
                0,
                "record",
                format!("decodes to {record:?}, expected {expected:?}"),
            ));
        }
    }
    Ok(examples.len())
}

fn page_fail(dir: &Path, name: &str, e: crossdb_page::PageError) -> GoldenError {
    match e {
        crossdb_page::PageError::Format { error, .. } => fail(
            dir,
            name,
            error.offset,
            error.field,
            error.problem.to_string(),
        ),
        other => fail(dir, name, 0, "page", other.to_string()),
    }
}

/// Every `page-row/1` example decodes to its summary (wiki: CrossDB-Storage-Format, "ROW pages").
fn check_page_row(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_page::golden::{row_examples, summarize_row};
    let examples = row_examples();
    for (name, expected) in &examples {
        let bytes = read(dir, name)?;
        let page = crossdb_page::RowPage::open(&bytes[..], expected.id, 0)
            .map_err(|e| page_fail(dir, name, e))?;
        let found = summarize_row(&page);
        if &found != expected {
            return Err(fail(
                dir,
                name,
                0,
                "page",
                format!("decodes to {found:?}, expected {expected:?}"),
            ));
        }
    }
    Ok(examples.len())
}

/// Every `page-btree/1` example decodes to its summary (wiki: CrossDB-Storage-Format, "BTREE pages").
fn check_page_btree(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_page::golden::{btree_examples, summarize_btree};
    let examples = btree_examples();
    for (name, expected) in &examples {
        let bytes = read(dir, name)?;
        let page = crossdb_page::BtreePage::open(&bytes[..], expected.id, 0)
            .map_err(|e| page_fail(dir, name, e))?;
        let found = summarize_btree(&page);
        if &found != expected {
            return Err(fail(
                dir,
                name,
                0,
                "page",
                format!("decodes to {found:?}, expected {expected:?}"),
            ));
        }
    }
    // Compressed leaves (codec 1): the virtual node's entries before the deltas, then the deltas.
    let compressed = crossdb_page::golden::btree_compressed_examples();
    for (name, expected) in &compressed {
        let bytes = read(dir, name)?;
        let page = crossdb_page::BtreePage::open(&bytes[..], expected.leaf.id, 0)
            .map_err(|e| page_fail(dir, name, e))?;
        let found = crossdb_page::golden::summarize_compressed_btree(&page);
        if &found != expected {
            return Err(fail(
                dir,
                name,
                0,
                "page",
                format!("decodes to {found:?}, expected {expected:?}"),
            ));
        }
    }
    Ok(examples.len() + compressed.len())
}

/// Every `lz4-block/1` block `<name>.lz4` decodes under the strict rules to `<name>.raw`, and the encoder still
/// writes it from `<name>.raw` (wiki: CrossDB-Storage-Format, "LZ4 blocks").
fn check_lz4_block(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| fail(dir, ".", 0, "directory", e.to_string()))?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".lz4").map(str::to_owned))
        .collect();
    names.sort();
    for name in &names {
        let block_name = format!("{name}.lz4");
        let block = read(dir, &block_name)?;
        let raw = read(dir, &format!("{name}.raw"))?;
        let found = crossdb_compress::lz4::decompress(&block, raw.len())
            .map_err(|e| fail(dir, &block_name, e.offset as u64, "block", e.what))?;
        if found != raw {
            return Err(fail(dir, &block_name, 0, "block", "decodes to other bytes"));
        }
        if crossdb_compress::lz4::compress(&raw) != block {
            return Err(fail(
                dir,
                &block_name,
                0,
                "block",
                "re-encodes to other bytes",
            ));
        }
    }
    Ok(names.len())
}

/// Every `page-alloc/1` example decodes to its summary (wiki: CrossDB-Storage-Format, "ALLOC pages").
fn check_page_alloc(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_page::golden::{alloc_examples, summarize_alloc};
    let examples = alloc_examples();
    for (name, expected) in &examples {
        let bytes = read(dir, name)?;
        let page = crossdb_page::AllocPage::open(&bytes[..], expected.id, 0)
            .map_err(|e| page_fail(dir, name, e))?;
        let found = summarize_alloc(&page);
        if &found != expected {
            return Err(fail(
                dir,
                name,
                0,
                "page",
                format!("decodes to {found:?}, expected {expected:?}"),
            ));
        }
    }
    Ok(examples.len())
}

/// Every `page-locator/1` example decodes to its summary (wiki: CrossDB-Storage-Format, "LOCATOR pages").
fn check_page_locator(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_page::golden::{locator_examples, summarize_locator};
    let examples = locator_examples();
    for (name, expected) in &examples {
        let bytes = read(dir, name)?;
        let page = crossdb_page::LocatorPage::open(&bytes[..], expected.id, 0)
            .map_err(|e| page_fail(dir, name, e))?;
        let found = summarize_locator(&page);
        if &found != expected {
            return Err(fail(
                dir,
                name,
                0,
                "page",
                format!("decodes to {found:?}, expected {expected:?}"),
            ));
        }
    }
    Ok(examples.len())
}

/// Every `page-anchor/1` example decodes to its summary (wiki: CrossDB-Storage-Format, "ANCHOR pages").
fn check_page_anchor(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_page::golden::{anchor_examples, summarize_anchor};
    let examples = anchor_examples();
    for (name, expected) in &examples {
        let bytes = read(dir, name)?;
        let page = crossdb_page::AnchorPage::open(&bytes[..], crossdb_page::anchor::anchor_id(), 0)
            .map_err(|e| page_fail(dir, name, e))?;
        let found = summarize_anchor(&page);
        if &found != expected {
            return Err(fail(
                dir,
                name,
                0,
                "page",
                format!("decodes to {found:?}, expected {expected:?}"),
            ));
        }
    }
    Ok(examples.len())
}

/// Every `page-doc/1` example decodes to its summary (wiki: CrossDB-Storage-Format, "DOC pages").
fn check_page_doc(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_page::golden::{doc_examples, summarize_doc};
    let examples = doc_examples();
    for (name, expected) in &examples {
        let bytes = read(dir, name)?;
        let page = crossdb_page::DocPage::open(&bytes[..], expected.id, 0)
            .map_err(|e| page_fail(dir, name, e))?;
        let found = summarize_doc(&page);
        if &found != expected {
            return Err(fail(
                dir,
                name,
                0,
                "page",
                format!("decodes to {found:?}, expected {expected:?}"),
            ));
        }
    }
    Ok(examples.len())
}

/// Every `page-csr/1` example decodes to its summary (wiki: CrossDB-Storage-Format, "CSR pages").
fn check_page_csr(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_page::golden::{csr_examples, summarize_csr};
    let examples = csr_examples();
    for (name, expected) in &examples {
        let bytes = read(dir, name)?;
        let page = crossdb_page::CsrPage::open(&bytes[..], expected.id, 0)
            .map_err(|e| page_fail(dir, name, e))?;
        let found = summarize_csr(&page);
        if &found != expected {
            return Err(fail(
                dir,
                name,
                0,
                "page",
                format!("decodes to {found:?}, expected {expected:?}"),
            ));
        }
    }
    Ok(examples.len())
}

/// doc-binary/1 (DB 18): every image in `docs.txt` decodes to its document and encodes back to its bytes.
fn check_doc_binary(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let text = String::from_utf8(read(dir, "docs.txt")?)
        .map_err(|_| fail(dir, "docs.txt", 0, "file", "not UTF-8"))?;
    crossdb_types::vectors::check_doc_binary_file(&text)
        .map_err(|e| fail(dir, "docs.txt", e.line as u64, "vector", e.problem))
}

/// row-record/2 (DB 18): every record in `rows.txt` decodes, with its overflow chains, to its row, and encodes back
/// to its bytes and chains.
fn check_row_record_v2(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let text = String::from_utf8(read(dir, "rows.txt")?)
        .map_err(|_| fail(dir, "rows.txt", 0, "file", "not UTF-8"))?;
    crossdb_types::vectors::check_row_record_v2_file(&text)
        .map_err(|e| fail(dir, "rows.txt", e.line as u64, "vector", e.problem))
}

/// The `data-file/1` example decodes to its summary (wiki: CrossDB-Storage-Format, "Data files").
fn check_data_file(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let (name, expected) = crossdb_page::golden::data_file_example();
    let bytes = read(dir, name)?;
    let found = crossdb_page::golden::summarize_data_file(&bytes, expected.class)
        .map_err(|e| page_fail(dir, name, e))?;
    if found != expected {
        return Err(fail(
            dir,
            name,
            0,
            "data file",
            format!("decodes to {found:?}, expected {expected:?}"),
        ));
    }
    Ok(1)
}

/// The `doublewrite/1` example decodes to its summary (wiki: CrossDB-Storage-Format, "The doublewrite file").
fn check_doublewrite(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let (name, expected) = crossdb_page::golden::doublewrite_example();
    let bytes = read(dir, name)?;
    let found =
        crossdb_page::golden::summarize_doublewrite(&bytes).map_err(|e| page_fail(dir, name, e))?;
    if found != expected {
        return Err(fail(
            dir,
            name,
            0,
            "doublewrite",
            format!("decodes to {found:?}, expected {expected:?}"),
        ));
    }
    Ok(1)
}

/// Every `spill/1` example decodes to its summary, each listed slot for the page it was written for (wiki:
/// CrossDB-Storage-Format, "Spill files (DB 14)").
fn check_spill(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_buffer::golden::{spill_examples, summarize_spill};
    let examples = spill_examples();
    for (name, expected) in &examples {
        let bytes = read(dir, name)?;
        let slots: Vec<_> = expected.slots.iter().map(|(n, p)| (*n, p.id)).collect();
        let found = summarize_spill(&bytes, &slots).map_err(|e| page_fail(dir, name, e))?;
        if &found != expected {
            return Err(fail(
                dir,
                name,
                0,
                "spill file",
                format!("decodes to {found:?}, expected {expected:?}"),
            ));
        }
    }
    Ok(examples.len())
}

/// Every `version-record/1` and `/2` example decodes to its record with the current reader, and the encoder still
/// writes its bytes (wiki: CrossDB-Storage-Format, "Version records (DB 28)").
fn check_version_record(g: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_mvcc::VersionRecord;
    let examples = crossdb_mvcc::golden::examples_for(g.version);
    for (name, expected) in &examples {
        let bytes = read(dir, name)?;
        let found = VersionRecord::decode(&bytes, 0)
            .map_err(|e| fail(dir, name, e.offset, e.field, e.problem.to_string()))?;
        if &found != expected {
            return Err(fail(
                dir,
                name,
                0,
                "version record",
                format!("decodes to {found:?}, expected {expected:?}"),
            ));
        }
        if found.encode() != bytes {
            return Err(fail(
                dir,
                name,
                0,
                "version record",
                "re-encodes to other bytes",
            ));
        }
    }
    Ok(examples.len())
}

/// Every `exec-spill/1` example decodes to its header and rows, and the encoder still writes its bytes (wiki:
/// CrossDB-Storage-Format, "Executor spill files (DB 41)").
fn check_exec_spill(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let examples = crossdb_exec::golden::examples();
    for ex in &examples {
        let bytes = read(dir, ex.name)?;
        let wrong = |what: String| fail(dir, ex.name, 0, "executor spill file", what);
        let (header, batches) =
            crossdb_exec::spill::decode_file(&ex.types, &bytes).map_err(|e| wrong(e.message))?;
        let found = (header.query, header.file, header.columns as usize);
        let expected = (ex.query, ex.file, ex.types.len());
        if found != expected {
            return Err(wrong(format!(
                "has the header {found:?}, expected {expected:?}"
            )));
        }
        let mut rows = Vec::new();
        for b in &batches {
            rows.extend(b.rows().map_err(|e| wrong(e.message))?);
        }
        let want = ex.rows().map_err(|e| wrong(e.message))?;
        if rows != want {
            return Err(wrong(format!("decodes to {rows:?}, expected {want:?}")));
        }
        if ex.encode().map_err(|e| wrong(e.message))? != bytes {
            return Err(wrong("re-encodes to other bytes".to_string()));
        }
    }
    Ok(examples.len())
}

/// The `wal-segment/1` to `/3` examples' two segments decode to them (wiki: CrossDB-Storage-Format, "Write-ahead log
/// (DB 16)", "Checkpoint records (DB 17)" and "BTREE operations (DB 18)").
fn check_wal_segment(g: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_wal::golden::{
        build_segments, segments_example, segments_example_v2, segments_example_v3,
        summarize_segments,
    };
    let expected = match g.version {
        1 => segments_example(),
        2 => segments_example_v2(),
        _ => segments_example_v3(),
    };
    let mut files = Vec::new();
    for (name, _) in build_segments(&expected) {
        let bytes = read(dir, &name)?;
        files.push((name, bytes));
    }
    let found = summarize_segments(&files).map_err(|e| {
        fail(
            dir,
            &e.file,
            e.offset,
            e.error.field,
            e.error.problem.to_string(),
        )
    })?;
    if found != expected {
        return Err(fail(
            dir,
            &files[0].0,
            0,
            "log",
            format!("decodes to {found:?}, expected {expected:?}"),
        ));
    }
    Ok(files.len())
}

/// Every `wal-control/1` and `/2` example decodes to its fields (wiki: CrossDB-Storage-Format, "The control file").
fn check_wal_control(g: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let examples = if g.version == 1 {
        crossdb_wal::golden::control_examples()
    } else {
        crossdb_wal::golden::control_examples_v2()
    };
    for (name, expected) in &examples {
        let bytes = read(dir, name)?;
        let found = crossdb_wal::golden::summarize_control(&bytes)
            .map_err(|e| fail(dir, name, e.offset, e.field, e.problem.to_string()))?;
        if &found != expected {
            return Err(fail(
                dir,
                name,
                0,
                "control file",
                format!("decodes to {found:?}, expected {expected:?}"),
            ));
        }
    }
    Ok(examples.len())
}

/// row-record/1 (DB 23): every vector in `rows.txt` encodes to its bytes and its bytes decode to its values.
fn check_row_record(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let text = String::from_utf8(read(dir, "rows.txt")?)
        .map_err(|_| fail(dir, "rows.txt", 0, "file", "not UTF-8"))?;
    let rows = crossdb_types::vectors::parse_rows(&text)
        .map_err(|e| fail(dir, "rows.txt", e.line as u64, "vector", e.problem))?;
    for r in &rows {
        crossdb_types::vectors::check_row(r).map_err(|p| fail(dir, "rows.txt", 0, "vector", p))?;
    }
    Ok(rows.len())
}

/// row-key/1 and row-key/2 (DB 23 and DB 18): every key in `keys.txt` is what the encoder writes for its values,
/// and decodes to values with the same key.
fn check_row_key(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let text = String::from_utf8(read(dir, "keys.txt")?)
        .map_err(|_| fail(dir, "keys.txt", 0, "file", "not UTF-8"))?;
    let keys = crossdb_types::vectors::parse_keys(&text)
        .map_err(|e| fail(dir, "keys.txt", e.line as u64, "vector", e.problem))?;
    for k in &keys {
        crossdb_types::vectors::check_key(k).map_err(|p| fail(dir, "keys.txt", 0, "vector", p))?;
    }
    Ok(keys.len())
}

/// uca-sortkey/1 (DB 24, wiki CrossDB-Sort-Key-Format): in every file, each text's sort key under the file's
/// collation (named on its first line) is the key written after `;`.
fn check_uca_sortkey(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| fail(dir, "", 0, "directory", e.to_string()))?
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.ends_with(".txt"))
        .collect();
    names.sort();
    for name in &names {
        let text = String::from_utf8(read(dir, name)?)
            .map_err(|_| fail(dir, name, 0, "file", "not UTF-8"))?;
        let mut collation = None;
        for (at, line) in lines_at(text.as_bytes()) {
            if let Some(rest) = line.strip_prefix("# uca-sortkey/1 golden file: collation ") {
                let n = rest.split(' ').next().unwrap_or("");
                collation = Some(
                    crossdb_unicode::collation::Collation::resolve(n)
                        .map_err(|e| fail(dir, name, at, "collation", e.to_string()))?,
                );
                continue;
            }
            if line.starts_with('#') {
                continue;
            }
            let c = collation.as_ref().ok_or_else(|| {
                fail(
                    dir,
                    name,
                    at,
                    "collation",
                    "a data line before the collation line",
                )
            })?;
            let (cps, key) = line
                .split_once(';')
                .ok_or_else(|| fail(dir, name, at, "line", "no ';'"))?;
            let mut s = String::new();
            for h in cps.split_whitespace() {
                let ch = u32::from_str_radix(h, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| {
                        fail(dir, name, at, "text", format!("{h} is not a scalar value"))
                    })?;
                s.push(ch);
            }
            let got: String = c
                .sort_key(&s)
                .ok_or_else(|| {
                    fail(
                        dir,
                        name,
                        at,
                        "collation",
                        "a binary collation has no sort key",
                    )
                })?
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect();
            if got != key {
                return Err(fail(
                    dir,
                    name,
                    at,
                    "sort key",
                    format!("computed {got}, the file has {key}"),
                ));
            }
        }
    }
    Ok(names.len())
}

/// Every bench-accepts file parses and writes back byte for byte (wiki: CrossDB-Bench-Result-Format).
fn check_bench_accepts(_: &Golden, dir: &Path) -> Result<usize, GoldenError> {
    use crossdb_bench_format::Accepts;
    check_text_files(dir, |_, text| {
        Accepts::parse(text)
            .map(|a| a.write())
            .map_err(|e| (e.to_string(), e.line))
    })
}

/// Runs `parse` on every `.txt` file in `dir`; each must parse and write back to the same bytes. `parse` returns the
/// rewritten text, or the error and its 1-based line.
fn check_text_files(
    dir: &Path,
    parse: impl Fn(&str, &str) -> Result<String, (String, usize)>,
) -> Result<usize, GoldenError> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| fail(dir, "", 0, "directory", e.to_string()))?
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.ends_with(".txt"))
        .collect();
    names.sort();
    for name in &names {
        let bytes = read(dir, name)?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|e| fail(dir, name, e.valid_up_to() as u64, "text", "not UTF-8"))?;
        let line_offset = |line: usize| -> u64 {
            text.split_inclusive('\n')
                .take(line.saturating_sub(1))
                .map(|l| l.len() as u64)
                .sum()
        };
        let written = parse(name, text).map_err(|(message, line)| {
            fail(
                dir,
                name,
                line_offset(line),
                format!("line {line}"),
                message,
            )
        })?;
        if written != text {
            let at = written
                .bytes()
                .zip(text.bytes())
                .position(|(a, b)| a != b)
                .unwrap_or(written.len().min(text.len()));
            return Err(fail(
                dir,
                name,
                at as u64,
                "rewrite",
                "writing the parsed file does not give the same bytes",
            ));
        }
    }
    Ok(names.len())
}

pub const GOLDEN: &[Golden] = &[
    Golden {
        id: "crc32c",
        version: 1,
        check: check_vectors,
    },
    Golden {
        id: "xxh64",
        version: 1,
        check: check_vectors,
    },
    Golden {
        id: "xxh3-64",
        version: 1,
        check: check_vectors,
    },
    Golden {
        id: "xxh3-128",
        version: 1,
        check: check_vectors,
    },
    Golden {
        id: "siphash-c-d",
        version: 1,
        check: check_siphash,
    },
    Golden {
        id: "leb128",
        version: 1,
        check: check_vectors,
    },
    Golden {
        id: "zigzag",
        version: 1,
        check: check_zigzag,
    },
    Golden {
        id: "fastlanes-pack",
        version: 1,
        check: check_fastlanes_pack,
    },
    Golden {
        id: "fastlanes-transpose",
        version: 1,
        check: check_fastlanes_transpose,
    },
    Golden {
        id: "seq-pack",
        version: 1,
        check: check_seq_pack,
    },
    Golden {
        id: "runtime-trace",
        version: 1,
        check: check_runtime_trace,
    },
    Golden {
        id: "probe-journal",
        version: 1,
        check: check_probe_journal,
    },
    Golden {
        id: "bench-result",
        version: 1,
        check: check_bench_result,
    },
    Golden {
        id: "bench-accepts",
        version: 1,
        check: check_bench_accepts,
    },
    Golden {
        id: "lock-holder",
        version: 1,
        check: check_lock_holder,
    },
    Golden {
        id: "crossql-corpus",
        version: 1,
        check: check_crossql_corpus,
    },
    Golden {
        id: "crossql-corpus",
        version: 2,
        check: check_crossql_corpus,
    },
    Golden {
        id: "crossdb-ir-text",
        version: 1,
        check: check_ir_text_v1,
    },
    Golden {
        id: "crossdb-ir-text",
        version: 2,
        check: check_ir_text,
    },
    Golden {
        id: "crossdb-plan",
        version: 1,
        check: check_plan,
    },
    Golden {
        id: "crossdb-plan",
        version: 2,
        check: check_plan,
    },
    Golden {
        id: "crossdb-plan",
        version: 3,
        check: check_plan,
    },
    Golden {
        id: "crossdb-plan",
        version: 4,
        check: check_plan,
    },
    Golden {
        id: "c-abi",
        version: 1,
        check: check_c_abi,
    },
    Golden {
        id: "row-record",
        version: 1,
        check: check_row_record,
    },
    Golden {
        id: "row-key",
        version: 1,
        check: check_row_key,
    },
    Golden {
        id: "row-key",
        version: 2,
        check: check_row_key,
    },
    Golden {
        id: "quarantine-log",
        version: 1,
        check: check_quarantine_log,
    },
    Golden {
        id: "otlp-file",
        version: 1,
        check: check_otlp_file,
    },
    Golden {
        id: "page-row",
        version: 1,
        check: check_page_row,
    },
    Golden {
        id: "page-btree",
        version: 1,
        check: check_page_btree,
    },
    Golden {
        id: "page-alloc",
        version: 1,
        check: check_page_alloc,
    },
    Golden {
        id: "page-locator",
        version: 1,
        check: check_page_locator,
    },
    Golden {
        id: "page-anchor",
        version: 1,
        check: check_page_anchor,
    },
    Golden {
        id: "data-file",
        version: 1,
        check: check_data_file,
    },
    Golden {
        id: "doublewrite",
        version: 1,
        check: check_doublewrite,
    },
    Golden {
        id: "uca-sortkey",
        version: 1,
        check: check_uca_sortkey,
    },
    Golden {
        id: "wal-segment",
        version: 1,
        check: check_wal_segment,
    },
    Golden {
        id: "wal-control",
        version: 1,
        check: check_wal_control,
    },
    Golden {
        id: "wal-segment",
        version: 2,
        check: check_wal_segment,
    },
    Golden {
        id: "wal-segment",
        version: 3,
        check: check_wal_segment,
    },
    Golden {
        id: "wal-control",
        version: 2,
        check: check_wal_control,
    },
    Golden {
        id: "spill",
        version: 1,
        check: check_spill,
    },
    Golden {
        id: "version-record",
        version: 1,
        check: check_version_record,
    },
    Golden {
        id: "version-record",
        version: 2,
        check: check_version_record,
    },
    Golden {
        id: "lz4-block",
        version: 1,
        check: check_lz4_block,
    },
    Golden {
        id: "page-doc",
        version: 1,
        check: check_page_doc,
    },
    Golden {
        id: "page-csr",
        version: 1,
        check: check_page_csr,
    },
    Golden {
        id: "doc-binary",
        version: 1,
        check: check_doc_binary,
    },
    Golden {
        id: "row-record",
        version: 2,
        check: check_row_record_v2,
    },
    Golden {
        id: "exec-spill",
        version: 1,
        check: check_exec_spill,
    },
];

/// The result of one format version.
#[derive(Debug)]
pub struct Outcome {
    pub name: String,
    pub golden: String,
    /// Files decoded and files whose digests were checked, or the first problem.
    pub result: Result<(usize, usize), GoldenError>,
}

/// Runs every registered format version's digests and golden check, with `checks` as the table of checks.
pub fn check_all_with(root: &Path, checks: &[Golden]) -> Vec<Outcome> {
    let mut out = Vec::new();
    for r in registry(root) {
        let name = format!("{}/{}", r.id, r.version);
        let dir = root.join(&r.golden);
        let result = match checks
            .iter()
            .find(|g| g.id == r.id && g.version == r.version)
        {
            None => Err(GoldenError {
                file: "formats.txt".into(),
                offset: 0,
                field: name.clone(),
                message: "registered, but crossdb-golden has no check for it".into(),
            }),
            Some(g) => check_digests(&dir).and_then(|d| (g.check)(g, &dir).map(|n| (n, d))),
        };
        out.push(Outcome {
            name,
            golden: r.golden,
            result,
        });
    }
    let registered = registry(root);
    for g in checks {
        if !registered
            .iter()
            .any(|r| r.id == g.id && r.version == g.version)
        {
            out.push(Outcome {
                name: format!("{}/{}", g.id, g.version),
                golden: String::new(),
                result: Err(GoldenError {
                    file: "formats.txt".into(),
                    offset: 0,
                    field: format!("{}/{}", g.id, g.version),
                    message: "crossdb-golden checks it, but it is not registered".into(),
                }),
            });
        }
    }
    out
}

/// [`check_all_with`] with the real checks.
pub fn check_all(root: &Path) -> Vec<Outcome> {
    check_all_with(root, GOLDEN)
}
