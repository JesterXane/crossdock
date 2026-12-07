//! Test helper: the shared vector file `crossdb/vectors/hashes-v1.txt`, written by .NET (wiki:
//! CrossDB-Storage-Format, "Shared vector file"). It is compiled in with `include_str!`, so the tests read it under
//! Miri too, without file-system access.

use crate::rng::SplitMix64;

pub const SHARED: &str = include_str!("../../../vectors/hashes-v1.txt");

/// One line of the file, with its input already expanded.
pub struct Vector {
    pub line: String,
    pub algorithm: String,
    pub seed: u64,
    /// For hashes: the bytes named by `sm:N`. For `leb128`: empty (see [`Vector::value`]).
    pub input: Vec<u8>,
    /// For `leb128`: the value.
    pub value: u64,
    pub output: String,
}

/// `sm:N`: the first `n` bytes of SplitMix64 seeded with `n`, each output little-endian.
pub fn splitmix_bytes(seed: u64, n: usize) -> Vec<u8> {
    let mut rng = SplitMix64::new(seed);
    let mut out = Vec::with_capacity(n + 8);
    while out.len() < n {
        out.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    out.truncate(n);
    out
}

pub fn shared_vectors() -> Vec<Vector> {
    SHARED
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|line| {
            let parts: Vec<&str> = line.split(' ').collect();
            assert_eq!(parts.len(), 4, "{line}");
            let seed = u64::from_str_radix(parts[1], 16).unwrap();
            let (input, value) = match parts[2].strip_prefix("sm:") {
                Some(n) => {
                    let n: usize = n.parse().unwrap();
                    (splitmix_bytes(n as u64, n), 0)
                }
                None => (Vec::new(), u64::from_str_radix(parts[2], 16).unwrap()),
            };
            Vector {
                line: line.to_string(),
                algorithm: parts[0].to_string(),
                seed,
                input,
                value,
                output: parts[3].to_string(),
            }
        })
        .collect()
}

/// Lowercase hexadecimal of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn the_input_stream_is_splitmix64_little_endian() {
    // SplitMix64 seeded with 0 starts e220a8397b1dcdaf (testdata/rng/reference.txt); the .NET test checks the same.
    assert_eq!(
        hex(&splitmix_bytes(0, 16)),
        "afcd1d7b39a820e2f465b9a16a9e786e"
    );
    assert!(shared_vectors().len() > 3000);
}
