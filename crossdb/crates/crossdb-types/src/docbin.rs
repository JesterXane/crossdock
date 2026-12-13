//! `doc-binary/1` (CrossDB-Storage-Format, "doc-binary/1"; DB 18 decisions 43, 188 and 190): how a `DOCUMENT` is
//! stored. It has the nodes and tags of the canonical document encoding ([`Document::encode`]), which stays the value
//! and key form, and adds an offset table to each array and object. A member is found by binary search on its name,
//! and an element by its index, without decoding the nodes before it.
//!
//! An image is a version byte (1) and the root node. Integers are little-endian `u32`, with no alignment. An array
//! is its count, its body length and one offset per element, then the elements. An object is its count, its body
//! length and one 12-byte entry per member (name head, name offset, value offset), then each member's name (`u32`
//! length and UTF-8 bytes) and value. Offsets count from the container's tag byte. The layout is canonical: every
//! node follows the one before it, so each document has exactly one image.

use std::cmp::Ordering;

use crossdb_prims::varint;

use crate::document::{Document, JsonNumber};
use crate::error::DecodeError;
use crate::ty::MAX_NESTING;

/// The format version, the image's first byte.
pub const VERSION: u8 = 1;

const TAG_NULL: u8 = 0x00;
const TAG_FALSE: u8 = 0x01;
const TAG_TRUE: u8 = 0x02;
const TAG_NUMBER: u8 = 0x03;
const TAG_ZERO: u8 = 0x04;
const TAG_STRING: u8 = 0x05;
const TAG_ARRAY: u8 = 0x06;
const TAG_OBJECT: u8 = 0x07;

/// A container's header: tag, count and body length.
const CONTAINER_HEADER: usize = 9;
/// One object member entry: name head, name offset and value offset.
const MEMBER_ENTRY: usize = 12;

/// A member name's head: its first 4 bytes as a big-endian integer, padded with zero bytes.
pub fn name_head(name: &[u8]) -> u32 {
    let mut b = [0u8; 4];
    let n = name.len().min(4);
    b[..n].copy_from_slice(&name[..n]);
    u32::from_be_bytes(b)
}

fn put_u32(out: &mut [u8], at: usize, v: u32) {
    out[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn len32(n: usize) -> u32 {
    u32::try_from(n).expect("a doc-binary/1 image is under 2^32 bytes")
}

/// The image of `doc`. Panics if it would reach 2^32 bytes.
pub fn encode(doc: &Document) -> Vec<u8> {
    let mut out = vec![VERSION];
    node(doc, &mut out);
    len32(out.len());
    out
}

fn node(doc: &Document, out: &mut Vec<u8>) {
    match doc {
        Document::Null => out.push(TAG_NULL),
        Document::Bool(false) => out.push(TAG_FALSE),
        Document::Bool(true) => out.push(TAG_TRUE),
        Document::Number(JsonNumber::Zero) => out.push(TAG_ZERO),
        Document::Number(JsonNumber::NonZero {
            negative,
            digits,
            exponent,
        }) => {
            out.push(TAG_NUMBER);
            out.push(u8::from(*negative));
            varint::encode_to_vec(digits.len() as u64, out);
            varint::encode_signed_to_vec(*exponent, out);
            out.extend_from_slice(digits.as_bytes());
        }
        Document::String(s) => {
            out.push(TAG_STRING);
            out.extend_from_slice(&len32(s.len()).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        Document::Array(items) => {
            let start = out.len();
            out.push(TAG_ARRAY);
            out.extend_from_slice(&len32(items.len()).to_le_bytes());
            out.extend_from_slice(&[0; 4]);
            let table = out.len();
            out.resize(table + 4 * items.len(), 0);
            for (i, item) in items.iter().enumerate() {
                let off = len32(out.len() - start);
                put_u32(out, table + 4 * i, off);
                node(item, out);
            }
            let body = len32(out.len() - start - CONTAINER_HEADER);
            put_u32(out, start + 5, body);
        }
        Document::Object(members) => {
            let start = out.len();
            out.push(TAG_OBJECT);
            out.extend_from_slice(&len32(members.len()).to_le_bytes());
            out.extend_from_slice(&[0; 4]);
            let table = out.len();
            out.resize(table + MEMBER_ENTRY * members.len(), 0);
            for (i, (name, value)) in members.iter().enumerate() {
                let e = table + MEMBER_ENTRY * i;
                put_u32(out, e, name_head(name.as_bytes()));
                let name_off = len32(out.len() - start);
                put_u32(out, e + 4, name_off);
                out.extend_from_slice(&len32(name.len()).to_le_bytes());
                out.extend_from_slice(name.as_bytes());
                let value_off = len32(out.len() - start);
                put_u32(out, e + 8, value_off);
                node(value, out);
            }
            let body = len32(out.len() - start - CONTAINER_HEADER);
            put_u32(out, start + 5, body);
        }
    }
}

/// Checks that `image` is a canonical `doc-binary/1` image (`base` is its offset, for errors).
pub fn check(image: &[u8], base: usize) -> Result<(), DecodeError> {
    let c = Checker { s: image, base };
    match image.first() {
        None => return Err(c.err(0, "the image is empty")),
        Some(&VERSION) => {}
        Some(_) => return Err(c.err(0, "the version is not 1")),
    }
    if u32::try_from(image.len()).is_err() {
        return Err(c.err(0, "the image is 2^32 bytes or longer"));
    }
    let end = c.node(1, 0)?;
    if end != image.len() {
        return Err(c.err(end, "bytes left after the root node"));
    }
    Ok(())
}

/// Checks `image` and decodes it to a document.
pub fn decode(image: &[u8], base: usize) -> Result<Document, DecodeError> {
    check(image, base)?;
    Ok(DocRef::root(image).to_document())
}

struct Checker<'a> {
    s: &'a [u8],
    base: usize,
}

impl Checker<'_> {
    fn err(&self, at: usize, what: impl Into<String>) -> DecodeError {
        DecodeError::new(self.base + at, "doc-binary", what)
    }

    fn u32_at(&self, at: usize) -> Result<usize, DecodeError> {
        self.s
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")) as usize)
            .ok_or_else(|| self.err(at, "the input ends inside a length or offset"))
    }

    fn bytes(&self, at: usize, n: usize) -> Result<&[u8], DecodeError> {
        at.checked_add(n)
            .and_then(|end| self.s.get(at..end))
            .ok_or_else(|| self.err(at, "a length runs past the end of the input"))
    }

    fn utf8(&self, at: usize, n: usize) -> Result<&str, DecodeError> {
        std::str::from_utf8(self.bytes(at, n)?).map_err(|_| self.err(at, "invalid UTF-8"))
    }

    /// Checks the node at `at`; returns its end.
    fn node(&self, at: usize, depth: usize) -> Result<usize, DecodeError> {
        if depth > MAX_NESTING {
            return Err(self.err(at, "the document is nested too deeply"));
        }
        let tag = *self
            .s
            .get(at)
            .ok_or_else(|| self.err(at, "the input ends before a node"))?;
        match tag {
            TAG_NULL | TAG_FALSE | TAG_TRUE | TAG_ZERO => Ok(at + 1),
            TAG_NUMBER => self.number(at + 1),
            TAG_STRING => {
                let n = self.u32_at(at + 1)?;
                self.utf8(at + 5, n)?;
                Ok(at + 5 + n)
            }
            TAG_ARRAY => {
                let n = self.u32_at(at + 1)?;
                let end = self.body_end(at)?;
                let table = at + CONTAINER_HEADER;
                let mut cur = table
                    .checked_add(n.checked_mul(4).ok_or_else(|| self.err(at + 1, "count"))?)
                    .filter(|&c| c <= end)
                    .ok_or_else(|| self.err(at + 1, "the offset table runs past the array"))?;
                for i in 0..n {
                    if self.u32_at(table + 4 * i)? != cur - at {
                        return Err(
                            self.err(table + 4 * i, "an element offset does not match the layout")
                        );
                    }
                    cur = self.node(cur, depth + 1)?;
                }
                if cur != end {
                    return Err(self.err(at + 5, "the body length does not match the layout"));
                }
                Ok(end)
            }
            TAG_OBJECT => {
                let n = self.u32_at(at + 1)?;
                let end = self.body_end(at)?;
                let table = at + CONTAINER_HEADER;
                let mut cur = n
                    .checked_mul(MEMBER_ENTRY)
                    .and_then(|t| table.checked_add(t))
                    .filter(|&c| c <= end)
                    .ok_or_else(|| self.err(at + 1, "the member table runs past the object"))?;
                let mut prev: Option<&[u8]> = None;
                for i in 0..n {
                    let e = table + MEMBER_ENTRY * i;
                    if self.u32_at(e + 4)? != cur - at {
                        return Err(self.err(e + 4, "a name offset does not match the layout"));
                    }
                    let len = self.u32_at(cur)?;
                    let name = self.utf8(cur + 4, len)?.as_bytes();
                    if self.u32_at(e)? as u32 != name_head(name) {
                        return Err(self.err(e, "a name head does not match its name"));
                    }
                    if prev.is_some_and(|p| p >= name) {
                        return Err(self.err(cur, "member names are not sorted and unique"));
                    }
                    prev = Some(name);
                    cur += 4 + len;
                    if self.u32_at(e + 8)? != cur - at {
                        return Err(self.err(e + 8, "a value offset does not match the layout"));
                    }
                    cur = self.node(cur, depth + 1)?;
                }
                if cur != end {
                    return Err(self.err(at + 5, "the body length does not match the layout"));
                }
                Ok(end)
            }
            _ => Err(self.err(at, format!("unknown node tag 0x{tag:02X}"))),
        }
    }

    /// A container's end, from its body length.
    fn body_end(&self, at: usize) -> Result<usize, DecodeError> {
        let b = self.u32_at(at + 5)?;
        (at + CONTAINER_HEADER)
            .checked_add(b)
            .filter(|&e| e <= self.s.len())
            .ok_or_else(|| self.err(at + 5, "the body length runs past the end of the input"))
    }

    /// Checks a number's body at `at`; returns its end.
    fn number(&self, at: usize) -> Result<usize, DecodeError> {
        match self.s.get(at) {
            Some(0 | 1) => {}
            _ => return Err(self.err(at, "a number's sign byte is not 0 or 1")),
        }
        let (n, len) = varint::decode(self.s.get(at + 1..).unwrap_or(&[]))
            .map_err(|e| self.err(at + 1, format!("digit count: {e}")))?;
        if n == 0 {
            return Err(self.err(at + 1, "a non-zero number has no digits"));
        }
        let e_at = at + 1 + len;
        let (_, elen) = varint::decode_signed(self.s.get(e_at..).unwrap_or(&[]))
            .map_err(|e| self.err(e_at, format!("exponent: {e}")))?;
        let d_at = e_at + elen;
        let n = usize::try_from(n).map_err(|_| self.err(at + 1, "digit count"))?;
        let digits = self.bytes(d_at, n)?;
        if !digits.iter().all(u8::is_ascii_digit) || digits[0] == b'0' || digits[n - 1] == b'0' {
            return Err(self.err(d_at, "a number's digits are not canonical"));
        }
        Ok(d_at + n)
    }
}

/// What a node is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Null,
    Bool,
    Number,
    String,
    Array,
    Object,
}

/// A node of a checked image, read in place.
#[derive(Debug, Clone, Copy)]
pub struct DocRef<'a> {
    s: &'a [u8],
    at: usize,
}

impl<'a> DocRef<'a> {
    /// The root node of `image`, which [`check`] has accepted.
    pub fn root(image: &'a [u8]) -> DocRef<'a> {
        DocRef { s: image, at: 1 }
    }

    fn u32_at(&self, at: usize) -> usize {
        u32::from_le_bytes(self.s[at..at + 4].try_into().expect("a checked image")) as usize
    }

    fn tag(&self) -> u8 {
        self.s[self.at]
    }

    pub fn kind(&self) -> Kind {
        match self.tag() {
            TAG_NULL => Kind::Null,
            TAG_FALSE | TAG_TRUE => Kind::Bool,
            TAG_NUMBER | TAG_ZERO => Kind::Number,
            TAG_STRING => Kind::String,
            TAG_ARRAY => Kind::Array,
            _ => Kind::Object,
        }
    }

    /// The boolean, for a boolean node.
    pub fn as_bool(&self) -> Option<bool> {
        match self.tag() {
            TAG_FALSE => Some(false),
            TAG_TRUE => Some(true),
            _ => None,
        }
    }

    /// The string, for a string node.
    pub fn as_str(&self) -> Option<&'a str> {
        (self.tag() == TAG_STRING).then(|| {
            let n = self.u32_at(self.at + 1);
            std::str::from_utf8(&self.s[self.at + 5..self.at + 5 + n]).expect("a checked image")
        })
    }

    /// The element or member count of a container; 0 for a scalar.
    pub fn len(&self) -> usize {
        match self.tag() {
            TAG_ARRAY | TAG_OBJECT => self.u32_at(self.at + 1),
            _ => 0,
        }
    }

    /// Whether the node is an empty container or a scalar.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Element `i` of an array.
    pub fn index(&self, i: usize) -> Option<DocRef<'a>> {
        (self.tag() == TAG_ARRAY && i < self.len()).then(|| DocRef {
            s: self.s,
            at: self.at + self.u32_at(self.at + CONTAINER_HEADER + 4 * i),
        })
    }

    /// Member `i` of an object: its name and value, in name order.
    pub fn member(&self, i: usize) -> Option<(&'a str, DocRef<'a>)> {
        if self.tag() != TAG_OBJECT || i >= self.len() {
            return None;
        }
        let e = self.at + CONTAINER_HEADER + MEMBER_ENTRY * i;
        let name_at = self.at + self.u32_at(e + 4);
        let n = self.u32_at(name_at);
        let name =
            std::str::from_utf8(&self.s[name_at + 4..name_at + 4 + n]).expect("a checked image");
        let value = DocRef {
            s: self.s,
            at: self.at + self.u32_at(e + 8),
        };
        Some((name, value))
    }

    /// The value of member `name` of an object, by binary search on the name head and then the name.
    pub fn get(&self, name: &str) -> Option<DocRef<'a>> {
        if self.tag() != TAG_OBJECT {
            return None;
        }
        let want = name.as_bytes();
        let head = name_head(want);
        let (mut lo, mut hi) = (0, self.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let e = self.at + CONTAINER_HEADER + MEMBER_ENTRY * mid;
            let order = (self.u32_at(e) as u32).cmp(&head).then_with(|| {
                let (got, _) = self.member(mid).expect("in range");
                got.as_bytes().cmp(want)
            });
            match order {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return self.member(mid).map(|(_, v)| v),
            }
        }
        None
    }

    /// The node as a document.
    pub fn to_document(&self) -> Document {
        match self.tag() {
            TAG_NULL => Document::Null,
            TAG_FALSE => Document::Bool(false),
            TAG_TRUE => Document::Bool(true),
            TAG_ZERO => Document::Number(JsonNumber::Zero),
            TAG_NUMBER => {
                let at = self.at + 1;
                let negative = self.s[at] == 1;
                let (n, len) = varint::decode(&self.s[at + 1..]).expect("a checked image");
                let (exponent, elen) =
                    varint::decode_signed(&self.s[at + 1 + len..]).expect("a checked image");
                let d = at + 1 + len + elen;
                let digits = String::from_utf8(self.s[d..d + n as usize].to_vec())
                    .expect("checked ASCII digits");
                Document::Number(JsonNumber::NonZero {
                    negative,
                    digits,
                    exponent,
                })
            }
            TAG_STRING => Document::String(self.as_str().expect("a string").to_string()),
            TAG_ARRAY => Document::Array(
                (0..self.len())
                    .map(|i| self.index(i).expect("in range").to_document())
                    .collect(),
            ),
            _ => Document::Object(
                (0..self.len())
                    .map(|i| {
                        let (name, v) = self.member(i).expect("in range");
                        (name.to_string(), v.to_document())
                    })
                    .collect(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> Document {
        Document::parse(text).unwrap()
    }

    #[test]
    fn documents_round_trip_and_equal_documents_have_equal_images() {
        for text in [
            "null",
            "true",
            "0",
            "-12.5e3",
            "\"héllo\"",
            "[]",
            "{}",
            "[1, [2, [3]], {\"a\": null}]",
            "{\"b\": 1, \"a\": 2, \"abcde\": [true], \"abcd\": \"x\", \"\": 0}",
        ] {
            let d = doc(text);
            let image = encode(&d);
            check(&image, 0).unwrap();
            assert_eq!(decode(&image, 0).unwrap(), d, "{text}");
        }
        assert_eq!(
            encode(&doc("{\"a\": 1, \"b\": 2}")),
            encode(&doc("{\"b\": 2, \"a\": 1}"))
        );
    }

    #[test]
    fn members_and_elements_are_found_in_place() {
        let d = doc(
            "{\"lines\": [{\"sku\": \"A1\"}, {\"sku\": \"B2\"}], \"id\": 7, \"abcd1\": 1, \"abcd2\": 2, \"z\": false}",
        );
        let image = encode(&d);
        check(&image, 0).unwrap();
        let root = DocRef::root(&image);
        assert_eq!(root.kind(), Kind::Object);
        assert_eq!(root.len(), 5);
        let sku = root
            .get("lines")
            .and_then(|l| l.index(1))
            .and_then(|l| l.get("sku"))
            .and_then(|s| s.as_str());
        assert_eq!(sku, Some("B2"));
        // Same head ("abcd"), different names.
        assert_eq!(root.get("abcd2").unwrap().to_document(), doc("2"));
        assert_eq!(root.get("abcd1").unwrap().to_document(), doc("1"));
        assert_eq!(root.get("z").and_then(|z| z.as_bool()), Some(false));
        assert!(root.get("abcd").is_none() && root.get("missing").is_none());
        assert!(root.get("lines").unwrap().index(2).is_none());
    }

    #[test]
    fn every_non_canonical_image_is_rejected() {
        let image = encode(&doc("{\"a\": [1, \"x\"], \"b\": true}"));
        check(&image, 0).unwrap();
        // Every single-byte change but one that keeps the layout is caught or still canonical and different.
        for i in 0..image.len() {
            for flip in [0x01u8, 0x80] {
                let mut bad = image.clone();
                bad[i] ^= flip;
                if let Ok(()) = check(&bad, 0) {
                    // A change that is still canonical must be a different document.
                    assert_ne!(
                        decode(&bad, 0).unwrap(),
                        decode(&image, 0).unwrap(),
                        "byte {i}"
                    );
                }
            }
        }
        let mut extra = image.clone();
        extra.push(0);
        assert!(check(&extra, 0).is_err());
        assert!(check(&image[..image.len() - 1], 0).is_err());
        assert!(check(&[], 0).is_err());
        assert!(check(&[2, 0], 0).is_err());
        // Unsorted names: swap the order by hand-building b before a.
        let mut unsorted = encode(&doc("{\"a\": 1, \"b\": 2}"));
        let a = unsorted.iter().position(|&c| c == b'a').unwrap();
        let b = unsorted.iter().position(|&c| c == b'b').unwrap();
        unsorted.swap(a, b);
        assert!(check(&unsorted, 0).is_err());
    }

    #[test]
    fn nesting_past_the_limit_is_rejected() {
        let mut d = Document::Null;
        for _ in 0..=MAX_NESTING {
            d = Document::Array(vec![d]);
        }
        let image = encode(&d);
        assert!(check(&image, 0).is_err());
    }
}
