//! The choice stream: the one source of randomness for property tests and typed fuzz inputs (DB 6, JAM-733).
//!
//! A test reads every value it needs from a [`Choices`]. Underneath is a plain byte buffer: each draw consumes the
//! next few bytes, big-endian, and records where it read them (a [`Block`]). Callers can also mark [`Span`]s, for
//! example one list element, so the shrinker can delete a whole element at once.
//!
//! This is the design of Hypothesis's internal test-case reduction (MacIver and Donaldson, "Test-Case Reduction via
//! Test-Case Generation: Insights from the Hypothesis Reducer", ECOOP 2020): a test case *is* its byte buffer, so one
//! shrinker works for every type, and every buffer, including a fuzzer's raw input, decodes to some valid test case.
//!
//! Two rules make shrinking the buffer shrink the value:
//!
//! - A shorter buffer, or an equally long buffer that is lexicographically smaller (the "shortlex" order), is simpler.
//! - Every generator maps smaller bytes to simpler values: integers are read big-endian, so lowering bytes lowers the
//!   number; [`Choices::more`] stops a list on a zero byte, so zeroing a flag shortens the list.

use crossdb_prims::rng::Xoshiro256StarStar;

/// Where one draw read its bytes: `start..end` in the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub start: usize,
    pub end: usize,
}

/// A marked group of draws, `start..end` in the buffer, for example one list element. Spans nest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    /// Nesting depth: 0 for an outermost span.
    pub depth: u32,
}

enum Source {
    /// Draws come from a generator and are appended to the buffer, up to `max_len` bytes.
    Generate {
        rng: Xoshiro256StarStar,
        max_len: usize,
    },
    /// Draws are read from a fixed buffer. Reading past its end yields zero bytes and sets `overrun`.
    Replay,
}

/// A stream of choices backed by a byte buffer. See the module documentation.
pub struct Choices {
    buf: Vec<u8>,
    pos: usize,
    source: Source,
    overrun: bool,
    blocks: Vec<Block>,
    spans: Vec<Span>,
    open: Vec<usize>,
    notes: Vec<String>,
    keep_notes: bool,
}

impl Choices {
    /// A stream that generates fresh choices from `seed`, at most `max_len` bytes of them. Past `max_len`, draws read
    /// zero bytes and the stream reports [`Choices::overrun`].
    pub fn generate(seed: u64, max_len: usize) -> Choices {
        Choices::new(
            Vec::new(),
            Source::Generate {
                rng: Xoshiro256StarStar::seed_from_u64(seed),
                max_len,
            },
        )
    }

    /// A stream that replays `buf`. Draws past its end read zero bytes and set [`Choices::overrun`].
    pub fn replay(buf: &[u8]) -> Choices {
        Choices::new(buf.to_vec(), Source::Replay)
    }

    fn new(buf: Vec<u8>, source: Source) -> Choices {
        Choices {
            buf,
            pos: 0,
            source,
            overrun: false,
            blocks: Vec::new(),
            spans: Vec::new(),
            open: Vec::new(),
            notes: Vec::new(),
            keep_notes: false,
        }
    }

    /// Keeps the text passed to [`Choices::note`], for the report of a failing case.
    pub(crate) fn keep_notes(&mut self) {
        self.keep_notes = true;
    }

    /// Whether a draw wanted more bytes than the buffer had (or than `max_len` allowed).
    pub fn overrun(&self) -> bool {
        self.overrun
    }

    /// The bytes consumed so far. After a test, this is the test case.
    pub fn consumed(&self) -> &[u8] {
        &self.buf[..self.pos.min(self.buf.len())]
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// The closed spans, in the order they closed.
    pub fn spans(&self) -> &[Span] {
        &self.spans
    }

    /// The notes recorded for this case (only kept when the runner asks for them).
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// Records a line describing a drawn value; the property runner prints the notes of the shrunk failing case.
    pub fn note(&mut self, text: impl FnOnce() -> String) {
        if self.keep_notes {
            self.notes.push(text());
        }
    }

    /// Opens a span; close it with [`Choices::end_span`].
    pub fn start_span(&mut self) {
        self.open.push(self.pos);
    }

    /// Closes the most recently opened span.
    pub fn end_span(&mut self) {
        let start = self
            .open
            .pop()
            .expect("end_span without a matching start_span");
        self.spans.push(Span {
            start,
            end: self.pos,
            depth: self.open.len() as u32,
        });
    }

    /// Reads `n` raw bytes as one block.
    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        let mut out = vec![0u8; n];
        self.fill(&mut out);
        out
    }

    /// Fills `out` with raw bytes, as one block.
    pub fn fill(&mut self, out: &mut [u8]) {
        let start = self.pos;
        let n = out.len();
        match &mut self.source {
            Source::Generate { rng, max_len } => {
                let room = max_len.saturating_sub(self.buf.len());
                let take = n.min(room);
                let at = self.buf.len();
                self.buf.resize(at + take, 0);
                rng.fill_bytes(&mut self.buf[at..]);
                if take < n {
                    self.overrun = true;
                }
            }
            Source::Replay => {
                if self.buf.len() < start + n {
                    self.overrun = true;
                }
            }
        }
        let have = self.buf.len().saturating_sub(start).min(n);
        out[..have].copy_from_slice(&self.buf[start..start + have]);
        out[have..].fill(0);
        self.pos = start + have;
        self.blocks.push(Block {
            start,
            end: self.pos,
        });
    }

    /// `bits` random bits (1 to 64), read from `ceil(bits / 8)` bytes, big-endian, as one block.
    ///
    /// When generating, one draw in 16 is all zeros and one in 16 is all ones, so boundary values come up often.
    pub fn bits(&mut self, bits: u32) -> u64 {
        assert!((1..=64).contains(&bits), "bits must be 1 to 64");
        let n = bits.div_ceil(8) as usize;
        let mask = if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        if let Source::Generate { rng, max_len } = &mut self.source
            && self.buf.len() + n <= *max_len
        {
            let start = self.buf.len();
            let value = match rng.next_u64() & 15 {
                0 => 0,
                1 => mask,
                _ => rng.next_u64() & mask,
            };
            let be = value.to_be_bytes();
            self.buf.extend_from_slice(&be[8 - n..]);
            self.pos = start + n;
            self.blocks.push(Block {
                start,
                end: self.pos,
            });
            return value;
        }
        let mut raw = [0u8; 8];
        self.fill(&mut raw[8 - n..]);
        u64::from_be_bytes(raw) & mask
    }

    /// A value in `low..=high`. Smaller bytes give values closer to `low`.
    pub fn int_in(&mut self, low: u64, high: u64) -> u64 {
        assert!(low <= high, "empty range");
        let span = high - low;
        if span == 0 {
            return low;
        }
        let bits = 64 - span.leading_zeros();
        let raw = self.bits(bits);
        // Values past `span` fold back; this keeps every buffer valid and keeps 0 mapping to `low`.
        low + if raw <= span { raw } else { raw % (span + 1) }
    }

    /// A signed value in `low..=high`, shrinking toward the value nearest zero in the range.
    pub fn i64_in(&mut self, low: i64, high: i64) -> i64 {
        assert!(low <= high, "empty range");
        let origin = 0i64.clamp(low, high);
        let up = (high as i128 - origin as i128) as u64;
        let down = (origin as i128 - low as i128) as u64;
        if up == 0 && down == 0 {
            return origin;
        }
        // One byte picks the direction (0: up, so shrinking prefers non-negative), then the magnitude.
        let negative = down > 0 && (up == 0 || self.bits(1) == 1);
        if negative {
            origin - self.int_in(0, down) as i64
        } else {
            origin + self.int_in(0, up) as i64
        }
    }

    /// Any `u64`.
    pub fn u64(&mut self) -> u64 {
        self.bits(64)
    }

    /// A boolean; `false` is the simpler value.
    pub fn bool(&mut self) -> bool {
        self.bits(1) == 1
    }

    /// An index into a list of `len` choices; 0 is the simplest.
    pub fn index(&mut self, len: usize) -> usize {
        assert!(len > 0, "no choices");
        self.int_in(0, len as u64 - 1) as usize
    }

    /// One of `items`; the first is the simplest.
    pub fn pick<'t, T>(&mut self, items: &'t [T]) -> &'t T {
        &items[self.index(items.len())]
    }

    /// Whether a list being drawn gets one more element. Each call reads one flag byte; zero means stop, so the
    /// shrinker shortens lists by zeroing flags. When generating, the list continues with probability
    /// `average / (average + 1)`, giving lists of about `average` elements.
    ///
    /// Draw each element inside a span that starts before this call, so deleting the span removes the element and its
    /// flag together. [`Choices::list`] does this.
    pub fn more(&mut self, average: u32) -> bool {
        let start = self.pos;
        let flag = match &mut self.source {
            Source::Generate { rng, max_len } if self.buf.len() < *max_len => {
                let go = rng.below(u64::from(average) + 1) < u64::from(average);
                let byte = if go { 1 + rng.below(255) as u8 } else { 0 };
                self.buf.push(byte);
                self.pos = start + 1;
                self.blocks.push(Block {
                    start,
                    end: self.pos,
                });
                byte
            }
            _ => {
                let mut b = [0u8];
                self.fill(&mut b);
                b[0]
            }
        };
        flag != 0
    }

    /// A list of `min..=max` elements, about `average` long, each drawn by `element` inside its own span.
    pub fn list<T>(
        &mut self,
        min: usize,
        max: usize,
        average: u32,
        mut element: impl FnMut(&mut Choices) -> T,
    ) -> Vec<T> {
        let mut out = Vec::new();
        while out.len() < max {
            self.start_span();
            let go = out.len() < min || self.more(average);
            if !go {
                self.end_span();
                break;
            }
            out.push(element(self));
            self.end_span();
            if self.overrun {
                break;
            }
        }
        out
    }

    /// A byte vector of `min..=max` bytes; length first, then the bytes as one block.
    pub fn byte_vec(&mut self, min: usize, max: usize) -> Vec<u8> {
        let len = self.int_in(min as u64, max as u64) as usize;
        self.bytes(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaying_a_generated_buffer_gives_the_same_values() {
        let mut g = Choices::generate(7, 4096);
        let a: Vec<u64> = g.list(0, 50, 8, |c| c.int_in(10, 1000));
        let s = g.i64_in(-5, 5);
        let b = g.byte_vec(0, 16);
        let buf = g.consumed().to_vec();
        let mut r = Choices::replay(&buf);
        assert_eq!(r.list(0, 50, 8, |c| c.int_in(10, 1000)), a);
        assert_eq!(r.i64_in(-5, 5), s);
        assert_eq!(r.byte_vec(0, 16), b);
        assert!(!r.overrun());
        assert_eq!(r.consumed(), &buf[..]);
    }

    #[test]
    fn zero_bytes_decode_to_the_simplest_values() {
        let mut r = Choices::replay(&[0; 64]);
        assert_eq!(r.int_in(3, 9), 3);
        assert_eq!(r.i64_in(-100, 100), 0);
        assert_eq!(r.i64_in(5, 10), 5);
        assert_eq!(r.i64_in(-10, -5), -5);
        assert!(!r.bool());
        assert_eq!(r.list(0, 10, 4, |c| c.u64()), Vec::<u64>::new());
        assert_eq!(r.list(2, 10, 4, |c| c.int_in(0, 3)), vec![0, 0]);
        assert!(!r.overrun());
    }

    #[test]
    fn every_buffer_decodes_and_reading_past_the_end_is_an_overrun() {
        let mut r = Choices::replay(&[0xFF, 0xFF]);
        assert_eq!(r.int_in(0, 9), 0xFFFF_u64 % 16 % 10);
        assert!(!r.overrun());
        // Only one byte is left for an 8-byte draw: it is read, the rest are zeros, and the stream reports the overrun.
        assert_eq!(r.u64(), 0xFF00_0000_0000_0000);
        assert!(r.overrun());
    }

    #[test]
    fn integers_are_big_endian_so_lower_bytes_mean_smaller_values() {
        let mut a = Choices::replay(&[0x01, 0x00]);
        let mut b = Choices::replay(&[0x00, 0xFF]);
        assert!(b.bits(16) < a.bits(16));
    }

    #[test]
    fn spans_and_blocks_cover_each_list_element() {
        let mut g = Choices::generate(3, 4096);
        let v = g.list(3, 3, 1, |c| c.bits(16));
        assert_eq!(v.len(), 3);
        assert_eq!(g.spans().len(), 3);
        for s in g.spans() {
            assert_eq!(
                s.end - s.start,
                2,
                "a forced element has no flag byte, only its 2-byte draw"
            );
        }
        let mut g = Choices::generate(4, 4096);
        let v = g.list(0, 100, 5, |c| c.bits(8));
        // One span per element, plus the final span holding only the stop flag.
        assert_eq!(g.spans().len(), v.len() + usize::from(v.len() < 100));
    }

    #[test]
    fn generation_respects_max_len() {
        let mut g = Choices::generate(1, 10);
        let v = g.bytes(64);
        assert_eq!(v.len(), 64);
        assert!(g.overrun());
        assert_eq!(g.consumed().len(), 10);
        assert!(v[10..].iter().all(|&b| b == 0));
    }
}
