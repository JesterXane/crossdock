//! Trace context (DB 11 design decision 8): W3C Trace Context `traceparent`, passed explicitly through every engine
//! entry point.
//!
//! The header format is W3C Trace Context Level 1, a W3C Recommendation of 23 November 2021
//! (<https://www.w3.org/TR/trace-context/>, section 3.2):
//! `version "-" trace-id "-" parent-id "-" trace-flags`, every field lowercase hex: version 2 digits (`ff` is
//! forbidden), trace-id 32 digits, parent-id 16 digits, trace-flags 2 digits. An all-zero trace-id or parent-id is
//! invalid. The sampled flag is bit 0. A header with a higher version is parsed only if it is at least 55 characters
//! long and the character after the flags is the end or a dash (section 3.2.4); unknown fields are ignored, and this
//! code always writes version `00`.
//!
//! An invalid header is not an error: the specification says to ignore it, so [`TraceContext::parse`] returns `None`
//! and the caller starts a new trace.

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

/// A 16-byte trace id. Never all zeros.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TraceId(pub [u8; 16]);

/// An 8-byte span id. Never all zeros.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SpanId(pub [u8; 8]);

fn hex(bytes: &[u8], f: &mut fmt::Formatter<'_>) -> fmt::Result {
    for b in bytes {
        write!(f, "{b:02x}")?;
    }
    Ok(())
}

impl fmt::Display for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        hex(&self.0, f)
    }
}
impl fmt::Debug for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TraceId({self})")
    }
}
impl fmt::Display for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        hex(&self.0, f)
    }
}
impl fmt::Debug for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SpanId({self})")
    }
}

/// The sampled flag (bit 0 of trace-flags).
pub const SAMPLED: u8 = 0x01;

/// The context of one span: its trace, its own span id and the trace flags.
///
/// Parsed from an incoming `traceparent`, the span id is the *caller's* span (the header's parent-id); the engine's
/// first span is then created with [`TraceContext::child`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TraceContext {
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub flags: u8,
    /// Whether this context came from another process (an incoming header). OTLP records it in the span's flags.
    pub remote: bool,
}

fn parse_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let b = s.as_bytes();
    if b.len() != 2 * N {
        return None;
    }
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = (digit(b[2 * i])? << 4) | digit(b[2 * i + 1])?;
    }
    Some(out)
}

impl TraceContext {
    /// Parses a `traceparent` header value. `None` means the header must be ignored (W3C Trace Context section
    /// 3.2): wrong length, uppercase or other non-lowercase-hex characters, version `ff`, all-zero ids.
    pub fn parse(header: &str) -> Option<TraceContext> {
        let version = parse_hex::<1>(header.get(0..2)?)?[0];
        if version == 0xff {
            return None;
        }
        if version == 0 {
            if header.len() != 55 {
                return None;
            }
        } else {
            // A future version: at least the 55 characters of version 00, then the end or a dash.
            if header.len() < 55 || (header.len() > 55 && header.as_bytes()[55] != b'-') {
                return None;
            }
        }
        let b = header.as_bytes();
        if b[2] != b'-' || b[35] != b'-' || b[52] != b'-' {
            return None;
        }
        let trace_id = parse_hex::<16>(header.get(3..35)?)?;
        let span_id = parse_hex::<8>(header.get(36..52)?)?;
        let flags = parse_hex::<1>(header.get(53..55)?)?[0];
        if trace_id == [0; 16] || span_id == [0; 8] {
            return None;
        }
        Some(TraceContext {
            trace_id: TraceId(trace_id),
            span_id: SpanId(span_id),
            // Only the sampled bit is defined for version 00; the others are reserved and written as zero.
            flags: flags & SAMPLED,
            remote: true,
        })
    }

    /// The `traceparent` header for this context, always version `00`.
    pub fn header(&self) -> String {
        format!(
            "00-{}-{}-{:02x}",
            self.trace_id,
            self.span_id,
            self.flags & SAMPLED
        )
    }

    /// A new trace with fresh ids.
    pub fn root(ids: &dyn IdSource, sampled: bool) -> TraceContext {
        TraceContext {
            trace_id: ids.trace_id(),
            span_id: ids.span_id(),
            flags: if sampled { SAMPLED } else { 0 },
            remote: false,
        }
    }

    /// The context of a child span: same trace and flags, a fresh span id, local.
    pub fn child(&self, ids: &dyn IdSource) -> TraceContext {
        TraceContext {
            span_id: ids.span_id(),
            remote: false,
            ..*self
        }
    }

    pub fn sampled(&self) -> bool {
        self.flags & SAMPLED != 0
    }
}

/// Where new trace and span ids come from. The deterministic simulator passes its own; [`RandomIds`] is the default.
pub trait IdSource {
    /// A random 64-bit value; ids are built from it. Must never return the same value twice in a row forever.
    fn next_u64(&self) -> u64;

    fn trace_id(&self) -> TraceId {
        loop {
            let mut id = [0u8; 16];
            id[..8].copy_from_slice(&self.next_u64().to_le_bytes());
            id[8..].copy_from_slice(&self.next_u64().to_le_bytes());
            if id != [0; 16] {
                return TraceId(id);
            }
        }
    }

    fn span_id(&self) -> SpanId {
        loop {
            let id = self.next_u64().to_le_bytes();
            if id != [0; 8] {
                return SpanId(id);
            }
        }
    }
}

/// Ids from a SplitMix64 sequence whose seed comes from the standard library's per-process random hash keys
/// (`RandomState`). Not cryptographic: trace ids only need to be unlikely to collide, and W3C Trace Context
/// section 3.2.2.3 asks for randomness, not secrecy.
pub struct RandomIds {
    state: AtomicU64,
}

impl RandomIds {
    pub fn new() -> RandomIds {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(0x0D_B11);
        RandomIds {
            state: AtomicU64::new(h.finish()),
        }
    }
}

impl Default for RandomIds {
    fn default() -> RandomIds {
        RandomIds::new()
    }
}

impl IdSource for RandomIds {
    fn next_u64(&self) -> u64 {
        // SplitMix64 (Steele, Lea and Flood, "Fast splittable pseudorandom number generators", OOPSLA 2014).
        let mut z = self
            .state
            .fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
            .wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Fixed ids from a counter, for tests and the simulator: 1, 2, 3, ...
pub struct CountingIds(AtomicU64);

impl CountingIds {
    pub fn new(first: u64) -> CountingIds {
        CountingIds(AtomicU64::new(first))
    }
}

impl IdSource for CountingIds {
    fn next_u64(&self) -> u64 {
        self.0.fetch_add(1, Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

    #[test]
    fn the_specifications_example_parses_and_writes_back() {
        let t = TraceContext::parse(EXAMPLE).unwrap();
        assert_eq!(t.trace_id.to_string(), "0af7651916cd43dd8448eb211c80319c");
        assert_eq!(t.span_id.to_string(), "b7ad6b7169203331");
        assert!(t.sampled());
        assert!(t.remote);
        assert_eq!(t.header(), EXAMPLE);
    }

    #[test]
    fn invalid_headers_are_ignored() {
        for bad in [
            "",
            "00",
            "ff-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            "00-0AF7651916CD43DD8448EB211C80319C-b7ad6b7169203331-01",
            "00-00000000000000000000000000000000-b7ad6b7169203331-01",
            "00-0af7651916cd43dd8448eb211c80319c-0000000000000000-01",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01-extra",
            "00_0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b716920333g-01",
            "0g-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-1",
        ] {
            assert_eq!(TraceContext::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_future_version_is_read_for_its_known_fields_and_written_as_version_00() {
        let t = TraceContext::parse(
            "cc-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01-what-the-future",
        )
        .unwrap();
        assert_eq!(t.header(), EXAMPLE);
        assert!(
            TraceContext::parse("cc-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01")
                .is_some()
        );
        assert_eq!(
            TraceContext::parse("cc-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01x"),
            None
        );
    }

    #[test]
    fn reserved_flag_bits_are_dropped() {
        let t =
            TraceContext::parse("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-ff").unwrap();
        assert_eq!(t.flags, SAMPLED);
        assert!(t.header().ends_with("-01"));
    }

    #[test]
    fn a_child_keeps_the_trace_and_gets_a_new_local_span() {
        let ids = CountingIds::new(1);
        let parent = TraceContext::parse(EXAMPLE).unwrap();
        let child = parent.child(&ids);
        assert_eq!(child.trace_id, parent.trace_id);
        assert_ne!(child.span_id, parent.span_id);
        assert_eq!(child.flags, parent.flags);
        assert!(!child.remote);
        assert_eq!(child.span_id.0, 1u64.to_le_bytes());
    }

    #[test]
    fn root_ids_are_never_zero_and_differ() {
        let zeros = CountingIds::new(0);
        let t = TraceContext::root(&zeros, false);
        assert_ne!(t.trace_id.0, [0; 16]);
        assert_ne!(t.span_id.0, [0; 8]);
        assert!(!t.sampled());
        let random = RandomIds::new();
        let a = TraceContext::root(&random, true);
        let b = TraceContext::root(&random, true);
        assert_ne!(a.trace_id, b.trace_id);
    }
}
