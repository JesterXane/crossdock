//! The regression gate's comparison: one run against the trailing baseline of its machine class (DB 9, JAM-736;
//! proof decisions 10 and 11).
//!
//! **Baseline.** For each benchmark, the last `window` (default 7) *accepted* earlier runs of the same class, newest
//! first by `unix_s`. A run is accepted for a benchmark when it measured it, it is neither noisy nor planted, and its
//! verdict for it is not `regression` — or it is, and the accepts ledger says `accepted` or `not-a-regression`. An
//! `accepted` decision also restarts the window: older runs are left out, because the slowdown was intended.
//! Fewer than `min_runs` (3) accepted runs gives `no-baseline`.
//!
//! **Verdict.** The baseline's samples are pooled. `change` is the run's median over the pooled median, minus 1.
//! - `regression`: `change` > the threshold (default 5%, settable per benchmark) **and** a one-sided permutation
//!   test of "the run's median exceeds the baseline's" ([`stats::permutation_test`], 9,999 permutations) gives
//!   p ≤ 0.01;
//! - `watch`: `change` > the threshold, not significant;
//! - `faster`: `change` < −threshold and the opposite test gives p ≤ 0.01;
//! - `pass`: otherwise. A noisy run gets `noisy` for every benchmark and is not tested.
//!
//! The permutation seed is the run's seed mixed with the XXH64 of the benchmark's name, so a comparison is
//! reproducible from the files alone.

use std::collections::BTreeMap;

use crossdb_bench_format::{Accepts, BenchRecord, RunFile, VerdictRecord};
use crossdb_prims::xxhash::xxh64;

use crate::harness::stats;

/// The comparison's settings (module documentation).
#[derive(Debug, Clone)]
pub struct CompareConfig {
    pub window: usize,
    pub min_runs: usize,
    pub threshold: f64,
    /// Per-benchmark thresholds, by `suite/name`.
    pub thresholds: BTreeMap<String, f64>,
    pub alpha: f64,
    pub permutations: usize,
}

impl Default for CompareConfig {
    fn default() -> Self {
        CompareConfig {
            window: 7,
            min_runs: 3,
            threshold: 0.05,
            thresholds: BTreeMap::new(),
            alpha: 0.01,
            permutations: 9_999,
        }
    }
}

impl CompareConfig {
    pub fn threshold_for(&self, name: &str) -> f64 {
        self.thresholds.get(name).copied().unwrap_or(self.threshold)
    }
}

/// Whether `run` counts as an accepted baseline run for `name`, and whether it restarts the window.
fn accepted(run: &RunFile, name: &str, accepts: &Accepts) -> (bool, bool) {
    let measured = run
        .bench(name)
        .is_some_and(|b| b.refused.is_none() && !b.samples.is_empty());
    if !measured || run.run.noisy.is_some() || run.run.plant.is_some() {
        return (false, false);
    }
    let decision = accepts.decision(&run.run.id, name);
    let flagged = run
        .verdicts
        .iter()
        .any(|v| v.name == name && v.result == "regression");
    match (flagged, decision) {
        (false, _) => (true, false),
        (true, Some("not-a-regression")) => (true, false),
        (true, Some("accepted")) => (true, true),
        (true, _) => (false, false),
    }
}

/// The baseline runs of `name` for `current`: newest first, at most `window`.
pub fn baseline<'a>(
    current: &RunFile,
    history: &'a [RunFile],
    name: &str,
    accepts: &Accepts,
    window: usize,
) -> Vec<&'a RunFile> {
    let mut earlier: Vec<&RunFile> = history
        .iter()
        .filter(|r| r.machine.class == current.machine.class && r.run.id != current.run.id)
        .filter(|r| (r.run.unix_s, &r.run.id) < (current.run.unix_s, &current.run.id))
        .collect();
    earlier.sort_by(|a, b| (b.run.unix_s, &b.run.id).cmp(&(a.run.unix_s, &a.run.id)));
    let mut out = Vec::new();
    for r in earlier {
        if out.len() == window {
            break;
        }
        let (ok, restart) = accepted(r, name, accepts);
        if ok {
            out.push(r);
        }
        if restart {
            break;
        }
    }
    out
}

fn verdict(name: &str, result: &str, runs: usize, threshold: f64) -> VerdictRecord {
    VerdictRecord {
        name: name.to_string(),
        result: result.to_string(),
        baseline_runs: runs as u64,
        baseline_median_ns: None,
        change: None,
        p_value: None,
        threshold,
    }
}

/// The verdict of one benchmark of `current` (module documentation).
pub fn judge(
    current: &RunFile,
    bench: &BenchRecord,
    history: &[RunFile],
    accepts: &Accepts,
    cfg: &CompareConfig,
) -> VerdictRecord {
    let name = bench.name.as_str();
    let threshold = cfg.threshold_for(name);
    let runs = baseline(current, history, name, accepts, cfg.window);
    if current.run.noisy.is_some() {
        return verdict(name, "noisy", runs.len(), threshold);
    }
    if runs.len() < cfg.min_runs || bench.samples.is_empty() {
        return verdict(name, "no-baseline", runs.len(), threshold);
    }
    let pooled: Vec<f64> = runs
        .iter()
        .filter_map(|r| r.bench(name))
        .flat_map(|b| b.samples.iter().copied())
        .collect();
    let base = stats::median_in_place(&mut pooled.clone());
    let now = stats::median_in_place(&mut bench.samples.clone());
    let change = now / base - 1.0;
    let seed = current.run.seed ^ xxh64(name.as_bytes(), 0);
    let mut v = verdict(name, "pass", runs.len(), threshold);
    v.baseline_median_ns = Some(base);
    v.change = Some(change);
    if change > threshold {
        let p = stats::permutation_test(&bench.samples, &pooled, cfg.permutations, seed).p_value;
        v.p_value = Some(p);
        v.result = if p <= cfg.alpha {
            "regression"
        } else {
            "watch"
        }
        .to_string();
    } else if change < -threshold {
        let p = stats::permutation_test(&pooled, &bench.samples, cfg.permutations, seed).p_value;
        v.p_value = Some(p);
        if p <= cfg.alpha {
            v.result = "faster".to_string();
        }
    }
    v
}

/// The verdicts of every measured benchmark of `current`, in run order. Refused benchmarks get none.
pub fn compare(
    current: &RunFile,
    history: &[RunFile],
    accepts: &Accepts,
    cfg: &CompareConfig,
) -> Vec<VerdictRecord> {
    current
        .benches
        .iter()
        .filter(|b| b.refused.is_none())
        .map(|b| judge(current, b, history, accepts, cfg))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_bench_format::{Accept, example_run};
    use crossdb_prims::rng::Xoshiro256StarStar;

    /// A run of one throughput benchmark `s/b` whose 528 samples are lognormal-ish noise (2% spread) around `median`.
    fn run(id: &str, unix_s: u64, median: f64, seed: u64) -> RunFile {
        let mut r = example_run();
        r.run.id = id.to_string();
        r.run.unix_s = unix_s;
        r.run.seed = seed;
        r.run.plant = None;
        r.run.noisy = None;
        r.verdicts.clear();
        let mut rng = Xoshiro256StarStar::seed_from_u64(seed);
        let mut b = r.benches[0].clone();
        b.name = "s/b".into();
        b.samples = (0..528)
            .map(|_| {
                let u = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
                median * (1.0 + 0.02 * (u - 0.5) * 2.0)
            })
            .collect();
        r.benches = vec![b];
        r
    }

    fn history(n: usize, median: f64) -> Vec<RunFile> {
        (0..n)
            .map(|i| run(&format!("h{i}"), 1000 + i as u64, median, 100 + i as u64))
            .collect()
    }

    fn quick() -> CompareConfig {
        CompareConfig {
            permutations: 999,
            ..CompareConfig::default()
        }
    }

    fn one(current: &RunFile, h: &[RunFile], accepts: &Accepts) -> VerdictRecord {
        compare(current, h, accepts, &quick()).remove(0)
    }

    #[test]
    fn a_planted_ten_percent_slowdown_is_a_regression_and_noise_is_not() {
        let h = history(7, 100.0);
        let slow = one(&run("now", 9999, 110.0, 7), &h, &Accepts::default());
        assert_eq!(slow.result, "regression", "{slow:?}");
        assert!((0.08..0.12).contains(&slow.change.unwrap()), "{slow:?}");
        assert!(slow.p_value.unwrap() <= 0.01);
        assert_eq!(slow.baseline_runs, 7);
        let same = one(&run("now", 9999, 100.5, 8), &h, &Accepts::default());
        assert_eq!(same.result, "pass", "{same:?}");
        let fast = one(&run("now", 9999, 85.0, 9), &h, &Accepts::default());
        assert_eq!(fast.result, "faster", "{fast:?}");
    }

    #[test]
    fn a_large_but_insignificant_change_is_watched() {
        // A short, noisy run (31 samples spread ±50%) whose median is 6% above a baseline as noisy: larger than
        // the threshold, but well inside what 31 such samples vary by.
        let wide = |r: &mut RunFile, median: f64, n: usize, seed: u64| {
            let mut rng = Xoshiro256StarStar::seed_from_u64(seed);
            r.benches[0].samples = (0..n)
                .map(|_| {
                    let u = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
                    median * (1.0 + (u - 0.5))
                })
                .collect();
        };
        let mut h = history(3, 100.0);
        for (i, r) in h.iter_mut().enumerate() {
            wide(r, 100.0, 31, 40 + i as u64);
        }
        let mut now = run("now", 9999, 100.0, 1);
        wide(&mut now, 100.0, 31, 2);
        let base = {
            let mut pooled: Vec<f64> = h
                .iter()
                .flat_map(|r| r.benches[0].samples.clone())
                .collect();
            stats::median_in_place(&mut pooled)
        };
        let m = stats::median_in_place(&mut now.benches[0].samples.clone());
        let scale = base * 1.06 / m;
        for s in &mut now.benches[0].samples {
            *s *= scale;
        }
        let v = one(&now, &h, &Accepts::default());
        assert!((v.change.unwrap() - 0.06).abs() < 1e-9, "{v:?}");
        assert_eq!(v.result, "watch", "{v:?}");
    }

    #[test]
    fn too_few_runs_noisy_runs_and_planted_runs_are_handled() {
        let h = history(2, 100.0);
        assert_eq!(
            one(&run("now", 9999, 120.0, 1), &h, &Accepts::default()).result,
            "no-baseline"
        );
        let mut h = history(7, 100.0);
        for r in &mut h[4..] {
            r.run.plant = Some("s/b=10".into());
        }
        let v = one(&run("now", 9999, 100.0, 1), &h, &Accepts::default());
        assert_eq!(v.baseline_runs, 4, "planted runs never enter the baseline");
        let mut noisy = run("now", 9999, 150.0, 1);
        noisy.run.noisy = Some("busy".into());
        assert_eq!(one(&noisy, &h, &Accepts::default()).result, "noisy");
    }

    #[test]
    fn flagged_runs_leave_the_baseline_unless_accepted_and_acceptance_restarts_it() {
        let mut h = history(8, 100.0);
        // h7, the newest, ran 20% slower and was flagged.
        h[7] = run("h7", 1007, 120.0, 77);
        h[7].verdicts = vec![VerdictRecord {
            result: "regression".into(),
            ..verdict("s/b", "regression", 7, 0.05)
        }];
        let now = run("now", 9999, 120.0, 1);
        let v = one(&now, &h, &Accepts::default());
        assert_eq!(v.result, "regression", "the flagged run is left out: {v:?}");
        assert_eq!(v.baseline_runs, 7);

        let mut accepts = Accepts::default();
        accepts.entries.push(Accept {
            run: "h7".into(),
            name: "s/b".into(),
            ticket: "JAM-1".into(),
            decision: "accepted".into(),
        });
        let mut h2 = h.clone();
        h2.push(run("h8", 1008, 120.0, 88));
        h2.push(run("h9", 1009, 120.0, 99));
        let v = one(&now, &h2, &accepts);
        assert_eq!(
            v.baseline_runs, 3,
            "the window restarts at the accepted run: {v:?}"
        );
        assert_eq!(v.result, "pass", "{v:?}");

        accepts.entries[0].decision = "not-a-regression".into();
        let v = one(&now, &h, &accepts);
        assert_eq!(v.baseline_runs, 7);
    }

    #[test]
    fn other_classes_and_later_runs_are_ignored() {
        let mut h = history(7, 100.0);
        h[0].machine.class = "other".into();
        h[1].run.unix_s = 10_000;
        let v = one(&run("now", 9999, 100.0, 1), &h, &Accepts::default());
        assert_eq!(v.baseline_runs, 5);
    }
}
