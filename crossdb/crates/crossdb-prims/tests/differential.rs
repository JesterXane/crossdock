//! Randomized differential tests (DB 4, JAM-731): every SIMD tier this CPU has against the scalar tier, on
//! `CROSSDB_DIFFERENTIAL_INPUTS` inputs (default 10^8) per kernel, element type and tier. The inputs are generated
//! from SplitMix64 with a fixed seed per kernel and type, so a failure prints the seed and chunk that reproduce it.
//!
//! The tests are `#[ignore]`d in the normal run (the unit tests already run a smaller sample on every tier). CI
//! runs them on every leg with `cargo test --release -p crossdb-prims --test differential -- --ignored`; each
//! prints one `differential:` line per kernel, type and tier, which CI copies to the job summary. They will move
//! onto DB 6's property-testing helper when it lands.
#![forbid(unsafe_code)]

use crossdb_prims::bitpack::{fastlanes, seq};
use crossdb_prims::rng::SplitMix64;
use crossdb_prims::simd::element::ALL_OPS;
use crossdb_prims::simd::{Element, FloatOrder, Tier, compare, gather, mask_words, prefix, select};

/// Elements per chunk; each chunk has its own seed, operator and float order.
const CHUNK: usize = 1 << 16;

fn inputs() -> usize {
    std::env::var("CROSSDB_DIFFERENTIAL_INPUTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000_000)
}

fn tiers() -> Vec<Tier> {
    Tier::available()
        .into_iter()
        .filter(|&t| t != Tier::Scalar)
        .collect()
}

fn report(kernel: &str, ty: &str, seed: u64, inputs: usize, tiers: &[Tier]) {
    for t in tiers {
        println!(
            "differential: kernel={kernel} type={ty} tier={t} inputs={inputs} seed={seed:#x} mismatches=0"
        );
    }
    if tiers.is_empty() {
        println!(
            "differential: kernel={kernel} type={ty} tier=none inputs=0 seed={seed:#x} (no SIMD tier on this CPU)"
        );
    }
}

/// A value: half the time one of a few small values (so equal values are common), otherwise any bit pattern.
fn value<T: Element>(rng: &mut SplitMix64) -> T {
    let b = rng.next_u64();
    if b & 1 == 0 {
        T::from_bits64(b >> 61)
    } else {
        T::from_bits64(b)
    }
}

fn column<T: Element>(rng: &mut SplitMix64, n: usize) -> Vec<T> {
    (0..n).map(|_| value(rng)).collect()
}

/// The chunk lengths cycle through ones that are not multiples of the vector or word size, so tails are covered.
fn chunk_len(c: usize) -> usize {
    CHUNK - [0, 1, 7, 63, 65, 1023][c % 6]
}

fn compares<T: Element>(seed: u64) {
    let tiers = tiers();
    let total = inputs();
    let (mut done, mut c) = (0, 0usize);
    while done < total {
        let mut rng = SplitMix64::new(seed ^ c as u64);
        let n = chunk_len(c).min(total - done);
        let a: Vec<T> = column(&mut rng, n);
        let b: Vec<T> = column(&mut rng, n);
        let k = value::<T>(&mut rng);
        let (lo, hi) = (value::<T>(&mut rng), value::<T>(&mut rng));
        let op = ALL_OPS[c % 6];
        let order = if (c / 6) % 2 == 0 {
            FloatOrder::Ieee
        } else {
            FloatOrder::Total
        };
        let mut want = [
            vec![0u64; mask_words(n)],
            vec![0u64; mask_words(n)],
            vec![0u64; mask_words(n)],
        ];
        compare::compare_const_with(Tier::Scalar, &a, op, k, order, &mut want[0]).unwrap();
        compare::compare_cols_with(Tier::Scalar, &a, &b, op, order, &mut want[1]).unwrap();
        compare::between_with(Tier::Scalar, &a, lo, hi, order, &mut want[2]).unwrap();
        let mut got = vec![0u64; mask_words(n)];
        for &t in &tiers {
            let ctx = || {
                format!(
                    "{} tier {t} seed {seed:#x} chunk {c} {op:?} {order:?}",
                    T::NAME
                )
            };
            compare::compare_const_with(t, &a, op, k, order, &mut got).unwrap();
            assert!(got == want[0], "compare_const {}", ctx());
            compare::compare_cols_with(t, &a, &b, op, order, &mut got).unwrap();
            assert!(got == want[1], "compare_cols {}", ctx());
            compare::between_with(t, &a, lo, hi, order, &mut got).unwrap();
            assert!(got == want[2], "between {}", ctx());
        }
        done += n;
        c += 1;
    }
    for kernel in ["compare_const", "compare_cols", "between"] {
        report(kernel, T::NAME, seed, total, &tiers);
    }
}

/// Selection, filters and gather share a column; the selection vector is a random subset of its rows.
fn selections<T: Element>(seed: u64) {
    let tiers = tiers();
    let total = inputs();
    let (mut done, mut c) = (0, 0usize);
    while done < total {
        let mut rng = SplitMix64::new(seed ^ c as u64);
        let n = chunk_len(c).min(total - done);
        let col: Vec<T> = column(&mut rng, n);
        let density = c % 4; // 0: dense to 3: sparse
        let mask: Vec<u64> = (0..mask_words(n))
            .map(|_| (0..density).fold(rng.next_u64(), |m, _| m & rng.next_u64()))
            .collect();
        let k = value::<T>(&mut rng);
        let op = ALL_OPS[c % 6];
        let order = if (c / 6) % 2 == 0 {
            FloatOrder::Ieee
        } else {
            FloatOrder::Total
        };
        let mut sel = Vec::new();
        select::select_with(Tier::Scalar, &mask, n, &mut sel).unwrap();
        let mut filtered = Vec::new();
        select::filter_const_with(Tier::Scalar, &col, &sel, op, k, order, &mut filtered).unwrap();
        let mut gathered = vec![T::default(); sel.len()];
        gather::gather_with(Tier::Scalar, &col, &sel, &mut gathered).unwrap();
        for &t in &tiers {
            let ctx = || format!("{} tier {t} seed {seed:#x} chunk {c}", T::NAME);
            let mut s = Vec::new();
            select::select_with(t, &mask, n, &mut s).unwrap();
            assert!(s == sel, "select {}", ctx());
            let mut f = Vec::new();
            select::filter_const_with(t, &col, &sel, op, k, order, &mut f).unwrap();
            assert!(f == filtered, "filter_const {}", ctx());
            let mut g = vec![T::default(); sel.len()];
            gather::gather_with(t, &col, &sel, &mut g).unwrap();
            // Compare the Debug text, so NaN payloads and signed zeros are compared exactly.
            assert!(
                format!("{g:?}") == format!("{gathered:?}"),
                "gather {}",
                ctx()
            );
        }
        done += n;
        c += 1;
    }
    for kernel in ["select", "filter_const", "gather"] {
        report(kernel, T::NAME, seed, total, &tiers);
    }
}

fn prefix_sums<T: Element>(seed: u64) {
    let tiers = tiers();
    let total = inputs();
    let (mut done, mut c) = (0, 0usize);
    while done < total {
        let mut rng = SplitMix64::new(seed ^ c as u64);
        let n = chunk_len(c).min(total - done);
        let x: Vec<T> = column(&mut rng, n);
        let scan = if c % 2 == 0 {
            prefix::Scan::Inclusive
        } else {
            prefix::Scan::Exclusive
        };
        let mut want = vec![T::default(); n];
        prefix::prefix_sum_with(Tier::Scalar, &x, &mut want, scan).unwrap();
        let mut got = vec![T::default(); n];
        for &t in &tiers {
            prefix::prefix_sum_with(t, &x, &mut got, scan).unwrap();
            assert!(
                format!("{got:?}") == format!("{want:?}"),
                "prefix {} tier {t} seed {seed:#x} chunk {c}",
                T::NAME
            );
        }
        done += n;
        c += 1;
    }
    report("prefix_sum", T::NAME, seed, total, &tiers);
}

macro_rules! per_type {
    ($name:ident, $f:ident, $($t:ty: $seed:literal),*) => {
        #[test]
        #[ignore = "10^8 inputs; run by CI with --ignored"]
        fn $name() {
            std::thread::scope(|s| {
                $(s.spawn(|| $f::<$t>($seed));)*
            });
        }
    };
}

per_type!(differential_compare, compares, i8: 0xD1F0_0001, u8: 0xD1F0_0002, i16: 0xD1F0_0003, u16: 0xD1F0_0004,
    i32: 0xD1F0_0005, u32: 0xD1F0_0006, i64: 0xD1F0_0007, u64: 0xD1F0_0008, f32: 0xD1F0_0009, f64: 0xD1F0_000A);
per_type!(differential_select_filter_gather, selections, i8: 0xD1F1_0001, u8: 0xD1F1_0002, i16: 0xD1F1_0003,
    u16: 0xD1F1_0004, i32: 0xD1F1_0005, u32: 0xD1F1_0006, i64: 0xD1F1_0007, u64: 0xD1F1_0008, f32: 0xD1F1_0009,
    f64: 0xD1F1_000A);
per_type!(differential_prefix_sum, prefix_sums, i8: 0xD1F2_0001, u8: 0xD1F2_0002, i16: 0xD1F2_0003,
    u16: 0xD1F2_0004, i32: 0xD1F2_0005, u32: 0xD1F2_0006, i64: 0xD1F2_0007, u64: 0xD1F2_0008, f32: 0xD1F2_0009,
    f64: 0xD1F2_000A);

fn fastlanes_unpack<T: fastlanes::Word + std::fmt::Debug>(name: &str, seed: u64) {
    let tiers = tiers();
    let total = inputs();
    let bits = T::BITS;
    let (mut done, mut c) = (0, 0u64);
    while done < total {
        let mut rng = SplitMix64::new(seed ^ c);
        let width = (c % (u64::from(bits) + 1)) as u32;
        let m = if width == 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        let values: [T; fastlanes::VECTOR] =
            std::array::from_fn(|_| T::from_u64(rng.next_u64() & m));
        let mut packed = vec![T::default(); fastlanes::packed_len::<T>(width)];
        fastlanes::pack_with(Tier::Scalar, &values, width, &mut packed)
            .unwrap()
            .unwrap();
        for &t in &tiers {
            let mut out = [T::default(); fastlanes::VECTOR];
            fastlanes::unpack_with(t, &packed, width, &mut out)
                .unwrap()
                .unwrap();
            assert!(
                out == values,
                "fastlanes {name} width {width} tier {t} seed {seed:#x} chunk {c}"
            );
            let mut repacked = vec![T::default(); packed.len()];
            fastlanes::pack_with(t, &values, width, &mut repacked)
                .unwrap()
                .unwrap();
            assert!(
                repacked == packed,
                "fastlanes pack {name} width {width} tier {t} seed {seed:#x} chunk {c}"
            );
        }
        done += fastlanes::VECTOR;
        c += 1;
    }
    report("fastlanes_unpack", name, seed, total, &tiers);
}

#[test]
#[ignore = "10^8 inputs; run by CI with --ignored"]
fn differential_fastlanes_unpack() {
    std::thread::scope(|s| {
        s.spawn(|| fastlanes_unpack::<u8>("u8", 0xD1F3_0001));
        s.spawn(|| fastlanes_unpack::<u16>("u16", 0xD1F3_0002));
        s.spawn(|| fastlanes_unpack::<u32>("u32", 0xD1F3_0003));
        s.spawn(|| fastlanes_unpack::<u64>("u64", 0xD1F3_0004));
    });
}

#[test]
#[ignore = "10^8 inputs; run by CI with --ignored"]
fn differential_seq_unpack() {
    let seed = 0xD1F4_0001;
    let tiers = tiers();
    let total = inputs();
    let (mut done, mut c) = (0, 0usize);
    while done < total {
        let mut rng = SplitMix64::new(seed ^ c as u64);
        let width = (c % 65) as u32;
        let n = (chunk_len(c) / 16).min(total - done);
        let m = if width == 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        let values: Vec<u64> = (0..n).map(|_| rng.next_u64() & m).collect();
        let mut bytes = Vec::new();
        seq::pack(&values, width, &mut bytes).unwrap();
        for &t in &tiers {
            let mut out = vec![0u64; n];
            seq::unpack_with(t, &bytes, width, &mut out)
                .unwrap()
                .unwrap();
            assert!(
                out == values,
                "seq width {width} tier {t} seed {seed:#x} chunk {c}"
            );
        }
        done += n;
        c += 1;
    }
    report("seq_unpack", "u64", seed, total, &tiers);
}

#[test]
#[ignore = "10^8 inputs; run by CI with --ignored"]
fn differential_crc32c() {
    let seed = 0xD1F5_0001;
    let total = inputs();
    let hw = crossdb_prims::crc32c::hardware_available();
    let (mut done, mut c) = (0, 0u64);
    let mut rng = SplitMix64::new(seed);
    while done < total {
        let n = (rng.next_u64() % 4096) as usize;
        let data: Vec<u8> = (0..n).map(|_| rng.next_u64() as u8).collect();
        let crc = rng.next_u64() as u32;
        let soft = crossdb_prims::crc32c::append_software(crc, &data);
        if let Some(h) = crossdb_prims::crc32c::append_hardware(crc, &data) {
            assert_eq!(h, soft, "crc32c seed {seed:#x} input {c}");
        }
        done += n.max(1);
        c += 1;
    }
    let tier = if hw { "hardware" } else { "none" };
    println!(
        "differential: kernel=crc32c type=u8 tier={tier} inputs={total} seed={seed:#x} mismatches=0"
    );
}

/// Names the tiers this run covered and the ones it skipped because the CPU lacks them (for example AVX-512 on a
/// runner without it), so the summary shows what was not tested.
#[test]
#[ignore = "part of the differential run"]
fn differential_tiers() {
    let present: Vec<&str> = Tier::available().iter().map(|t| t.label()).collect();
    let arch_tiers: &[Tier] = if cfg!(target_arch = "aarch64") {
        &[Tier::Scalar, Tier::Neon]
    } else {
        &[Tier::Scalar, Tier::Sse42, Tier::Avx2, Tier::Avx512]
    };
    let skipped: Vec<&str> = arch_tiers
        .iter()
        .filter(|t| !t.is_available())
        .map(|t| t.label())
        .collect();
    let skipped = if skipped.is_empty() {
        "none".to_string()
    } else {
        skipped.join(",")
    };
    println!(
        "differential: tiers present={} skipped={skipped}",
        present.join(",")
    );
}
