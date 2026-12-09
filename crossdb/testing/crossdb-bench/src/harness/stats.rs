//! The harness's statistics (DB 9, JAM-736; proof decisions 4 and 11a).
//!
//! - [`quantile`]: the sample quantile, by linear interpolation between order statistics.
//! - [`quantile_interval`]: an exact, distribution-free confidence interval for any quantile, from order statistics.
//! - [`min_samples`]: the fewest samples for which that interval exists at a given level.
//! - [`permutation_test`]: whether one set of samples has a larger median than another by more than chance.
//!
//! **Quantile intervals.** Let `X(1) <= ... <= X(n)` be `n` independent samples of a continuous distribution and
//! `xi` its `q`-quantile. The number `B` of samples below `xi` is Binomial(n, q), so for ranks `r < s`
//! `P(X(r) <= xi < X(s)) = P(r <= B <= s - 1)`. That needs nothing about the distribution beyond continuity and
//! independence. [`quantile_interval`] picks the interval **equal-tailed**: the largest `r` with `P(B <= r - 1)` at
//! most `(1 - level) / 2`, and the smallest `s` with `P(B >= s)` at most `(1 - level) / 2`, so the coverage
//! `1 - P(B <= r - 1) - P(B >= s)` is at least `level`. For the median of 31 samples at 99% that is `[X(8), X(24)]`,
//! coverage 0.99667, the interval DB 10's format benchmark used. The tests check the coverage by simulation on
//! skewed and heavy-tailed distributions.
//!
//! **Permutation test.** Under "no change", every split of the pooled samples into groups of the original sizes is
//! equally likely, the observed split included. Counting the splits whose median difference is at least the
//! observed one, among `P` random splits plus the observed one, gives `p = (1 + count) / (1 + P)`, which is never
//! below the true probability of so large a difference under "no change" ([`permutation_test`]).

use crossdb_prims::rng::Xoshiro256StarStar;

/// `values`, sorted ascending (`f64::total_cmp`).
pub fn sorted(values: &[f64]) -> Vec<f64> {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    v
}

/// The `q`-quantile (`0 <= q <= 1`) of `sorted`, by linear interpolation between the order statistics at
/// `(n - 1) q` (Hyndman and Fan's definition 7). For `q = 0.5` this is the usual median: the middle value, or the
/// mean of the two middle values.
pub fn quantile(sorted: &[f64], q: f64) -> f64 {
    assert!(!sorted.is_empty(), "quantile of no values");
    let h = (sorted.len() - 1) as f64 * q.clamp(0.0, 1.0);
    let lo = h.floor() as usize;
    let hi = (lo + 1).min(sorted.len() - 1);
    let frac = h - lo as f64;
    // Exactly on an order statistic: that value, also when a neighbour is infinite (0 * inf would be NaN).
    if frac == 0.0 || lo == hi {
        return sorted[lo];
    }
    sorted[lo] + frac * (sorted[hi] - sorted[lo])
}

/// The cumulative probabilities `P(B <= i)` for `i` in `0..=n`, `B ~ Binomial(n, q)`, `0 < q < 1`. The probability
/// mass is computed in logarithms by the ratio of consecutive terms, so large `n` and extreme `q` do not underflow
/// before the sum.
fn binomial_cdf(n: usize, q: f64) -> Vec<f64> {
    let (lq, lp) = (q.ln(), (1.0 - q).ln());
    let mut log_pmf = n as f64 * lp;
    let mut cdf = Vec::with_capacity(n + 1);
    let mut sum = 0.0;
    for i in 0..=n {
        sum += log_pmf.exp();
        cdf.push(sum.min(1.0));
        if i < n {
            log_pmf += ((n - i) as f64).ln() - ((i + 1) as f64).ln() + lq - lp;
        }
    }
    cdf
}

/// An order-statistic confidence interval.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interval {
    pub low: f64,
    pub high: f64,
    /// The 1-based ranks of the order statistics that bound it.
    pub low_rank: usize,
    pub high_rank: usize,
    /// Its exact coverage under the assumptions of the module documentation.
    pub coverage: f64,
}

impl Interval {
    /// Whether `x` lies in the interval (ends included).
    pub fn contains(&self, x: f64) -> bool {
        self.low <= x && x <= self.high
    }
}

/// The equal-tailed interval for the `q`-quantile of the population `sorted` was drawn from, at coverage at least
/// `level` (module documentation). `None` when there are too few samples for that level ([`min_samples`]).
pub fn quantile_interval(sorted: &[f64], q: f64, level: f64) -> Option<Interval> {
    let n = sorted.len();
    if n == 0 || !(0.0 < q && q < 1.0) || !(0.0 < level && level < 1.0) {
        return None;
    }
    let tail = (1.0 - level) / 2.0;
    let cdf = binomial_cdf(n, q);
    // r: the largest rank with P(B <= r - 1) <= tail; ranks start at 1.
    let r = (1..=n).take_while(|&r| cdf[r - 1] <= tail).last()?;
    // s: the smallest rank with P(B >= s) = 1 - P(B <= s - 1) <= tail.
    let s = (1..=n).find(|&s| 1.0 - cdf[s - 1] <= tail)?;
    if r >= s {
        return None;
    }
    let coverage = cdf[s - 1] - cdf[r - 1];
    Some(Interval {
        low: sorted[r - 1],
        high: sorted[s - 1],
        low_rank: r,
        high_rank: s,
        coverage,
    })
}

/// The fewest samples for which [`quantile_interval`] gives an interval for the `q`-quantile at `level`, if one
/// up to `max` samples does. `q` and `level` must lie strictly between 0 and 1.
pub fn min_samples(q: f64, level: f64, max: usize) -> Option<usize> {
    assert!(
        q > 0.0 && q < 1.0,
        "q = {q} is not strictly between 0 and 1"
    );
    assert!(
        level > 0.0 && level < 1.0,
        "level = {level} is not strictly between 0 and 1"
    );
    let probe: Vec<f64> = (0..max).map(|i| i as f64).collect();
    (1..=max).find(|&n| quantile_interval(&probe[..n], q, level).is_some())
}

/// The median of `v`, reordering it (`select_nth_unstable_by`, linear time).
pub fn median_in_place(v: &mut [f64]) -> f64 {
    let n = v.len();
    let mid = n / 2;
    let (lower, upper, _) = v.select_nth_unstable_by(mid, f64::total_cmp);
    if n % 2 == 1 {
        *upper
    } else {
        let below = lower.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (below + *upper) / 2.0
    }
}

/// The result of a [`permutation_test`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Permutation {
    /// `median(a) - median(b)`.
    pub observed: f64,
    /// The one-sided p-value of a difference at least this large under "no change".
    pub p_value: f64,
    pub permutations: usize,
}

/// A one-sided permutation test of "the median of `a` exceeds the median of `b`" (module documentation), with
/// `permutations` random splits drawn from a generator seeded with `seed`. With `P` splits the smallest possible
/// p-value is `1 / (1 + P)`, so resolving 0.01 needs at least 99; the gate uses 9,999.
pub fn permutation_test(a: &[f64], b: &[f64], permutations: usize, seed: u64) -> Permutation {
    assert!(!a.is_empty() && !b.is_empty(), "both groups need samples");
    let (ma, mb) = (
        median_in_place(&mut a.to_vec()),
        median_in_place(&mut b.to_vec()),
    );
    let observed = ma - mb;
    if !observed.is_finite() {
        // No finite difference to test (a NaN or infinite sample): never significant.
        return Permutation {
            observed,
            p_value: 1.0,
            permutations,
        };
    }
    let mut pooled: Vec<f64> = a.iter().chain(b).copied().collect();
    let total = pooled.len();
    let mut rng = Xoshiro256StarStar::seed_from_u64(seed);
    // Equal differences count as "at least as large"; the tolerance absorbs rounding in the medians (a few ulps
    // of their magnitude), not of the difference, which can be far smaller.
    let bar = observed - ma.abs().max(mb.abs()) * 1e-12;
    let mut count = 0usize;
    for _ in 0..permutations {
        // A uniformly random choice of `a.len()` elements into the front (partial Fisher-Yates).
        for i in 0..a.len() {
            let j = i + rng.below((total - i) as u64) as usize;
            pooled.swap(i, j);
        }
        let (front, back) = pooled.split_at(a.len());
        let d = median_in_place(&mut front.to_vec()) - median_in_place(&mut back.to_vec());
        if d >= bar {
            count += 1;
        }
    }
    Permutation {
        observed,
        p_value: (1 + count) as f64 / (1 + permutations) as f64,
        permutations,
    }
}

/// The exact one-sided Wilcoxon-Mann-Whitney rank-sum test of "`a` tends to be larger than `b`" (Mann and Whitney,
/// "On a test of whether one of two random variables is stochastically larger than the other", Annals of
/// Mathematical Statistics 18(1), 1947). The statistic is the sum of `a`'s ranks in the pooled sample, ties taking
/// their mid-rank; the p-value is the share of all C(n + m, n) ways to choose `n` of the pooled ranks whose sum is at
/// least the observed one, counted exactly by dynamic programming over the doubled ranks (so mid-ranks stay whole).
/// Returns `None` when a group is empty or the pooled sample is above 50 values.
pub fn rank_sum_p(a: &[f64], b: &[f64]) -> Option<f64> {
    let (n, total) = (a.len(), a.len() + b.len());
    if a.is_empty() || b.is_empty() || total > 50 {
        return None;
    }
    let mut pooled: Vec<(f64, bool)> = a
        .iter()
        .map(|&x| (x, true))
        .chain(b.iter().map(|&x| (x, false)))
        .collect();
    pooled.sort_by(|x, y| x.0.total_cmp(&y.0));
    // Doubled mid-ranks: a run of ties at 1-based positions i..=j gets i + j.
    let mut doubled = vec![0usize; total];
    let mut i = 0;
    while i < total {
        let mut j = i;
        // Ties by value (`==`), so -0.0 and 0.0 tie, as the brute-force check in the tests counts them.
        while j + 1 < total && pooled[j + 1].0 == pooled[i].0 {
            j += 1;
        }
        for d in &mut doubled[i..=j] {
            *d = (i + 1) + (j + 1);
        }
        i = j + 1;
    }
    let observed: usize = (0..total)
        .filter(|&k| pooled[k].1)
        .map(|k| doubled[k])
        .sum();
    // ways[k][s]: subsets of k of the ranks seen so far with doubled sum s. Every count is at most C(50, 25), about
    // 1.3e14, below 2^53, so the f64 counts are exact integers.
    let max: usize = doubled.iter().sum();
    let mut ways = vec![vec![0f64; max + 1]; n + 1];
    ways[0][0] = 1.0;
    for &r in &doubled {
        for k in (1..=n).rev() {
            for s in (r..=max).rev() {
                ways[k][s] += ways[k - 1][s - r];
            }
        }
    }
    let all: f64 = ways[n].iter().sum();
    let tail: f64 = ways[n][observed..].iter().sum();
    Some(tail / all)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rank-sum p-value by listing every split (the definition), for checking the counting.
    fn rank_sum_brute(a: &[f64], b: &[f64]) -> f64 {
        let pooled: Vec<f64> = a.iter().chain(b).copied().collect();
        let rank = |x: f64| {
            let below = pooled.iter().filter(|&&y| y < x).count() as f64;
            let equal = pooled.iter().filter(|&&y| y == x).count() as f64;
            below + (equal + 1.0) / 2.0
        };
        let observed: f64 = a.iter().map(|&x| rank(x)).sum();
        let (n, total) = (a.len(), pooled.len());
        let (mut hit, mut all) = (0u64, 0u64);
        for mask in 0u32..(1 << total) {
            if mask.count_ones() as usize != n {
                continue;
            }
            all += 1;
            let s: f64 = (0..total)
                .filter(|i| mask >> i & 1 == 1)
                .map(|i| rank(pooled[i]))
                .sum();
            if s >= observed - 1e-9 {
                hit += 1;
            }
        }
        hit as f64 / all as f64
    }

    #[test]
    fn the_rank_sum_test_matches_its_definition_and_the_published_extremes() {
        // Full separation, 5 against 5: only 1 of C(10, 5) = 252 splits is as extreme.
        let low = [1.0, 2.0, 3.0, 4.0, 5.0];
        let high = [6.0, 7.0, 8.0, 9.0, 10.0];
        assert!((rank_sum_p(&high, &low).unwrap() - 1.0 / 252.0).abs() < 1e-12);
        // One swap: 2 of 252.
        let swapped = [5.0, 7.0, 8.0, 9.0, 10.0];
        let rest = [1.0, 2.0, 3.0, 4.0, 6.0];
        assert!((rank_sum_p(&swapped, &rest).unwrap() - 2.0 / 252.0).abs() < 1e-12);
        // Full separation, 9 against 9: 1 of C(18, 9) = 48,620.
        let lo: Vec<f64> = (0..9).map(f64::from).collect();
        let hi: Vec<f64> = (9..18).map(f64::from).collect();
        assert!((rank_sum_p(&hi, &lo).unwrap() - 1.0 / 48_620.0).abs() < 1e-15);
        assert_eq!(rank_sum_p(&[], &lo), None);
        // Random groups with many ties, against the definition.
        let mut rng = crossdb_prims::rng::SplitMix64::new(11);
        for _ in 0..200 {
            let n = 1 + (rng.next_u64() % 7) as usize;
            let m = 1 + (rng.next_u64() % 7) as usize;
            let a: Vec<f64> = (0..n).map(|_| (rng.next_u64() % 5) as f64).collect();
            let b: Vec<f64> = (0..m).map(|_| (rng.next_u64() % 5) as f64).collect();
            let fast = rank_sum_p(&a, &b).unwrap();
            let slow = rank_sum_brute(&a, &b);
            assert!((fast - slow).abs() < 1e-12, "{a:?} {b:?}: {fast} != {slow}");
        }
    }

    /// Uniform in (0, 1), never 0.
    fn uniform(rng: &mut Xoshiro256StarStar) -> f64 {
        ((rng.next_u64() >> 11) as f64 + 0.5) * (1.0 / (1u64 << 53) as f64)
    }

    /// Standard normal, by Box-Muller.
    fn normal(rng: &mut Xoshiro256StarStar) -> f64 {
        let (u, v) = (uniform(rng), uniform(rng));
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }

    /// The three test populations, each with its exact quantile function.
    struct Population {
        name: &'static str,
        draw: fn(&mut Xoshiro256StarStar) -> f64,
        quantile: fn(f64) -> f64,
    }

    /// z with Phi(z) = 0.99, for the log-normal's 99th percentile.
    const Z99: f64 = 2.326_347_874_040_841;

    const POPULATIONS: [Population; 3] = [
        Population {
            name: "exponential",
            draw: |r| -uniform(r).ln(),
            quantile: |q| -(1.0 - q).ln(),
        },
        Population {
            name: "log-normal (sigma 1)",
            draw: |r| normal(r).exp(),
            quantile: |q| if q == 0.5 { 1.0 } else { Z99.exp() },
        },
        Population {
            name: "Pareto (alpha 1.5, infinite variance)",
            draw: |r| uniform(r).powf(-1.0 / 1.5),
            quantile: |q| (1.0 - q).powf(-1.0 / 1.5),
        },
    ];

    #[test]
    fn quantiles_interpolate_between_order_statistics() {
        assert_eq!(quantile(&[1.0, 2.0, 3.0], 0.5), 2.0);
        assert_eq!(quantile(&[1.0, 2.0, 3.0, 4.0], 0.5), 2.5);
        assert_eq!(quantile(&[5.0], 0.99), 5.0);
        assert_eq!(quantile(&[0.0, 10.0], 0.25), 2.5);
    }

    #[test]
    fn the_binomial_cdf_is_exact_for_small_n() {
        let c = binomial_cdf(4, 0.5);
        let want = [1.0, 5.0, 11.0, 15.0, 16.0].map(|x| x / 16.0);
        for (got, want) in c.iter().zip(want) {
            assert!((got - want).abs() < 1e-12, "{c:?}");
        }
        let big = binomial_cdf(100_000, 0.99);
        assert!((big[100_000] - 1.0).abs() < 1e-9, "{}", big[100_000]);
    }

    #[test]
    fn median_intervals_match_db10s() {
        // n = 31: [X(8), X(24)], coverage 1 - 2 P(B <= 7) = 0.99667 (DB 10's `median_interval`).
        let d: Vec<f64> = (0..31).map(f64::from).collect();
        let i = quantile_interval(&d, 0.5, 0.99).unwrap();
        assert_eq!((i.low_rank, i.high_rank), (8, 24));
        assert_eq!((i.low, i.high), (7.0, 23.0));
        assert!((i.coverage - 0.99667).abs() < 1e-5, "{}", i.coverage);
        // n = 11: only (min, max), coverage 1 - 2/2048.
        let d: Vec<f64> = (0..11).map(f64::from).collect();
        let i = quantile_interval(&d, 0.5, 0.99).unwrap();
        assert_eq!((i.low_rank, i.high_rank), (1, 11));
        assert!((i.coverage - (1.0 - 2.0 / 2048.0)).abs() < 1e-12);
        // n = 7: even (min, max) covers only 1 - 2/128 < 99%.
        assert!(quantile_interval(&d[..7], 0.5, 0.99).is_none());
    }

    #[test]
    fn p99_needs_528_samples_at_99_percent() {
        // The upper bound needs P(B = n) = 0.99^n <= 0.005: 0.99^527 = 0.00501, 0.99^528 = 0.00496.
        assert_eq!(min_samples(0.99, 0.99, 1 << 12), Some(528));
        // The median: (min, max) of 8 covers 1 - 2/256 = 0.9922; of 7, 1 - 2/128 = 0.9844.
        assert_eq!(min_samples(0.5, 0.99, 1 << 12), Some(8));
        assert_eq!(min_samples(0.999, 0.99, 100), None);
        let d: Vec<f64> = (0..528).map(f64::from).collect();
        let i = quantile_interval(&d, 0.99, 0.99).unwrap();
        assert_eq!(i.high_rank, 528);
        assert!(i.coverage >= 0.99);
    }

    /// The interval's actual coverage, by simulation: `trials` samples of `n` from `pop`, counting how often the
    /// interval holds the true quantile.
    fn simulated_coverage(pop: &Population, q: f64, n: usize, trials: usize, seed: u64) -> f64 {
        let mut rng = Xoshiro256StarStar::seed_from_u64(seed);
        let truth = (pop.quantile)(q);
        let mut hits = 0;
        let mut v = vec![0.0; n];
        for _ in 0..trials {
            for x in v.iter_mut() {
                *x = (pop.draw)(&mut rng);
            }
            v.sort_by(f64::total_cmp);
            if quantile_interval(&v, q, 0.99).unwrap().contains(truth) {
                hits += 1;
            }
        }
        hits as f64 / trials as f64
    }

    #[test]
    fn intervals_cover_the_true_quantile_on_skewed_and_heavy_tailed_populations() {
        // Exact coverage is at least 0.99 (0.99667 for the median of 31). 4,000 trials have a standard error of
        // about 0.0016 near 0.99, so 0.985 is more than three standard errors below.
        for pop in &POPULATIONS {
            let median = simulated_coverage(pop, 0.5, 31, 4000, 1);
            let p99 = simulated_coverage(pop, 0.99, 600, 4000, 2);
            assert!(median >= 0.985, "{}: median coverage {median}", pop.name);
            assert!(p99 >= 0.985, "{}: p99 coverage {p99}", pop.name);
        }
    }

    /// Benchmark-like samples: a base time with 2% log-normal noise, scaled by `factor`.
    fn timings(rng: &mut Xoshiro256StarStar, n: usize, factor: f64) -> Vec<f64> {
        (0..n)
            .map(|_| 100.0 * factor * (0.02 * normal(rng)).exp())
            .collect()
    }

    #[test]
    fn the_permutation_test_rarely_flags_no_change() {
        // Tonight 31 rounds against 3 baseline runs of 31; alpha 0.01. 400 trials: the false-alarm rate should be
        // at most 0.01 (standard error 0.005), so 0.025 is three standard errors above.
        let mut rng = Xoshiro256StarStar::seed_from_u64(3);
        let trials = 400;
        let mut alarms = 0;
        for t in 0..trials {
            let a = timings(&mut rng, 31, 1.0);
            let b = timings(&mut rng, 93, 1.0);
            if permutation_test(&a, &b, 999, t).p_value <= 0.01 {
                alarms += 1;
            }
        }
        let rate = alarms as f64 / trials as f64;
        assert!(rate <= 0.025, "false-alarm rate {rate}");
    }

    #[test]
    fn the_permutation_test_flags_a_ten_percent_slowdown() {
        let mut rng = Xoshiro256StarStar::seed_from_u64(4);
        for t in 0..50 {
            let a = timings(&mut rng, 31, 1.10);
            let b = timings(&mut rng, 93, 1.0);
            let p = permutation_test(&a, &b, 999, t);
            assert!(p.p_value <= 0.01, "trial {t}: {p:?}");
            assert!((p.observed / 100.0 - 0.10).abs() < 0.03, "{p:?}");
        }
        // A speed-up is not "slower".
        let a = timings(&mut rng, 31, 0.9);
        let b = timings(&mut rng, 93, 1.0);
        assert!(permutation_test(&a, &b, 999, 9).p_value > 0.5);
    }

    #[test]
    fn the_smallest_p_value_is_one_over_one_plus_the_permutations() {
        let a = [10.0; 5];
        let b = [1.0; 5];
        let p = permutation_test(&a, &b, 99, 1);
        assert!(p.p_value >= 0.01 - 1e-12);
    }

    #[test]
    fn edge_values_do_not_make_nan_or_false_significance() {
        // On an order statistic next to an infinity, the quantile is that statistic.
        assert_eq!(quantile(&[1.0, f64::INFINITY], 0.0), 1.0);
        assert_eq!(quantile(&[f64::INFINITY], 0.5), f64::INFINITY);
        // A NaN difference is never significant.
        let p = permutation_test(&[f64::NAN, 1.0], &[1.0, 1.0], 99, 1);
        assert_eq!(p.p_value, 1.0);
        // -0.0 and 0.0 tie in the rank-sum test: the same p as all zeros.
        assert_eq!(
            rank_sum_p(&[-0.0, 1.0], &[0.0, 1.0]),
            rank_sum_p(&[0.0, 1.0], &[0.0, 1.0])
        );
    }
}
