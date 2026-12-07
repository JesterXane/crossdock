//! The DB 4 (JAM-731) visual demo, as a library so its steps are tested:
//!
//! 1. the SIMD dispatch: CPU features, tiers and the tier each kernel uses (the `prims.dispatch` event);
//! 2. the shared vector file written by .NET, checked line by line by the Rust implementations;
//! 3. throughput of each kernel on every tier this CPU has;
//! 4. epoch-based reclamation under concurrent readers and writers.
//!
//! The epoch run swaps raw pointers through an `AtomicPtr`, as a lock-free structure does, so it uses `unsafe` to
//! read and retire them; each block states why it is sound.

use std::collections::BTreeMap;
use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crossdb_prims::bitpack::{fastlanes, seq};
use crossdb_prims::epoch::{Collector, EpochStats};
use crossdb_prims::rng::SplitMix64;
use crossdb_prims::simd::{FloatOrder, Op, Tier, compare, gather, mask_words, prefix, select};
use crossdb_prims::{crc32c, varint, xxhash};

/// `sm:N`: the first `n` bytes of SplitMix64 seeded with `n`, each output little-endian (wiki:
/// CrossDB-Storage-Format, "Shared vector file").
pub fn splitmix_bytes(n: usize) -> Vec<u8> {
    let mut rng = SplitMix64::new(n as u64);
    let mut out = Vec::with_capacity(n + 8);
    while out.len() < n {
        out.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    out.truncate(n);
    out
}

/// Per algorithm: lines that matched, and the lines that did not.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct VectorResult {
    pub passed: usize,
    pub failed: Vec<String>,
}

/// Checks every line of the shared vector file against the Rust implementations.
pub fn check_vectors(text: &str) -> Result<BTreeMap<String, VectorResult>, String> {
    let mut out: BTreeMap<String, VectorResult> = BTreeMap::new();
    for line in text.lines().map(|l| l.trim_end_matches('\r')) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split(' ').collect();
        let [algorithm, seed, input, output] = parts[..] else {
            return Err(format!("not four fields: {line}"));
        };
        let seed = u64::from_str_radix(seed, 16).map_err(|e| format!("{line}: {e}"))?;
        let data = match input.strip_prefix("sm:") {
            Some(n) => splitmix_bytes(n.parse().map_err(|e| format!("{line}: {e}"))?),
            None => Vec::new(),
        };
        let got = match algorithm {
            "crc32c" => format!("{:08x}", crc32c::crc32c(&data)),
            "xxh64" => format!("{:016x}", xxhash::xxh64(&data, seed)),
            "xxh3-64" => format!("{:016x}", xxhash::xxh3_64(&data, seed)),
            "xxh3-128" => format!("{:032x}", xxhash::xxh3_128(&data, seed)),
            "leb128" => {
                let value = u64::from_str_radix(input, 16).map_err(|e| format!("{line}: {e}"))?;
                let mut bytes = Vec::new();
                varint::encode_to_vec(value, &mut bytes);
                bytes.iter().map(|b| format!("{b:02x}")).collect()
            }
            other => return Err(format!("unknown algorithm {other}: {line}")),
        };
        let r = out.entry(algorithm.to_string()).or_default();
        if got == output {
            r.passed += 1;
        } else {
            r.failed.push(format!("{line} (Rust: {got})"));
        }
    }
    Ok(out)
}

/// One throughput measurement.
#[derive(Debug, Clone)]
pub struct Throughput {
    pub kernel: &'static str,
    pub tier: Tier,
    /// Elements per second.
    pub elements: f64,
    /// Input bytes per second.
    pub bytes: f64,
}

/// The best rate of `runs` timed runs of `f`, each repeated until it takes at least `min`.
fn measure(min: Duration, runs: usize, mut f: impl FnMut()) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..runs {
        let mut reps = 0u32;
        let start = Instant::now();
        while start.elapsed() < min {
            f();
            reps += 1;
        }
        best = best.min(start.elapsed().as_secs_f64() / f64::from(reps));
    }
    1.0 / best
}

/// Throughput of each kernel on every tier this CPU has, over `n` elements (each timed run lasts at least
/// `min`; the best of three is kept).
pub fn throughput(n: usize, min: Duration) -> Vec<Throughput> {
    let mut rng = SplitMix64::new(0x7470);
    let col: Vec<i32> = (0..n).map(|_| (rng.next_u64() % 1000) as i32).collect();
    let mut mask = vec![0u64; mask_words(n)];
    compare::compare_const(&col, Op::Lt, 500, FloatOrder::Ieee, &mut mask).expect("lengths match");
    let mut sel = Vec::new();
    select::select(&mask, n, &mut sel).expect("lengths match");
    let rows: Vec<u32> = (0..n).map(|_| (rng.next_u64() % n as u64) as u32).collect();
    let ucol: Vec<u32> = col.iter().map(|&x| x as u32).collect();
    let vectors = n / fastlanes::VECTOR;
    let width = 10;
    let fl_values: Vec<[u32; fastlanes::VECTOR]> = (0..vectors)
        .map(|v| std::array::from_fn(|i| ucol[v * fastlanes::VECTOR + i] & 0x3FF))
        .collect();
    let fl_packed: Vec<Vec<u32>> = fl_values
        .iter()
        .map(|v| {
            let mut p = vec![0u32; fastlanes::packed_len::<u32>(width)];
            fastlanes::pack(v, width, &mut p).expect("values fit");
            p
        })
        .collect();
    let seq_values: Vec<u64> = ucol.iter().map(|&x| u64::from(x & 0x3FF)).collect();
    let mut seq_packed = Vec::new();
    seq::pack(&seq_values, width, &mut seq_packed).expect("values fit");
    let bytes: Vec<u8> = (0..n * 4).map(|_| rng.next_u64() as u8).collect();

    let mut out = Vec::new();
    for tier in Tier::available() {
        let mut push = |kernel, elems: usize, in_bytes: usize, rate: f64| {
            out.push(Throughput {
                kernel,
                tier,
                elements: rate * elems as f64,
                bytes: rate * in_bytes as f64,
            })
        };
        let mut m = vec![0u64; mask_words(n)];
        let r = measure(min, 3, || {
            compare::compare_const_with(
                tier,
                black_box(&col),
                Op::Lt,
                500,
                FloatOrder::Ieee,
                &mut m,
            )
            .unwrap();
        });
        push("compare i32 < c", n, n * 4, r);
        let r = measure(min, 3, || {
            compare::between_with(tier, black_box(&col), 100, 600, FloatOrder::Ieee, &mut m)
                .unwrap();
        });
        push("between i32", n, n * 4, r);
        let mut s = Vec::with_capacity(n + 64);
        let r = measure(min, 3, || {
            s.clear();
            select::select_with(tier, black_box(&mask), n, &mut s).unwrap();
        });
        push("bitmask to selection (50%)", n, n / 8, r);
        let mut f = Vec::with_capacity(n + 64);
        let r = measure(min, 3, || {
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
            .unwrap();
        });
        push("filter on selection i32", sel.len(), sel.len() * 8, r);
        let mut g = vec![0u32; n];
        let r = measure(min, 3, || {
            gather::gather_with(tier, black_box(&ucol), &rows, &mut g).unwrap();
        });
        push("gather u32 (random rows)", n, n * 8, r);
        let mut p = vec![0u32; n];
        let r = measure(min, 3, || {
            prefix::prefix_sum_with(tier, black_box(&ucol), &mut p, prefix::Scan::Inclusive)
                .unwrap();
        });
        push("prefix sum u32", n, n * 4, r);
        let mut v = [0u32; fastlanes::VECTOR];
        let r = measure(min, 3, || {
            for packed in black_box(&fl_packed) {
                fastlanes::unpack_with(tier, packed, width, &mut v)
                    .unwrap()
                    .unwrap();
                black_box(&v);
            }
        });
        push(
            "fastlanes unpack u32 w=10",
            vectors * fastlanes::VECTOR,
            vectors * fastlanes::VECTOR * 10 / 8,
            r,
        );
        let mut sv = vec![0u64; n];
        let r = measure(min, 3, || {
            seq::unpack_with(tier, black_box(&seq_packed), width, &mut sv)
                .unwrap()
                .unwrap();
        });
        push("seq unpack w=10", n, seq_packed.len(), r);
        if tier == Tier::Scalar {
            let r = measure(min, 3, || {
                black_box(crc32c::append_software(0, black_box(&bytes)));
            });
            push("crc32c (software)", bytes.len(), bytes.len(), r);
        } else if tier == Tier::best() {
            let r = measure(min, 3, || {
                black_box(crc32c::crc32c(black_box(&bytes)));
            });
            push("crc32c (hardware)", bytes.len(), bytes.len(), r);
            let r = measure(min, 3, || {
                black_box(xxhash::xxh3_64(black_box(&bytes), 0));
            });
            push("xxh3-64 (scalar code)", bytes.len(), bytes.len(), r);
        }
    }
    out
}

/// What an epoch-reclamation run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EpochRun {
    pub readers: usize,
    pub writers: usize,
    pub reads: usize,
    pub swaps: usize,
    /// Objects freed while the threads were running, and after they stopped.
    pub freed_while_running: usize,
    pub dropped_total: usize,
    pub stats: EpochStats,
    pub elapsed: Duration,
}

/// Readers keep reading a shared object while writers replace it; every replaced object is retired and must be
/// freed exactly once, never while a reader can still see it (each object checks a canary when read and dropped).
pub fn epoch_run(readers: usize, writers: usize, rounds: usize) -> EpochRun {
    struct Node {
        canary: u64,
        drops: Arc<AtomicUsize>,
    }
    impl Drop for Node {
        fn drop(&mut self) {
            assert_eq!(self.canary, 0xC0FFEE, "a node was freed twice");
            self.canary = 0;
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }
    let drops = Arc::new(AtomicUsize::new(0));
    let node = |drops: &Arc<AtomicUsize>| {
        Box::into_raw(Box::new(Node {
            canary: 0xC0FFEE,
            drops: drops.clone(),
        }))
    };
    let collector = Collector::new();
    let shared = Arc::new(AtomicPtr::new(node(&drops)));
    let reads = AtomicUsize::new(0);
    let start = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..writers {
            let (c, shared, drops) = (collector.clone(), shared.clone(), drops.clone());
            s.spawn(move || {
                let h = c.register();
                for _ in 0..rounds {
                    let g = h.pin();
                    let old = shared.swap(node(&drops), Ordering::AcqRel);
                    // SAFETY: `old` came from `Box::into_raw`; the swap unlinked it, so threads that pin from now
                    // on cannot load it; only this thread received it from the swap, so it is retired once.
                    unsafe { g.retire_raw(old) };
                }
            });
        }
        for _ in 0..readers {
            let (c, shared, reads) = (collector.clone(), shared.clone(), &reads);
            s.spawn(move || {
                let h = c.register();
                let mut n = 0;
                for _ in 0..rounds {
                    let _g = h.pin();
                    let p = shared.load(Ordering::Acquire);
                    // SAFETY: `p` was loaded while pinned, so it is not freed before `_g` drops; it is never null
                    // while the threads run.
                    if unsafe { (*p).canary } == 0xC0FFEE {
                        n += 1;
                    }
                }
                reads.fetch_add(n, Ordering::Relaxed);
            });
        }
    });
    let elapsed = start.elapsed();
    let stats = collector.stats();
    let freed_while_running = drops.load(Ordering::Relaxed);
    let last = shared.swap(std::ptr::null_mut(), Ordering::AcqRel);
    {
        let h = collector.register();
        // SAFETY: every thread has finished, so nothing else holds `last`; it came from `Box::into_raw`.
        unsafe { h.pin().retire_raw(last) };
    }
    drop(collector);
    EpochRun {
        readers,
        writers,
        reads: reads.load(Ordering::Relaxed),
        swaps: writers * rounds,
        freed_while_running,
        dropped_total: drops.load(Ordering::Relaxed),
        stats,
        elapsed,
    }
}
