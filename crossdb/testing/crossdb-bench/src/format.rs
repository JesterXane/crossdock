//! Benchmarks of the format framing (DB 10, JAM-737; CLAUDE.md rule 17).
//!
//! The hot path is the header check every page read runs: [`PagePrefix::read`] (the prefix fields and the CRC32C
//! of the page) and the dispatch from the page version to its decoder. The target (proof decision 14): the check
//! costs no measurable time beyond the CRC32C of the same bytes, at page sizes from 4 KiB to 64 KiB.
//!
//! Cases, per page size, all on the same sealed page:
//!
//! - `crc32c only` (the limit): the CRC32C of the bytes the check covers, `page[8..len]`;
//! - `check + match`: [`PagePrefix::read`], then a `match` on the version that calls the version's decoder;
//! - `reference check + match`: the same through [`PagePrefix::read_reference`], the field-by-field reader that
//!   [`PagePrefix::read`]'s fused fast path replaced (the Invent step: both run in the same pass);
//! - `check + table`: [`PagePrefix::read`], then [`VersionTable::decode`];
//! - `check + match + counter`: `check + match` and a [`format::count`] of the read.
//!
//! and once: `counter` alone, one [`format::count`].
//!
//! The decoder is the same stub in every case (it reads the page type), so the cases differ only by the framing.
//!
//! **Statistics.** The cases run interleaved in rounds ([`crate::prims::run`]), so round `k` of every case ran in
//! the same pass. For each check case, [`overhead`] takes the per-round differences `check_k - crc_k` and gives
//! their median and a distribution-free confidence interval for that median: with `n` differences sorted, the
//! interval `[d_(j), d_(n+1-j)]` misses the median only if at least `n + 1 - j` of the `n` differences fall on
//! one side of it, which has probability `2 * P(Binomial(n, 1/2) <= j - 1)` when the differences are independent
//! with a continuous distribution. [`overhead`] picks the largest `j` that keeps that at or below 1%. The target
//! holds at a page size if the interval contains zero.

use std::hint::black_box;

use crossdb_prims::crc32c;
use crossdb_prims::format::{
    self, Checksum, Event, FormatError, FormatKey, PagePrefix, VersionTable,
};

use crate::prims::{Case, Sample};

/// The page sizes of the format benchmark.
pub const PAGE_SIZES: [(&str, usize); 5] = [
    ("4KiB", 4 << 10),
    ("8KiB", 8 << 10),
    ("16KiB", 16 << 10),
    ("32KiB", 32 << 10),
    ("64KiB", 64 << 10),
];

/// The stub decoder: reads the page type.
fn decode_v1(bytes: &[u8], _base: u64) -> Result<u16, FormatError> {
    Ok(u16::from_le_bytes([bytes[8], bytes[9]]))
}

static TABLE: VersionTable<u16> = VersionTable {
    field: "page version",
    decoders: &[decode_v1],
};

const KEY: FormatKey = FormatKey::of("seq-pack");

fn check_match(page: &[u8]) -> Result<u16, FormatError> {
    let prefix = PagePrefix::read(page, Checksum::Crc32c, 0)?;
    match prefix.version {
        1 => decode_v1(page, 0),
        _ => TABLE.decode(prefix.version, page, 0, 10),
    }
}

/// `check + match` through the reference reader (the DB 10 code before the fused fast path).
fn check_reference_match(page: &[u8]) -> Result<u16, FormatError> {
    let prefix = PagePrefix::read_reference(page, Checksum::Crc32c, 0)?;
    match prefix.version {
        1 => decode_v1(page, 0),
        _ => TABLE.decode(prefix.version, page, 0, 10),
    }
}

fn check_table(page: &[u8]) -> Result<u16, FormatError> {
    let prefix = PagePrefix::read(page, Checksum::Crc32c, 0)?;
    TABLE.decode(prefix.version, page, 0, 10)
}

/// A sealed page of `len` bytes with seeded contents.
pub fn sealed_page(len: usize) -> Vec<u8> {
    let mut page = vec![0u8; len];
    let mut rng = crossdb_prims::rng::SplitMix64::new(len as u64);
    for chunk in page[format::PAGE_PREFIX_LEN..].chunks_mut(8) {
        let v = rng.next_u64().to_le_bytes();
        chunk.copy_from_slice(&v[..chunk.len()]);
    }
    PagePrefix {
        page_type: 7,
        version: 1,
        len: len as u32,
    }
    .write(&mut page, Checksum::Crc32c);
    page
}

/// The cases described in the module documentation.
pub fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    let hw = if crc32c::hardware_available() {
        "hw"
    } else {
        "scalar"
    };
    for &(size, len) in &PAGE_SIZES {
        let page = std::sync::Arc::new(sealed_page(len));
        let p = page.clone();
        cases.push(Case::new(
            "format",
            "crc32c only",
            hw,
            size,
            1,
            len,
            move || {
                black_box(crc32c::crc32c(black_box(&p[8..])));
            },
        ));
        let p = page.clone();
        cases.push(Case::new(
            "format",
            "check + match",
            hw,
            size,
            1,
            len,
            move || {
                black_box(check_match(black_box(&p)).unwrap());
            },
        ));
        let p = page.clone();
        cases.push(Case::new(
            "format",
            "reference check + match",
            hw,
            size,
            1,
            len,
            move || {
                black_box(check_reference_match(black_box(&p)).unwrap());
            },
        ));
        let p = page.clone();
        cases.push(Case::new(
            "format",
            "check + table",
            hw,
            size,
            1,
            len,
            move || {
                black_box(check_table(black_box(&p)).unwrap());
            },
        ));
        let p = page.clone();
        cases.push(Case::new(
            "format",
            "check + match + counter",
            hw,
            size,
            1,
            len,
            move || {
                let v = black_box(check_match(black_box(&p)).unwrap());
                format::count(KEY, 1, Event::Read);
                black_box(v);
            },
        ));
    }
    cases.push(Case::new("format", "counter", "-", "-", 1, 0, || {
        format::count(black_box(KEY), 1, Event::Read);
    }));
    cases
}

/// The overhead of one case over another, per operation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Overhead {
    /// The median of the per-round differences, in nanoseconds.
    pub median_ns: f64,
    /// The confidence interval of that median, in nanoseconds.
    pub low_ns: f64,
    pub high_ns: f64,
    /// The interval's coverage (at least 0.99 when there are enough rounds; see [`overhead`]).
    pub coverage: f64,
}

impl Overhead {
    /// Whether the interval contains zero: no measurable overhead at this coverage.
    pub fn within_noise(&self) -> bool {
        self.low_ns <= 0.0 && 0.0 <= self.high_ns
    }
}

/// `P(Binomial(n, 1/2) <= k)`.
fn binomial_cdf_half(n: usize, k: usize) -> f64 {
    let mut term = 0.5f64.powi(n as i32); // C(n, 0) / 2^n
    let mut sum = term;
    for i in 1..=k.min(n) {
        term *= (n + 1 - i) as f64 / i as f64;
        sum += term;
    }
    sum
}

/// The order-statistic interval of the module documentation, for the median of `diffs` at coverage of at least
/// `level`. With too few values for `level`, it is the whole range and its actual coverage.
pub fn median_interval(diffs: &[f64], level: f64) -> (f64, f64, f64) {
    let mut d = diffs.to_vec();
    d.sort_by(f64::total_cmp);
    let n = d.len();
    let mut j = 1;
    while j < n.div_ceil(2) && 1.0 - 2.0 * binomial_cdf_half(n, j) >= level {
        j += 1;
    }
    let coverage = 1.0 - 2.0 * binomial_cdf_half(n, j - 1);
    (d[j - 1], d[n - j], coverage)
}

/// The overhead of `case` over `baseline`, from their per-round samples.
pub fn overhead(case: &Sample, baseline: &Sample) -> Overhead {
    let diffs: Vec<f64> = case
        .samples
        .iter()
        .zip(&baseline.samples)
        .map(|(a, b)| a - b)
        .collect();
    let mut sorted = diffs.clone();
    sorted.sort_by(f64::total_cmp);
    let (low_ns, high_ns, coverage) = median_interval(&diffs, 0.99);
    Overhead {
        median_ns: sorted[sorted.len() / 2],
        low_ns,
        high_ns,
        coverage,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_check_case_accepts_its_page() {
        for &(_, len) in &PAGE_SIZES {
            let page = sealed_page(len);
            assert_eq!(check_match(&page), Ok(7));
            assert_eq!(check_table(&page), Ok(7));
            assert_eq!(check_reference_match(&page), Ok(7));
        }
    }

    #[test]
    fn the_binomial_cdf_is_exact_for_small_n() {
        assert_eq!(binomial_cdf_half(1, 0), 0.5);
        assert_eq!(binomial_cdf_half(4, 1), 5.0 / 16.0);
        assert!((binomial_cdf_half(11, 11) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn the_interval_has_the_coverage_it_reports() {
        // n = 11: only (min, max) reaches 99% (1 - 2/2048 = 0.99902); the next pair gives 1 - 24/2048 = 0.98828.
        let d: Vec<f64> = (0..11).map(f64::from).collect();
        let (lo, hi, c) = median_interval(&d, 0.99);
        assert_eq!((lo, hi), (0.0, 10.0));
        assert!((c - (1.0 - 2.0 / 2048.0)).abs() < 1e-12);
        // n = 31: j = 8 gives 1 - 2 * P(B <= 7) = 0.99667, and j = 9 gives 0.98933.
        let d: Vec<f64> = (0..31).map(f64::from).collect();
        let (lo, hi, c) = median_interval(&d, 0.99);
        assert_eq!((lo, hi), (7.0, 23.0));
        assert!((c - 0.99667).abs() < 1e-5, "{c}");
    }

    #[test]
    fn overhead_is_within_noise_only_when_the_interval_holds_zero() {
        let s = |v: Vec<f64>| Sample {
            group: "g",
            name: String::new(),
            tier: "t",
            size: "s",
            elements: 1,
            bytes: 1,
            median_ns: 0.0,
            min_ns: 0.0,
            samples: v,
        };
        let base = s(vec![10.0; 31]);
        let same = s((0..31).map(|i| 10.0 + f64::from(i % 3) - 1.0).collect());
        assert!(overhead(&same, &base).within_noise());
        let slower = s(vec![12.0; 31]);
        let o = overhead(&slower, &base);
        assert!(!o.within_noise());
        assert_eq!(o.median_ns, 2.0);
    }
}
