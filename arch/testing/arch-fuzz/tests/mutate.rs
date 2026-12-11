//! A seeded, standard-library mutation fuzzer for every target, run by `cargo test`. It mutates the format's golden
//! files with byte flips, dictionary splices, deletions, line duplications and swaps, and truncations. A failure
//! prints the seed and the input, so it can be reproduced with `ARCH_FUZZ_SEED=<seed> ARCH_FUZZ_ITERS=1`.
//!
//! `ARCH_FUZZ_ITERS` sets the number of inputs per target (default 20,000); `ARCH_FUZZ_SEED` the first seed.
#![forbid(unsafe_code)]

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;

use arch_fuzz::Target;

/// xorshift64*: a small, deterministic generator; quality is ample for choosing mutations.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

fn mutate(rng: &mut Rng, mut input: Vec<u8>, target: &Target) -> Vec<u8> {
    // One mutation half the time, two a quarter, and so on up to eight: most inputs stay near a valid file.
    let mut count = 1;
    while count < 8 && rng.below(2) == 0 {
        count += 1;
    }
    for _ in 0..count {
        let len = input.len();
        match rng.below(9) {
            8 => {
                // Replace the value after a ": " with a well-formed value of some type.
                let starts: Vec<usize> = input
                    .windows(2)
                    .enumerate()
                    .filter(|(_, w)| w == b": ")
                    .map(|(i, _)| i + 2)
                    .collect();
                if starts.is_empty() || target.values.is_empty() {
                    continue;
                }
                let at = starts[rng.below(starts.len())];
                let end = input[at..]
                    .iter()
                    .position(|&b| b == b'\n' || b == b'\r')
                    .map_or(input.len(), |p| at + p);
                let value = target.values[rng.below(target.values.len())];
                input.splice(at..end, value.iter().copied());
            }
            0 if len > 0 => {
                let i = rng.below(len);
                input[i] ^= 1 << rng.below(8);
            }
            1 => {
                let token = target.dictionary[rng.below(target.dictionary.len())];
                let at = rng.below(len + 1);
                input.splice(at..at, token.iter().copied());
            }
            2 if len > 0 => {
                let at = rng.below(len);
                let n = 1 + rng.below((len - at).min(32));
                input.drain(at..at + n);
            }
            3 => {
                let lines: Vec<&[u8]> = input.split(|&b| b == b'\n').collect();
                let pick = lines[rng.below(lines.len())].to_vec();
                let at = rng.below(len + 1);
                let mut line = pick;
                line.push(b'\n');
                input.splice(at..at, line);
            }
            4 => {
                let mut lines: Vec<Vec<u8>> =
                    input.split(|&b| b == b'\n').map(<[u8]>::to_vec).collect();
                let (a, b) = (rng.below(lines.len()), rng.below(lines.len()));
                lines.swap(a, b);
                input = lines.join(&b'\n');
            }
            5 if len > 0 => input.truncate(rng.below(len)),
            6 => {
                let at = rng.below(len + 1);
                input.insert(at, rng.next() as u8);
            }
            _ => {
                // Re-indent a line by one space, a classic way to break block structure.
                if let Some(nl) = input.iter().position(|&b| b == b'\n') {
                    input.insert(nl + 1, b' ');
                }
            }
        }
    }
    input.truncate(target.max_len);
    input
}

/// Where each format's golden files are, relative to `arch/`, and their extension. Every version's directory is
/// read, so the service descriptor's seeds include format 3's `run:` files.
const GOLDEN: &[(&str, &str, &str)] = &[
    (
        "service-descriptor",
        "crates/arch-descriptor/golden/service-descriptor",
        "cxd",
    ),
    ("artifact", "crates/arch-artifact/golden/artifact", "cxa"),
    ("run-api", "tools/arch-run/golden/run-api", "msg"),
    ("run-log", "tools/arch-run/golden/run-log", "cxl"),
    ("run-state", "tools/arch-run/golden/run-state", "cxs"),
];

/// The seed inputs, valid and invalid: the golden files of a format of ours (a file with a `.model` is valid), or for
/// `msbuild-references` the repository's own MSBuild files plus a few the reader refuses.
fn seeds(target: &Target) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    if target.name == "msbuild-references" {
        return msbuild_seeds();
    }
    let &(_, dir, ext) = GOLDEN
        .iter()
        .find(|(name, _, _)| *name == target.name)
        .unwrap_or_else(|| panic!("no golden directory for target {}", target.name));
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(dir);
    let mut versions: Vec<_> = fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("{}: {e}", root.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    let mut paths = Vec::new();
    for v in versions {
        paths.extend(
            fs::read_dir(&v)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.extension().and_then(|x| x.to_str()) == Some(ext)),
        );
    }
    paths.sort();
    let (mut valid, mut invalid) = (Vec::new(), Vec::new());
    for p in paths {
        let bytes = fs::read(&p).unwrap();
        if p.with_extension("model").exists() {
            valid.push(bytes);
        } else {
            invalid.push(bytes);
        }
    }
    assert!(!valid.is_empty() && !invalid.is_empty(), "{}", target.name);
    (valid, invalid)
}

fn msbuild_seeds() -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut valid = vec![fs::read(repo.join("Directory.Build.props")).unwrap()];
    let mut stack = vec![repo.join("src")];
    let mut found = Vec::new();
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|x| x.to_str()) == Some("csproj") {
                found.push(p);
            }
        }
    }
    found.sort();
    valid.extend(found.iter().map(|p| fs::read(p).unwrap()));
    let invalid = [
        "<Project><Import Project='a.props'/></Project>",
        "<Project><ItemGroup Condition='x'><ProjectReference Include='a.csproj'/></ItemGroup></Project>",
        "<Project><ItemGroup><ProjectReference Include='$(A)a.csproj'/></ItemGroup></Project>",
        "<Project><ItemGroup><ProjectReference Include='a.csproj'></ItemGroup></Project>",
        "<!DOCTYPE p><Project/>",
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .collect();
    assert!(valid.len() > 1);
    (valid, invalid)
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[test]
fn every_target_survives_seeded_mutations() {
    let iters = env_u64("ARCH_FUZZ_ITERS", 20_000);
    let first_seed = env_u64("ARCH_FUZZ_SEED", 1);
    for target in arch_fuzz::targets::ALL {
        let (valid, invalid) = seeds(target);
        let mut accepted = 0u64;
        for i in 0..iters {
            let seed = first_seed + i;
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            // Mostly valid files, so mutations often stay valid and the round-trip runs.
            let pool = if rng.below(4) == 0 { &invalid } else { &valid };
            let base = pool[rng.below(pool.len())].clone();
            let input = mutate(&mut rng, base, target);
            if (target.accepts)(&input) {
                accepted += 1;
            }
            if let Err(panic) = catch_unwind(AssertUnwindSafe(|| (target.run)(&input))) {
                eprintln!(
                    "target {} failed at seed {seed}; input ({} bytes): {:?}",
                    target.name,
                    input.len(),
                    String::from_utf8_lossy(&input)
                );
                resume_unwind(panic);
            }
        }
        eprintln!(
            "target {}: {iters} inputs, {accepted} accepted",
            target.name
        );
        // The round-trip half of the property only runs on accepted inputs, so a mutator that broke every input
        // would test nothing: require a share of them to stay valid.
        assert!(
            iters < 1000 || accepted * 50 >= iters,
            "only {accepted} of {iters} inputs were accepted; the mutator is too destructive to test round-trips"
        );
        // Every golden file itself passes.
        for input in valid.iter().chain(&invalid) {
            (target.run)(input);
        }
    }
}
