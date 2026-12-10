//! Randomized differential tests (DB 4, JAM-731; on DB 6's property helper since JAM-733): every SIMD tier this CPU
//! has against the scalar tier, on `CROSSDB_DIFFERENTIAL_INPUTS` inputs (default 10^8) per kernel, element type and
//! tier.
//!
//! Each property case is one chunk: a column of up to 64Ki elements, with its operator, float order and density, all
//! drawn from the choice stream (`crossdb_fuzz::prop::check_until` runs chunks until the inputs are covered). A
//! mismatch is shrunk to the shortest column and simplest values that still differ, and the report gives the
//! `CROSSDB_PROP_REPLAY` buffer that reproduces it. `CROSSDB_PROP_SEED` sets a fresh seed.
//!
//! The tests are `#[ignore]`d in the normal run (the unit tests already run a smaller sample on every tier). CI
//! runs them on every leg with `cargo test --release -p crossdb-prims --test differential -- --ignored`; each
//! prints one `differential:` line per kernel, type and tier, which CI copies to the job summary.
#![forbid(unsafe_code)]

use crossdb_fuzz::Choices;
use crossdb_fuzz::prop::{self, Config};
use crossdb_prims::bitpack::{fastlanes, seq};
use crossdb_prims::simd::element::ALL_OPS;
use crossdb_prims::simd::{Element, FloatOrder, Tier, compare, gather, mask_words, prefix, select};
use crossdb_sys::events::WriterSink;

/// The most elements in one chunk.
const CHUNK: usize = 1 << 16;
/// How far below the most a full chunk ends: lengths that are not multiples of the vector or word size, so every
/// tail is covered.
const TAILS: [usize; 6] = [0, 1, 7, 63, 65, 1023];

fn inputs() -> u64 {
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

/// Runs `property` (one chunk per case, returning the inputs it covered) until [`inputs`] are covered.
fn run(name: &str, property: impl Fn(&mut Choices) -> Result<u64, String>) -> u64 {
    let config = Config {
        // A chunk of 64Ki 8-byte values with its mask fits easily.
        max_len: 16 << 20,
        ..Config::default()
    };
    prop::check_until(name, config, &WriterSink::stderr(), inputs(), property)
}

fn report(kernel: &str, ty: &str, name: &str, inputs: u64, tiers: &[Tier]) {
    let seed = prop::seed_of(name);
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

/// A chunk length up to `most`. Fifteen chunks in sixteen are full, ending at one of the [`TAILS`]; the rest (and
/// every shrunk chunk, since shrinking lowers the first draw to zero) take any length, so a failure shrinks short.
fn chunk_len(c: &mut Choices, most: usize) -> usize {
    if c.int_in(0, 15) != 0 {
        most - *c.pick(&TAILS)
    } else {
        c.int_in(0, most as u64) as usize
    }
}

/// A value: half the time one of a few small values (so equal values are common), otherwise any bit pattern.
fn value<T: Element>(c: &mut Choices) -> T {
    let b = c.u64();
    if b & 1 == 0 {
        T::from_bits64(b >> 61)
    } else {
        T::from_bits64(b)
    }
}

fn column<T: Element>(c: &mut Choices, n: usize) -> Vec<T> {
    (0..n).map(|_| value(c)).collect()
}

fn order(c: &mut Choices) -> FloatOrder {
    if c.bool() {
        FloatOrder::Total
    } else {
        FloatOrder::Ieee
    }
}

fn compares<T: Element>() {
    let tiers = tiers();
    let name = format!("differential: compare, {}", T::NAME);
    let covered = run(&name, |c| {
        let n = chunk_len(c, CHUNK);
        let a: Vec<T> = column(c, n);
        let b: Vec<T> = column(c, n);
        let k = value::<T>(c);
        let (lo, hi) = (value::<T>(c), value::<T>(c));
        let op = *c.pick(&ALL_OPS);
        let order = order(c);
        c.note(|| {
            format!("n={n} op={op:?} order={order:?} k={k:?} lo={lo:?} hi={hi:?} a={a:?} b={b:?}")
        });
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
            compare::compare_const_with(t, &a, op, k, order, &mut got).unwrap();
            if got != want[0] {
                return Err(format!("compare_const differs on tier {t}"));
            }
            compare::compare_cols_with(t, &a, &b, op, order, &mut got).unwrap();
            if got != want[1] {
                return Err(format!("compare_cols differs on tier {t}"));
            }
            compare::between_with(t, &a, lo, hi, order, &mut got).unwrap();
            if got != want[2] {
                return Err(format!("between differs on tier {t}"));
            }
        }
        Ok(n as u64)
    });
    for kernel in ["compare_const", "compare_cols", "between"] {
        report(kernel, T::NAME, &name, covered, &tiers);
    }
}

/// Selection, filters and gather share a column; the selection vector is a random subset of its rows.
fn selections<T: Element>() {
    let tiers = tiers();
    let name = format!("differential: select, filter and gather, {}", T::NAME);
    let covered = run(&name, |c| {
        let n = chunk_len(c, CHUNK);
        let col: Vec<T> = column(c, n);
        let density = c.int_in(0, 3); // 0: dense to 3: sparse
        let mask: Vec<u64> = (0..mask_words(n))
            .map(|_| (0..density).fold(c.u64(), |m, _| m & c.u64()))
            .collect();
        let k = value::<T>(c);
        let op = *c.pick(&ALL_OPS);
        let order = order(c);
        c.note(|| format!("n={n} op={op:?} order={order:?} k={k:?} mask={mask:#x?} col={col:?}"));
        let mut sel = Vec::new();
        select::select_with(Tier::Scalar, &mask, n, &mut sel).unwrap();
        let mut filtered = Vec::new();
        select::filter_const_with(Tier::Scalar, &col, &sel, op, k, order, &mut filtered).unwrap();
        let mut gathered = vec![T::default(); sel.len()];
        gather::gather_with(Tier::Scalar, &col, &sel, &mut gathered).unwrap();
        for &t in &tiers {
            let mut s = Vec::new();
            select::select_with(t, &mask, n, &mut s).unwrap();
            if s != sel {
                return Err(format!("select differs on tier {t}"));
            }
            let mut f = Vec::new();
            select::filter_const_with(t, &col, &sel, op, k, order, &mut f).unwrap();
            if f != filtered {
                return Err(format!("filter_const differs on tier {t}"));
            }
            let mut g = vec![T::default(); sel.len()];
            gather::gather_with(t, &col, &sel, &mut g).unwrap();
            // Compare the Debug text, so NaN payloads and signed zeros are compared exactly.
            if format!("{g:?}") != format!("{gathered:?}") {
                return Err(format!("gather differs on tier {t}"));
            }
        }
        Ok(n as u64)
    });
    for kernel in ["select", "filter_const", "gather"] {
        report(kernel, T::NAME, &name, covered, &tiers);
    }
}

fn prefix_sums<T: Element>() {
    let tiers = tiers();
    let name = format!("differential: prefix sum, {}", T::NAME);
    let covered = run(&name, |c| {
        let n = chunk_len(c, CHUNK);
        let x: Vec<T> = column(c, n);
        let scan = if c.bool() {
            prefix::Scan::Exclusive
        } else {
            prefix::Scan::Inclusive
        };
        c.note(|| format!("n={n} scan={scan:?} x={x:?}"));
        let mut want = vec![T::default(); n];
        prefix::prefix_sum_with(Tier::Scalar, &x, &mut want, scan).unwrap();
        let mut got = vec![T::default(); n];
        for &t in &tiers {
            prefix::prefix_sum_with(t, &x, &mut got, scan).unwrap();
            if format!("{got:?}") != format!("{want:?}") {
                return Err(format!("prefix_sum differs on tier {t}"));
            }
        }
        Ok(n as u64)
    });
    report("prefix_sum", T::NAME, &name, covered, &tiers);
}

macro_rules! per_type {
    ($name:ident, $f:ident, $($t:ty),*) => {
        #[test]
        #[ignore = "10^8 inputs; run by CI with --ignored"]
        fn $name() {
            std::thread::scope(|s| {
                $(s.spawn(|| $f::<$t>());)*
            });
        }
    };
}

per_type!(
    differential_compare,
    compares,
    i8,
    u8,
    i16,
    u16,
    i32,
    u32,
    i64,
    u64,
    f32,
    f64
);
per_type!(
    differential_select_filter_gather,
    selections,
    i8,
    u8,
    i16,
    u16,
    i32,
    u32,
    i64,
    u64,
    f32,
    f64
);
per_type!(
    differential_prefix_sum,
    prefix_sums,
    i8,
    u8,
    i16,
    u16,
    i32,
    u32,
    i64,
    u64,
    f32,
    f64
);

/// A width from 0 to `bits` and the mask of its low bits.
fn width_mask(c: &mut Choices, bits: u32) -> (u32, u64) {
    let width = c.int_in(0, u64::from(bits)) as u32;
    let m = if width == 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    };
    (width, m)
}

fn fastlanes_unpack<T: fastlanes::Word + std::fmt::Debug>(ty: &str) {
    let tiers = tiers();
    let name = format!("differential: fastlanes unpack, {ty}");
    let covered = run(&name, |c| {
        let (width, m) = width_mask(c, T::BITS);
        let values: [T; fastlanes::VECTOR] = std::array::from_fn(|_| T::from_u64(c.u64() & m));
        c.note(|| format!("width={width} values={values:?}"));
        let mut packed = vec![T::default(); fastlanes::packed_len::<T>(width)];
        fastlanes::pack_with(Tier::Scalar, &values, width, &mut packed)
            .unwrap()
            .unwrap();
        for &t in &tiers {
            let mut out = [T::default(); fastlanes::VECTOR];
            fastlanes::unpack_with(t, &packed, width, &mut out)
                .unwrap()
                .unwrap();
            if out != values {
                return Err(format!("fastlanes unpack differs on tier {t}"));
            }
            let mut repacked = vec![T::default(); packed.len()];
            fastlanes::pack_with(t, &values, width, &mut repacked)
                .unwrap()
                .unwrap();
            if repacked != packed {
                return Err(format!("fastlanes pack differs on tier {t}"));
            }
        }
        Ok(fastlanes::VECTOR as u64)
    });
    report("fastlanes_unpack", ty, &name, covered, &tiers);
}

#[test]
#[ignore = "10^8 inputs; run by CI with --ignored"]
fn differential_fastlanes_unpack() {
    std::thread::scope(|s| {
        s.spawn(|| fastlanes_unpack::<u8>("u8"));
        s.spawn(|| fastlanes_unpack::<u16>("u16"));
        s.spawn(|| fastlanes_unpack::<u32>("u32"));
        s.spawn(|| fastlanes_unpack::<u64>("u64"));
    });
}

#[test]
#[ignore = "10^8 inputs; run by CI with --ignored"]
fn differential_seq_unpack() {
    let tiers = tiers();
    let name = "differential: seq unpack, u64";
    let covered = run(name, |c| {
        let (width, m) = width_mask(c, 64);
        let n = chunk_len(c, CHUNK / 16);
        let values: Vec<u64> = (0..n).map(|_| c.u64() & m).collect();
        c.note(|| format!("width={width} values={values:#x?}"));
        let mut bytes = Vec::new();
        seq::pack(&values, width, &mut bytes).unwrap();
        for &t in &tiers {
            let mut out = vec![0u64; n];
            seq::unpack_with(t, &bytes, width, &mut out)
                .unwrap()
                .unwrap();
            if out != values {
                return Err(format!("seq unpack differs on tier {t}"));
            }
        }
        Ok(n as u64)
    });
    report("seq_unpack", "u64", name, covered, &tiers);
}

#[test]
#[ignore = "10^8 inputs; run by CI with --ignored"]
fn differential_crc32c() {
    let name = "differential: crc32c, u8";
    let hw = crossdb_prims::crc32c::hardware_available();
    let covered = run(name, |c| {
        let n = c.int_in(0, 4095) as usize;
        let data = c.bytes(n);
        let crc = c.bits(32) as u32;
        c.note(|| format!("crc={crc:#x} data={data:02x?}"));
        let soft = crossdb_prims::crc32c::append_software(crc, &data);
        if let Some(h) = crossdb_prims::crc32c::append_hardware(crc, &data)
            && h != soft
        {
            return Err(format!("hardware {h:#x} != software {soft:#x}"));
        }
        Ok(n.max(1) as u64)
    });
    let tier = if hw { "hardware" } else { "none" };
    let seed = prop::seed_of(name);
    println!(
        "differential: kernel=crc32c type=u8 tier={tier} inputs={covered} seed={seed:#x} mismatches=0"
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
