//! The DB 4 (JAM-731) head-to-head: CrossDB's primitives against the rivals the user approved (CLAUDE.md rule 17),
//! in one process, on the same inputs, on DB 9's runner (`crossdb_bench::harness::runner`, JAM-736): warm-up to
//! steady state, rounds in a seeded shuffled order, and the clock's own cost subtracted (ported in JAM-999).
//!
//! Before any case is timed, the rival's output is compared with CrossDB's on the same input, and the run stops on
//! the first difference: a rival that computes something else is not measured.
//!
//! ```text
//! crossdb-rivals [--cpu 0] [--quick] [--only <group>] [--summary <markdown file to append>]
//! ```

mod ffi;

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::hint::black_box;
use std::io::Write;
use std::time::Duration;

use crossdb_bench::harness::{clock, runner};
use crossdb_bench::prims::Case;
use crossdb_prims::arena::Arena;
use crossdb_prims::bitpack::fastlanes;
use crossdb_prims::bitset::Bitset;
use crossdb_prims::epoch::Collector;
use crossdb_prims::rng::SplitMix64;
use crossdb_prims::simd::{FloatOrder, Op, Tier, compare, gather, select};
use crossdb_prims::siphash::{SipHasher13, SipHasher24};
use crossdb_prims::{crc32c, varint, xxhash};

/// CrossDB's label in the `tier` column; every other label is a rival.
const OURS: &str = "crossdb";

/// One case's result: its identity from the `Case`, and the runner's median and minimum per operation.
struct Sample {
    group: &'static str,
    name: String,
    tier: &'static str,
    size: &'static str,
    elements: usize,
    bytes: usize,
    median_ns: f64,
    min_ns: f64,
    steady: bool,
    warmup: Duration,
}

impl Sample {
    /// `bench: key=value ...`, one line per result: DB 4's line, plus whether the warm-up reached steady state.
    fn line(&self) -> String {
        format!(
            "bench: group={} name=\"{}\" tier={} size={} elements={} bytes={} median_ns={:.1} min_ns={:.1} \
             elements_per_s={:.3e} gb_per_s={:.3} steady={} warmup_ms={}",
            self.group,
            self.name,
            self.tier,
            self.size,
            self.elements,
            self.bytes,
            self.median_ns,
            self.min_ns,
            self.elements as f64 / self.median_ns * 1e9,
            self.bytes as f64 / self.median_ns,
            self.steady,
            self.warmup.as_millis()
        )
    }
}

/// Runs one group's cases as one suite on DB 9's runner, and returns one `Sample` per case, in order.
fn run(name: &'static str, cases: Vec<Case>, clk: clock::Clock, report: &clock::ClockReport, cfg: &runner::Config) -> Vec<Sample> {
    let ids: Vec<_> = cases.iter().map(|c| (c.group, c.name.clone(), c.tier, c.size, c.elements, c.bytes)).collect();
    let suite = runner::Suite { name, benchmarks: cases.into_iter().map(Case::into_benchmark).collect() };
    let result = runner::run(vec![suite], clk, report.clone(), cfg);
    assert_eq!(result.results.len(), ids.len(), "one result per case, in order");
    ids.into_iter()
        .zip(result.results)
        .map(|((group, name, tier, size, elements, bytes), m)| Sample {
            group,
            name,
            tier,
            size,
            elements,
            bytes,
            median_ns: m.median_ns,
            min_ns: m.samples.iter().copied().fold(f64::INFINITY, f64::min),
            steady: m.steady,
            warmup: m.warmup,
        })
        .collect()
}

fn random_bytes(seed: u64, n: usize) -> Vec<u8> {
    let mut r = SplitMix64::new(seed);
    (0..n).map(|_| r.next_u64() as u8).collect()
}

fn hashes(cases: &mut Vec<Case>) {
    let k0 = 0x0706_0504_0302_0100u64;
    let k1 = 0x0F0E_0D0C_0B0A_0908u64;
    let mut key = [0u8; 16];
    key[..8].copy_from_slice(&k0.to_le_bytes());
    key[8..].copy_from_slice(&k1.to_le_bytes());
    for (size, len) in [("16B", 16), ("256B", 256), ("4KiB", 4096), ("1MiB", 1 << 20)] {
        let d = random_bytes(0xA5A5 + len as u64, len);
        // SAFETY (every rival call in this function): `d` is `len` readable bytes and `key` 16.
        unsafe {
            assert_eq!(ffi::rv_crc32c_corsix(d.as_ptr(), len), crc32c::crc32c(&d), "corsix crc32c {size}");
            assert_eq!(ffi::rv_crc32c_isal(d.as_ptr(), len), crc32c::crc32c(&d), "isa-l crc32c {size}");
            assert_eq!(ffi::rv_xxh64(d.as_ptr(), len), xxhash::xxh64(&d, 0), "xxh64 {size}");
            assert_eq!(ffi::rv_xxh3_64(d.as_ptr(), len), xxhash::xxh3_64(&d, 0), "xxh3-64 {size}");
            let mut h = [0u64; 2];
            ffi::rv_xxh3_128(d.as_ptr(), len, h.as_mut_ptr());
            assert_eq!((u128::from(h[1]) << 64) | u128::from(h[0]), xxhash::xxh3_128(&d, 0), "xxh3-128 {size}");
            assert_eq!(ffi::rv_siphash13(d.as_ptr(), len, key.as_ptr()), SipHasher13::hash(k0, k1, &d), "sip13");
            assert_eq!(ffi::rv_siphash24(d.as_ptr(), len, key.as_ptr()), SipHasher24::hash(k0, k1, &d), "sip24");
        }
        macro_rules! case {
            ($name:expr, $who:expr, |$d:ident| $body:expr) => {{
                let $d = d.clone();
                cases.push(Case::new("hash", $name, $who, size, len, len, move || {
                    black_box($body);
                }));
            }};
        }
        case!("crc32c", OURS, |d| crc32c::crc32c(black_box(&d)));
        // SAFETY (the rival cases below): as above.
        case!("crc32c", "corsix", |d| unsafe { ffi::rv_crc32c_corsix(black_box(d.as_ptr()), len) });
        case!("crc32c", "isa-l", |d| unsafe { ffi::rv_crc32c_isal(black_box(d.as_ptr()), len) });
        case!("xxh64", OURS, |d| xxhash::xxh64(black_box(&d), 0));
        case!("xxh64", "xxhash", |d| unsafe { ffi::rv_xxh64(black_box(d.as_ptr()), len) });
        case!("xxh3-64", OURS, |d| xxhash::xxh3_64(black_box(&d), 0));
        case!("xxh3-64", "xxhash", |d| unsafe { ffi::rv_xxh3_64(black_box(d.as_ptr()), len) });
        case!("xxh3-128", OURS, |d| xxhash::xxh3_128(black_box(&d), 0));
        case!("xxh3-128", "xxhash", |d| unsafe {
            let mut h = [0u64; 2];
            ffi::rv_xxh3_128(black_box(d.as_ptr()), len, h.as_mut_ptr());
            h
        });
        case!("siphash-1-3", OURS, |d| SipHasher13::hash(k0, k1, black_box(&d)));
        case!("siphash-1-3", "reference", |d| unsafe {
            ffi::rv_siphash13(black_box(d.as_ptr()), len, key.as_ptr())
        });
        case!("siphash-1-3", "std", |d| {
            use std::hash::{BuildHasher, Hasher};
            let mut h = std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default().build_hasher();
            h.write(black_box(&d));
            h.finish()
        });
        case!("siphash-2-4", OURS, |d| SipHasher24::hash(k0, k1, black_box(&d)));
        case!("siphash-2-4", "reference", |d| unsafe {
            ffi::rv_siphash24(black_box(d.as_ptr()), len, key.as_ptr())
        });
    }
}

fn fastlanes_unpack(cases: &mut Vec<Case>, quick: bool) {
    let sizes: &[(&str, usize)] = if quick { &[("L1", 16)] } else { &[("L1", 16), ("mem", 16_384)] };
    for &w in &[3u32, 10, 21] {
        for &(size, vectors) in sizes {
            let per = fastlanes::packed_len::<u32>(w);
            let mut r = SplitMix64::new(0xF1A5 + u64::from(w));
            let mut packed = vec![0u32; per * vectors];
            for v in 0..vectors {
                let values: Box<[u32; fastlanes::VECTOR]> =
                    Box::new(std::array::from_fn(|_| (r.next_u64() & ((1 << w) - 1)) as u32));
                fastlanes::pack(&values, w, &mut packed[v * per..(v + 1) * per]).unwrap();
            }
            // The rivals decode the same words to the same values.
            let mut ours = Box::new([0u32; fastlanes::VECTOR]);
            let mut theirs = Box::new([0u32; fastlanes::VECTOR]);
            for v in 0..vectors.min(64) {
                fastlanes::unpack(&packed[v * per..(v + 1) * per], w, &mut ours).unwrap();
                // SAFETY: the input is `per` words, the output 1024.
                unsafe { ffi::rv_fastlanes_unpack_u32_scalar(packed[v * per..].as_ptr(), theirs.as_mut_ptr(), w as u8) };
                assert_eq!(ours, theirs, "fastlanes scalar w={w}");
                // SAFETY: as above.
                unsafe { ffi::rv_fastlanes_unpack_u32_avx2(packed[v * per..].as_ptr(), theirs.as_mut_ptr(), w as u8) };
                assert_eq!(ours, theirs, "fastlanes avx2 w={w}");
            }
            let elements = vectors * fastlanes::VECTOR;
            let bytes = packed.len() * 4;
            let name = format!("fastlanes u32 w={w}");
            // Each CrossDB tier on its own too ("crossdb@<tier>", not rivals), to tell a slow kernel from a wrong
            // choice by the measured dispatch.
            for tier in Tier::available() {
                let p = packed.clone();
                let mut out = Box::new([0u32; fastlanes::VECTOR]);
                let label: &'static str = Box::leak(format!("{OURS}@{tier}").into_boxed_str());
                cases.push(Case::new("unpack", name.clone(), label, size, elements, bytes, move || {
                    for v in 0..vectors {
                        let src = &p[v * per..(v + 1) * per];
                        fastlanes::unpack_with(tier, black_box(src), w, &mut out).unwrap().unwrap();
                        black_box(&out);
                    }
                }));
            }
            for who in [OURS, "fastlanes-scalar", "fastlanes-avx2"] {
                let p = packed.clone();
                let mut out = Box::new([0u32; fastlanes::VECTOR]);
                cases.push(Case::new("unpack", name.clone(), who, size, elements, bytes, move || {
                    for v in 0..vectors {
                        let src = &p[v * per..(v + 1) * per];
                        match who {
                            OURS => fastlanes::unpack(black_box(src), w, &mut out).unwrap(),
                            // SAFETY: `src` is `per` words and `out` 1024.
                            "fastlanes-scalar" => unsafe {
                                ffi::rv_fastlanes_unpack_u32_scalar(src.as_ptr(), out.as_mut_ptr(), w as u8)
                            },
                            // SAFETY: as above.
                            _ => unsafe { ffi::rv_fastlanes_unpack_u32_avx2(src.as_ptr(), out.as_mut_ptr(), w as u8) },
                        }
                        black_box(&out);
                    }
                }));
            }
        }
    }
}

fn varints(cases: &mut Vec<Case>) {
    const N: usize = 4096;
    for (size, bits) in [("1B", 7u32), ("mixed", 0)] {
        let mut r = SplitMix64::new(0x7A41 + u64::from(bits));
        let values: Vec<u32> = (0..N)
            .map(|_| {
                let b = if bits == 0 { (r.next_u64() % 32 + 1) as u32 } else { bits };
                (r.next_u64() as u32) & (((1u64 << b) - 1) as u32)
            })
            .collect();
        let mut ours = Vec::new();
        for &v in &values {
            varint::encode_to_vec(u64::from(v), &mut ours);
        }
        let encoded_len = ours.len();
        // MaskedVByte writes the same LEB128 bytes; varint-simd too.
        let mut mvb = vec![0u8; N * 5 + 16];
        // SAFETY: `values` is N values; `mvb` has room for N five-byte varints.
        let n = unsafe { ffi::rv_vbyte_encode(values.as_ptr(), N, mvb.as_mut_ptr()) };
        assert_eq!(&mvb[..n], &ours[..], "maskedvbyte encoding");
        let mut vs = Vec::new();
        for &v in &values {
            let (b, l) = varint_simd::encode(v);
            vs.extend_from_slice(&b[..l as usize]);
        }
        assert_eq!(vs, ours, "varint-simd encoding");
        let mut padded = ours.clone();
        padded.extend_from_slice(&[0; 16]); // varint-simd's unchecked decoder reads 16 bytes
        let mut decoded = vec![0u32; N];
        // SAFETY: `padded` holds N varints; `decoded` N slots.
        let read = unsafe { ffi::rv_maskedvbyte_decode(padded.as_ptr(), decoded.as_mut_ptr(), N as u64) };
        assert_eq!((read, &decoded), (encoded_len, &values), "maskedvbyte decode");
        let mut at = 0;
        for &v in &values {
            // SAFETY: 16 readable bytes follow every varint (the padding).
            let (d, l) = unsafe { varint_simd::decode_unsafe::<u32>(padded[at..].as_ptr()) };
            assert_eq!(d, v, "varint-simd decode");
            at += l;
        }

        // Every case writes into a buffer allocated once, outside the timed loop.
        let bytes = encoded_len;
        let v1: Vec<u64> = values.iter().map(|&v| u64::from(v)).collect();
        let mut e1 = Vec::with_capacity(N * varint::MAX_LEN);
        cases.push(Case::new("varint", "encode u32", OURS, size, N, bytes, move || {
            e1.clear();
            varint::encode_batch(black_box(&v1), &mut e1);
            black_box(e1.len());
        }));
        let v2 = values.clone();
        let mut e2 = vec![0u8; N * 5 + 16];
        cases.push(Case::new("varint", "encode u32", "maskedvbyte", size, N, bytes, move || {
            // SAFETY: as for the check above.
            black_box(unsafe { ffi::rv_vbyte_encode(black_box(v2.as_ptr()), N, e2.as_mut_ptr()) });
        }));
        let v3 = values.clone();
        let mut e3 = vec![0u8; N * 5 + 16];
        cases.push(Case::new("varint", "encode u32", "varint-simd", size, N, bytes, move || {
            let mut at = 0;
            for &v in black_box(&v3) {
                at += varint_simd::encode_to_slice(v, &mut e3[at..]) as usize;
            }
            black_box(at);
        }));
        let b1 = padded.clone();
        let mut d1 = vec![0u64; N];
        let mut check = vec![0u64; N];
        assert_eq!(varint::decode_batch(&b1, &mut check), Ok(encoded_len));
        assert!(check.iter().zip(&values).all(|(&a, &b)| a == u64::from(b)), "decode_batch");
        cases.push(Case::new("varint", "decode u32", OURS, size, N, bytes, move || {
            black_box(varint::decode_batch(black_box(&b1), &mut d1).unwrap());
        }));
        let b2 = padded.clone();
        let mut d2 = vec![0u32; N];
        cases.push(Case::new("varint", "decode u32", "maskedvbyte", size, N, bytes, move || {
            // SAFETY: as for the check above.
            black_box(unsafe { ffi::rv_maskedvbyte_decode(black_box(b2.as_ptr()), d2.as_mut_ptr(), N as u64) });
        }));
        let b3 = padded.clone();
        let mut d3 = vec![0u32; N];
        cases.push(Case::new("varint", "decode u32", "varint-simd", size, N, bytes, move || {
            let mut at = 0;
            for d in d3.iter_mut() {
                // SAFETY: `b3` has 16 readable bytes after every varint (the padding).
                let (v, l) = unsafe { varint_simd::decode_unsafe::<u32>(black_box(b3[at..].as_ptr())) };
                *d = v;
                at += l;
            }
            black_box(at);
        }));
    }
}


fn rank_select(cases: &mut Vec<Case>, quick: bool) {
    const Q: usize = 1024;
    let sizes: &[(&str, usize)] = if quick { &[("64Kib", 1 << 16)] } else { &[("64Kib", 1 << 16), ("256Mib", 1 << 28)] };
    for &(size, len) in sizes {
        let mut r = SplitMix64::new(0x5E1E + len as u64);
        let words: Vec<u64> = (0..len / 64).map(|_| r.next_u64()).collect();
        let bits: &'static Bitset = Box::leak(Box::new(Bitset::from_words(words, len).unwrap()));
        let rs: &'static _ = Box::leak(Box::new(bits.rank_select()));
        let ones = rs.count();
        let pos: Vec<u64> = (0..Q).map(|_| r.next_u64() % len as u64).collect();
        let ranks: Vec<u64> = (0..Q).map(|_| r.next_u64() % ones as u64).collect();
        let w = bits.words().as_ptr();
        // SAFETY: `w` is `len / 64` words, leaked, so it outlives the structures.
        let (sux, simple, pasta) = unsafe {
            (
                ffi::rv_sux_rank9sel_new(w, len as u64) as usize,
                ffi::rv_sux_simpleselect_new(w, len as u64) as usize,
                ffi::rv_pasta_flat_new(w, len as u64) as usize,
            )
        };
        for (&p, &k) in pos.iter().zip(&ranks) {
            let want_rank = rs.rank(p as usize) as u64;
            let want_select = rs.select(k as usize).unwrap() as u64;
            // SAFETY: the handles are live; p < len and k < ones.
            unsafe {
                assert_eq!(ffi::rv_sux_rank9sel_rank(sux as _, p), want_rank, "sux rank");
                assert_eq!(ffi::rv_pasta_flat_rank(pasta as _, p), want_rank, "pasta rank");
                assert_eq!(ffi::rv_sux_rank9sel_select(sux as _, k), want_select, "sux select");
                assert_eq!(ffi::rv_sux_simpleselect_select(simple as _, k), want_select, "sux simpleselect");
                assert_eq!(ffi::rv_pasta_flat_select(pasta as _, k), want_select, "pasta select");
            }
        }
        type Query = fn(usize, u64) -> u64;
        let rank_impls: [(&'static str, Query); 2] = [
            // SAFETY (each): the handle is live and the query in range, as checked above.
            ("sux-rank9sel", |s, p| unsafe { ffi::rv_sux_rank9sel_rank(s as _, p) }),
            ("pasta-flat", |s, p| unsafe { ffi::rv_pasta_flat_rank(s as _, p) }),
        ];
        let select_impls: [(&'static str, Query); 3] = [
            ("sux-rank9sel", |s, k| unsafe { ffi::rv_sux_rank9sel_select(s as _, k) }),
            ("sux-simpleselect", |s, k| unsafe { ffi::rv_sux_simpleselect_select(s as _, k) }),
            ("pasta-flat", |s, k| unsafe { ffi::rv_pasta_flat_select(s as _, k) }),
        ];
        let handle = |who: &str| match who {
            "sux-rank9sel" => sux,
            "sux-simpleselect" => simple,
            _ => pasta,
        };
        let p = pos.clone();
        cases.push(Case::new("bitset", format!("rank ({Q} random)"), OURS, size, Q, 0, move || {
            black_box(p.iter().map(|&q| rs.rank(black_box(q as usize))).sum::<usize>());
        }));
        for (who, f) in rank_impls {
            let (p, s) = (pos.clone(), handle(who));
            cases.push(Case::new("bitset", format!("rank ({Q} random)"), who, size, Q, 0, move || {
                black_box(p.iter().map(|&q| f(s, black_box(q))).sum::<u64>());
            }));
        }
        let k = ranks.clone();
        cases.push(Case::new("bitset", format!("select ({Q} random)"), OURS, size, Q, 0, move || {
            black_box(k.iter().map(|&q| rs.select(black_box(q as usize)).unwrap()).sum::<usize>());
        }));
        for (who, f) in select_impls {
            let (k, s) = (ranks.clone(), handle(who));
            cases.push(Case::new("bitset", format!("select ({Q} random)"), who, size, Q, 0, move || {
                black_box(k.iter().map(|&q| f(s, black_box(q))).sum::<u64>());
            }));
        }
    }
}

fn columns(cases: &mut Vec<Case>, quick: bool) {
    let sizes: &[(&str, usize)] =
        if quick { &[("L1", 4096)] } else { &[("L1", 4096), ("L2", 65_536), ("mem", 16 << 20)] };
    for &(size, n) in sizes {
        let mut r = SplitMix64::new(0xC01 + n as u64);
        let col: Vec<i32> = (0..n).map(|_| r.next_u64() as i32).collect();
        let c = 0i32; // about half the rows pass
        let (lo, hi) = (-(1 << 30), 1 << 30); // about half
        let fc = -(1 << 29); // the filter keeps about three quarters of the selection
        let words = n / 64;
        let mut ours = vec![0u64; words];
        let mut theirs = vec![0u64; words];
        compare::compare_const(&col, Op::Lt, c, FloatOrder::Ieee, &mut ours).unwrap();
        // SAFETY (every rival call in this function): every pointer covers the length passed with it.
        unsafe { ffi::rv_hwy_lt_i32(col.as_ptr(), n, c, theirs.as_mut_ptr()) };
        assert_eq!(ours, theirs, "highway lt");
        let mask = ours.clone();
        compare::between(&col, lo, hi, FloatOrder::Ieee, &mut ours).unwrap();
        unsafe { ffi::rv_hwy_between_i32(col.as_ptr(), n, lo, hi, theirs.as_mut_ptr()) };
        assert_eq!(ours, theirs, "highway between");
        let mut sel = Vec::new();
        select::select(&mask, n, &mut sel).unwrap();
        let mut hsel = vec![0u32; n + 64];
        let m = unsafe { ffi::rv_hwy_select(mask.as_ptr(), n, hsel.as_mut_ptr()) };
        assert_eq!(&hsel[..m], &sel[..], "highway select");
        let mut f = Vec::new();
        select::filter_const(&col, &sel, Op::Ge, fc, FloatOrder::Ieee, &mut f).unwrap();
        let mut hf = vec![0u32; sel.len() + 64];
        let m = unsafe { ffi::rv_hwy_filter_ge_i32(col.as_ptr(), sel.as_ptr(), sel.len(), fc, hf.as_mut_ptr()) };
        assert_eq!(&hf[..m], &f[..], "highway filter");
        let values: Vec<u32> = (0..n).map(|_| r.next_u64() as u32).collect();
        let rows: Vec<u32> = (0..n).map(|_| (r.next_u64() % n as u64) as u32).collect();
        let mut g = vec![0u32; n];
        gather::gather(&values, &rows, &mut g).unwrap();
        let mut hg = vec![0u32; n];
        unsafe { ffi::rv_hwy_gather_u32(values.as_ptr(), rows.as_ptr(), n, hg.as_mut_ptr()) };
        assert_eq!(g, hg, "highway gather");

        macro_rules! pair {
            ($name:expr, $elements:expr, $bytes:expr, $ours:expr, $hwy:expr) => {{
                cases.push(Case::new("column", $name, OURS, size, $elements, $bytes, $ours));
                cases.push(Case::new("column", $name, "highway", size, $elements, $bytes, $hwy));
            }};
        }
        let (c1, c2) = (col.clone(), col.clone());
        let (mut o1, mut o2) = (vec![0u64; words], vec![0u64; words]);
        pair!(
            "i32 < c",
            n,
            n * 4,
            move || compare::compare_const(black_box(&c1), Op::Lt, c, FloatOrder::Ieee, &mut o1).unwrap(),
            move || unsafe { ffi::rv_hwy_lt_i32(black_box(c2.as_ptr()), n, c, o2.as_mut_ptr()) }
        );
        let (c1, c2) = (col.clone(), col.clone());
        let (mut o1, mut o2) = (vec![0u64; words], vec![0u64; words]);
        pair!(
            "i32 between",
            n,
            n * 4,
            move || compare::between(black_box(&c1), lo, hi, FloatOrder::Ieee, &mut o1).unwrap(),
            move || unsafe { ffi::rv_hwy_between_i32(black_box(c2.as_ptr()), n, lo, hi, o2.as_mut_ptr()) }
        );
        let (m1, m2) = (mask.clone(), mask.clone());
        let mut s1 = Vec::with_capacity(n + 64);
        let mut s2 = vec![0u32; n + 64];
        pair!(
            "bitmask to selection (50%)",
            n,
            n / 8,
            move || {
                s1.clear();
                select::select(black_box(&m1), n, &mut s1).unwrap();
                black_box(s1.len());
            },
            move || {
                black_box(unsafe { ffi::rv_hwy_select(black_box(m2.as_ptr()), n, s2.as_mut_ptr()) });
            }
        );
        let (c1, c2, sl1, sl2) = (col.clone(), col.clone(), sel.clone(), sel.clone());
        let k = sel.len();
        let mut f1 = Vec::with_capacity(k + 64);
        let mut f2 = vec![0u32; k + 64];
        pair!(
            "filter i32 >= c on selection",
            k,
            k * 8,
            move || {
                f1.clear();
                select::filter_const(black_box(&c1), &sl1, Op::Ge, fc, FloatOrder::Ieee, &mut f1).unwrap();
                black_box(f1.len());
            },
            move || {
                black_box(unsafe { ffi::rv_hwy_filter_ge_i32(c2.as_ptr(), black_box(sl2.as_ptr()), k, fc, f2.as_mut_ptr()) });
            }
        );
        let (v1, v2, r1, r2) = (values.clone(), values.clone(), rows.clone(), rows.clone());
        let (mut g1, mut g2) = (vec![0u32; n], vec![0u32; n]);
        pair!(
            "gather u32 random rows",
            n,
            n * 8,
            move || gather::gather(&v1, black_box(&r1), &mut g1).unwrap(),
            move || unsafe { ffi::rv_hwy_gather_u32(v2.as_ptr(), black_box(r2.as_ptr()), n, g2.as_mut_ptr()) }
        );

        if size == "mem" {
            // DuckDB, through SQL: the whole query against CrossDB's kernel plus a count of the set bits.
            // SAFETY: `col` is n values.
            let duck = unsafe { ffi::rv_duck_new(col.as_ptr(), n) } as usize;
            assert_ne!(duck, 0, "DuckDB failed to start");
            let count = |bits: &[u64]| bits.iter().map(|w| i64::from(w.count_ones())).sum::<i64>();
            // SAFETY: `duck` is live for the rest of the process.
            unsafe {
                assert_eq!(ffi::rv_duck_count_lt(duck as _, c), count(&mask), "duckdb count lt");
                assert_eq!(ffi::rv_duck_count_between(duck as _, lo, hi), count(&ours), "duckdb count between");
            }
            let c1 = col.clone();
            let mut o = vec![0u64; words];
            cases.push(Case::new("sql", "count(*) where x < c", OURS, size, n, n * 4, move || {
                compare::compare_const(black_box(&c1), Op::Lt, c, FloatOrder::Ieee, &mut o).unwrap();
                black_box(count(&o));
            }));
            // SAFETY (the three DuckDB cases): `duck` is live for the rest of the process.
            cases.push(Case::new("sql", "count(*) where x < c", "duckdb", size, n, n * 4, move || {
                black_box(unsafe { ffi::rv_duck_count_lt(duck as _, black_box(c)) });
            }));
            let c1 = col.clone();
            let mut o = vec![0u64; words];
            cases.push(Case::new("sql", "count(*) where x between", OURS, size, n, n * 4, move || {
                compare::between(black_box(&c1), lo, hi, FloatOrder::Ieee, &mut o).unwrap();
                black_box(count(&o));
            }));
            cases.push(Case::new("sql", "count(*) where x between", "duckdb", size, n, n * 4, move || {
                black_box(unsafe { ffi::rv_duck_count_between(duck as _, black_box(lo), hi) });
            }));
            cases.push(Case::new("sql", "SELECT 1 (per-query overhead)", "duckdb", "-", 1, 0, move || {
                black_box(unsafe { ffi::rv_duck_noop(duck as _) });
            }));
        }
    }
}

fn memory(cases: &mut Vec<Case>) {
    const N: usize = 1024;
    let mut a = Arena::new();
    cases.push(Case::new("arena", "alloc u64 x1024 + reset", OURS, "-", N, 0, move || {
        for i in 0..N {
            black_box(a.alloc(black_box(i as u64)));
        }
        a.reset();
    }));
    let mut b = bumpalo::Bump::new();
    cases.push(Case::new("arena", "alloc u64 x1024 + reset", "bumpalo", "-", N, 0, move || {
        for i in 0..N {
            black_box(b.alloc(black_box(i as u64)));
        }
        b.reset();
    }));

    let ours: &'static Collector = Box::leak(Box::new(Collector::new()));
    let h = ours.register();
    cases.push(Case::new("epoch", "pin + unpin x1024", OURS, "-", N, 0, move || {
        for _ in 0..N {
            black_box(h.pin());
        }
    }));
    let cb: &'static crossbeam_epoch::Collector = Box::leak(Box::new(crossbeam_epoch::Collector::new()));
    let ch = cb.register();
    cases.push(Case::new("epoch", "pin + unpin x1024", "crossbeam-epoch", "-", N, 0, move || {
        for _ in 0..N {
            black_box(ch.pin());
        }
    }));
    let sz: &'static seize::Collector = Box::leak(Box::new(seize::Collector::new()));
    cases.push(Case::new("epoch", "pin + unpin x1024", "seize", "-", N, 0, move || {
        for _ in 0..N {
            black_box(sz.enter());
        }
    }));

    let h = ours.register();
    cases.push(Case::new("epoch", "pin + retire Box<u64> x1024", OURS, "-", N, 0, move || {
        for i in 0..N {
            h.pin().retire(Box::new(black_box(i as u64)));
        }
    }));
    let ch = cb.register();
    cases.push(Case::new("epoch", "pin + retire Box<u64> x1024", "crossbeam-epoch", "-", N, 0, move || {
        for i in 0..N {
            let g = ch.pin();
            let p = crossbeam_epoch::Owned::new(black_box(i as u64)).into_shared(&g);
            // SAFETY: `p` was never shared, so no other thread can hold it.
            unsafe { g.defer_destroy(p) };
        }
    }));
    cases.push(Case::new("epoch", "pin + retire Box<u64> x1024", "seize", "-", N, 0, move || {
        use seize::Guard;
        for i in 0..N {
            let g = sz.enter();
            // SAFETY: the pointer was never shared and comes from `Box::into_raw`, as `reclaim::boxed` requires.
            unsafe { g.defer_retire(Box::into_raw(Box::new(black_box(i as u64))), seize::reclaim::boxed) };
        }
    }));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cpu = 0usize;
    let mut quick = false;
    let mut only: Option<String> = None;
    let mut summary: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--cpu" => cpu = it.next().and_then(|v| v.parse().ok()).expect("--cpu <n>"),
            "--quick" => quick = true,
            "--only" => only = it.next().cloned(),
            "--summary" => summary = it.next().cloned(),
            _ => {
                eprintln!("usage: crossdb-rivals [--cpu 0] [--quick] [--only <group>] [--summary <file>]");
                std::process::exit(2);
            }
        }
    }
    crossdb_sys::thread::pin_current_thread(cpu).expect("pin to the CPU");
    // DB 4's protocol (rounds per case, round length) on DB 9's runner; warm-up, shuffle seed and the rest are DB 9's
    // defaults.
    let cfg = runner::Config {
        round: Duration::from_millis(if quick { 1 } else { 4 }),
        rounds: if quick { 5 } else { 11 },
        ..runner::Config::default()
    };
    let (clk, clock_report) = clock::choose(Duration::from_millis(50));
    println!("{}", crossdb_prims::simd::dispatch_report().event().kv_line());
    // SAFETY: Highway returns a static, NUL-terminated name.
    let hwy = unsafe { CStr::from_ptr(ffi::rv_hwy_target()) }.to_string_lossy().into_owned();
    println!(
        "highway target: {hwy}; pinned to cpu {cpu}; {} rounds of ~{:?} per case; runner=db9 shuffle_seed={} {}",
        cfg.rounds,
        cfg.round,
        cfg.seed,
        clock_report.chosen_measure().kv()
    );

    let groups: [(&str, fn(&mut Vec<Case>, bool)); 6] = [
        ("hash", |c, _| hashes(c)),
        ("unpack", fastlanes_unpack),
        ("varint", |c, _| varints(c)),
        ("bitset", rank_select),
        ("column", columns),
        ("memory", |c, _| memory(c)),
    ];
    let mut all: Vec<Sample> = Vec::new();
    for (name, build) in groups {
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        let mut cases = Vec::new();
        build(&mut cases, quick);
        eprintln!("running {name} ({} cases, outputs checked)", cases.len());
        for s in run(name, cases, clk, &clock_report, &cfg) {
            println!("{}", s.line());
            all.push(s);
        }
    }

    // One row per comparison: CrossDB, the fastest rival, and CrossDB's speed-up over it (below 1: slower).
    let mut rows: BTreeMap<(String, String, String), Vec<&Sample>> = BTreeMap::new();
    for s in &all {
        rows.entry((s.group.to_string(), s.name.clone(), s.size.to_string())).or_default().push(s);
    }
    let mut md = String::from(
        "| group | case | size | CrossDB ns | fastest rival | rival ns | CrossDB speed-up |\n|---|---|---|---|---|---|---|\n",
    );
    for ((g, n, z), ss) in &rows {
        let ours = ss.iter().find(|s| s.tier == OURS);
        let best = ss
            .iter()
            .filter(|s| !s.tier.starts_with(OURS))
            .min_by(|a, b| a.median_ns.total_cmp(&b.median_ns));
        match (ours, best) {
            (Some(o), Some(b)) => {
                md.push_str(&format!(
                    "| {g} | {n} | {z} | {:.1} | {} | {:.1} | {:.2}x |\n",
                    o.median_ns, b.tier, b.median_ns, b.median_ns / o.median_ns
                ));
                for t in ss.iter().filter(|s| s.tier.starts_with(OURS) && s.tier != OURS) {
                    md.push_str(&format!(
                        "| {g} | {n} | {z} | {:.1} ({}) | {} | {:.1} | {:.2}x |\n",
                        t.median_ns, t.tier, b.tier, b.median_ns, b.median_ns / t.median_ns
                    ));
                }
            }
            (None, Some(b)) => md.push_str(&format!("| {g} | {n} | {z} | - | {} | {:.1} | - |\n", b.tier, b.median_ns)),
            _ => {}
        }
    }
    println!("\n{md}");
    if let Some(path) = summary {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).expect("open the summary");
        f.write_all(md.as_bytes()).expect("write the summary");
    }
}
