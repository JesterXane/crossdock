//! The DB 6 fuzzer's hot paths (JAM-733, design decision 13; on this harness by decisions O and 22a), each bounded
//! by its limit (rule 17):
//!
//! - `fuzz loop [<target>]`: executions per second of one in-process [`Fuzzer`] on a real fuzz target, bounded by
//!   `fuzz loop limit [empty target]`, the same loop on a target that does nothing. The targets are crossdb-fuzz's
//!   own source files, compiled into this crate ([`crate::targets`]; approved 2026-12-09), so these are the targets
//!   the nightly fuzzes. This crate is an ordinary build, not a fuzz build: only the software counters exist, so the
//!   loop measured is choose, mutate, run, collect and schedule, without the compiler's coverage counters (those
//!   need a `crossdb-fuzz run` build on Linux). [`LOOP_EXCLUDED`] are left out (`planted`: its planted crash would end a run).
//! - `scan [<path>, <size>]`: the coverage-map scan ([`coverage::scan_slice`]) of a map with one counter in 64 hit,
//!   on the AVX2 path (x86_64 with AVX2 only) and the 64-bit word path, bounded by `scan limit [plain read,
//!   <size>]`, a read of the same bytes (memory bandwidth).
//! - `shrink [planted]`: shrink steps per second, one step being one candidate tried: a whole shrink of a planted
//!   crash with long values, through the layout's fix-up, bounded by `shrink limit [recorded answers]`, the same
//!   shrink replaying the recorded answers, so the target costs nothing.

use std::hint::black_box;

use crossdb_fuzz::coverage;
use crossdb_fuzz::engine::{Fuzzer, Options, Outcome};
use crossdb_fuzz::shrink::shrink_bytes;
use crossdb_fuzz::target::{Target, no_seeds};
use crossdb_sys::events::NoopSink;

use crate::harness::runner::{Benchmark, Suite};
use crate::targets;

static SINK: NoopSink = NoopSink;

/// The target the fuzz loop limit runs: it does nothing.
pub static EMPTY: Target = Target {
    name: "empty",
    run: |_| {},
    dictionary: &[],
    layout: None,
    seeds: no_seeds,
    max_len: 4096,
};

/// Targets the fuzz loop leaves out: `planted`, whose planted crash would end a run, and differential targets whose
/// run calls a reference implementation (an outside library is not our loop's cost; ARCH 59's OpenSSL target is
/// listed here when it lands).
pub const LOOP_EXCLUDED: &[&str] = &["planted"];

/// The real targets the fuzz loop is measured on: every listed target except the self-tests and [`LOOP_EXCLUDED`].
pub fn loop_targets() -> Vec<&'static Target> {
    targets::ALL
        .iter()
        .filter(|t| {
            !t.name.starts_with(crossdb_fuzz::cli::HIDDEN_PREFIX)
                && !LOOP_EXCLUDED.contains(&t.name)
        })
        .collect()
}

/// A fuzzer for `target` with a fixed seed, no corpus folder, panics caught, and no progress or sync work.
pub fn fuzzer(target: &'static Target) -> Fuzzer<'static> {
    let options = Options {
        seed: 0x0D_B6,
        runs: Some(0),
        progress_every: std::time::Duration::MAX,
        sync_every: std::time::Duration::MAX,
        ..Options::default()
    };
    Fuzzer::new(target, options, &SINK)
}

/// Runs `n` more executions of `f`; panics if the target crashed (a benchmark must not end early).
pub fn fuzz_batch(f: &mut Fuzzer<'static>, n: u64) -> u64 {
    f.extend_runs(n);
    match f.run() {
        Outcome::Finished(stats) => stats.execs,
        Outcome::Crashed { message, .. } => panic!("a benchmark target crashed: {message}"),
    }
}

fn loop_name(target: &str) -> String {
    format!("fuzz loop [{target}]")
}

const LOOP_LIMIT: &str = "fuzz loop limit [empty target]";

/// A map of `size` counters with one hit in 64.
pub fn sparse_map(size: usize) -> Vec<u8> {
    let mut m = vec![0u8; size];
    for i in (0..size).step_by(64) {
        m[i] = 1 + (i / 64 % 7) as u8;
    }
    m
}

/// Puts back the hits the scan zeroed (only the hit positions, so refilling costs far less than the scan).
fn refill(m: &mut [u8]) {
    for i in (0..m.len()).step_by(64) {
        m[i] = 1 + (i / 64 % 7) as u8;
    }
}

/// The memory-bandwidth limit of a scan: a read of every byte of `m` as 64-bit words.
pub fn plain_read(m: &[u8]) -> u64 {
    let mut acc = 0u64;
    for w in m.as_chunks::<8>().0 {
        acc ^= u64::from_ne_bytes(*w);
    }
    acc
}

fn size_label(size: usize) -> String {
    if size >= 1 << 20 {
        format!("{}MiB", size >> 20)
    } else {
        format!("{}KiB", size >> 10)
    }
}

/// The scan sizes: the software map alone is 4 KiB; a target's compiler counters add tens of KiB to MiBs.
pub const SCAN_SIZES: [usize; 2] = [64 << 10, 1 << 20];

/// The planted crash the shrink benchmarks shrink: the three crash records with long values, so the shrink takes
/// many steps through the checksum and length fields.
pub fn shrink_input() -> Vec<u8> {
    let (a, b, c) = (vec![0u8; 200], vec![0u8; 120], vec![7u8; 60]);
    targets::planted::encode(&[(0x10, &a), (0x20, &b), (0x30, &c)])
}

/// Whether the planted target panics on `d` once its checksum is repaired (the shrink's test).
pub fn planted_fails(d: &[u8]) -> bool {
    let target = &targets::planted::TARGET;
    let mut c = d.to_vec();
    if let Some(layout) = target.layout {
        (layout.fix)(&mut c);
    }
    crossdb_fuzz::prop::quietly(|| (target.run)(&c)).is_err()
}

/// A whole shrink of [`shrink_input`] with `fails`; returns the steps (candidates tried).
pub fn shrink_once(fails: impl FnMut(&[u8]) -> bool) -> u64 {
    shrink_bytes(&shrink_input(), u64::MAX, fails).runs
}

/// The answers a real shrink of [`shrink_input`] gets, in order, for the limit to replay.
pub fn recorded_answers() -> Vec<bool> {
    let mut answers = Vec::new();
    shrink_once(|d| {
        let a = planted_fails(d);
        answers.push(a);
        a
    });
    answers
}

pub fn suite() -> Suite {
    crossdb_fuzz::prop::install_quiet_hook();
    let mut benchmarks = Vec::new();

    let mut empty = fuzzer(&EMPTY);
    benchmarks.push(
        Benchmark::throughput(LOOP_LIMIT, 1, 0, move |n| {
            black_box(fuzz_batch(&mut empty, n));
        })
        .as_limit(),
    );
    for t in loop_targets() {
        let mut f = fuzzer(t);
        benchmarks.push(
            Benchmark::throughput(loop_name(t.name), 1, 0, move |n| {
                black_box(fuzz_batch(&mut f, n));
            })
            .bounded_by(LOOP_LIMIT),
        );
    }

    for size in SCAN_SIZES {
        let label = size_label(size);
        let limit = format!("scan limit [plain read, {label}]");
        let map = sparse_map(size);
        benchmarks.push(
            Benchmark::throughput(&limit, size as u64, size as u64, move |n| {
                for _ in 0..n {
                    black_box(plain_read(black_box(&map)));
                }
            })
            .as_limit(),
        );
        // The AVX2 path first where the CPU has it; only x86_64 has one, so elsewhere the list is never changed.
        #[cfg_attr(not(target_arch = "x86_64"), allow(unused_mut))]
        let mut paths = vec![("word", false)];
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            paths.insert(0, ("avx2", true));
        }
        for (path, simd) in paths {
            let mut map = sparse_map(size);
            let mut out = Vec::with_capacity(size / 64 + 1);
            benchmarks.push(
                Benchmark::throughput(
                    format!("scan [{path}, {label}]"),
                    size as u64,
                    size as u64,
                    move |n| {
                        for _ in 0..n {
                            coverage::scan_slice(&mut map, simd, &mut out);
                            black_box(&out);
                            refill(&mut map);
                        }
                    },
                )
                .bounded_by(&limit),
            );
        }
    }

    let answers = recorded_answers();
    let steps = answers.len() as u64;
    benchmarks.push(
        Benchmark::throughput("shrink limit [recorded answers]", steps, 0, move |n| {
            for _ in 0..n {
                let mut next = answers.iter();
                black_box(shrink_once(|d| {
                    black_box(d);
                    *next
                        .next()
                        .expect("the same shrink asks the same questions")
                }));
            }
        })
        .as_limit(),
    );
    benchmarks.push(
        Benchmark::throughput("shrink [planted]", steps, 0, move |n| {
            for _ in 0..n {
                black_box(shrink_once(planted_fails));
            }
        })
        .bounded_by("shrink limit [recorded answers]"),
    );

    Suite {
        name: "fuzz",
        benchmarks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loop_runs_every_real_target_except_planted() {
        let names: Vec<&str> = loop_targets().iter().map(|t| t.name).collect();
        assert!(!names.contains(&"planted"));
        assert!(names.iter().all(|n| !n.starts_with("selftest-")));
        for expected in [
            "hashes",
            "varint",
            "bitpack",
            "runtime-trace",
            "probe-journal",
            "md5",
            "bench-result",
            "bench-accepts",
        ] {
            assert!(
                names.contains(&expected),
                "{expected} missing from {names:?}"
            );
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri: thousands of executions")]
    fn a_fuzzer_continues_batch_by_batch() {
        crossdb_fuzz::prop::install_quiet_hook();
        for t in loop_targets().into_iter().chain([&EMPTY]) {
            let mut f = fuzzer(t);
            let first = fuzz_batch(&mut f, 300);
            assert!(first >= 300, "{}: {first}", t.name);
            assert!(fuzz_batch(&mut f, 200) >= first + 200, "{}", t.name);
        }
    }

    #[test]
    fn the_scan_finds_every_hit_and_clears_it() {
        let mut m = sparse_map(4096);
        let mut out = Vec::new();
        for simd in [false, true] {
            coverage::scan_slice(&mut m, simd, &mut out);
            assert_eq!(out.len(), 4096 / 64);
            assert!(m.iter().all(|&b| b == 0));
            refill(&mut m);
            assert_eq!(m, sparse_map(4096));
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri: thousands of shrink steps")]
    fn the_limit_replays_the_same_shrink() {
        crossdb_fuzz::prop::install_quiet_hook();
        assert!(planted_fails(&shrink_input()));
        let answers = recorded_answers();
        assert!(answers.len() > 100, "the shrink should take many steps");
        let mut next = answers.iter();
        let steps = shrink_once(|_| *next.next().unwrap());
        assert_eq!(steps, answers.len() as u64);
        assert!(next.next().is_none());
    }
}
