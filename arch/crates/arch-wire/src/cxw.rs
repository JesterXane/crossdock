//! The cxw primitives: wire types, tags, varints and ZigZag, a writer and a bounded reader (wiki ARCH-RPC-Format,
//! "The cxw encoding").

use crate::error::{Code, Error};

/// The deepest nesting of records, implicit records and map entries; the message is depth 1 (decision 29).
pub const MAX_DEPTH: u32 = 64;
/// The most items in one list or map.
pub const MAX_ITEMS: usize = 1 << 20;
/// The largest field number a tag may carry (2^29 − 1, Protocol Buffers' largest).
pub const MAX_FIELD: u32 = (1 << 29) - 1;

/// A wire type that cxw uses. Protocol Buffers' groups (3 and 4) and the unassigned 6 and 7 are refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WireType {
    Varint,
    I64,
    Len,
    I32,
}

impl WireType {
    /// The wire type's ID, the low three bits of a tag.
    pub fn id(self) -> u8 {
        match self {
            WireType::Varint => 0,
            WireType::I64 => 1,
            WireType::Len => 2,
            WireType::I32 => 5,
        }
    }

    pub fn from_id(id: u8) -> Option<WireType> {
        match id {
            0 => Some(WireType::Varint),
            1 => Some(WireType::I64),
            2 => Some(WireType::Len),
            5 => Some(WireType::I32),
            _ => None,
        }
    }

    /// Whether a list of values of this wire type is packed.
    pub fn packs(self) -> bool {
        self != WireType::Len
    }

    pub fn name(self) -> &'static str {
        match self {
            WireType::Varint => "VARINT",
            WireType::I64 => "I64",
            WireType::Len => "LEN",
            WireType::I32 => "I32",
        }
    }
}

/// ZigZag: `(n << 1) ^ (n >> 63)`, as Protocol Buffers' `sint64`.
pub fn zigzag(n: i64) -> u64 {
    ((n << 1) ^ (n >> 63)) as u64
}

/// The inverse of [`zigzag`].
pub fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// Appends cxw bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Writer {
        Writer::default()
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    /// An unsigned LEB128 varint, in its shortest form.
    pub fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.buf.push((v as u8) | 0x80);
            v >>= 7;
        }
        self.buf.push(v as u8);
    }

    /// Four bytes, little-endian.
    pub fn fixed32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// Eight bytes, little-endian.
    pub fn fixed64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// A varint length, then the bytes.
    pub fn bytes(&mut self, b: &[u8]) {
        self.varint(b.len() as u64);
        self.buf.extend_from_slice(b);
    }

    /// The tag `(field << 3) | wire type`.
    pub fn tag(&mut self, field: u32, wire: WireType) {
        self.varint((u64::from(field) << 3) | u64::from(wire.id()));
    }

    /// A `LEN` value whose content `content` writes into a fresh writer.
    pub fn nested(
        &mut self,
        content: impl FnOnce(&mut Writer) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut inner = Writer::new();
        content(&mut inner)?;
        self.bytes(&inner.buf);
        Ok(())
    }
}

/// Reads cxw bytes, refusing anything the encoding doesn't allow. Offsets in errors count from the message start.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    /// The offset of `buf[0]` in the message.
    origin: usize,
    depth: u32,
}

impl<'a> Reader<'a> {
    /// A reader of one message, at depth 1.
    pub fn new(buf: &'a [u8]) -> Reader<'a> {
        Reader {
            buf,
            pos: 0,
            origin: 0,
            depth: 1,
        }
    }

    /// The offset of the next byte in the message.
    pub fn offset(&self) -> usize {
        self.origin + self.pos
    }

    pub fn depth(&self) -> u32 {
        self.depth
    }

    pub fn at_end(&self) -> bool {
        self.pos == self.buf.len()
    }

    /// An error at the current offset.
    pub fn error(&self, code: Code, what: impl std::fmt::Display) -> Error {
        Error::new(code, format!("{what} (at byte {})", self.offset()))
    }

    pub fn varint(&mut self) -> Result<u64, Error> {
        let start = self.offset();
        let mut v: u64 = 0;
        for i in 0..10 {
            let Some(&b) = self.buf.get(self.pos) else {
                return Err(Error::new(
                    Code::Truncated,
                    format!("the input ends inside a varint (at byte {start})"),
                ));
            };
            self.pos += 1;
            let low = u64::from(b & 0x7f);
            if i == 9 && b > 1 {
                return Err(Error::new(
                    Code::BadVarint,
                    format!("a varint is more than 64 bits (at byte {start})"),
                ));
            }
            v |= low << (7 * i);
            if b & 0x80 == 0 {
                if b == 0 && i > 0 {
                    return Err(Error::new(
                        Code::BadVarint,
                        format!("a varint is not in its shortest form (at byte {start})"),
                    ));
                }
                return Ok(v);
            }
        }
        Err(Error::new(
            Code::BadVarint,
            format!("a varint is longer than 10 bytes (at byte {start})"),
        ))
    }

    fn take(&mut self, n: usize, what: &str) -> Result<&'a [u8], Error> {
        if self.buf.len() - self.pos < n {
            return Err(self.error(Code::Truncated, format!("the input ends inside {what}")));
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn fixed32(&mut self) -> Result<u32, Error> {
        let b = self.take(4, "an I32 value")?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn fixed64(&mut self) -> Result<u64, Error> {
        let b = self.take(8, "an I64 value")?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }

    /// A `LEN` value's bytes, and their offset in the message.
    pub fn len_bytes(&mut self) -> Result<(&'a [u8], usize), Error> {
        let len = self.varint()?;
        let at = self.offset();
        let n = usize::try_from(len).unwrap_or(usize::MAX);
        if self.buf.len() - self.pos < n {
            return Err(self.error(
                Code::Truncated,
                format!("a LEN of {len} bytes is longer than the bytes left"),
            ));
        }
        Ok((self.take(n, "a LEN value")?, at))
    }

    /// A reader of a `LEN` value that holds a record, implicit record or map entry: one level deeper.
    pub fn nested(&mut self) -> Result<Reader<'a>, Error> {
        let (buf, origin) = self.len_bytes()?;
        if self.depth >= MAX_DEPTH {
            return Err(Error::new(
                Code::TooDeep,
                format!("records are nested more than {MAX_DEPTH} deep (at byte {origin})"),
            ));
        }
        Ok(Reader {
            buf,
            pos: 0,
            origin,
            depth: self.depth + 1,
        })
    }

    /// A reader of a packed list's `LEN` value, at the same depth.
    pub fn packed(&mut self) -> Result<Reader<'a>, Error> {
        let (buf, origin) = self.len_bytes()?;
        Ok(Reader {
            buf,
            pos: 0,
            origin,
            depth: self.depth,
        })
    }

    /// The next field's number and wire type, or `None` at the end of the record.
    pub fn next_field(&mut self) -> Result<Option<(u32, WireType)>, Error> {
        if self.at_end() {
            return Ok(None);
        }
        let at = self.offset();
        let tag = self.varint()?;
        let id = (tag & 7) as u8;
        let Some(wire) = WireType::from_id(id) else {
            return Err(Error::new(
                Code::BadWireType,
                format!("wire type {id} is not used by cxw (at byte {at})"),
            ));
        };
        let field = tag >> 3;
        if field == 0 || field > u64::from(MAX_FIELD) {
            return Err(Error::new(
                Code::BadTag,
                format!("field number {field} is out of range (at byte {at})"),
            ));
        }
        Ok(Some((field as u32, wire)))
    }

    /// Skips a value of wire type `wire`, which must still be well formed.
    pub fn skip(&mut self, wire: WireType) -> Result<(), Error> {
        match wire {
            WireType::Varint => self.varint().map(drop),
            WireType::I64 => self.fixed64().map(drop),
            WireType::I32 => self.fixed32().map(drop),
            WireType::Len => self.len_bytes().map(drop),
        }
    }

    /// Refuses `got` for a field whose type uses `want`.
    pub fn expect(&self, field: u32, got: WireType, want: WireType) -> Result<(), Error> {
        if got == want {
            Ok(())
        } else {
            Err(self.error(
                Code::WrongWireType,
                format!(
                    "field {field} has wire type {} where its type uses {}",
                    got.name(),
                    want.name()
                ),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_varint(b: &[u8]) -> Result<u64, Code> {
        Reader::new(b).varint().map_err(|e| e.code)
    }

    #[test]
    fn varints_are_shortest_leb128() {
        for (v, bytes) in [
            (0u64, &[0x00][..]),
            (1, &[0x01]),
            (127, &[0x7f]),
            (128, &[0x80, 0x01]),
            (150, &[0x96, 0x01]),
            (
                u64::MAX,
                &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01],
            ),
        ] {
            let mut w = Writer::new();
            w.varint(v);
            assert_eq!(w.as_bytes(), bytes, "{v}");
            assert_eq!(read_varint(bytes), Ok(v));
        }
    }

    #[test]
    fn non_shortest_long_and_wide_varints_are_refused() {
        assert_eq!(read_varint(&[0x80, 0x00]), Err(Code::BadVarint));
        assert_eq!(read_varint(&[0x81, 0x80, 0x00]), Err(Code::BadVarint));
        assert_eq!(
            read_varint(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02]),
            Err(Code::BadVarint)
        );
        assert_eq!(read_varint(&[0x80; 11]), Err(Code::BadVarint));
        assert_eq!(read_varint(&[0x80]), Err(Code::Truncated));
        assert_eq!(read_varint(&[]), Err(Code::Truncated));
    }

    #[test]
    fn zigzag_matches_protocol_buffers() {
        // The table in protobuf.dev's Encoding page, "Signed Integers".
        for (n, z) in [
            (0i64, 0u64),
            (-1, 1),
            (1, 2),
            (-2, 3),
            (i64::MAX, u64::MAX - 1),
            (i64::MIN, u64::MAX),
        ] {
            assert_eq!(zigzag(n), z);
            assert_eq!(unzigzag(z), n);
        }
    }

    #[test]
    fn tags_carry_field_and_wire_type() {
        let mut w = Writer::new();
        w.tag(1, WireType::Varint);
        w.tag(2, WireType::Len);
        w.tag(16, WireType::I32);
        assert_eq!(w.as_bytes(), &[0x08, 0x12, 0x85, 0x01]);
        let mut r = Reader::new(w.as_bytes());
        assert_eq!(r.next_field().unwrap(), Some((1, WireType::Varint)));
        assert_eq!(r.next_field().unwrap(), Some((2, WireType::Len)));
        assert_eq!(r.next_field().unwrap(), Some((16, WireType::I32)));
        assert_eq!(r.next_field().unwrap(), None);
    }

    #[test]
    fn groups_unassigned_types_and_field_zero_are_refused() {
        for id in [3u8, 4, 6, 7] {
            assert_eq!(
                Reader::new(&[0x08 | id]).next_field().unwrap_err().code,
                Code::BadWireType
            );
        }
        assert_eq!(
            Reader::new(&[0x00]).next_field().unwrap_err().code,
            Code::BadTag
        );
        // Field 2^29: (2^29 << 3) = 2^32, five varint bytes.
        assert_eq!(
            Reader::new(&[0x80, 0x80, 0x80, 0x80, 0x10])
                .next_field()
                .unwrap_err()
                .code,
            Code::BadTag
        );
    }

    #[test]
    fn a_len_longer_than_the_rest_is_truncated() {
        assert_eq!(
            Reader::new(&[0x05, 1, 2]).len_bytes().unwrap_err().code,
            Code::Truncated
        );
        let mut r = Reader::new(&[0x02, 1, 2, 9]);
        assert_eq!(r.len_bytes().unwrap(), (&[1u8, 2][..], 1));
        assert_eq!(r.offset(), 3);
    }

    #[test]
    fn nesting_stops_past_the_limit() {
        // `levels` nested `LEN` records inside the message, each holding the next as field 1.
        fn nest(levels: u32) -> Vec<u8> {
            let mut inner: Vec<u8> = Vec::new();
            for _ in 0..levels {
                let mut w = Writer::new();
                w.tag(1, WireType::Len);
                w.bytes(&inner);
                inner = w.into_bytes();
            }
            inner
        }
        fn walk(r: &mut Reader<'_>) -> Result<u32, Error> {
            let mut deepest = r.depth();
            while let Some((_, wire)) = r.next_field()? {
                assert_eq!(wire, WireType::Len);
                deepest = deepest.max(walk(&mut r.nested()?)?);
            }
            Ok(deepest)
        }
        // The message itself is depth 1: 63 levels inside it reach 64, and 64 levels would make 65.
        assert_eq!(walk(&mut Reader::new(&nest(MAX_DEPTH - 1))), Ok(MAX_DEPTH));
        assert_eq!(
            walk(&mut Reader::new(&nest(MAX_DEPTH))).unwrap_err().code,
            Code::TooDeep
        );
    }
}
