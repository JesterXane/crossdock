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

/// Bits per block of the rank index: 8 words, so one `u64` count per 512 bits (12.5% overhead).
pub const BLOCK_BITS: usize = 512;
const BLOCK_WORDS: usize = BLOCK_BITS / 64;

/// The rank/select index of a [`Bitset`]: the number of ones before each 512-bit block.
pub struct RankSelect<'a> {
    bits: &'a Bitset,
    /// `before[b]` = ones before block `b`; one extra entry holds the total.
    before: Vec<u64>,
}

impl<'a> RankSelect<'a> {
    fn new(bits: &'a Bitset) -> Self {
        let mut before = Vec::with_capacity(bits.words.len().div_ceil(BLOCK_WORDS) + 1);
        let mut acc = 0u64;
        for block in bits.words.chunks(BLOCK_WORDS) {
            before.push(acc);
            acc += block.iter().map(|w| u64::from(w.count_ones())).sum::<u64>();
        }
        before.push(acc);
        RankSelect { bits, before }
    }

    /// The bitset this index is over.
    pub fn bits(&self) -> &'a Bitset {
        self.bits
    }

    /// The number of set bits.
    pub fn count(&self) -> usize {
        *self.before.last().expect("the total is always present") as usize
    }

    /// The number of set bits before position `i` (`i <= len`): one block count plus at most 8 popcounts.
    #[track_caller]
    pub fn rank(&self, i: usize) -> usize {
        assert!(
            i <= self.bits.len,
            "rank position {i} is past the end of a bitset of {} bits",
            self.bits.len
        );
        let w = i / 64;
        let block = w / BLOCK_WORDS;
        let mut r = self.before[block] as usize;
        for word in &self.bits.words[block * BLOCK_WORDS..w] {
            r += word.count_ones() as usize;
        }
        if !i.is_multiple_of(64) {
            r += (self.bits.words[w] & ((1u64 << (i % 64)) - 1)).count_ones() as usize;
        }
        r
    }

    /// The position of the set bit with rank `k`: a binary search over the block counts, then at most 8 words.
    pub fn select(&self, k: usize) -> Option<usize> {
        if k >= self.count() {
            return None;
        }
        let k = k as u64;
        // The last block whose count-before is <= k.
        let block = self.before.partition_point(|&b| b <= k) - 1;
        let mut left = k - self.before[block];
        for (j, &word) in self.bits.words[block * BLOCK_WORDS..].iter().enumerate() {
            let c = u64::from(word.count_ones());
            if left < c {
                return Some(
                    (block * BLOCK_WORDS + j) * 64 + select_in_word(word, left as u32) as usize,
                );
            }
            left -= c;
        }
        unreachable!("the block counts say the bit is in this block")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::SplitMix64;

    fn random(rng: &mut SplitMix64, len: usize, density: u32) -> Bitset {
        let mut b = Bitset::new(len);
        for i in 0..len {
            if rng.next_u64() % 8 < u64::from(density) {
                b.set(i);
            }
        }
        b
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
        let mut rng = SplitMix64::new(51);
        for len in [0, 1, 63, 64, 65, 1000] {
            let a = random(&mut rng, len, 4);
            let b = random(&mut rng, len, 4);
            let check = |r: &Bitset, f: &dyn Fn(bool, bool) -> bool| {
                for i in 0..len {
                    assert_eq!(r.test(i), f(a.test(i), b.test(i)), "len {len} bit {i}");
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
        }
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
        let mut rng = SplitMix64::new(52);
        for _ in 0..if cfg!(miri) { 100 } else { 100_000 } {
            let w = rng.next_u64() & rng.next_u64();
            let ones: Vec<u32> = (0..64).filter(|b| w >> b & 1 == 1).collect();
            for (k, &p) in ones.iter().enumerate() {
                assert_eq!(select_in_word(w, k as u32), p);
            }
        }
        assert_eq!(select_in_word(u64::MAX, 63), 63);
        assert_eq!(select_in_word(1 << 63, 0), 63);
    }

    #[test]
    fn the_index_agrees_with_scanning_rank_and_select() {
        let mut rng = SplitMix64::new(53);
        let lens: &[usize] = if cfg!(miri) {
            &[0, 1, 600]
        } else {
            &[0, 1, 63, 64, 511, 512, 513, 5000]
        };
        for &len in lens {
            for density in [0, 1, 4, 8] {
                let b = random(&mut rng, len, density);
                let rs = b.rank_select();
                assert_eq!(rs.count(), b.count());
                let ones: Vec<usize> = b.iter_ones().collect();
                for i in 0..=len {
                    assert_eq!(rs.rank(i), b.rank(i), "len {len} rank {i}");
                }
                for (k, &p) in ones.iter().enumerate() {
                    assert_eq!(rs.select(k), Some(p));
                    assert_eq!(b.select(k), Some(p));
                    assert_eq!(rs.rank(p), k);
                }
                assert_eq!(rs.select(ones.len()), None);
                assert_eq!(b.select(ones.len()), None);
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
