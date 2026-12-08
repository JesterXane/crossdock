//! Benchmarks of the DB 4 primitives (CLAUDE.md rule 17), and the hardware limits that bound them.
//!
//! Method:
//!
//! - every case is calibrated once so one sample takes about [`Config::sample`];
//! - the cases run in rounds, and each round starts at a different case, so slow drift (turbo budget, thermal
//!   throttling on a laptop) spreads over every case instead of favoring the ones that run first;
//! - the result of a case is the median and the minimum of its samples, in nanoseconds per operation;
//! - the thread is pinned to one logical CPU (`--cpu`), so a hybrid CPU's scheduler cannot move it between
//!   performance and efficiency cores mid-run.
//!
//! The limits are measured the same way: read bandwidth by buffer size with [`simd::probe::read_xor_with`], the
//! CRC32C instruction's throughput with [`simd::probe::crc32_ceiling`], the cost of moving a cache line between two
//! cores with an atomic ping-pong, and the system allocator's cost per allocation.

use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossdb_prims::arena::Arena;
use crossdb_prims::bitpack::{fastlanes, seq};
use crossdb_prims::bitset::Bitset;
use crossdb_prims::epoch::Collector;
use crossdb_prims::rng::SplitMix64;
use crossdb_prims::simd::{
    self, FloatOrder, Op, Tier, compare, gather, mask_words, prefix, select,
};
use crossdb_prims::siphash::{SipHasher13, SipHasher24};
use crossdb_prims::{crc32c, varint, xxhash};

/// How long to measure.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// The target length of one sample.
    pub sample: Duration,
    /// The number of rounds (samples per case).
    pub rounds: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            sample: Duration::from_millis(4),
            rounds: 11,
        }
    }
}

/// One thing to measure: `run` performs one operation of `elements` elements over `bytes` input bytes.
pub struct Case {
    pub group: &'static str,
    pub name: String,
    pub tier: &'static str,
    pub size: &'static str,
    pub elements: usize,
    pub bytes: usize,
    run: Box<dyn FnMut()>,
}

impl Case {
    pub fn new(
        group: &'static str,
        name: impl Into<String>,
        tier: &'static str,
        size: &'static str,
        elements: usize,
        bytes: usize,
        run: impl FnMut() + 'static,
    ) -> Case {
        Case {
            group,
            name: name.into(),
            tier,
            size,
            elements,
            bytes,
            run: Box::new(run),
        }
    }
}

/// The measured result of one case.
#[derive(Debug, Clone)]
pub struct Sample {
    pub group: &'static str,
    pub name: String,
    pub tier: &'static str,
    pub size: &'static str,
    pub elements: usize,
    pub bytes: usize,
    /// Nanoseconds per operation: median and minimum over the rounds.
    pub median_ns: f64,
    pub min_ns: f64,
    /// Nanoseconds per operation of every round, in round order (round `k` of every case ran in the same pass).
    pub samples: Vec<f64>,
}

impl Sample {
    pub fn elements_per_s(&self) -> f64 {
        self.elements as f64 / self.median_ns * 1e9
    }
    pub fn gb_per_s(&self) -> f64 {
        self.bytes as f64 / self.median_ns
    }
    /// `bench: key=value ...`, one line per result, for logs and the run summary.
    pub fn line(&self) -> String {
        format!(
            "bench: group={} name=\"{}\" tier={} size={} elements={} bytes={} median_ns={:.1} min_ns={:.1} \
             elements_per_s={:.3e} gb_per_s={:.3}",
            self.group,
            self.name,
            self.tier,
            self.size,
            self.elements,
            self.bytes,
            self.median_ns,
            self.min_ns,
            self.elements_per_s(),
            self.gb_per_s()
        )
    }
}

/// Runs the cases interleaved, as the module documentation describes.
pub fn run(mut cases: Vec<Case>, cfg: Config) -> Vec<Sample> {
    // Calibrate: repetitions so one sample takes about `cfg.sample`.
    let reps: Vec<u64> = cases
        .iter_mut()
        .map(|c| {
            (c.run)();
            let mut n = 1u64;
            loop {
                let t = Instant::now();
                for _ in 0..n {
                    (c.run)();
                }
                let e = t.elapsed();
                if e >= cfg.sample / 4 || n >= 1 << 30 {
                    let per = e.as_secs_f64() / n as f64;
                    break ((cfg.sample.as_secs_f64() / per.max(1e-12)) as u64).max(1);
                }
                n *= 4;
            }
        })
        .collect();
    let mut samples: Vec<Vec<f64>> = vec![Vec::with_capacity(cfg.rounds); cases.len()];
    let n = cases.len();
    for round in 0..cfg.rounds {
        for k in 0..n {
            let i = (k + round * n / cfg.rounds.max(1)) % n;
            let c = &mut cases[i];
            let t = Instant::now();
            for _ in 0..reps[i] {
                (c.run)();
            }
            samples[i].push(t.elapsed().as_nanos() as f64 / reps[i] as f64);
        }
    }
    cases
        .into_iter()
        .zip(samples)
        .map(|(c, samples)| {
            let mut s = samples.clone();
            s.sort_by(f64::total_cmp);
            Sample {
                group: c.group,
                name: c.name,
                tier: c.tier,
                size: c.size,
                elements: c.elements,
                bytes: c.bytes,
                median_ns: s[s.len() / 2],
                min_ns: s[0],
                samples,
            }
        })
        .collect()
}

fn rng_vec<T>(seed: u64, n: usize, f: impl Fn(u64) -> T) -> Vec<T> {
    let mut r = SplitMix64::new(seed);
    (0..n).map(|_| f(r.next_u64())).collect()
}

/// The buffer sizes the kernels run at: in L1, in L2, and in memory.
pub const SIZES: [(&str, usize); 3] = [("L1", 2048), ("L2", 65_536), ("mem", 16 << 20)];

/// The SIMD kernel cases: every kernel, on every tier this CPU has, at every size.
pub fn kernel_cases(sizes: &[(&'static str, usize)]) -> Vec<Case> {
    let mut cases = Vec::new();
    for &(size, n) in sizes {
        let col: Arc<Vec<i32>> = Arc::new(rng_vec(1, n, |x| (x % 1000) as i32));
        let col2: Arc<Vec<i32>> = Arc::new(rng_vec(2, n, |x| (x % 1000) as i32));
        let colf: Arc<Vec<f64>> = Arc::new(rng_vec(3, n, |x| (x % 1000) as f64 / 8.0));
        let ucol: Arc<Vec<u32>> = Arc::new(col.iter().map(|&x| x as u32).collect());
        let ucol64: Arc<Vec<u64>> = Arc::new(col.iter().map(|&x| x as u64).collect());
        let mut mask = vec![0u64; mask_words(n)];
        compare::compare_const(&col, Op::Lt, 500, FloatOrder::Ieee, &mut mask).unwrap();
        let mask = Arc::new(mask);
        let mut sel = Vec::new();
        select::select(&mask, n, &mut sel).unwrap();
        let sel = Arc::new(sel);
        let rows: Arc<Vec<u32>> = Arc::new(rng_vec(4, n, |x| (x % n as u64) as u32));
        for tier in Tier::available() {
            let t = tier.label();
            macro_rules! case {
                ($group:literal, $name:expr, $elems:expr, $bytes:expr, |$($v:ident),*| $body:expr) => {{
                    $(let $v = $v.clone();)*
                    cases.push(Case::new($group, $name, t, size, $elems, $bytes, move || { $body; }));
                }};
            }
            let mut m = vec![0u64; mask_words(n)];
            case!("compare", "i32 < c", n, n * 4, |col| {
                compare::compare_const_with(
                    tier,
                    black_box(&col),
                    Op::Lt,
                    500,
                    FloatOrder::Ieee,
                    &mut m,
                )
                .unwrap()
            });
            let mut m = vec![0u64; mask_words(n)];
            case!("compare", "i32 < i32 (columns)", n, n * 8, |col, col2| {
                compare::compare_cols_with(
                    tier,
                    black_box(&col),
                    &col2,
                    Op::Lt,
                    FloatOrder::Ieee,
                    &mut m,
                )
                .unwrap()
            });
            let mut m = vec![0u64; mask_words(n)];
            case!("compare", "i32 between", n, n * 4, |col| {
                compare::between_with(tier, black_box(&col), 100, 600, FloatOrder::Ieee, &mut m)
                    .unwrap()
            });
            let mut m = vec![0u64; mask_words(n)];
            case!("compare", "f64 <= c (total order)", n, n * 8, |colf| {
                compare::compare_const_with(
                    tier,
                    black_box(&colf),
                    Op::Le,
                    60.0,
                    FloatOrder::Total,
                    &mut m,
                )
                .unwrap()
            });
            let mut s = Vec::with_capacity(n + 64);
            case!("select", "bitmask to selection (50%)", n, n / 8, |mask| {
                s.clear();
                select::select_with(tier, black_box(&mask), n, &mut s).unwrap()
            });
            let mut f = Vec::with_capacity(n + 64);
            case!(
                "select",
                "filter i32 >= c on selection",
                sel.len(),
                sel.len() * 8,
                |col, sel| {
                    f.clear();
                    select::filter_const_with(
                        tier,
                        &col,
                        black_box(&sel),
                        Op::Ge,
                        250,
                        FloatOrder::Ieee,
                        &mut f,
                    )
                    .unwrap()
                }
            );
            let mut g = vec![0u32; n];
            case!("gather", "u32 random rows", n, n * 8, |ucol, rows| {
                gather::gather_with(tier, black_box(&ucol), &rows, &mut g).unwrap()
            });
            let mut g = vec![0u64; n];
            case!("gather", "u64 random rows", n, n * 12, |ucol64, rows| {
                gather::gather_with(tier, black_box(&ucol64), &rows, &mut g).unwrap()
            });
            let mut p = vec![0u32; n];
            case!("prefix", "u32 inclusive", n, n * 4, |ucol| {
                prefix::prefix_sum_with(tier, black_box(&ucol), &mut p, prefix::Scan::Inclusive)
                    .unwrap()
            });
            let mut p = vec![0u64; n];
            case!("prefix", "u64 inclusive", n, n * 8, |ucol64| {
                prefix::prefix_sum_with(tier, black_box(&ucol64), &mut p, prefix::Scan::Inclusive)
                    .unwrap()
            });
            for width in [3u32, 10, 21] {
                let m = (1u32 << width) - 1;
                let vectors = n.div_ceil(fastlanes::VECTOR);
                let packed: Arc<Vec<Vec<u32>>> = Arc::new(
                    (0..vectors)
                        .map(|v| {
                            let vals: [u32; fastlanes::VECTOR] = std::array::from_fn(|i| {
                                ucol[(v * fastlanes::VECTOR + i) % n].wrapping_mul(2654435761) & m
                            });
                            let mut p = vec![0u32; fastlanes::packed_len::<u32>(width)];
                            fastlanes::pack(&vals, width, &mut p).unwrap();
                            p
                        })
                        .collect(),
                );
                let mut out = [0u32; fastlanes::VECTOR];
                let elems = vectors * fastlanes::VECTOR;
                case!(
                    "unpack",
                    format!("fastlanes u32 w={width}"),
                    elems,
                    elems * width as usize / 8,
                    |packed| {
                        for p in black_box(&packed).iter() {
                            fastlanes::unpack_with(tier, p, width, &mut out)
                                .unwrap()
                                .unwrap();
                            black_box(&out);
                        }
                    }
                );
                let vals: Vec<u64> = ucol
                    .iter()
                    .map(|&x| u64::from(x.wrapping_mul(2654435761) & m))
                    .collect();
                let mut bytes = Vec::new();
                seq::pack(&vals, width, &mut bytes).unwrap();
                let bytes = Arc::new(bytes);
                let mut out = vec![0u64; n];
                case!(
                    "unpack",
                    format!("seq w={width}"),
                    n,
                    bytes.len(),
                    |bytes| {
                        seq::unpack_with(tier, black_box(&bytes), width, &mut out)
                            .unwrap()
                            .unwrap()
                    }
                );
            }
        }
    }
    cases
}

/// The hash and checksum cases, at input lengths from 16 bytes to 1 MiB.
pub fn hash_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for (size, len) in [
        ("16B", 16usize),
        ("256B", 256),
        ("4KiB", 4096),
        ("1MiB", 1 << 20),
    ] {
        let data: Arc<Vec<u8>> = Arc::new(rng_vec(5, len, |x| x as u8));
        macro_rules! case {
            ($name:expr, $tier:expr, |$d:ident| $body:expr) => {{
                let $d = data.clone();
                cases.push(Case::new("hash", $name, $tier, size, len, len, move || {
                    black_box($body);
                }));
            }};
        }
        let hw = if crc32c::hardware_available() {
            "hardware"
        } else {
            "none"
        };
        case!("crc32c", hw, |d| crc32c::crc32c(black_box(&d)));
        case!("crc32c software", "scalar", |d| crc32c::append_software(
            0,
            black_box(&d)
        ));
        let xxh3 = xxhash::long_input_path();
        case!("xxh64", "scalar", |d| xxhash::xxh64(black_box(&d), 0));
        case!("xxh3-64", xxh3, |d| xxhash::xxh3_64(black_box(&d), 0));
        case!("xxh3-128", xxh3, |d| xxhash::xxh3_128(black_box(&d), 0));
        case!("siphash-1-3", "scalar", |d| SipHasher13::hash(
            1,
            2,
            black_box(&d)
        ));
        case!("siphash-2-4", "scalar", |d| SipHasher24::hash(
            1,
            2,
            black_box(&d)
        ));
        case!("std SipHasher13 (DefaultHasher)", "scalar", |d| {
            use std::hash::{BuildHasher, Hasher};
            let mut h =
                std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default().build_hasher();
            h.write(black_box(&d));
            h.finish()
        });
    }
    cases
}

/// Varint, bitset, arena and epoch cases.
pub fn structure_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    let n = 4096;
    for (size, shift) in [("1B", 7u32), ("mixed", 0), ("10B", 64)] {
        let values: Arc<Vec<u64>> = Arc::new(rng_vec(6, n, |x| match shift {
            0 => x >> (x % 64),
            64 => x | 1 << 63,
            s => x % (1 << s),
        }));
        let mut encoded = Vec::new();
        for &v in values.iter() {
            varint::encode_to_vec(v, &mut encoded);
        }
        let encoded = Arc::new(encoded);
        let v = values.clone();
        let mut buf = Vec::with_capacity(n * 10);
        cases.push(Case::new(
            "varint",
            "leb128 encode",
            "scalar",
            size,
            n,
            n * 8,
            move || {
                buf.clear();
                for &x in black_box(&v).iter() {
                    varint::encode_to_vec(x, &mut buf);
                }
                black_box(&buf);
            },
        ));
        let e = encoded.clone();
        let len = encoded.len();
        cases.push(Case::new(
            "varint",
            "leb128 decode",
            "scalar",
            size,
            n,
            len,
            move || {
                let mut at = 0;
                let mut acc = 0u64;
                let b = black_box(&e);
                while at < b.len() {
                    let (v, used) = varint::decode(&b[at..]).unwrap();
                    acc ^= v;
                    at += used;
                }
                black_box(acc);
            },
        ));
    }
    for (size, len) in [("64Kib", 1usize << 16), ("256Mib", 1 << 28)] {
        let mut bits = Bitset::new(len);
        let mut r = SplitMix64::new(7);
        for _ in 0..len / 2 {
            bits.set((r.next_u64() % len as u64) as usize);
        }
        let bits: &'static Bitset = Box::leak(Box::new(bits));
        let rs = Arc::new(bits.rank_select());
        let ones = rs.count();
        let queries: Arc<Vec<usize>> = Arc::new(rng_vec(8, 1024, |x| (x % len as u64) as usize));
        let (r2, q2) = (rs.clone(), queries.clone());
        cases.push(Case::new(
            "bitset",
            "rank (1024 random queries)",
            "scalar",
            size,
            1024,
            0,
            move || {
                let mut acc = 0;
                for &q in black_box(&q2).iter() {
                    acc += r2.rank(q);
                }
                black_box(acc);
            },
        ));
        let (r3, q3) = (rs.clone(), queries.clone());
        cases.push(Case::new(
            "bitset",
            "select (1024 random queries)",
            "scalar",
            size,
            1024,
            0,
            move || {
                let mut acc = 0;
                for &q in black_box(&q3).iter() {
                    acc += r3.select(q % ones).unwrap_or(0);
                }
                black_box(acc);
            },
        ));
    }
    let mut arena = Arena::new();
    cases.push(Case::new(
        "arena",
        "alloc u64 x1024 + reset",
        "scalar",
        "-",
        1024,
        0,
        move || {
            for i in 0..1024u64 {
                black_box(arena.alloc(i));
            }
            arena.reset();
        },
    ));
    cases.push(Case::new(
        "arena",
        "std Box<u64> x1024 (system allocator floor)",
        "scalar",
        "-",
        1024,
        0,
        move || {
            let mut v: [Option<Box<u64>>; 64] = std::array::from_fn(|_| None);
            for i in 0..1024u64 {
                v[(i % 64) as usize] = Some(black_box(Box::new(i)));
            }
            black_box(&v);
        },
    ));
    let collector = Collector::new();
    let handle = collector.register();
    cases.push(Case::new(
        "epoch",
        "pin + unpin x1024",
        "scalar",
        "-",
        1024,
        0,
        move || {
            for _ in 0..1024 {
                black_box(handle.pin());
            }
        },
    ));
    let handle = collector.register();
    cases.push(Case::new(
        "epoch",
        "pin + retire Box<u64> x1024",
        "scalar",
        "-",
        1024,
        0,
        move || {
            for i in 0..1024u64 {
                handle.pin().retire(Box::new(i));
            }
        },
    ));
    cases
}

/// Hardware-limit cases: read bandwidth by buffer size on every tier, and the CRC32C instruction ceiling.
pub fn limit_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for (size, bytes) in [
        ("16KiB", 16usize << 10),
        ("256KiB", 256 << 10),
        ("1MiB", 1 << 20),
        ("8MiB", 8 << 20),
        ("256MiB", 256 << 20),
    ] {
        let data: Arc<Vec<u64>> = Arc::new(rng_vec(9, bytes / 8, |x| x));
        for tier in Tier::available() {
            let d = data.clone();
            cases.push(Case::new(
                "limit",
                "read bandwidth",
                tier.label(),
                size,
                bytes / 8,
                bytes,
                move || {
                    black_box(simd::probe::read_xor_with(tier, black_box(&d)).unwrap());
                },
            ));
        }
        if bytes <= 1 << 20 && simd::probe::crc32_ceiling(&[]).is_some() {
            let d = data.clone();
            cases.push(Case::new(
                "limit",
                "crc32 instruction ceiling (8 chains)",
                "hardware",
                size,
                bytes,
                bytes,
                move || {
                    black_box(simd::probe::crc32_ceiling(black_box(&d)));
                },
            ));
        }
    }
    cases
}

/// One-way latency of moving a cache line between two cores: two threads, pinned to `a` and `b`, bounce a counter
/// `rounds` times. Returns nanoseconds per one-way hand-off.
pub fn ping_pong(a: usize, b: usize, rounds: u64) -> std::io::Result<f64> {
    let flag = Arc::new(AtomicU64::new(0));
    let f2 = flag.clone();
    let other = std::thread::spawn(move || -> std::io::Result<()> {
        crossdb_sys::thread::pin_current_thread(b)?;
        for i in 0..rounds {
            while f2.load(Ordering::Acquire) != 2 * i + 1 {
                std::hint::spin_loop();
            }
            f2.store(2 * i + 2, Ordering::Release);
        }
        Ok(())
    });
    crossdb_sys::thread::pin_current_thread(a)?;
    let start = Instant::now();
    for i in 0..rounds {
        flag.store(2 * i + 1, Ordering::Release);
        while flag.load(Ordering::Acquire) != 2 * i + 2 {
            std::hint::spin_loop();
        }
    }
    let e = start.elapsed();
    other.join().expect("the ping-pong thread panicked")?;
    Ok(e.as_nanos() as f64 / (2 * rounds) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_group_runs_and_reports() {
        let cfg = Config {
            sample: Duration::from_micros(200),
            rounds: 3,
        };
        let mut cases = kernel_cases(&[("tiny", 3000)]);
        cases.extend(hash_cases().into_iter().filter(|c| c.size == "16B"));
        let n = cases.len();
        let s = run(cases, cfg);
        assert_eq!(s.len(), n);
        assert!(
            s.iter()
                .all(|x| x.median_ns > 0.0 && x.min_ns <= x.median_ns)
        );
        assert!(s[0].line().starts_with("bench: group=compare"));
        assert!(ping_pong(0, 0, 10).is_ok() || crossdb_sys::thread::available_cpus() < 1);
    }
}
