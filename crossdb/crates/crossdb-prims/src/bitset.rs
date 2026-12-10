//! A fixed-length bitset in `u64` words (DB 4, JAM-731), the same word layout as the bitmasks the
//! [`crate::simd::compare`] kernels write: bit `i` is bit `i % 64` of word `i / 64`. Bits past the length are always
//! zero, so counts and set operations never see them.
//!
//! [`RankSelect`] is a small index over a bitset for constant-time `rank` (ones before a position) and fast
//! `select` (the position of the k-th one). It borrows the bitset, so the bitset cannot change while an index
//! over it exists.

/// A fixed-length bitset.
#[derive(Clone, PartialEq, Eq, Hash, Default)]
pub struct Bitset {
    words: Vec<u64>,
    len: usize,
}

/// The words given to [`Bitset::from_words`] do not describe a bitset of that length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitsetError {
    /// The number of words is not `len.div_ceil(64)`.
    WordCount { expected: usize, actual: usize },
    /// A bit past the length is set.
    BitPastEnd { index: usize },
}

impl std::fmt::Display for BitsetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BitsetError::WordCount { expected, actual } => {
                write!(f, "{actual} words given; expected {expected}")
            }
            BitsetError::BitPastEnd { index } => {
                write!(f, "bit {index} is set but is past the end of the bitset")
            }
        }
    }
}

impl std::error::Error for BitsetError {}

fn tail_mask(len: usize) -> u64 {
    match len % 64 {
        0 => u64::MAX,
        r => (1u64 << r) - 1,
    }
}

impl Bitset {
    /// `len` bits, all zero.
    pub fn new(len: usize) -> Self {
        Bitset {
            words: vec![0; len.div_ceil(64)],
            len,
        }
    }

    /// `len` bits, all one.
    pub fn ones(len: usize) -> Self {
        let mut b = Bitset {
            words: vec![u64::MAX; len.div_ceil(64)],
            len,
        };
        b.clear_tail();
        b
    }

    /// A bitset over the words of a bitmask, for example one written by a compare kernel. The bits past `len`
    /// must be zero.
    pub fn from_words(words: Vec<u64>, len: usize) -> Result<Self, BitsetError> {
        let expected = len.div_ceil(64);
        if words.len() != expected {
            return Err(BitsetError::WordCount {
                expected,
                actual: words.len(),
            });
        }
        if let Some(&last) = words.last() {
            let extra = last & !tail_mask(len);
            if extra != 0 {
                return Err(BitsetError::BitPastEnd {
                    index: (expected - 1) * 64 + extra.trailing_zeros() as usize,
                });
            }
        }
        Ok(Bitset { words, len })
    }

    fn clear_tail(&mut self) {
        let m = tail_mask(self.len);
        if let Some(last) = self.words.last_mut() {
            *last &= m;
        }
    }

    /// The number of bits.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The words, bit `i` in bit `i % 64` of word `i / 64`.
    pub fn words(&self) -> &[u64] {
        &self.words
    }

    #[track_caller]
    fn check(&self, i: usize) {
        assert!(
            i < self.len,
            "bit {i} is out of range for a bitset of {} bits",
            self.len
        );
    }

    /// Whether bit `i` is set. Panics if `i >= len`, like slice indexing.
    #[track_caller]
    pub fn test(&self, i: usize) -> bool {
        self.check(i);
        self.words[i / 64] >> (i % 64) & 1 == 1
    }

    /// Bit `i`, or `None` past the end.
    pub fn get(&self, i: usize) -> Option<bool> {
        (i < self.len).then(|| self.words[i / 64] >> (i % 64) & 1 == 1)
    }

    /// Sets bit `i`. Panics if `i >= len`.
    #[track_caller]
    pub fn set(&mut self, i: usize) {
        self.check(i);
        self.words[i / 64] |= 1 << (i % 64);
    }

    /// Clears bit `i`. Panics if `i >= len`.
    #[track_caller]
    pub fn clear(&mut self, i: usize) {
        self.check(i);
        self.words[i / 64] &= !(1 << (i % 64));
    }

    /// Sets or clears bit `i`. Panics if `i >= len`.
    #[track_caller]
    pub fn assign(&mut self, i: usize, value: bool) {
        if value { self.set(i) } else { self.clear(i) }
    }

    /// The number of set bits.
    pub fn count(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// The positions of the set bits, ascending.
    pub fn iter_ones(&self) -> Ones<'_> {
        Ones {
            words: &self.words,
            index: 0,
            current: self.words.first().copied().unwrap_or(0),
        }
    }

    #[track_caller]
    fn same_len(&self, other: &Bitset) {
        assert_eq!(
            self.len, other.len,
            "set operations need bitsets of the same length"
        );
    }

    /// `self &= other`. Panics if the lengths differ.
    #[track_caller]
    pub fn and(&mut self, other: &Bitset) {
        self.same_len(other);
        self.words
            .iter_mut()
            .zip(&other.words)
            .for_each(|(a, b)| *a &= b);
    }

    /// `self |= other`. Panics if the lengths differ.
    #[track_caller]
    pub fn or(&mut self, other: &Bitset) {
        self.same_len(other);
        self.words
            .iter_mut()
            .zip(&other.words)
            .for_each(|(a, b)| *a |= b);
    }

    /// `self ^= other`. Panics if the lengths differ.
    #[track_caller]
    pub fn xor(&mut self, other: &Bitset) {
        self.same_len(other);
        self.words
            .iter_mut()
            .zip(&other.words)
            .for_each(|(a, b)| *a ^= b);
    }

    /// `self &= !other`. Panics if the lengths differ.
    #[track_caller]
    pub fn and_not(&mut self, other: &Bitset) {
        self.same_len(other);
        self.words
            .iter_mut()
            .zip(&other.words)
            .for_each(|(a, b)| *a &= !b);
    }

    /// Flips every bit; bits past the length stay zero.
    pub fn not(&mut self) {
        self.words.iter_mut().for_each(|w| *w = !*w);
        self.clear_tail();
    }

    /// The number of set bits before position `i` (`i <= len`), by scanning. Use [`RankSelect`] for repeated calls.
    #[track_caller]
    pub fn rank(&self, i: usize) -> usize {
        assert!(
            i <= self.len,
            "rank position {i} is past the end of a bitset of {} bits",
            self.len
        );
        let full: usize = self.words[..i / 64]
            .iter()
            .map(|w| w.count_ones() as usize)
            .sum();
        let part = if i.is_multiple_of(64) {
            0
        } else {
            (self.words[i / 64] & ((1u64 << (i % 64)) - 1)).count_ones() as usize
        };
        full + part
    }

    /// The position of the set bit with rank `k` (the `k`-th one, counting from 0), by scanning.
    pub fn select(&self, k: usize) -> Option<usize> {
        let mut left = k;
        for (w, &word) in self.words.iter().enumerate() {
            let c = word.count_ones() as usize;
            if left < c {
                return Some(w * 64 + select_in_word(word, left as u32) as usize);
            }
            left -= c;
        }
        None
    }

    /// Builds the rank/select index over this bitset.
    pub fn rank_select(&self) -> RankSelect<'_> {
        RankSelect::new(self)
    }
}

impl std::fmt::Debug for Bitset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bitset({} bits, ones: ", self.len)?;
        f.debug_list().entries(self.iter_ones()).finish()?;
        f.write_str(")")
    }
}

/// The position (0..64) of the set bit of `word` with rank `k`; `k` is below `word.count_ones()`. Clears the lowest
/// set bits by halves: at most six popcounts, no loop over bits.
#[inline]
pub fn select_in_word(word: u64, k: u32) -> u32 {
    debug_assert!(k < word.count_ones());
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    if std::arch::is_x86_feature_detected!("bmi2") {
        // SAFETY: BMI2 was just detected.
        return unsafe { select_in_word_bmi2(word, k) };
    }
    select_in_word_portable(word, k)
}

/// Whether the CPU has POPCNT, BMI1 and BMI2, for the rank/select paths compiled with them: detected once, then one
/// relaxed load per call.
#[cfg(all(target_arch = "x86_64", not(miri)))]
#[inline]
fn fast_bits() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    // 0: not yet detected, 1: no, 2: yes.
    static FAST: AtomicU8 = AtomicU8::new(0);
    match FAST.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let yes = std::arch::is_x86_feature_detected!("popcnt")
                && std::arch::is_x86_feature_detected!("bmi1")
                && std::arch::is_x86_feature_detected!("bmi2");
            FAST.store(if yes { 2 } else { 1 }, Ordering::Relaxed);
            yes
        }
    }
}

/// [`select_in_word`] with BMI2: `pdep` deposits the single bit `1 << k` at the position of the `k`-th set bit of
/// `word`, and `tzcnt` reads that position.
#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "bmi1,bmi2")]
fn select_in_word_bmi2(word: u64, k: u32) -> u32 {
    core::arch::x86_64::_pdep_u64(1u64 << k, word).trailing_zeros()
}

/// [`select_in_word`] without BMI2.
#[inline]
pub fn select_in_word_portable(word: u64, k: u32) -> u32 {
    debug_assert!(k < word.count_ones());
    let mut w = word;
    let mut k = k;
    let mut pos = 0;
    for shift in [32u32, 16, 8, 4, 2, 1] {
        let low = w & ((1u64 << shift) - 1);
        let c = low.count_ones();
        if k >= c {
            k -= c;
            w >>= shift;
            pos += shift;
        } else {
            w = low;
        }
    }
    pos
}

/// The positions of the set bits of a bitset.
pub struct Ones<'a> {
    words: &'a [u64],
    index: usize,
    current: u64,
}

impl Iterator for Ones<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        while self.current == 0 {
            self.index += 1;
            self.current = *self.words.get(self.index)?;
        }
        let bit = self.current.trailing_zeros() as usize;
        self.current &= self.current - 1;
        Some(self.index * 64 + bit)
    }
}

/// Bits per block of the rank index: 8 words.
pub const BLOCK_BITS: usize = 512;
const BLOCK_WORDS: usize = BLOCK_BITS / 64;
/// One select hint per this many ones: with dense bits the blocks between two hints are one or two, so the search
/// between them is a step or none.
pub const SELECT_SAMPLE: usize = 512;

/// A 1 in the low bit of each of the seven 9-bit fields of a rank9 in-block count word.
const ONES_STEP_9: u64 = 1 | 1 << 9 | 1 << 18 | 1 << 27 | 1 << 36 | 1 << 45 | 1 << 54;
/// The high bit of each of the seven 9-bit fields.
const MSBS_STEP_9: u64 = ONES_STEP_9 << 8;

/// For each 9-bit field, its low bit is set when the field of `x` is at most the field of `y` (Vigna's
/// `ULEQ_STEP_9`, "Broadword implementation of rank/select queries", 2008).
#[inline]
const fn uleq_step_9(x: u64, y: u64) -> u64 {
    (((((y | MSBS_STEP_9).wrapping_sub(x & !MSBS_STEP_9)) | (x ^ y)) ^ (x & !y)) & MSBS_STEP_9) >> 8
}

/// The rank/select index of a [`Bitset`], 25% of the bitset's size plus the select hints:
///
/// - **counts** (the layout of Vigna's rank9, "Broadword implementation of rank/select queries", 2008): per 512-bit
///   block, the ones before the block (`u64`) and, packed in a second `u64`, seven 9-bit counts of the ones in the
///   block before each of its words 1 to 7. A rank reads one 16-byte entry and popcounts one word.
/// - **select hints:** the block holding every 512th one, so a select searches only the blocks between two hints
///   instead of the whole index; inside the block, one broadword comparison of all seven in-block counts finds the
///   word, with no loop.
pub struct RankSelect<'a> {
    bits: &'a Bitset,
    /// `counts[2b]` = ones before block `b`; `counts[2b + 1]` = the 9-bit in-block counts. Two extra entries hold the
    /// total.
    counts: Vec<u64>,
    /// `hints[j]` = the block holding the one with rank `j * SELECT_SAMPLE`.
    hints: Vec<u32>,
}

impl<'a> RankSelect<'a> {
    fn new(bits: &'a Bitset) -> Self {
        let blocks = bits.words.len().div_ceil(BLOCK_WORDS);
        assert!(blocks < u32::MAX as usize, "a bitset of at most 2^41 bits");
        let mut counts = Vec::with_capacity(2 * blocks + 2);
        let mut hints = Vec::new();
        let mut acc = 0u64;
        for (b, block) in bits.words.chunks(BLOCK_WORDS).enumerate() {
            counts.push(acc);
            let mut inner = 0u64;
            let mut rel = 0u64;
            for (j, w) in block.iter().enumerate() {
                if j > 0 {
                    rel |= inner << (9 * (j - 1));
                }
                inner += u64::from(w.count_ones());
            }
            // Words missing from a short last block count as empty: their fields repeat the block's total.
            for j in block.len().max(1)..BLOCK_WORDS {
                rel |= inner << (9 * (j - 1));
            }
            counts.push(rel);
            // Every multiple of SELECT_SAMPLE in [acc, acc + inner) has its one in this block.
            let mut next = (hints.len() * SELECT_SAMPLE) as u64;
            while next < acc + inner {
                hints.push(b as u32);
                next += SELECT_SAMPLE as u64;
            }
            acc += inner;
        }
        counts.push(acc);
        counts.push(0);
        RankSelect {
            bits,
            counts,
            hints,
        }
    }

    /// The bitset this index is over.
    pub fn bits(&self) -> &'a Bitset {
        self.bits
    }

    /// The number of set bits.
    pub fn count(&self) -> usize {
        self.counts[self.counts.len() - 2] as usize
    }

    /// The number of set bits before position `i` (`i <= len`): one count entry and one popcount.
    #[track_caller]
    pub fn rank(&self, i: usize) -> usize {
        assert!(
            i <= self.bits.len,
            "rank position {i} is past the end of a bitset of {} bits",
            self.bits.len
        );
        #[cfg(all(target_arch = "x86_64", not(miri)))]
        if fast_bits() {
            // SAFETY: `fast_bits` has just confirmed POPCNT, BMI1 and BMI2.
            return unsafe { self.rank_fast(i) };
        }
        self.rank_in(i)
    }

    /// [`Self::rank_in`] compiled with POPCNT: the baseline x86-64 CPU has no popcount instruction, so `count_ones`
    /// is otherwise a sequence of shifts and masks.
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    #[target_feature(enable = "popcnt,bmi1,bmi2")]
    fn rank_fast(&self, i: usize) -> usize {
        self.rank_in(i)
    }

    #[inline(always)]
    fn rank_in(&self, i: usize) -> usize {
        let w = i / 64;
        let block = w / BLOCK_WORDS;
        let j = w % BLOCK_WORDS;
        let mut r = self.counts[2 * block];
        if j > 0 {
            r += (self.counts[2 * block + 1] >> (9 * (j - 1))) & 0x1FF;
        }
        if !i.is_multiple_of(64) {
            r += u64::from((self.bits.words[w] & ((1u64 << (i % 64)) - 1)).count_ones());
        }
        r as usize
    }

    /// The position of the set bit with rank `k`: the hints bound the block, a search over the counts between them
    /// finds it, the in-block counts find the word, and [`select_in_word`] the bit.
    pub fn select(&self, k: usize) -> Option<usize> {
        if k >= self.count() {
            return None;
        }
        #[cfg(all(target_arch = "x86_64", not(miri)))]
        if fast_bits() {
            // SAFETY: `fast_bits` has just confirmed POPCNT, BMI1 and BMI2.
            return Some(unsafe { self.select_fast(k) });
        }
        Some(self.select_in(k, select_in_word_portable))
    }

    /// [`Self::select_in`] compiled with POPCNT, BMI1 and BMI2, with `pdep` for the bit within the word.
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    #[target_feature(enable = "popcnt,bmi1,bmi2")]
    fn select_fast(&self, k: usize) -> usize {
        self.select_in(k, |w, k| select_in_word_bmi2(w, k))
    }

    /// The position of the one with rank `k`, which exists; `in_word` finds a bit within a word.
    #[inline(always)]
    fn select_in(&self, k: usize, in_word: impl Fn(u64, u32) -> u32) -> usize {
        let kk = k as u64;
        let h = k / SELECT_SAMPLE;
        let lo = self.hints[h] as usize;
        let hi = match self.hints.get(h + 1) {
            Some(&b) => b as usize,
            None => self.counts.len() / 2 - 2,
        };
        // The last block in lo..=hi whose count-before is <= k (block `lo` qualifies by construction).
        let mut a = lo;
        let mut z = hi;
        while a < z {
            let mid = (a + z).div_ceil(2);
            if self.counts[2 * mid] <= kk {
                a = mid;
            } else {
                z = mid - 1;
            }
        }
        let block = a;
        let left = kk - self.counts[2 * block];
        let rel = self.counts[2 * block + 1];
        // The word: how many of the seven in-block counts (before words 1 to 7) are at most `left`. Multiplying the
        // flags by ONES_STEP_9 sums them into the top field.
        let j =
            ((uleq_step_9(rel, left * ONES_STEP_9).wrapping_mul(ONES_STEP_9) >> 54) & 7) as usize;
        let before = if j == 0 {
            0
        } else {
            (rel >> (9 * (j - 1))) & 0x1FF
        };
        let w = block * BLOCK_WORDS + j;
        w * 64 + in_word(self.bits.words[w], (left - before) as u32) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_fuzz::Choices;
    use crossdb_fuzz::prop::{self, Config};
    use crossdb_sys::events::WriterSink;

    /// A bitset of `len` bits, each set with probability `density / 8` (0, 1, 4 or 8), drawn a word at a time.
    fn random(c: &mut Choices, len: usize, density: u32) -> Bitset {
        let words = len.div_ceil(64);
        let word = |c: &mut Choices| match density {
            0 => 0,
            1 => c.u64() & c.u64() & c.u64(),
            4 => c.u64(),
            8 => u64::MAX,
            _ => unreachable!("density is 0, 1, 4 or 8"),
        };
        let mut w: Vec<u64> = (0..words).map(|_| word(c)).collect();
        if !len.is_multiple_of(64)
            && let Some(last) = w.last_mut()
        {
            *last &= (1u64 << (len % 64)) - 1;
        }
        Bitset::from_words(w, len).unwrap()
    }

    #[test]
    fn set_clear_test_count_and_iterate() {
        let mut b = Bitset::new(130);
        for i in [0, 63, 64, 129] {
            b.set(i);
        }
        assert_eq!(b.count(), 4);
        assert!(b.test(63) && !b.test(62));
        b.clear(63);
        b.assign(1, true);
        assert_eq!(b.iter_ones().collect::<Vec<_>>(), [0, 1, 64, 129]);
        assert_eq!(b.get(130), None);
        assert_eq!(Bitset::ones(130).count(), 130);
        assert_eq!(Bitset::new(0).iter_ones().count(), 0);
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn out_of_range_panics() {
        Bitset::new(10).set(10);
    }

    #[test]
    fn set_operations_and_not_keep_the_tail_clear() {
        prop::check("bitset: set operations and not keep the tail clear", |c| {
            // The word-boundary lengths are drawn half the time.
            let len = if c.bool() {
                *c.pick(&[0, 1, 63, 64, 65, 1000])
            } else {
                c.int_in(0, 1000) as usize
            };
            let a = random(c, len, 4);
            let b = random(c, len, 4);
            c.note(|| format!("len={len} a={:x?} b={:x?}", a.words(), b.words()));
            let check = |r: &Bitset, f: &dyn Fn(bool, bool) -> bool| {
                for i in 0..len {
                    assert_eq!(r.test(i), f(a.test(i), b.test(i)), "bit {i}");
                }
                assert_eq!(Bitset::from_words(r.words().to_vec(), len).as_ref(), Ok(r));
            };
            let mut r = a.clone();
            r.and(&b);
            check(&r, &|x, y| x && y);
            let mut r = a.clone();
            r.or(&b);
            check(&r, &|x, y| x || y);
            let mut r = a.clone();
            r.xor(&b);
            check(&r, &|x, y| x ^ y);
            let mut r = a.clone();
            r.and_not(&b);
            check(&r, &|x, y| x && !y);
            let mut r = a.clone();
            r.not();
            check(&r, &|x, _| !x);
            assert_eq!(r.count(), len - a.count());
            Ok(())
        });
    }

    #[test]
    fn from_words_refuses_bad_input() {
        assert_eq!(
            Bitset::from_words(vec![0; 2], 64),
            Err(BitsetError::WordCount {
                expected: 1,
                actual: 2
            })
        );
        assert_eq!(
            Bitset::from_words(vec![1 << 5], 5),
            Err(BitsetError::BitPastEnd { index: 5 })
        );
        assert!(Bitset::from_words(vec![u64::MAX], 64).is_ok());
    }

    #[test]
    fn select_in_word_matches_a_scan() {
        prop::check_cases(
            "bitset: select_in_word == a scan",
            if cfg!(miri) { 100 } else { 100_000 },
            |c| {
                let w = c.u64() & c.u64();
                c.note(|| format!("w={w:#x}"));
                let ones: Vec<u32> = (0..64).filter(|b| w >> b & 1 == 1).collect();
                for (k, &p) in ones.iter().enumerate() {
                    assert_eq!(select_in_word(w, k as u32), p, "k={k}");
                    assert_eq!(select_in_word_portable(w, k as u32), p, "portable k={k}");
                }
                Ok(())
            },
        );
        assert_eq!(select_in_word(u64::MAX, 63), 63);
        assert_eq!(select_in_word(1 << 63, 0), 63);
    }

    /// Every length and density is its own property, so each is always covered; the bits are drawn.
    #[test]
    fn the_index_agrees_with_scanning_rank_and_select() {
        let lens: &[usize] = if cfg!(miri) {
            &[0, 1, 600]
        } else {
            &[0, 1, 63, 64, 511, 512, 513, 5000, 70_001, 200_003]
        };
        let config = Config {
            cases: if cfg!(miri) { 1 } else { 4 },
            max_len: 1 << 20,
            ..Config::default()
        };
        for &len in lens {
            for density in [0, 1, 4, 8] {
                let name = format!("bitset: rank/select index, len {len} density {density}/8");
                prop::check_with(&name, config, &WriterSink::stderr(), |c| {
                    let b = random(c, len, density);
                    c.note(|| format!("words={:x?}", b.words()));
                    let rs = b.rank_select();
                    assert_eq!(rs.count(), b.count());
                    let ones: Vec<usize> = b.iter_ones().collect();
                    // The scanning rank and select are quadratic over a whole bitset: long ones check every 97th.
                    let step = if len > 5000 { 97 } else { 1 };
                    for i in (0..=len).step_by(step) {
                        assert_eq!(rs.rank(i), b.rank(i), "len {len} rank {i}");
                    }
                    for (k, &p) in ones.iter().enumerate() {
                        assert_eq!(rs.select(k), Some(p), "len {len} select {k}");
                        assert_eq!(rs.rank(p), k);
                        if k % step == 0 {
                            assert_eq!(b.select(k), Some(p));
                        }
                    }
                    assert_eq!(rs.select(ones.len()), None);
                    assert_eq!(b.select(ones.len()), None);
                    Ok(())
                });
            }
        }
    }

    #[test]
    fn compare_bitmasks_become_bitsets() {
        use crate::simd::{FloatOrder, Op, compare::compare_const, mask_words};
        let col: Vec<u32> = (0..200).collect();
        let mut mask = vec![0; mask_words(200)];
        compare_const(&col, Op::Ge, 190, FloatOrder::Ieee, &mut mask).unwrap();
        let b = Bitset::from_words(mask, 200).unwrap();
        assert_eq!(
            b.iter_ones().collect::<Vec<_>>(),
            (190..200).collect::<Vec<_>>()
        );
    }
}
