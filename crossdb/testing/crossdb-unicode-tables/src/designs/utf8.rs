//! Candidate 3: lookup driven by the UTF-8 bytes. The table's shape follows UTF-8's own:
//!
//! - 1 byte (U+0000 to U+007F): `ascii[b0]`;
//! - 2 bytes (U+0080 to U+07FF): `two[((b0 & 0x1F) << 6 | (b1 & 0x3F)) - 0x80]`, one load and no stage-1;
//! - 3 and 4 bytes: the bits of every byte but the last are exactly `c >> 6`, so they index stage 1 directly, and
//!   the last byte's low 6 bits are the offset in the 64-entry data block.
//!
//! The text is walked byte by byte; a code point is never assembled. ICU has UTF-8 trie macros in the same spirit
//! (`UCPTRIE_FAST_U8_NEXT`); this design fuses that idea with the fold loop and gives 2-byte sequences a direct table.
//! The input must be valid UTF-8, which `&str` guarantees.

use super::{Combined, Design, Elem, Table, compact_blocks, elements};

pub struct Utf8Driven;

pub struct Utf8Table<T> {
    ascii: [T; 128],
    two: Vec<T>,
    /// Data block offsets for `c >> 6` from 0x20 (U+0800) up to `high_start >> 6`.
    stage1: Vec<u32>,
    data: Vec<T>,
    high_start: u32,
    high_value: u32,
}

impl Design for Utf8Driven {
    const NAME: &'static str = "UTF-8-driven";
    type Table<T: Elem> = Utf8Table<T>;
    fn build<T: Elem>(values: &[u32]) -> Utf8Table<T> {
        let high_value = values[0x10FFFF];
        let high_start = (0..values.len())
            .rev()
            .find(|&c| values[c] != high_value)
            .map_or(0, |c| c as u32 + 1)
            .max(0x800)
            .next_multiple_of(64);
        let mut ascii = [T::default(); 128];
        for (c, a) in ascii.iter_mut().enumerate() {
            *a = T::from_u32(values[c]);
        }
        let two = values[0x80..0x800]
            .iter()
            .map(|&v| T::from_u32(v))
            .collect();
        let rest: Vec<T> = elements(&values[0x800..high_start as usize], 64);
        let (data, stage1) = compact_blocks(&rest, 64);
        Utf8Table {
            ascii,
            two,
            stage1,
            data,
            high_start,
            high_value,
        }
    }
}

/// Where one code point's value is, found from its bytes once and shared by every table of [`Combined`].
#[derive(Clone, Copy)]
enum Key {
    Ascii(u8),
    Two(usize),
    /// `c >> 6` minus 0x20, and the low 6 bits.
    Block(usize, u32),
    High,
}

impl<T: Elem> Utf8Table<T> {
    #[inline(always)]
    fn by_key(&self, key: Key) -> u32 {
        match key {
            Key::Ascii(b) => self.ascii[b as usize].to_u32(),
            Key::Two(i) => self.two[i].to_u32(),
            Key::Block(k, low) => self.data[(self.stage1[k] + low) as usize].to_u32(),
            Key::High => self.high_value,
        }
    }

    /// The key of the code point at `b[*i]`, advancing `*i` past it. `limit` is `high_start >> 6`.
    #[inline(always)]
    fn key(b: &[u8], i: &mut usize, limit: usize) -> Key {
        let b0 = b[*i];
        if b0 < 0x80 {
            *i += 1;
            Key::Ascii(b0)
        } else if b0 < 0xE0 {
            let k = (usize::from(b0 & 0x1F) << 6 | usize::from(b[*i + 1] & 0x3F)) - 0x80;
            *i += 2;
            Key::Two(k)
        } else if b0 < 0xF0 {
            let k = usize::from(b0 & 0x0F) << 6 | usize::from(b[*i + 1] & 0x3F);
            let low = u32::from(b[*i + 2] & 0x3F);
            *i += 3;
            if k >= limit {
                Key::High
            } else {
                Key::Block(k - 0x20, low)
            }
        } else {
            let k = usize::from(b0 & 0x07) << 12
                | usize::from(b[*i + 1] & 0x3F) << 6
                | usize::from(b[*i + 2] & 0x3F);
            let low = u32::from(b[*i + 3] & 0x3F);
            *i += 4;
            if k >= limit {
                Key::High
            } else {
                Key::Block(k - 0x20, low)
            }
        }
    }
}

impl<T: Elem> Table for Utf8Table<T> {
    #[inline(always)]
    fn get(&self, c: u32) -> u32 {
        if c < 0x80 {
            self.ascii[c as usize].to_u32()
        } else if c < 0x800 {
            self.two[(c - 0x80) as usize].to_u32()
        } else if c < self.high_start {
            self.data[(self.stage1[((c >> 6) - 0x20) as usize] + (c & 63)) as usize].to_u32()
        } else {
            self.high_value
        }
    }

    fn bytes(&self) -> usize {
        size_of::<[T; 128]>()
            + size_of_val(self.two.as_slice())
            + self.stage1.len() * 4
            + size_of_val(self.data.as_slice())
    }

    fn fold_text(&self, text: &str) -> u64 {
        let b = text.as_bytes();
        let limit = (self.high_start >> 6) as usize;
        let (mut i, mut sum) = (0, 0u64);
        while i < b.len() {
            sum = sum.wrapping_add(u64::from(self.by_key(Self::key(b, &mut i, limit))));
        }
        sum
    }
}

impl Combined<Utf8Driven> {
    /// The combined fold walking the UTF-8 bytes once: each code point's key is found once and read from all ten
    /// tables. The tables' `high_start` differ, so the key uses the largest and each table maps blocks at or above
    /// its own `high_start` to its high value.
    #[inline(never)]
    pub fn fold_utf8(&self, text: &str) -> u64 {
        let b = text.as_bytes();
        let limit = 0x11_0000 >> 6;
        let (mut i, mut sum) = (0, 0u64);
        while i < b.len() {
            let key = Utf8Table::<u8>::key(b, &mut i, limit);
            sum = sum
                .wrapping_add(u64::from(self.gcb.by_key_checked(key)))
                .wrapping_add(u64::from(self.wb.by_key_checked(key)))
                .wrapping_add(u64::from(self.sb.by_key_checked(key)))
                .wrapping_add(u64::from(self.incb.by_key_checked(key)))
                .wrapping_add(u64::from(self.extpict.by_key_checked(key)))
                .wrapping_add(u64::from(self.case.by_key_checked(key)))
                .wrapping_add(u64::from(self.ccc.by_key_checked(key)))
                .wrapping_add(u64::from(self.decomposition.by_key_checked(key)))
                .wrapping_add(u64::from(self.quick_check.by_key_checked(key)))
                .wrapping_add(u64::from(self.ducet.by_key_checked(key)));
        }
        sum
    }
}

impl<T: Elem> Utf8Table<T> {
    #[inline(always)]
    fn by_key_checked(&self, key: Key) -> u32 {
        match key {
            Key::Block(k, _) if k >= self.stage1.len() => self.high_value,
            _ => self.by_key(key),
        }
    }
}
