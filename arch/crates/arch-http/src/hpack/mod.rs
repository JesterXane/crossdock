//! HPACK, header compression for HTTP/2 ([RFC 7541](https://www.rfc-editor.org/rfc/rfc7541)).
//!
//! - [`Decoder`]: every representation of §6, the dynamic table of §4 with its size limit, and Huffman strings.
//!   It always decodes a whole block, even past the header list limit, so its table stays in step with the peer's
//!   encoder (RFC 9113 §4.3); fields past the limit are counted, not kept.
//! - [`Encoder`]: static-table indexes where an entry matches, otherwise literals without indexing, Huffman-coded
//!   when shorter. It never adds to the dynamic table, so it never needs a table size update and the order in which
//!   blocks are sent cannot desynchronize the peer.
//!
//! Test vectors: RFC 7541 Appendix C (the integer examples of C.1 and every request and response of C.3 to C.6).

pub mod huffman;
mod tables;
#[cfg(test)]
mod vectors;

use std::collections::VecDeque;

pub(crate) use tables::STATIC;

/// The per-entry overhead of §4.1.
pub const ENTRY_OVERHEAD: usize = 32;

/// Why a header block was refused: a COMPRESSION_ERROR in HTTP/2 (RFC 9113 §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HpackError {
    /// The block ended inside a representation.
    Truncated,
    /// An integer larger than 2^32 − 1.
    IntegerOverflow,
    /// Index 0, or an index past the end of the static and dynamic tables.
    BadIndex,
    /// A dynamic table size update larger than the limit, or after the first field of a block.
    BadSizeUpdate,
    Huffman(huffman::HuffmanError),
}

/// Decodes an integer with an `n`-bit prefix (§5.1) from `input[*at..]`. The prefix bits are the low `n` bits of
/// the first byte.
pub fn decode_int(input: &[u8], at: &mut usize, n: u8) -> Result<u32, HpackError> {
    let first = *input.get(*at).ok_or(HpackError::Truncated)?;
    *at += 1;
    let max = (1u32 << n) - 1;
    let mut v = u32::from(first) & max;
    if v < max {
        return Ok(v);
    }
    let mut shift = 0u32;
    loop {
        let b = *input.get(*at).ok_or(HpackError::Truncated)?;
        *at += 1;
        let add = u64::from(b & 0x7f) << shift;
        let sum = u64::from(v) + add;
        if shift > 28 || sum > u64::from(u32::MAX) {
            return Err(HpackError::IntegerOverflow);
        }
        v = sum as u32;
        if b & 0x80 == 0 {
            return Ok(v);
        }
        shift += 7;
    }
}

/// Appends `v` with an `n`-bit prefix; `flags` are the first byte's bits above the prefix.
pub fn encode_int(v: u32, n: u8, flags: u8, out: &mut Vec<u8>) {
    let max = (1u32 << n) - 1;
    if v < max {
        out.push(flags | v as u8);
        return;
    }
    out.push(flags | max as u8);
    let mut rest = v - max;
    while rest >= 128 {
        out.push((rest & 0x7f) as u8 | 0x80);
        rest >>= 7;
    }
    out.push(rest as u8);
}

fn decode_string(input: &[u8], at: &mut usize) -> Result<Vec<u8>, HpackError> {
    let huffman = input.get(*at).ok_or(HpackError::Truncated)? & 0x80 != 0;
    let len = decode_int(input, at, 7)? as usize;
    let end = at
        .checked_add(len)
        .filter(|&e| e <= input.len())
        .ok_or(HpackError::Truncated)?;
    let raw = &input[*at..end];
    *at = end;
    if huffman {
        huffman::decode(raw).map_err(HpackError::Huffman)
    } else {
        Ok(raw.to_vec())
    }
}

fn encode_string(s: &[u8], out: &mut Vec<u8>) {
    let h = huffman::encoded_len(s);
    if h < s.len() {
        encode_int(h as u32, 7, 0x80, out);
        out.extend_from_slice(&huffman::encode(s));
    } else {
        encode_int(s.len() as u32, 7, 0, out);
        out.extend_from_slice(s);
    }
}

/// A decoded header list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decoded {
    /// The fields, in order, up to the header list limit.
    pub fields: Vec<(Vec<u8>, Vec<u8>)>,
    /// The list's size by RFC 9113 §6.5.2 (name + value + 32 per field), counting every field.
    pub list_size: usize,
    /// Whether some fields were dropped because the list was larger than the limit.
    pub too_large: bool,
}

/// The decoder of one direction of one connection.
pub struct Decoder {
    table: VecDeque<(Vec<u8>, Vec<u8>)>,
    size: usize,
    /// The table's current maximum size, as set by the last size update.
    max_size: usize,
    /// The largest maximum the peer may set: our SETTINGS_HEADER_TABLE_SIZE.
    limit: usize,
}

impl Decoder {
    pub fn new(limit: usize) -> Decoder {
        Decoder {
            table: VecDeque::new(),
            size: 0,
            max_size: limit,
            limit,
        }
    }

    /// The dynamic table's size in octets (§4.1).
    pub fn table_size(&self) -> usize {
        self.size
    }

    fn get(&self, index: u32) -> Result<(Vec<u8>, Vec<u8>), HpackError> {
        let i = index as usize;
        if i == 0 {
            return Err(HpackError::BadIndex);
        }
        if i <= STATIC.len() {
            let (n, v) = STATIC[i - 1];
            return Ok((n.as_bytes().to_vec(), v.as_bytes().to_vec()));
        }
        self.table
            .get(i - STATIC.len() - 1)
            .cloned()
            .ok_or(HpackError::BadIndex)
    }

    fn evict_to(&mut self, max: usize) {
        while self.size > max {
            match self.table.pop_back() {
                Some((n, v)) => self.size -= n.len() + v.len() + ENTRY_OVERHEAD,
                None => break,
            }
        }
    }

    fn insert(&mut self, name: Vec<u8>, value: Vec<u8>) {
        let size = name.len() + value.len() + ENTRY_OVERHEAD;
        if size > self.max_size {
            // §4.4: an entry larger than the table empties it and is not added.
            self.table.clear();
            self.size = 0;
            return;
        }
        self.evict_to(self.max_size - size);
        self.table.push_front((name, value));
        self.size += size;
    }

    /// Decodes one complete header block. `max_list` is the header list size limit (SETTINGS_MAX_HEADER_LIST_SIZE).
    pub fn decode(&mut self, block: &[u8], max_list: usize) -> Result<Decoded, HpackError> {
        let mut out = Decoded::default();
        let mut at = 0;
        let mut seen_field = false;
        while at < block.len() {
            let b = block[at];
            let (name, value) = if b & 0x80 != 0 {
                // §6.1 indexed header field.
                let i = decode_int(block, &mut at, 7)?;
                self.get(i)?
            } else if b & 0xe0 == 0x20 {
                // §6.3 dynamic table size update: only before the block's first field (§4.2).
                if seen_field {
                    return Err(HpackError::BadSizeUpdate);
                }
                let size = decode_int(block, &mut at, 5)? as usize;
                if size > self.limit {
                    return Err(HpackError::BadSizeUpdate);
                }
                self.max_size = size;
                self.evict_to(size);
                continue;
            } else {
                // §6.2.1 with incremental indexing (01), §6.2.2 without (0000), §6.2.3 never indexed (0001).
                let (indexing, prefix) = if b & 0xc0 == 0x40 {
                    (true, 6)
                } else {
                    (false, 4)
                };
                let i = decode_int(block, &mut at, prefix)?;
                let name = if i == 0 {
                    decode_string(block, &mut at)?
                } else {
                    self.get(i)?.0
                };
                let value = decode_string(block, &mut at)?;
                if indexing {
                    self.insert(name.clone(), value.clone());
                }
                (name, value)
            };
            seen_field = true;
            let size = name.len() + value.len() + ENTRY_OVERHEAD;
            out.list_size = out.list_size.saturating_add(size);
            if out.list_size > max_list {
                out.too_large = true;
            } else {
                out.fields.push((name, value));
            }
        }
        Ok(out)
    }
}

/// The encoder of one direction of one connection (see the module comment).
#[derive(Default)]
pub struct Encoder;

impl Encoder {
    /// Appends the block for `fields` (names already lowercase).
    pub fn encode<'a>(
        &mut self,
        fields: impl IntoIterator<Item = (&'a [u8], &'a [u8])>,
        out: &mut Vec<u8>,
    ) {
        for (name, value) in fields {
            let mut name_index = 0;
            let mut full = 0;
            for (i, (n, v)) in STATIC.iter().enumerate() {
                if n.as_bytes() == name {
                    if name_index == 0 {
                        name_index = i + 1;
                    }
                    if v.as_bytes() == value {
                        full = i + 1;
                        break;
                    }
                }
            }
            if full != 0 {
                encode_int(full as u32, 7, 0x80, out);
            } else {
                // §6.2.2 literal without indexing.
                encode_int(name_index as u32, 4, 0, out);
                if name_index == 0 {
                    encode_string(name, out);
                }
                encode_string(value, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::vectors::VECTORS;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn rfc_7541_c1_integers() {
        let mut out = Vec::new();
        encode_int(10, 5, 0, &mut out);
        assert_eq!(out, [0b01010]);
        out.clear();
        encode_int(1337, 5, 0, &mut out);
        assert_eq!(out, [0b11111, 0b1001_1010, 0b0000_1010]);
        out.clear();
        encode_int(42, 8, 0, &mut out);
        assert_eq!(out, [42]);
        let mut at = 0;
        assert_eq!(
            decode_int(&[0b11111, 0b1001_1010, 0b0000_1010], &mut at, 5),
            Ok(1337)
        );
        assert_eq!(at, 3);
        let mut at = 0;
        assert_eq!(
            decode_int(&[0x1f, 0xff, 0xff, 0xff, 0xff, 0x7f], &mut at, 5),
            Err(HpackError::IntegerOverflow)
        );
        let mut at = 0;
        assert_eq!(
            decode_int(&[0x1f, 0x80], &mut at, 5),
            Err(HpackError::Truncated)
        );
    }

    #[test]
    fn rfc_7541_appendix_c_sequences() {
        // Each section's three blocks share one decoder; C.5 and C.6 use a 256-octet table.
        let mut dec = Decoder::new(4096);
        for (section, block, fields, table_size) in VECTORS {
            if section.ends_with(".1") {
                let limit = if section.starts_with("C.5") || section.starts_with("C.6") {
                    256
                } else {
                    4096
                };
                dec = Decoder::new(limit);
            }
            let got = dec
                .decode(&hex(block), 1 << 20)
                .unwrap_or_else(|e| panic!("{section}: {e:?}"));
            let want: Vec<(Vec<u8>, Vec<u8>)> = fields
                .iter()
                .map(|(n, v)| (n.as_bytes().to_vec(), v.as_bytes().to_vec()))
                .collect();
            assert_eq!(got.fields, want, "{section}");
            assert_eq!(dec.table_size(), *table_size, "{section}");
        }
    }

    #[test]
    fn encoder_output_decodes_to_its_input() {
        let fields: Vec<(&[u8], &[u8])> = vec![
            (b":status", b"200"),
            (b":status", b"413"),
            (b"content-type", b"application/problem+json"),
            (b"x-custom", b"value with spaces"),
            (b"date", b"Sun, 06 Nov 1994 08:49:37 GMT"),
        ];
        let mut out = Vec::new();
        Encoder.encode(fields.iter().copied(), &mut out);
        assert_eq!(out[0], 0x88, ":status 200 is static index 8");
        let got = Decoder::new(4096).decode(&out, 1 << 20).unwrap();
        let got: Vec<(&[u8], &[u8])> = got
            .fields
            .iter()
            .map(|(n, v)| (n.as_slice(), v.as_slice()))
            .collect();
        assert_eq!(got, fields);
    }

    #[test]
    fn bad_blocks_are_refused() {
        let mut d = Decoder::new(4096);
        assert_eq!(d.decode(&[0x80], 1 << 20), Err(HpackError::BadIndex));
        assert_eq!(
            d.decode(&[0xbe], 1 << 20),
            Err(HpackError::BadIndex),
            "index 62 with an empty dynamic table"
        );
        // A size update above the limit, and one after a field.
        assert_eq!(
            d.decode(&[0x3f, 0xe2, 0x1f], 1 << 20),
            Err(HpackError::BadSizeUpdate)
        );
        assert_eq!(
            d.decode(&[0x82, 0x20], 1 << 20),
            Err(HpackError::BadSizeUpdate)
        );
        assert!(d.decode(&[0x20, 0x82], 1 << 20).is_ok());
        assert_eq!(
            d.decode(&[0x40, 0x05, b'a'], 1 << 20),
            Err(HpackError::Truncated)
        );
    }

    #[test]
    fn list_limit_counts_but_keeps_the_table_in_step() {
        let mut d = Decoder::new(4096);
        // Literal with indexing, new name "a" (len 1) value "b": 1 + 1 + 32 = 34 octets.
        let block = [0x40, 0x01, b'a', 0x01, b'b', 0x40, 0x01, b'c', 0x01, b'd'];
        let got = d.decode(&block, 40).unwrap();
        assert!(got.too_large);
        assert_eq!(got.fields.len(), 1);
        assert_eq!(got.list_size, 68);
        assert_eq!(d.table_size(), 68, "both entries were still added");
    }

    #[test]
    fn oversized_entry_empties_the_table() {
        let mut d = Decoder::new(40);
        d.decode(&[0x40, 0x01, b'a', 0x01, b'b'], 1 << 20).unwrap();
        assert_eq!(d.table_size(), 34);
        d.decode(
            &[
                0x40, 0x01, b'a', 0x08, b'x', b'x', b'x', b'x', b'x', b'x', b'x', b'x',
            ],
            1 << 20,
        )
        .unwrap();
        assert_eq!(d.table_size(), 0);
    }
}
