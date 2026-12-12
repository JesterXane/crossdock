//! What generated entities use: the dirty-bit set, the exact equality that decides a revert, and the entity state
//! (decisions 7, 8 and 10; wiki ORM-Rust-Output, "Entities").

/// One bit per column, in `N` `u64` words: bit `i % 64` of word `i / 64` is column `i`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bits<const N: usize>([u64; N]);

impl<const N: usize> Default for Bits<N> {
    fn default() -> Self {
        Bits([0; N])
    }
}

impl<const N: usize> Bits<N> {
    pub fn get(&self, i: usize) -> bool {
        self.0[i / 64] >> (i % 64) & 1 == 1
    }

    pub fn set(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }

    pub fn clear(&mut self, i: usize) {
        self.0[i / 64] &= !(1 << (i % 64));
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|w| *w == 0)
    }

    /// The set bits, in order.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        (0..N * 64).filter(|&i| self.get(i))
    }

    pub fn words(&self) -> &[u64; N] {
        &self.0
    }
}

/// Whether an entity is new (to be inserted whole) or was loaded (changes are tracked).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Made with the entity's `new`: every column is written on insert; no dirty bits are kept.
    New,
    /// Materialized from a query: setters track changes.
    Loaded,
}

/// Exact equality (decision 8): the same bytes the engine would store. Floats compare by bit pattern, so a NaN
/// equals the same NaN and `-0.0` differs from `0.0`; text and bytes compare by bytes; a decimal compares its
/// coefficient and scale (`1.0` differs from `1.00`); a value with a time zone compares its ticks and offset.
pub trait Same {
    fn same(&self, other: &Self) -> bool;
}

macro_rules! same_by_eq {
    ($($t:ty),*) => {
        $(impl Same for $t {
            fn same(&self, other: &Self) -> bool {
                self == other
            }
        })*
    };
}

same_by_eq!(
    bool,
    i8,
    i16,
    i32,
    i64,
    i128,
    u8,
    u16,
    u32,
    u64,
    u128,
    String,
    Vec<u8>,
    crossdb_types::num::I256,
    crossdb_types::num::U256,
    crossdb_types::num::F16,
    crossdb_types::num::F128,
    crossdb_types::num::F256,
    crossdb_types::time::Date,
    crossdb_types::time::Time,
    crossdb_types::time::Timestamp,
    crossdb_types::time::IntervalYm,
    crossdb_types::time::IntervalDs,
    crossdb_types::uuid::Uuid,
    crossdb_types::document::Document,
    crossdb_types::hierarchy::Hierarchy,
    crossdb_types::value::GraphElement
);

impl Same for f32 {
    fn same(&self, other: &Self) -> bool {
        self.to_bits() == other.to_bits()
    }
}

impl Same for f64 {
    fn same(&self, other: &Self) -> bool {
        self.to_bits() == other.to_bits()
    }
}

impl Same for crossdb_types::num::Decimal {
    fn same(&self, other: &Self) -> bool {
        self.coefficient() == other.coefficient() && self.scale() == other.scale()
    }
}

impl Same for crossdb_types::time::TimeTz {
    fn same(&self, other: &Self) -> bool {
        self.ticks() == other.ticks() && self.offset() == other.offset()
    }
}

impl Same for crossdb_types::time::TimestampTz {
    fn same(&self, other: &Self) -> bool {
        self.utc() == other.utc() && self.offset() == other.offset()
    }
}

impl<T: Same> Same for Option<T> {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => true,
            _ => false,
        }
    }
}

/// A setter's tracking step on a loaded entity (decisions 7 and 8). `old` is the value just replaced and `new` the
/// value now held. The first change to column `bit` keeps `old` in `slot` and sets the bit; a change back to the kept
/// original drops it and clears the bit.
pub fn track<T: Same, const N: usize>(
    dirty: &mut Bits<N>,
    bit: usize,
    slot: &mut Option<T>,
    old: T,
    new: &T,
) {
    match slot {
        None => {
            if !old.same(new) {
                *slot = Some(old);
                dirty.set(bit);
            }
        }
        Some(original) => {
            if original.same(new) {
                *slot = None;
                dirty.clear(bit);
            }
        }
    }
}

/// A borrowed view value made owned, for an entity's field: `&str` to `String`, `&[u8]` to `Vec<u8>`, a graph element
/// cloned, and the same through `Option`. Generated `from_view` calls [`own`] on these.
pub trait Own {
    type Owned;
    fn own(self) -> Self::Owned;
}

impl Own for &str {
    type Owned = String;
    fn own(self) -> String {
        self.to_string()
    }
}

impl Own for &[u8] {
    type Owned = Vec<u8>;
    fn own(self) -> Vec<u8> {
        self.to_vec()
    }
}

impl Own for &crossdb_types::value::GraphElement {
    type Owned = crossdb_types::value::GraphElement;
    fn own(self) -> Self::Owned {
        self.clone()
    }
}

impl<T: Own> Own for Option<T> {
    type Owned = Option<T::Owned>;
    fn own(self) -> Self::Owned {
        self.map(Own::own)
    }
}

/// [`Own::own`], as a function.
pub fn own<T: Own>(value: T) -> T::Owned {
    value.own()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_keeps_the_original_and_a_revert_drops_it() {
        let mut dirty = Bits::<1>::default();
        let mut slot = None;
        track(&mut dirty, 3, &mut slot, "a".to_string(), &"b".to_string());
        assert!(dirty.get(3));
        assert_eq!(slot.as_deref(), Some("a"));
        track(&mut dirty, 3, &mut slot, "b".to_string(), &"c".to_string());
        assert_eq!(slot.as_deref(), Some("a"), "the first original is kept");
        track(&mut dirty, 3, &mut slot, "c".to_string(), &"a".to_string());
        assert!(dirty.is_empty());
        assert_eq!(slot, None);
    }

    #[test]
    fn floats_compare_by_bits() {
        assert!(f64::NAN.same(&f64::NAN));
        assert!(!0.0f64.same(&-0.0));
        let d = |c, s| crossdb_types::num::Decimal::new(c, s).unwrap();
        assert!(!d(10, 1).same(&d(100, 2)), "1.0 and 1.00 differ");
    }

    #[test]
    fn bits_span_words() {
        let mut b = Bits::<2>::default();
        b.set(0);
        b.set(64);
        b.set(127);
        assert_eq!(b.iter().collect::<Vec<_>>(), [0, 64, 127]);
        b.clear(64);
        assert_eq!(b.words(), &[1, 1 << 63]);
    }
}
