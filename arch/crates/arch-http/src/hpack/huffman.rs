//! The HPACK Huffman code ([RFC 7541 §5.2](https://www.rfc-editor.org/rfc/rfc7541#section-5.2), table in Appendix B).

use super::tables::HUFFMAN;
use std::sync::OnceLock;

const EOS: u16 = 256;
/// A tree node's child: a node index, or a leaf with `LEAF | symbol`.
const LEAF: u16 = 0x8000;
const NONE: u16 = u16::MAX;

/// The decoding tree, built once from the table: node `i` has children `[bit 0, bit 1]`.
fn tree() -> &'static [[u16; 2]] {
    static TREE: OnceLock<Vec<[u16; 2]>> = OnceLock::new();
    TREE.get_or_init(|| {
        let mut nodes = vec![[NONE, NONE]];
        for (sym, &(code, len)) in HUFFMAN.iter().enumerate() {
            let mut at = 0usize;
            for i in (0..len).rev() {
                let bit = ((code >> i) & 1) as usize;
                if i == 0 {
                    nodes[at][bit] = LEAF | sym as u16;
                } else {
                    if nodes[at][bit] == NONE {
                        nodes.push([NONE, NONE]);
                        nodes[at][bit] = (nodes.len() - 1) as u16;
                    }
                    at = nodes[at][bit] as usize;
                }
            }
        }
        nodes
    })
}

/// Why a Huffman string was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HuffmanError {
    /// The EOS symbol inside the string (§5.2: "MUST be treated as a decoding error").
    Eos,
    /// Padding longer than 7 bits, or padding that is not the most significant bits of EOS (all ones).
    Padding,
    /// A bit sequence that is no code.
    Invalid,
}

/// Decodes a Huffman-coded string literal.
pub fn decode(input: &[u8]) -> Result<Vec<u8>, HuffmanError> {
    let tree = tree();
    let mut out = Vec::with_capacity(input.len() * 8 / 5);
    let mut at = 0usize;
    // Bits read since the last symbol, and whether all of them were ones.
    let mut pending = 0u32;
    let mut all_ones = true;
    for &byte in input {
        for i in (0..8).rev() {
            let bit = ((byte >> i) & 1) as usize;
            pending += 1;
            all_ones &= bit == 1;
            let next = tree[at][bit];
            if next == NONE {
                return Err(HuffmanError::Invalid);
            }
            if next & LEAF != 0 {
                let sym = next & !LEAF;
                if sym == EOS {
                    return Err(HuffmanError::Eos);
                }
                out.push(sym as u8);
                at = 0;
                pending = 0;
                all_ones = true;
            } else {
                at = next as usize;
            }
        }
    }
    if pending > 7 || !all_ones {
        return Err(HuffmanError::Padding);
    }
    Ok(out)
}

/// The Huffman coding of `input`, padded with the most significant bits of EOS.
pub fn encode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut acc: u64 = 0;
    let mut bits = 0u32;
    for &b in input {
        let (code, len) = HUFFMAN[b as usize];
        acc = (acc << len) | u64::from(code);
        bits += u32::from(len);
        while bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
        acc &= (1u64 << bits) - 1;
    }
    if bits > 0 {
        out.push(((acc << (8 - bits)) | ((1u64 << (8 - bits)) - 1)) as u8);
    }
    out
}

/// The length of [`encode`]'s output, without building it.
pub fn encoded_len(input: &[u8]) -> usize {
    let bits: usize = input
        .iter()
        .map(|&b| usize::from(HUFFMAN[b as usize].1))
        .sum();
    bits.div_ceil(8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_7541_c4_strings() {
        // RFC 7541 C.4.1: "www.example.com" is f1e3 c2e5 f23a 6ba0 ab90 f4ff.
        let www = [
            0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab, 0x90, 0xf4, 0xff,
        ];
        assert_eq!(decode(&www).unwrap(), b"www.example.com");
        assert_eq!(encode(b"www.example.com"), www);
        assert_eq!(encoded_len(b"www.example.com"), 12);
        // C.4.2: "no-cache" is a8eb 1064 9cbf.
        assert_eq!(encode(b"no-cache"), [0xa8, 0xeb, 0x10, 0x64, 0x9c, 0xbf]);
    }

    #[test]
    fn every_byte_round_trips() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(decode(&encode(&all)).unwrap(), all);
        assert_eq!(decode(&[]).unwrap(), b"");
    }

    #[test]
    fn bad_padding_and_eos_are_refused() {
        // "0" is 00000 (5 bits): padding of three ones is fine, of three zeros is not.
        assert_eq!(decode(&[0b0000_0111]).unwrap(), b"0");
        assert_eq!(decode(&[0b0000_0000]), Err(HuffmanError::Padding));
        assert_eq!(decode(&[0b0000_0100]), Err(HuffmanError::Padding));
        // A whole byte of ones is more than 7 bits of padding.
        assert_eq!(decode(&[0x07, 0xff]), Err(HuffmanError::Padding));
        // EOS is 30 ones.
        assert_eq!(decode(&[0xff, 0xff, 0xff, 0xff]), Err(HuffmanError::Eos));
    }
}
