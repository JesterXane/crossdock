//! The Entropic power schedule: which corpus input to mutate next (DB 6, JAM-733).
//!
//! Entropic (Böhme, Manès and Cha, "Boosting Fuzzer Efficiency: An Information Theoretic Perspective", ESEC/FSE 2020)
//! gives each input an energy: an estimate of how much fuzzing it reveals about *globally rare* features. This is a
//! from-scratch reimplementation of the algorithm as LLVM libFuzzer implements it, where it is on by default
//! (`compiler-rt/lib/fuzzer/FuzzerCorpus.h`: `InputInfo::UpdateEnergy`, `InputInfo::UpdateFeatureFrequency`,
//! `InputCorpus::AddRareFeature`, `InputCorpus::UpdateFeatureFrequency`, `InputCorpus::UpdateCorpusDistribution`;
//! defaults in `FuzzerFlags.def`: frequency threshold 0xFF, 100 rarest features, no exec-time scaling). No code is
//! copied. In short:
//!
//! - A feature is *rare* from when it is first seen. The rare list keeps at least [`RAREST`] features and every
//!   feature seen fewer than [`THRESHOLD`] times; past that, the most abundant rare feature is dropped.
//! - Every execution of a mutant of input `I` counts, for each rare feature it hits, one global and one local (`I`'s)
//!   occurrence.
//! - `I`'s energy is the Shannon entropy estimate of its local incidence distribution over the rare features, with
//!   add-one smoothing and one extra "abundant" species for its executed mutations:
//!   `E = (-Σ x log x) / S + log S` over incidences `x` (local count + 1 for each rare feature `I` hit, 1 for each it
//!   did not, `executions + 1` for the abundant species) with `S = Σ x`.
//! - Inputs are drawn with probability proportional to energy; an input with no features, or fuzzed more than
//!   [`MAX_MUTATION_FACTOR`] times the average, gets weight zero; if all weights are zero, a vanilla schedule
//!   (weight `i + 1` by age) is used.

use crossdb_prims::rng::Xoshiro256StarStar;

use crate::coverage::Feature;

/// libFuzzer's `entropic_feature_frequency_threshold` default.
pub const THRESHOLD: u16 = 0xFF;
/// libFuzzer's `entropic_number_of_rarest_features` default.
pub const RAREST: usize = 100;
/// libFuzzer's `kMaxMutationFactor`.
pub const MAX_MUTATION_FACTOR: u64 = 20;
/// libFuzzer's `kSparseEnergyUpdates`: without a pending change, weights are recomputed one draw in this many.
pub const SPARSE_UPDATES: u64 = 100;

/// The schedule state of one corpus input.
#[derive(Debug, Clone, PartialEq)]
pub struct SeedStats {
    pub energy: f64,
    pub sum_incidence: f64,
    /// `(rare feature, local count)`, sorted by feature.
    pub freqs: Vec<(Feature, u16)>,
    pub needs_update: bool,
    /// Mutants of this input executed so far.
    pub executed: u64,
    /// Features the input reached when it was added.
    pub num_features: usize,
}

impl SeedStats {
    fn bump(&mut self, f: Feature) {
        self.needs_update = true;
        match self.freqs.binary_search_by_key(&f, |&(k, _)| k) {
            Ok(i) => self.freqs[i].1 = self.freqs[i].1.saturating_add(1),
            Err(i) => self.freqs.insert(i, (f, 1)),
        }
    }

    fn forget(&mut self, f: Feature) -> bool {
        match self.freqs.binary_search_by_key(&f, |&(k, _)| k) {
            Ok(i) => {
                self.freqs.remove(i);
                true
            }
            Err(_) => false,
        }
    }

    /// Recomputes the energy over `rare_count` rare features.
    pub fn update_energy(&mut self, rare_count: usize) {
        let mut energy = 0.0f64;
        let mut sum = 0.0f64;
        for &(_, n) in &self.freqs {
            let x = f64::from(n) + 1.0;
            energy -= x * x.ln();
            sum += x;
        }
        // Rare features this input has not hit: incidence 1 each, and 1 * ln 1 = 0.
        sum += rare_count.saturating_sub(self.freqs.len()) as f64;
        let abundant = self.executed as f64 + 1.0;
        energy -= abundant * abundant.ln();
        sum += abundant;
        if sum != 0.0 {
            energy = energy / sum + sum.ln();
        }
        self.energy = energy;
        self.sum_incidence = sum;
        self.needs_update = false;
    }
}

/// The global side of the schedule.
pub struct Entropic {
    global: Vec<u16>,
    is_rare: Vec<bool>,
    rare: Vec<Feature>,
    most_abundant: u16,
    rng: Xoshiro256StarStar,
    /// Prefix sums of the weights; empty when the distribution must be rebuilt.
    cumulative: Vec<f64>,
    dirty: bool,
}

impl Entropic {
    /// A schedule over `features` possible features (counters × 8 buckets).
    pub fn new(features: usize, seed: u64) -> Entropic {
        Entropic {
            global: vec![0; features],
            is_rare: vec![false; features],
            rare: Vec::new(),
            most_abundant: 0,
            rng: Xoshiro256StarStar::seed_from_u64(seed),
            cumulative: Vec::new(),
            dirty: true,
        }
    }

    pub fn rare_count(&self) -> usize {
        self.rare.len()
    }

    /// The starting stats of a newly added input: maximal energy.
    pub fn new_seed(&mut self, num_features: usize) -> SeedStats {
        self.dirty = true;
        SeedStats {
            energy: if self.rare.is_empty() {
                1.0
            } else {
                (self.rare.len() as f64).ln()
            },
            sum_incidence: self.rare.len() as f64,
            freqs: Vec::new(),
            needs_update: false,
            executed: 0,
            num_features,
        }
    }

    /// Makes `f`, just seen for the first time, a rare feature, dropping the most abundant ones while the list is
    /// over [`RAREST`] and its most abundant feature is over [`THRESHOLD`].
    pub fn add_rare(&mut self, f: Feature, seeds: &mut [SeedStats]) {
        let fi = f as usize;
        if fi >= self.global.len() || self.is_rare[fi] {
            return;
        }
        while self.rare.len() > RAREST && self.most_abundant > THRESHOLD {
            let mut top = [self.rare[0], self.rare[0]];
            let mut delete = 0;
            for (i, &g) in self.rare.iter().enumerate() {
                if self.global[g as usize] >= self.global[top[0] as usize] {
                    top[1] = top[0];
                    top[0] = g;
                    delete = i;
                }
            }
            self.is_rare[top[0] as usize] = false;
            self.rare.swap_remove(delete);
            for s in seeds.iter_mut() {
                if s.forget(top[0]) {
                    s.needs_update = true;
                }
            }
            self.most_abundant = self.global[top[1] as usize];
        }
        self.rare.push(f);
        self.is_rare[fi] = true;
        self.global[fi] = 0;
        for s in seeds.iter_mut() {
            s.forget(f);
            if s.energy > 0.0 {
                s.sum_incidence += 1.0;
                s.energy += s.sum_incidence.ln() / s.sum_incidence;
            }
        }
        self.dirty = true;
    }

    /// Counts one hit of `f` by a mutant of `seed` (if the mutant came from a corpus input).
    pub fn hit(&mut self, seed: Option<&mut SeedStats>, f: Feature) {
        let fi = f as usize;
        if fi >= self.global.len() || self.global[fi] == u16::MAX {
            return;
        }
        let freq = self.global[fi];
        self.global[fi] += 1;
        if freq > self.most_abundant || !self.is_rare[fi] {
            return;
        }
        if freq == self.most_abundant {
            self.most_abundant += 1;
        }
        if let Some(s) = seed {
            s.bump(f);
        }
    }

    /// Marks the distribution for a rebuild (for example after an input was added).
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    fn rebuild(&mut self, seeds: &mut [SeedStats]) {
        let rare = self.rare.len();
        for s in seeds.iter_mut() {
            if s.needs_update && s.energy != 0.0 {
                s.update_energy(rare);
            }
        }
        let n = seeds.len() as u64;
        let total: u64 = seeds.iter().map(|s| s.executed).sum();
        let mut weights: Vec<f64> = seeds
            .iter()
            .map(|s| {
                if s.num_features == 0 || s.executed / MAX_MUTATION_FACTOR > total / n {
                    0.0
                } else {
                    s.energy.max(0.0)
                }
            })
            .collect();
        if weights.iter().all(|&w| w <= 0.0) {
            weights = seeds
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    if s.num_features > 0 {
                        (i + 1) as f64
                    } else {
                        0.0
                    }
                })
                .collect();
        }
        if weights.iter().all(|&w| w <= 0.0) {
            weights = vec![1.0; seeds.len()];
        }
        self.cumulative.clear();
        let mut acc = 0.0;
        for w in weights {
            acc += w;
            self.cumulative.push(acc);
        }
        self.dirty = false;
    }

    /// Picks the index of the input to mutate next. `seeds` must not be empty.
    pub fn choose(&mut self, seeds: &mut [SeedStats]) -> usize {
        assert!(!seeds.is_empty(), "the corpus is empty");
        if self.dirty || self.cumulative.len() != seeds.len() || self.rng.below(SPARSE_UPDATES) == 0
        {
            self.rebuild(seeds);
        }
        let total = *self.cumulative.last().expect("non-empty");
        // A uniform draw in [0, total): 53 random bits scaled.
        let r = (self.rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64 * total;
        let i = self.cumulative.partition_point(|&c| c <= r);
        i.min(seeds.len() - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn energy_matches_a_hand_computation() {
        let mut s = SeedStats {
            energy: 0.0,
            sum_incidence: 0.0,
            freqs: vec![(1, 3), (2, 1)],
            needs_update: true,
            executed: 4,
            num_features: 1,
        };
        s.update_energy(5);
        // Incidences: 4, 2 (local, +1), three 1s (unhit rare features), 5 (abundant: 4 executions + 1).
        let xs = [4.0f64, 2.0, 1.0, 1.0, 1.0, 5.0];
        let sum: f64 = xs.iter().sum();
        let e = xs.iter().map(|x| -x * x.ln()).sum::<f64>() / sum + sum.ln();
        assert!((s.energy - e).abs() < 1e-12, "{} vs {e}", s.energy);
        assert_eq!(s.sum_incidence, sum);
    }

    #[test]
    fn an_input_that_hits_rare_features_gets_more_energy_than_one_that_does_not() {
        let mut ent = Entropic::new(64, 1);
        let mut seeds = vec![ent.new_seed(1), ent.new_seed(1)];
        for f in 0..8 {
            ent.add_rare(f, &mut seeds);
        }
        // Input 0's mutants keep hitting different rare features; input 1's hit nothing rare.
        for round in 0..40u32 {
            let (a, b) = seeds.split_at_mut(1);
            ent.hit(Some(&mut a[0]), round % 8);
            a[0].executed += 1;
            b[0].executed += 1;
        }
        for s in &mut seeds {
            s.update_energy(ent.rare_count());
        }
        assert!(seeds[0].energy > seeds[1].energy, "{seeds:?}");
    }

    #[test]
    fn the_rare_list_drops_the_most_abundant_feature_when_full() {
        let mut ent = Entropic::new(1024, 1);
        let mut seeds = vec![ent.new_seed(1)];
        for f in 0..=RAREST as u32 {
            ent.add_rare(f, &mut seeds);
        }
        for _ in 0..300 {
            ent.hit(Some(&mut seeds[0]), 7);
        }
        ent.add_rare(500, &mut seeds);
        ent.add_rare(501, &mut seeds);
        assert!(
            !ent.is_rare[7],
            "feature 7 was hit past the threshold and should be dropped"
        );
        assert!(ent.is_rare[500] && ent.is_rare[501]);
        assert!(seeds[0].freqs.iter().all(|&(f, _)| f != 7));
    }

    #[test]
    fn choose_follows_the_weights() {
        let mut ent = Entropic::new(16, 9);
        let mut seeds = vec![ent.new_seed(1), ent.new_seed(0), ent.new_seed(1)];
        seeds[0].energy = 1.0;
        seeds[2].energy = 3.0;
        let mut counts = [0u32; 3];
        // Input 0 is drawn with probability 1/4. The bounds put its count about 4 standard deviations from the
        // mean at 10,000 draws (Miri) and further at 40,000.
        let draws = if cfg!(miri) { 10_000 } else { 40_000 };
        for _ in 0..draws {
            counts[ent.choose(&mut seeds)] += 1;
        }
        assert_eq!(counts[1], 0, "an input without features is never chosen");
        let ratio = f64::from(counts[2]) / f64::from(counts[0]);
        assert!((2.7..3.3).contains(&ratio), "{counts:?}");
    }
}
