//! Coverage counters and the features the fuzzer learns from them (DB 6, JAM-733).
//!
//! **Where the counters come from.** `crossdb-fuzz run` compiles the code under test with rustc's built-in LLVM
//! SanitizerCoverage pass (`-C passes=sancov-module`, `-sanitizer-coverage-level=3`,
//! `-sanitizer-coverage-inline-8bit-counters`). The pass gives every control-flow edge a one-byte counter that the
//! instrumented code increments inline, and calls `__sanitizer_cov_8bit_counters_init(start, stop)` from a module
//! constructor with the bounds of the counter section (LLVM, "SanitizerCoverage", clang documentation:
//! <https://clang.llvm.org/docs/SanitizerCoverage.html>). This module defines that callback, under `cfg(fuzzing)`
//! only; no LLVM runtime and no libFuzzer is linked. On Windows (MSVC) the counter mode does not link
//! (`__start___sancov_cntrs` is unresolved; checked 2026-12-08 with Rust 1.100.1), so coverage fuzzing is Linux-only.
//!
//! **Software counters.** [`soft_hit`] bumps one of [`SOFT_COUNTERS`] counters by hand. Unit tests use them to drive
//! the engine in ordinary builds on every OS.
//!
//! **Features.** After each execution, [`CounterMap::collect`] turns every non-zero counter into a feature: the
//! counter's index and the bucket of its hit count (1, 2, 3, 4–7, 8–15, 16–31, 32–127, 128+), as AFL does (AFL
//! "technical details", section 2, "Detecting new behaviors": <https://lcamtuf.coredump.cx/afl/technical_details.txt>).
//! A feature never seen before makes the input interesting. Collecting also zeroes the counters for the next run.
//!
//! **Speed (rule 17, "SIMD sparse map diff", approved 2026-12-08).** Most counters are zero after a run, so the scan
//! tests 32 bytes at a time with AVX2 (`vptest`) or 8 at a time with plain 64-bit words elsewhere, and only looks at,
//! and zeroes, the non-zero words.

use std::sync::atomic::{AtomicU8, Ordering};

/// Counters in the software map.
pub const SOFT_COUNTERS: usize = 4096;

static SOFT: [AtomicU8; SOFT_COUNTERS] = [const { AtomicU8::new(0) }; SOFT_COUNTERS];

/// Bumps software counter `index % SOFT_COUNTERS` (saturating at 255, like the compiler's counters wrap but never
/// read as zero after a hit).
#[inline]
pub fn soft_hit(index: usize) {
    let c = &SOFT[index % SOFT_COUNTERS];
    let v = c.load(Ordering::Relaxed);
    c.store(v.saturating_add(1), Ordering::Relaxed);
}

#[cfg(fuzzing)]
mod sancov {
    use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

    pub(super) static START: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
    pub(super) static LEN: AtomicUsize = AtomicUsize::new(0);

    /// Called by the constructor of every instrumented module with the bounds of the whole counter section (the
    /// linker's `__start___sancov_cntrs` and `__stop___sancov_cntrs`), so every call passes the same range.
    // SAFETY: the symbol name and C signature are the ones SanitizerCoverage's inline 8-bit counter mode calls
    // (`void __sanitizer_cov_8bit_counters_init(char *start, char *end)`); no other item in the program defines it,
    // because no sanitizer runtime is linked.
    #[unsafe(no_mangle)]
    pub extern "C" fn __sanitizer_cov_8bit_counters_init(start: *mut u8, stop: *mut u8) {
        if start.is_null() || stop <= start {
            return;
        }
        if START
            .compare_exchange(
                std::ptr::null_mut(),
                start,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
        {
            LEN.store(stop as usize - start as usize, Ordering::SeqCst);
        }
    }
}

/// The compiler's counter section, if this is a fuzz build with instrumented code: `(start, len)`.
fn compiler_region() -> Option<(*mut u8, usize)> {
    #[cfg(fuzzing)]
    {
        let start = sancov::START.load(Ordering::SeqCst);
        let len = sancov::LEN.load(Ordering::SeqCst);
        if !start.is_null() && len > 0 {
            return Some((start, len));
        }
    }
    None
}

/// The hit-count bucket of a non-zero counter, as one bit (AFL's buckets).
#[inline]
pub fn bucket(count: u8) -> u8 {
    match count {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 4,
        4..=7 => 8,
        8..=15 => 16,
        16..=31 => 32,
        32..=127 => 64,
        _ => 128,
    }
}

/// A feature: `counter index * 8 + bucket bit number`.
pub type Feature = u32;

#[inline]
fn feature(index: usize, bucket_bit: u8) -> Feature {
    (index as u32) << 3 | bucket_bit.trailing_zeros()
}

/// The counter index a feature belongs to.
pub fn feature_counter(f: Feature) -> usize {
    (f >> 3) as usize
}

/// What one execution reached.
#[derive(Debug, Default, Clone)]
pub struct Hits {
    /// Every feature the execution reached, in counter order.
    pub features: Vec<Feature>,
    /// The features never seen before this execution.
    pub fresh: Vec<Feature>,
}

impl Hits {
    /// How many features were new.
    pub fn new_count(&self) -> usize {
        self.fresh.len()
    }
}

/// All counters (software first, then the compiler's), and the features seen so far.
pub struct CounterMap {
    compiler: Option<(*mut u8, usize)>,
    /// Per counter, the bucket bits seen so far.
    seen: Vec<u8>,
    /// Counters with at least one bucket seen.
    reached: usize,
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    simd: bool,
}

impl Default for CounterMap {
    fn default() -> CounterMap {
        CounterMap::new()
    }
}

impl CounterMap {
    /// The map for this process. In a fuzz build with instrumented code, it includes the compiler's counters.
    pub fn new() -> CounterMap {
        let compiler = compiler_region();
        let total = SOFT_COUNTERS + compiler.map_or(0, |(_, n)| n);
        let mut map = CounterMap {
            compiler,
            seen: vec![0; total],
            reached: 0,
            simd: simd_available(),
        };
        map.clear();
        map
    }

    /// Whether the compiler's counters are present (a fuzz build with instrumented code).
    pub fn instrumented(&self) -> bool {
        self.compiler.is_some()
    }

    /// Counters in the map.
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    /// Never true: the software counters are always present.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Counters reached at least once.
    pub fn reached(&self) -> usize {
        self.reached
    }

    /// Zeroes every counter without recording anything (for example after start-up code ran).
    pub fn clear(&mut self) {
        for c in &SOFT {
            c.store(0, Ordering::Relaxed);
        }
        if let Some((start, len)) = self.compiler {
            // SAFETY: `start..start + len` is the counter section the instrumented modules registered: static memory
            // that lives for the whole process. Only this thread runs instrumented code while the fuzzer runs it, so
            // nothing else touches the counters during the write.
            unsafe { std::ptr::write_bytes(start, 0, len) };
        }
    }

    /// Collects the features of the execution that just ran into `hits`, zeroing the counters, and marks them seen.
    pub fn collect(&mut self, hits: &mut Hits) {
        hits.features.clear();
        hits.fresh.clear();
        for (i, c) in SOFT.iter().enumerate() {
            let v = c.load(Ordering::Relaxed);
            if v != 0 {
                c.store(0, Ordering::Relaxed);
                self.record(i, v, hits);
            }
        }
        if let Some((start, len)) = self.compiler {
            self.collect_compiler(start, len, hits);
        }
    }

    /// Zeroes the compiler's counters that are non-zero, without recording them. The engine calls it right before
    /// each target run: the engine itself calls instrumented crates (`crossdb-prims` for random numbers and hashes,
    /// `crossdb-sys` for events and the shared slot), and their counts must not be credited to the input. The scan is
    /// the same sparse one as [`CounterMap::collect`], so it costs little when few counters are set.
    pub fn discard(&mut self) {
        if let Some((start, len)) = self.compiler {
            let head = start.align_offset(8).min(len);
            let words = (len - head) / 8;
            for i in (0..head).chain(head + words * 8..len) {
                // SAFETY: `i` lies inside the registered counter section; only this thread touches it while the
                // fuzzer runs.
                unsafe { start.add(i).write(0) };
            }
            let mut w = 0;
            #[cfg(target_arch = "x86_64")]
            if self.simd {
                while w + 4 <= words {
                    let at = head + w * 8;
                    // SAFETY: the 32 bytes lie inside the section (`w + 4 <= words`) and AVX2 was detected.
                    if !unsafe { avx2::all_zero_32(start.add(at)) } {
                        // SAFETY: as above; 32 writable bytes.
                        unsafe { std::ptr::write_bytes(start.add(at), 0, 32) };
                    }
                    w += 4;
                }
            }
            while w < words {
                let at = head + w * 8;
                // SAFETY: `at..at + 8` lies inside the section and is 8-byte aligned.
                unsafe {
                    if start.add(at).cast::<u64>().read() != 0 {
                        start.add(at).cast::<u64>().write(0);
                    }
                }
                w += 1;
            }
        }
    }

    /// Like [`CounterMap::collect`], but does not mark anything seen: for checking an input without learning from it.
    pub fn peek(&mut self, hits: &mut Hits) {
        let saved_seen = self.seen.clone();
        let saved_reached = self.reached;
        self.collect(hits);
        self.seen = saved_seen;
        self.reached = saved_reached;
    }

    #[inline]
    fn record(&mut self, index: usize, count: u8, hits: &mut Hits) {
        let b = bucket(count);
        let seen = &mut self.seen[index];
        if *seen & b == 0 {
            if *seen == 0 {
                self.reached += 1;
            }
            *seen |= b;
            hits.fresh.push(feature(index, b));
        }
        hits.features.push(feature(index, b));
    }

    fn collect_compiler(&mut self, start: *mut u8, len: usize, hits: &mut Hits) {
        let base = SOFT_COUNTERS;
        // Unaligned head, aligned 8-byte words, tail.
        let head = start.align_offset(8).min(len);
        for i in 0..head {
            self.take_byte(start, i, base, hits);
        }
        let words = (len - head) / 8;
        let mut w = 0;
        #[cfg(target_arch = "x86_64")]
        if self.simd {
            while w + 4 <= words {
                let at = head + w * 8;
                // SAFETY: `at..at + 32` lies inside the registered counter section (`w + 4 <= words`); `simd` is only
                // true when the CPU has AVX2 (`simd_available`).
                let zero = unsafe { avx2::all_zero_32(start.add(at)) };
                if !zero {
                    for k in 0..4 {
                        self.take_word(start, head + (w + k) * 8, base, hits);
                    }
                }
                w += 4;
            }
        }
        while w < words {
            self.take_word(start, head + w * 8, base, hits);
            w += 1;
        }
        for i in head + words * 8..len {
            self.take_byte(start, i, base, hits);
        }
    }

    #[inline]
    fn take_word(&mut self, start: *mut u8, at: usize, base: usize, hits: &mut Hits) {
        // SAFETY: `at..at + 8` lies inside the registered counter section and is 8-byte aligned (callers step from
        // the aligned head); only this thread touches the counters while the fuzzer runs instrumented code.
        let word = unsafe { start.add(at).cast::<u64>().read() };
        if word == 0 {
            return;
        }
        // SAFETY: as above.
        unsafe { start.add(at).cast::<u64>().write(0) };
        for (k, &v) in word.to_ne_bytes().iter().enumerate() {
            if v != 0 {
                self.record(base + at + k, v, hits);
            }
        }
    }

    #[inline]
    fn take_byte(&mut self, start: *mut u8, at: usize, base: usize, hits: &mut Hits) {
        // SAFETY: `at` lies inside the registered counter section; only this thread touches it while the fuzzer runs.
        let v = unsafe { start.add(at).read() };
        if v != 0 {
            // SAFETY: as above.
            unsafe { start.add(at).write(0) };
            self.record(base + at, v, hits);
        }
    }
}

fn simd_available() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use std::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_testz_si256};

    /// Whether the 32 bytes at `p` are all zero.
    ///
    /// # Safety
    ///
    /// `p..p + 32` must be readable, and the CPU must support AVX2.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn all_zero_32(p: *const u8) -> bool {
        // SAFETY: the caller guarantees 32 readable bytes; `loadu` has no alignment requirement.
        let v = unsafe { _mm256_loadu_si256(p.cast::<__m256i>()) };
        _mm256_testz_si256(v, v) == 1
    }
}

/// Scans a plain byte slice the way the compiler map is scanned, for tests and benchmarks of the scan itself:
/// returns `(index, count)` for every non-zero byte and zeroes them. `simd` selects the AVX2 path where available.
pub fn scan_slice(counters: &mut [u8], simd: bool, out: &mut Vec<(usize, u8)>) {
    out.clear();
    let len = counters.len();
    let start = counters.as_mut_ptr();
    let head = start.align_offset(8).min(len);
    let take = |i: usize, out: &mut Vec<(usize, u8)>| {
        // SAFETY: `i < len`, inside the exclusively borrowed slice.
        let v = unsafe { start.add(i).read() };
        if v != 0 {
            // SAFETY: as above.
            unsafe { start.add(i).write(0) };
            out.push((i, v));
        }
    };
    for i in 0..head {
        take(i, out);
    }
    let words = (len - head) / 8;
    let mut w = 0;
    #[cfg(target_arch = "x86_64")]
    if simd && simd_available() {
        while w + 4 <= words {
            // SAFETY: the 32 bytes are inside the slice (`w + 4 <= words`), and AVX2 was detected.
            if !unsafe { avx2::all_zero_32(start.add(head + w * 8)) } {
                // As `collect_compiler`: only the non-zero words of a non-zero block are read byte by byte.
                for k in 0..4 {
                    let at = head + (w + k) * 8;
                    // SAFETY: `at..at + 8` is inside the slice and 8-byte aligned (stepping from the aligned head).
                    if unsafe { start.add(at).cast::<u64>().read() } != 0 {
                        for i in at..at + 8 {
                            take(i, out);
                        }
                    }
                }
            }
            w += 4;
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = simd;
    while w < words {
        let at = head + w * 8;
        // SAFETY: `at..at + 8` is inside the slice and 8-byte aligned (stepping from the aligned head).
        let word = unsafe { start.add(at).cast::<u64>().read() };
        if word != 0 {
            for i in at..at + 8 {
                take(i, out);
            }
        }
        w += 1;
    }
    for i in head + words * 8..len {
        take(i, out);
    }
}

/// The software counters are process-wide; unit tests that use them hold this lock so they run one at a time.
#[cfg(test)]
pub(crate) static SOFT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_follow_afl() {
        let expect = [
            (1, 1),
            (2, 2),
            (3, 4),
            (4, 8),
            (7, 8),
            (8, 16),
            (15, 16),
            (16, 32),
            (31, 32),
            (32, 64),
            (127, 64),
            (128, 128),
            (255, 128),
        ];
        for (count, b) in expect {
            assert_eq!(bucket(count), b, "count {count}");
        }
        assert_eq!(bucket(0), 0);
    }

    #[test]
    fn new_features_are_reported_once_per_bucket() {
        let _g = SOFT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = CounterMap::new();
        let mut hits = Hits::default();
        soft_hit(5);
        map.collect(&mut hits);
        assert_eq!(hits.new_count(), 1);
        assert_eq!(hits.features, vec![feature(5, 1)]);
        soft_hit(5);
        map.collect(&mut hits);
        assert_eq!(
            hits.new_count(),
            0,
            "the same counter and bucket again is not new"
        );
        soft_hit(5);
        soft_hit(5);
        map.collect(&mut hits);
        assert_eq!(hits.new_count(), 1, "count 2 is a new bucket");
        assert_eq!(map.reached(), 1);
        map.collect(&mut hits);
        assert!(hits.features.is_empty(), "collecting zeroed the counters");
    }

    #[test]
    fn peek_does_not_learn() {
        let _g = SOFT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = CounterMap::new();
        let mut hits = Hits::default();
        soft_hit(9);
        map.peek(&mut hits);
        assert_eq!(hits.new_count(), 1);
        soft_hit(9);
        map.collect(&mut hits);
        assert_eq!(hits.new_count(), 1);
    }

    #[test]
    fn the_scan_finds_every_nonzero_byte_on_both_paths() {
        crate::prop::check("scan finds every non-zero byte", |c| {
            let len = c.int_in(0, 3000) as usize;
            let offset = c.int_in(0, 7) as usize;
            let mut backing = vec![0u8; len + offset];
            let hits = c.list(0, 64, 8, |c| {
                (
                    c.int_in(0, len.max(1) as u64 - 1) as usize,
                    c.int_in(1, 255) as u8,
                )
            });
            let mut expect = std::collections::BTreeMap::new();
            if len > 0 {
                for &(i, v) in &hits {
                    backing[offset + i] = v;
                    expect.insert(i, v);
                }
            }
            for simd in [false, true] {
                let mut copy = backing.clone();
                let mut out = Vec::new();
                scan_slice(&mut copy[offset..], simd, &mut out);
                let got: std::collections::BTreeMap<usize, u8> = out.into_iter().collect();
                if got != expect {
                    return Err(format!(
                        "simd={simd} len={len} offset={offset}: {got:?} != {expect:?}"
                    ));
                }
                if copy.iter().any(|&b| b != 0) {
                    return Err("the scan left a non-zero byte".into());
                }
            }
            Ok(())
        });
    }
}
