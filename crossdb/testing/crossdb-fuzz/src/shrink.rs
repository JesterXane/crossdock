//! Shrinking a failing choice buffer to the simplest one that still fails (DB 6, JAM-733).
//!
//! The shrinker never looks at values, only at the buffer and the [`Block`](crate::choice::Block)s and
//! [`Span`](crate::choice::Span)s the last failing run recorded. A candidate replaces the current best when the test
//! still fails on it (without reading past its end) and the bytes it consumed are smaller in shortlex order: shorter,
//! or equally long and lexicographically smaller. Every accepted step strictly decreases the buffer in that
//! well-founded order, so shrinking always terminates; a budget of test runs bounds the time as well.
//!
//! The passes follow Hypothesis's reducer (MacIver and Donaldson, ECOOP 2020): delete spans, delete blocks, zero
//! blocks, then lower each block's integer value by binary search. They repeat until a whole round changes nothing.

use crate::choice::{Block, Choices, Span};

/// What a shrink produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shrunk {
    /// The simplest failing buffer found.
    pub buf: Vec<u8>,
    /// Test runs spent.
    pub runs: u64,
    /// Candidates accepted.
    pub improvements: u64,
}

/// `a` is simpler than `b`: shorter, or as long and lexicographically smaller.
pub fn shortlex_less(a: &[u8], b: &[u8]) -> bool {
    a.len() < b.len() || (a.len() == b.len() && a < b)
}

struct State<F> {
    test: F,
    best: Vec<u8>,
    blocks: Vec<Block>,
    spans: Vec<Span>,
    runs: u64,
    budget: u64,
    improvements: u64,
}

impl<F: FnMut(&mut Choices) -> bool> State<F> {
    fn exhausted(&self) -> bool {
        self.runs >= self.budget
    }

    /// Runs the test on `candidate`; adopts it if it fails and is simpler.
    fn try_candidate(&mut self, candidate: &[u8]) -> bool {
        if self.exhausted() || !shortlex_less(candidate, &self.best) {
            return false;
        }
        self.runs += 1;
        let mut choices = Choices::replay(candidate);
        let failed = (self.test)(&mut choices);
        if !failed || choices.overrun() {
            return false;
        }
        let consumed = choices.consumed().to_vec();
        if !shortlex_less(&consumed, &self.best) {
            return false;
        }
        self.best = consumed;
        self.blocks = choices.blocks().to_vec();
        self.spans = choices.spans().to_vec();
        self.improvements += 1;
        true
    }

    fn without(&self, start: usize, end: usize) -> Vec<u8> {
        let mut c = Vec::with_capacity(self.best.len() - (end - start));
        c.extend_from_slice(&self.best[..start]);
        c.extend_from_slice(&self.best[end..]);
        c
    }

    fn delete_spans(&mut self) -> bool {
        let mut changed = false;
        // Largest spans first: deleting a whole list element beats deleting its parts one by one.
        let mut order: Vec<Span> = self.spans.clone();
        order.sort_by_key(|s| std::cmp::Reverse(s.end - s.start));
        for s in order {
            if self.exhausted() {
                break;
            }
            if s.end <= self.best.len() && s.start < s.end {
                let c = self.without(s.start, s.end);
                changed |= self.try_candidate(&c);
            }
        }
        changed
    }

    fn delete_blocks(&mut self) -> bool {
        let mut changed = false;
        for width in [2usize, 1] {
            let mut i = 0;
            while i + width <= self.blocks.len() && !self.exhausted() {
                let start = self.blocks[i].start;
                let end = self.blocks[i + width - 1].end;
                if start < end && end <= self.best.len() {
                    let c = self.without(start, end);
                    if self.try_candidate(&c) {
                        changed = true;
                        continue;
                    }
                }
                i += 1;
            }
        }
        changed
    }

    fn zero_blocks(&mut self) -> bool {
        let mut changed = false;
        let mut i = 0;
        while i < self.blocks.len() && !self.exhausted() {
            let b = self.blocks[i];
            if b.end <= self.best.len() && self.best[b.start..b.end].iter().any(|&x| x != 0) {
                let mut c = self.best.clone();
                c[b.start..b.end].fill(0);
                changed |= self.try_candidate(&c);
            }
            i += 1;
        }
        changed
    }

    /// Lowers the big-endian integer in `start..end` (at most 8 bytes) to the smallest value the test still fails on,
    /// by binary search between 0 and its current value.
    fn lower_integer(&mut self, start: usize, end: usize) -> bool {
        let read = |buf: &[u8]| {
            let mut v = 0u64;
            for &b in &buf[start..end] {
                v = (v << 8) | u64::from(b);
            }
            v
        };
        let with = |buf: &[u8], v: u64| {
            let mut c = buf.to_vec();
            let n = end - start;
            let be = v.to_be_bytes();
            c[start..end].copy_from_slice(&be[8 - n..]);
            c
        };
        let current = read(&self.best);
        if current == 0 {
            return false;
        }
        let (mut lo, mut hi) = (0u64, current);
        let mut changed = false;
        while lo < hi && !self.exhausted() {
            let mid = lo + (hi - lo) / 2;
            let c = with(&self.best, mid);
            // A success can change the buffer's structure; stop if this block no longer has the same extent.
            if self.try_candidate(&c) {
                changed = true;
                if self.best.len() < end {
                    break;
                }
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        changed
    }

    fn lower_blocks(&mut self) -> bool {
        let mut changed = false;
        let mut i = 0;
        while i < self.blocks.len() && !self.exhausted() {
            let b = self.blocks[i];
            if b.end <= self.best.len() {
                if b.end - b.start <= 8 {
                    changed |= self.lower_integer(b.start, b.end);
                } else {
                    // A raw byte block: lower each byte on its own.
                    for at in b.start..b.end {
                        if at < self.best.len() {
                            changed |= self.lower_integer(at, at + 1);
                        }
                    }
                }
            }
            i += 1;
        }
        changed
    }
}

/// Shrinks `failing`, a buffer on which `test` returns `true` (fails), spending at most `budget` test runs.
///
/// `test` must be deterministic: the same buffer must give the same answer.
pub fn shrink(failing: &[u8], budget: u64, test: impl FnMut(&mut Choices) -> bool) -> Shrunk {
    let mut state = State {
        test,
        best: Vec::new(),
        blocks: Vec::new(),
        spans: Vec::new(),
        runs: 0,
        budget,
        improvements: 0,
    };
    // The first run records the structure and trims unread trailing bytes.
    state.runs += 1;
    let mut first = Choices::replay(failing);
    let fails = (state.test)(&mut first);
    assert!(
        fails && !first.overrun(),
        "shrink was given a buffer that does not fail"
    );
    state.best = first.consumed().to_vec();
    state.blocks = first.blocks().to_vec();
    state.spans = first.spans().to_vec();

    loop {
        let mut changed = false;
        changed |= state.delete_spans();
        changed |= state.delete_blocks();
        changed |= state.zero_blocks();
        changed |= state.lower_blocks();
        if !changed || state.exhausted() {
            break;
        }
    }
    Shrunk {
        buf: state.best,
        runs: state.runs,
        improvements: state.improvements,
    }
}

/// Shrinks a raw input (bytes a target reads directly, not through a [`Choices`]) on which `fails` returns true,
/// spending at most `budget` calls. Passes, repeated until none helps: delete chunks of halving size (as delta
/// debugging does: Zeller and Hildebrandt, "Simplifying and Isolating Failure-Inducing Input", IEEE TSE 2002), then
/// lower each byte by binary search. Every accepted step is shortlex-smaller, so it terminates.
pub fn shrink_bytes(failing: &[u8], budget: u64, mut fails: impl FnMut(&[u8]) -> bool) -> Shrunk {
    let mut best = failing.to_vec();
    let (mut runs, mut improvements) = (0u64, 0u64);
    let mut attempt = |candidate: &[u8], best: &mut Vec<u8>, runs: &mut u64| {
        if *runs >= budget || !shortlex_less(candidate, best) {
            return false;
        }
        *runs += 1;
        if fails(candidate) {
            *best = candidate.to_vec();
            true
        } else {
            false
        }
    };
    loop {
        let mut changed = false;
        let mut chunk = best.len().div_ceil(2).max(1);
        loop {
            let mut at = 0;
            while at < best.len() && runs < budget {
                let end = (at + chunk).min(best.len());
                let mut c = Vec::with_capacity(best.len());
                c.extend_from_slice(&best[..at]);
                c.extend_from_slice(&best[end..]);
                if attempt(&c, &mut best, &mut runs) {
                    changed = true;
                    improvements += 1;
                } else {
                    at += chunk;
                }
            }
            if chunk == 1 {
                break;
            }
            chunk = chunk.div_ceil(2);
        }
        for i in 0..best.len() {
            let (mut lo, mut hi) = (0u8, best[i]);
            while lo < hi && runs < budget {
                let mid = lo + (hi - lo) / 2;
                let mut c = best.clone();
                c[i] = mid;
                if attempt(&c, &mut best, &mut runs) {
                    changed = true;
                    improvements += 1;
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
        }
        if !changed || runs >= budget {
            break;
        }
    }
    Shrunk {
        buf: best,
        runs,
        improvements,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find_failing(seed_from: u64, mut test: impl FnMut(&mut Choices) -> bool) -> Vec<u8> {
        for seed in seed_from.. {
            let mut c = Choices::generate(seed, 8192);
            if test(&mut c) && !c.overrun() {
                return c.consumed().to_vec();
            }
        }
        unreachable!()
    }

    #[test]
    fn shortlex_orders_by_length_then_bytes() {
        assert!(shortlex_less(&[9], &[0, 0]));
        assert!(shortlex_less(&[0, 1], &[0, 2]));
        assert!(!shortlex_less(&[1], &[1]));
    }

    #[test]
    fn an_integer_threshold_shrinks_to_the_boundary() {
        let test = |c: &mut Choices| c.int_in(0, 1_000_000) >= 1234;
        let failing = find_failing(1, test);
        let s = shrink(&failing, 10_000, test);
        let mut r = Choices::replay(&s.buf);
        assert_eq!(r.int_in(0, 1_000_000), 1234);
    }

    #[test]
    fn a_list_shrinks_to_the_one_element_that_matters() {
        let test = |c: &mut Choices| {
            let v = c.list(0, 100, 10, |c| c.int_in(0, 1000));
            v.iter().any(|&x| x > 500)
        };
        let failing = find_failing(1, test);
        let s = shrink(&failing, 50_000, test);
        let mut r = Choices::replay(&s.buf);
        assert_eq!(r.list(0, 100, 10, |c| c.int_in(0, 1000)), vec![501]);
    }

    #[test]
    fn a_sum_property_shrinks_to_a_minimal_pair() {
        // Fails when two elements sum past 100: the minimal list is two elements summing to exactly 101.
        let test = |c: &mut Choices| {
            let v = c.list(0, 50, 6, |c| c.int_in(0, 100));
            v.windows(2).any(|w| w[0] + w[1] > 100)
        };
        let failing = find_failing(1, test);
        let s = shrink(&failing, 50_000, test);
        let mut r = Choices::replay(&s.buf);
        let v = r.list(0, 50, 6, |c| c.int_in(0, 100));
        assert_eq!(v.len(), 2, "{v:?}");
        assert_eq!(v[0] + v[1], 101, "{v:?}");
    }

    #[test]
    fn raw_bytes_shrink_to_the_bytes_that_matter() {
        let fails = |d: &[u8]| d.windows(2).any(|w| w == [0x41, 0x42]) && d.len() >= 3;
        let input = b"xxxxxxABxxxxxxxxxxxxxxxxxxxxxxxx".to_vec();
        let s = shrink_bytes(&input, 10_000, fails);
        assert_eq!(s.buf.len(), 3);
        assert!(fails(&s.buf));
        // The third byte was lowered to zero; which side it sits on depends on which chunk deletion succeeded.
        assert!(
            s.buf == [0x00, 0x41, 0x42] || s.buf == [0x41, 0x42, 0x00],
            "{:?}",
            s.buf
        );
    }

    #[test]
    fn the_budget_bounds_the_runs() {
        let test = |c: &mut Choices| c.list(0, 100, 10, |c| c.u64()).len() > 3;
        let failing = find_failing(1, test);
        let s = shrink(&failing, 5, test);
        assert!(s.runs <= 5);
    }
}
