//! HTTP/2 ([RFC 9113](https://www.rfc-editor.org/rfc/rfc9113)): frames (§4, §6) and the server connection.

pub mod client;
pub(crate) mod server;

pub use client::{Client, ClientError};

/// The client connection preface (§3.4).
pub const PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// Frame types (§6).
pub mod kind {
    pub const DATA: u8 = 0;
    pub const HEADERS: u8 = 1;
    pub const PRIORITY: u8 = 2;
    pub const RST_STREAM: u8 = 3;
    pub const SETTINGS: u8 = 4;
    pub const PUSH_PROMISE: u8 = 5;
    pub const PING: u8 = 6;
    pub const GOAWAY: u8 = 7;
    pub const WINDOW_UPDATE: u8 = 8;
    pub const CONTINUATION: u8 = 9;
}

/// Frame flags (§6).
pub mod flag {
    pub const END_STREAM: u8 = 0x1;
    pub const ACK: u8 = 0x1;
    pub const END_HEADERS: u8 = 0x4;
    pub const PADDED: u8 = 0x8;
    pub const PRIORITY: u8 = 0x20;
}

/// Error codes (§7).
pub mod code {
    pub const NO_ERROR: u32 = 0x0;
    pub const PROTOCOL_ERROR: u32 = 0x1;
    pub const INTERNAL_ERROR: u32 = 0x2;
    pub const FLOW_CONTROL_ERROR: u32 = 0x3;
    pub const STREAM_CLOSED: u32 = 0x5;
    pub const FRAME_SIZE_ERROR: u32 = 0x6;
    pub const REFUSED_STREAM: u32 = 0x7;
    pub const CANCEL: u32 = 0x8;
    pub const COMPRESSION_ERROR: u32 = 0x9;
    pub const ENHANCE_YOUR_CALM: u32 = 0xb;
}

/// SETTINGS identifiers (§6.5.2).
pub mod setting {
    pub const HEADER_TABLE_SIZE: u16 = 0x1;
    pub const ENABLE_PUSH: u16 = 0x2;
    pub const MAX_CONCURRENT_STREAMS: u16 = 0x3;
    pub const INITIAL_WINDOW_SIZE: u16 = 0x4;
    pub const MAX_FRAME_SIZE: u16 = 0x5;
    pub const MAX_HEADER_LIST_SIZE: u16 = 0x6;
}

/// The largest flow-control window, 2^31 − 1 (§6.9.1).
pub const MAX_WINDOW: i64 = (1 << 31) - 1;
/// The initial window of every connection and stream before SETTINGS (§6.9.2).
pub const DEFAULT_WINDOW: i64 = 65_535;
/// The default and smallest SETTINGS_MAX_FRAME_SIZE (§6.5.2).
pub const DEFAULT_MAX_FRAME: usize = 16_384;

/// A frame header (§4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub len: usize,
    pub kind: u8,
    pub flags: u8,
    pub stream: u32,
}

impl FrameHeader {
    /// Reads the 9-octet header. The reserved bit of the stream identifier is ignored, as §4.1 requires.
    pub fn parse(b: &[u8; 9]) -> FrameHeader {
        FrameHeader {
            len: (usize::from(b[0]) << 16) | (usize::from(b[1]) << 8) | usize::from(b[2]),
            kind: b[3],
            flags: b[4],
            stream: u32::from_be_bytes([b[5], b[6], b[7], b[8]]) & 0x7fff_ffff,
        }
    }
}

/// Appends a frame.
pub fn frame(out: &mut Vec<u8>, kind: u8, flags: u8, stream: u32, payload: &[u8]) {
    let n = payload.len();
    out.extend_from_slice(&[(n >> 16) as u8, (n >> 8) as u8, n as u8, kind, flags]);
    out.extend_from_slice(&(stream & 0x7fff_ffff).to_be_bytes());
    out.extend_from_slice(payload);
}

/// Appends a SETTINGS frame with `values`.
pub fn settings(out: &mut Vec<u8>, values: &[(u16, u32)]) {
    let mut p = Vec::with_capacity(values.len() * 6);
    for (id, v) in values {
        p.extend_from_slice(&id.to_be_bytes());
        p.extend_from_slice(&v.to_be_bytes());
    }
    frame(out, kind::SETTINGS, 0, 0, &p);
}

pub fn window_update(out: &mut Vec<u8>, stream: u32, increment: u32) {
    frame(
        out,
        kind::WINDOW_UPDATE,
        0,
        stream,
        &increment.to_be_bytes(),
    );
}

pub fn rst_stream(out: &mut Vec<u8>, stream: u32, error: u32) {
    frame(out, kind::RST_STREAM, 0, stream, &error.to_be_bytes());
}

pub fn goaway(out: &mut Vec<u8>, last_stream: u32, error: u32, debug: &[u8]) {
    let mut p = Vec::with_capacity(8 + debug.len());
    p.extend_from_slice(&(last_stream & 0x7fff_ffff).to_be_bytes());
    p.extend_from_slice(&error.to_be_bytes());
    p.extend_from_slice(debug);
    frame(out, kind::GOAWAY, 0, 0, &p);
}

/// Appends a header block as HEADERS plus CONTINUATION frames of at most `max_frame` octets (§6.2, §6.10).
pub fn headers(out: &mut Vec<u8>, stream: u32, block: &[u8], end_stream: bool, max_frame: usize) {
    let mut chunks = block.chunks(max_frame.max(1)).peekable();
    let first = chunks.next().unwrap_or(&[]);
    let es = if end_stream { flag::END_STREAM } else { 0 };
    let eh = if chunks.peek().is_none() {
        flag::END_HEADERS
    } else {
        0
    };
    frame(out, kind::HEADERS, es | eh, stream, first);
    while let Some(c) = chunks.next() {
        let eh = if chunks.peek().is_none() {
            flag::END_HEADERS
        } else {
            0
        };
        frame(out, kind::CONTINUATION, eh, stream, c);
    }
}

/// Removes padding from a PADDED frame's payload (§6.1, §6.2). `None` if the padding is longer than the payload,
/// a PROTOCOL_ERROR.
pub fn unpad(flags: u8, payload: &[u8]) -> Option<&[u8]> {
    if flags & flag::PADDED == 0 {
        return Some(payload);
    }
    let (&pad, rest) = payload.split_first()?;
    let pad = usize::from(pad);
    if pad > rest.len() {
        return None;
    }
    Some(&rest[..rest.len() - pad])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_header_round_trip() {
        let mut out = Vec::new();
        frame(&mut out, kind::DATA, flag::END_STREAM, 0x8000_0003, b"abc");
        let h = FrameHeader::parse(out[..9].try_into().unwrap());
        assert_eq!(
            h,
            FrameHeader {
                len: 3,
                kind: 0,
                flags: 1,
                stream: 3
            }
        );
        assert_eq!(&out[9..], b"abc");
    }

    #[test]
    fn headers_split_into_continuations() {
        let mut out = Vec::new();
        headers(&mut out, 1, &[7u8; 10], true, 4);
        // 4 + 4 + 2 octets: HEADERS (END_STREAM), CONTINUATION, CONTINUATION (END_HEADERS).
        let h1 = FrameHeader::parse(out[0..9].try_into().unwrap());
        assert_eq!(
            (h1.kind, h1.flags, h1.len),
            (kind::HEADERS, flag::END_STREAM, 4)
        );
        let h2 = FrameHeader::parse(out[13..22].try_into().unwrap());
        assert_eq!((h2.kind, h2.flags), (kind::CONTINUATION, 0));
        let h3 = FrameHeader::parse(out[26..35].try_into().unwrap());
        assert_eq!(
            (h3.kind, h3.flags, h3.len),
            (kind::CONTINUATION, flag::END_HEADERS, 2)
        );
    }

    #[test]
    fn padding() {
        assert_eq!(unpad(flag::PADDED, &[2, b'a', 0, 0]), Some(&b"a"[..]));
        assert_eq!(unpad(flag::PADDED, &[3, b'a', 0, 0]), Some(&b""[..]));
        assert_eq!(unpad(flag::PADDED, &[4, b'a', 0, 0]), None);
        assert_eq!(unpad(flag::PADDED, &[]), None);
        assert_eq!(unpad(0, b"x"), Some(&b"x"[..]));
    }
}
