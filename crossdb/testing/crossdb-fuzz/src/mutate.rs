//! Input mutation (DB 6, JAM-733).
//!
//! Two kinds of mutation, chosen per input:
//!
//! - **Byte mutations** in the style of libFuzzer and AFL's "havoc" stage: a stack of 1 to 16 random edits (bit
//!   flips, "interesting" integers, small arithmetic, random bytes, inserts, deletes, copies, dictionary tokens and
//!   splicing with another corpus input). The interesting values are AFL's (`config.h`, `INTERESTING_8`, `_16` and
//!   `_32`: <https://github.com/google/AFL/blob/master/config.h>).
//! - **Spec-driven mutations** (rule 17 "Invent", approved 2026-12-08): a target that declares its format's layout
//!   ([`Layout`]) gets edits aimed at one field at a time (its integer boundaries, its length, its bytes), and its
//!   checksums recomputed afterwards, so most mutants pass the format's integrity checks and reach the code behind
//!   them. One mutant in 16 skips the fix-up, so the checks themselves stay tested.

use crossdb_prims::rng::Xoshiro256StarStar;

/// AFL's interesting 8-, 16- and 32-bit values.
pub const INTERESTING_8: [i8; 9] = [-128, -1, 0, 1, 16, 32, 64, 100, 127];
pub const INTERESTING_16: [i16; 10] = [-32768, -129, 128, 255, 256, 512, 1000, 1024, 4096, 32767];
pub const INTERESTING_32: [i32; 8] = [
    -2147483648,
    -100663046,
    -32769,
    32768,
    65535,
    65536,
    100663045,
    2147483647,
];

/// Byte order of an integer field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endian {
    Little,
    Big,
}

/// What a field of a format holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// A fixed marker (magic number, version). Mutated rarely.
    Magic,
    /// An unsigned integer of the field's width (1, 2, 4 or 8 bytes).
    Int(Endian),
    /// A length or count: mutated toward boundaries around the input's real size.
    Len(Endian),
    /// The byte length of another field of the same input, `of` being that field's index in the layout's field list
    /// (approved 2026-12-09). Mutated like `Len`, and also around the measured field's real length. The shrinker
    /// deletes bytes from the measured field and lowers this length in the same step.
    LenOf { endian: Endian, of: usize },
    /// Opaque bytes.
    Bytes,
    /// A checksum the fix-up recomputes. Mutating it directly tests the rejection path.
    Checksum,
}

/// One field of an input: `start..end` and its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub start: usize,
    pub end: usize,
    pub kind: FieldKind,
}

/// A target's format layout: where the fields of a given input are, and how to repair its checksums.
#[derive(Clone, Copy)]
pub struct Layout {
    /// The fields of an input, found leniently (an input too short or malformed yields the fields that fit).
    pub fields: fn(&[u8]) -> Vec<Field>,
    /// Recomputes every checksum of an input in place, as far as its structure can be found.
    pub fix: fn(&mut [u8]),
}

/// The mutator: a random generator, a dictionary, a maximum length and an optional layout.
pub struct Mutator {
    rng: Xoshiro256StarStar,
    dictionary: Vec<Vec<u8>>,
    max_len: usize,
    layout: Option<Layout>,
}

impl Mutator {
    pub fn new(seed: u64, max_len: usize, dictionary: &[&[u8]], layout: Option<Layout>) -> Mutator {
        Mutator {
            rng: Xoshiro256StarStar::seed_from_u64(seed),
            dictionary: dictionary.iter().map(|t| t.to_vec()).collect(),
            max_len: max_len.max(1),
            layout,
        }
    }

    pub fn below(&mut self, n: usize) -> usize {
        if n <= 1 {
            0
        } else {
            self.rng.below(n as u64) as usize
        }
    }

    fn chance(&mut self, one_in: u64) -> bool {
        self.rng.below(one_in) == 0
    }

    /// Mutates `data` in place. `other` is another corpus input to splice with, if any.
    pub fn mutate(&mut self, data: &mut Vec<u8>, other: Option<&[u8]>) {
        let layout = self.layout;
        match layout {
            Some(l) if self.chance(2) => {
                let edits = 1 << self.below(3);
                for _ in 0..edits {
                    self.field_edit(data, &l);
                }
                if !self.chance(16) {
                    (l.fix)(data);
                }
            }
            _ => {
                let edits = 1 << self.below(5);
                for _ in 0..edits {
                    self.byte_edit(data, other);
                }
                if let Some(l) = layout
                    && !self.chance(16)
                {
                    (l.fix)(data);
                }
            }
        }
        data.truncate(self.max_len);
    }

    /// Writes `value` as a `width`-byte integer at `at`.
    pub fn put_int(data: &mut [u8], at: usize, width: usize, value: u64, endian: Endian) {
        let le = value.to_le_bytes();
        for k in 0..width {
            data[at + k] = match endian {
                Endian::Little => le[k],
                Endian::Big => le[width - 1 - k],
            };
        }
    }

    /// Reads the `width`-byte integer at `at`.
    pub fn get_int(data: &[u8], at: usize, width: usize, endian: Endian) -> u64 {
        let mut v = 0u64;
        for k in 0..width {
            let b = match endian {
                Endian::Little => data[at + width - 1 - k],
                Endian::Big => data[at + k],
            };
            v = (v << 8) | u64::from(b);
        }
        v
    }

    fn interesting(&mut self, width: usize) -> u64 {
        match width {
            1 => *self.pick(&INTERESTING_8) as u8 as u64,
            2 => {
                if self.chance(2) {
                    *self.pick(&INTERESTING_16) as u16 as u64
                } else {
                    *self.pick(&INTERESTING_8) as i16 as u16 as u64
                }
            }
            _ => {
                let v = match self.below(3) {
                    0 => *self.pick(&INTERESTING_32) as i64,
                    1 => *self.pick(&INTERESTING_16) as i64,
                    _ => *self.pick(&INTERESTING_8) as i64,
                };
                let mask = if width >= 8 {
                    u64::MAX
                } else {
                    (1u64 << (width * 8)) - 1
                };
                (v as u64) & mask
            }
        }
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    fn random_range(&mut self, len: usize) -> (usize, usize) {
        let start = self.below(len);
        let max = (len - start).min(64);
        let n = 1 + self.below(max);
        (start, start + n)
    }

    /// One havoc edit.
    fn byte_edit(&mut self, data: &mut Vec<u8>, other: Option<&[u8]>) {
        let len = data.len();
        match self.below(16) {
            0 if len > 0 => {
                let i = self.below(len * 8);
                data[i / 8] ^= 1 << (i % 8);
            }
            1 if len > 0 => {
                let i = self.below(len);
                data[i] = self.interesting(1) as u8;
            }
            2 | 3 if len > 0 => {
                let width = [2usize, 4, 8][self.below(3)];
                if len >= width {
                    let at = self.below(len - width + 1);
                    let endian = if self.chance(2) {
                        Endian::Little
                    } else {
                        Endian::Big
                    };
                    let v = self.interesting(width);
                    Self::put_int(data, at, width, v, endian);
                }
            }
            4 if len > 0 => {
                let width = [1usize, 2, 4, 8][self.below(4)];
                if len >= width {
                    let at = self.below(len - width + 1);
                    let endian = if self.chance(2) {
                        Endian::Little
                    } else {
                        Endian::Big
                    };
                    let delta = 1 + self.below(35) as u64;
                    let v = Self::get_int(data, at, width, endian);
                    let v = if self.chance(2) {
                        v.wrapping_add(delta)
                    } else {
                        v.wrapping_sub(delta)
                    };
                    Self::put_int(data, at, width, v, endian);
                }
            }
            5 if len > 0 => {
                let i = self.below(len);
                data[i] = self.rng.next_u64() as u8;
            }
            6 if len > 1 => {
                let (s, e) = self.random_range(len);
                data.drain(s..e);
            }
            7 if len < self.max_len => {
                let at = self.below(len + 1);
                let n = (1 + self.below(16)).min(self.max_len - len);
                let mut bytes = vec![0u8; n];
                if self.chance(2) {
                    self.rng.fill_bytes(&mut bytes);
                } else {
                    bytes.fill(self.rng.next_u64() as u8);
                }
                data.splice(at..at, bytes);
            }
            8 if len > 1 => {
                // Copy a range over another place (overwrite).
                let (s, e) = self.random_range(len);
                let piece = data[s..e].to_vec();
                let at = self.below(len);
                for (k, b) in piece.into_iter().enumerate() {
                    if at + k < len {
                        data[at + k] = b;
                    }
                }
            }
            9 if len > 0 && len < self.max_len => {
                // Duplicate a range in place (insert).
                let (s, e) = self.random_range(len);
                let piece = data[s..e].to_vec();
                let at = self.below(len + 1);
                data.splice(at..at, piece);
            }
            10 | 11 if !self.dictionary.is_empty() => {
                let k = self.below(self.dictionary.len());
                let token = self.dictionary[k].clone();
                if self.chance(2) || len < token.len() {
                    let at = self.below(len + 1);
                    data.splice(at..at, token);
                } else {
                    let at = self.below(len - token.len() + 1);
                    data[at..at + token.len()].copy_from_slice(&token);
                }
            }
            12 | 13 => {
                if let Some(o) = other
                    && !o.is_empty()
                {
                    // Splice: a prefix of this input, then a suffix of the other.
                    let cut_a = self.below(len + 1);
                    let cut_b = self.below(o.len());
                    data.truncate(cut_a);
                    data.extend_from_slice(&o[cut_b..]);
                }
            }
            14 if len > 1 => {
                let (a, b) = (self.below(len), self.below(len));
                data.swap(a, b);
            }
            15 if len > 0 => {
                let n = self.below(len);
                data.truncate(n.max(1));
            }
            _ => {
                // The chosen edit does not apply to this input; insert one random byte instead.
                if len < self.max_len {
                    let at = self.below(len + 1);
                    data.insert(at, self.rng.next_u64() as u8);
                }
            }
        }
    }

    /// One edit aimed at a field of the layout.
    fn field_edit(&mut self, data: &mut Vec<u8>, layout: &Layout) {
        // `all` keeps the layout's own numbering, which `LenOf { of }` refers to.
        let all = (layout.fields)(data);
        let fields: Vec<Field> = all
            .iter()
            .copied()
            .filter(|f| f.start < f.end && f.end <= data.len())
            .collect();
        if fields.is_empty() {
            self.byte_edit(data, None);
            return;
        }
        let f = fields[self.below(fields.len())];
        let width = f.end - f.start;
        match f.kind {
            FieldKind::Magic => {
                if self.chance(8) {
                    let i = f.start + self.below(width);
                    data[i] ^= 1 << self.below(8);
                }
            }
            FieldKind::Int(endian) | FieldKind::Len(endian) | FieldKind::LenOf { endian, .. }
                if width <= 8 =>
            {
                let current = Self::get_int(data, f.start, width, endian);
                let v = match self.below(4) {
                    0 => self.interesting(width),
                    1 => current.wrapping_add(1 + self.below(16) as u64),
                    2 => current.wrapping_sub(1 + self.below(16) as u64),
                    _ => {
                        if !matches!(f.kind, FieldKind::Int(_)) {
                            // Around the real sizes: what remains after the field, the whole input, and for `LenOf`
                            // the measured field's own length.
                            let rest = (data.len() - f.end) as u64;
                            let measured = match f.kind {
                                FieldKind::LenOf { of, .. } => {
                                    all.get(of).map_or(0, |m| (m.end - m.start) as u64)
                                }
                                _ => 0,
                            };
                            let around = [rest, data.len() as u64, measured];
                            let base = around[self.below(3)];
                            base.wrapping_add(self.below(3) as u64).wrapping_sub(1)
                        } else {
                            self.rng.next_u64()
                        }
                    }
                };
                Self::put_int(data, f.start, width, v, endian);
            }
            FieldKind::Checksum => {
                let i = f.start + self.below(width);
                data[i] = self.rng.next_u64() as u8;
            }
            _ => {
                // Bytes (or an integer wider than 8): edit inside the field only.
                let mut piece = data[f.start..f.end].to_vec();
                for _ in 0..1 + self.below(4) {
                    if piece.is_empty() {
                        break;
                    }
                    let i = self.below(piece.len());
                    piece[i] = match self.below(3) {
                        0 => piece[i] ^ (1 << self.below(8)),
                        1 => self.interesting(1) as u8,
                        _ => self.rng.next_u64() as u8,
                    };
                }
                data[f.start..f.end].copy_from_slice(&piece);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutants_respect_max_len_and_vary() {
        let mut m = Mutator::new(1, 64, &[b"MAGIC"], None);
        let mut distinct = std::collections::HashSet::new();
        let n = if cfg!(miri) { 200 } else { 2000 };
        for _ in 0..n {
            let mut d = b"hello world".to_vec();
            m.mutate(&mut d, Some(b"other input"));
            assert!(d.len() <= 64);
            distinct.insert(d);
        }
        assert!(
            distinct.len() > n * 3 / 4,
            "only {} distinct mutants",
            distinct.len()
        );
    }

    #[test]
    fn mutating_an_empty_input_grows_it() {
        let mut m = Mutator::new(2, 64, &[], None);
        let grew = (0..100).any(|_| {
            let mut d = Vec::new();
            m.mutate(&mut d, None);
            !d.is_empty()
        });
        assert!(grew);
    }

    fn fields(d: &[u8]) -> Vec<Field> {
        let mut f = vec![Field {
            start: 0,
            end: 2.min(d.len()),
            kind: FieldKind::Magic,
        }];
        if d.len() >= 4 {
            f.push(Field {
                start: 2,
                end: 4,
                kind: FieldKind::Len(Endian::Little),
            });
        }
        if d.len() >= 5 {
            f.push(Field {
                start: d.len() - 1,
                end: d.len(),
                kind: FieldKind::Checksum,
            });
        }
        f
    }

    fn fix(d: &mut [u8]) {
        if d.len() >= 5 {
            let n = d.len();
            d[n - 1] = d[..n - 1].iter().fold(0u8, |a, &b| a.wrapping_add(b));
        }
    }

    #[test]
    fn spec_driven_mutants_mostly_keep_magic_and_checksum_valid() {
        let layout = Layout { fields, fix };
        let mut m = Mutator::new(3, 256, &[], Some(layout));
        let (mut valid, mut total) = (0, 0);
        for _ in 0..if cfg!(miri) { 300 } else { 4000 } {
            let mut d = vec![0xCA, 0xFE, 4, 0, 9, 9, 9, 0];
            fix(&mut d);
            m.mutate(&mut d, None);
            total += 1;
            let ok_magic = d.len() >= 2 && d[..2] == [0xCA, 0xFE];
            let mut fixed = d.clone();
            fix(&mut fixed);
            if ok_magic && fixed == d {
                valid += 1;
            }
        }
        // Half the mutants are field edits and 15 in 16 of all mutants are fixed up, so most stay well-formed.
        assert!(
            valid * 2 > total,
            "{valid} of {total} mutants were well-formed"
        );
    }
}
