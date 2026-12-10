//! `UUID`, and server-side UUIDv7 generation (RFC 9562).
//!
//! A UUID is 16 bytes in RFC 9562's byte order (section 4: the fields are big-endian), so comparing the bytes
//! compares UUIDv7 values by their timestamp first ([RFC 9562, section 5.7](https://www.rfc-editor.org/rfc/rfc9562#section-5.7)).

use std::fmt;

use crate::error::ValueError;

/// A UUID: 16 bytes in RFC 9562 order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Uuid(pub [u8; 16]);

impl Uuid {
    /// The version: the high 4 bits of byte 6 (RFC 9562, section 4.2).
    pub fn version(self) -> u8 {
        self.0[6] >> 4
    }

    /// Whether the variant field is RFC 9562's `10` (section 4.1).
    pub fn is_rfc_variant(self) -> bool {
        self.0[8] & 0xC0 == 0x80
    }

    /// The 48-bit Unix millisecond timestamp of a UUIDv7 (`unix_ts_ms`, RFC 9562, section 5.7).
    pub fn unix_millis(self) -> u64 {
        let mut b = [0u8; 8];
        b[2..].copy_from_slice(&self.0[..6]);
        u64::from_be_bytes(b)
    }

    /// Parses the canonical text: 36 characters `8-4-4-4-12`, hex digits in either case (RFC 9562, section 4).
    pub fn parse(text: &str) -> Result<Uuid, ValueError> {
        let err = |reason| ValueError::Parse {
            ty: "UUID",
            text: text.to_owned(),
            reason,
        };
        let b = text.as_bytes();
        if b.len() != 36 {
            return Err(err("a UUID is 36 characters"));
        }
        let mut out = [0u8; 16];
        let mut nibble = 0;
        for (i, &c) in b.iter().enumerate() {
            if matches!(i, 8 | 13 | 18 | 23) {
                if c != b'-' {
                    return Err(err("expected '-' at positions 9, 14, 19 and 24"));
                }
                continue;
            }
            let v = (c as char)
                .to_digit(16)
                .ok_or_else(|| err("a UUID has hex digits only"))? as u8;
            out[nibble / 2] |= if nibble % 2 == 0 { v << 4 } else { v };
            nibble += 1;
        }
        Ok(Uuid(out))
    }
}

impl fmt::Display for Uuid {
    /// The canonical text: lowercase `8-4-4-4-12`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, byte) in self.0.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Where a UUIDv7 generator gets its time and its random bits (approved by the user on 2026-12-09: CrossDB's
/// runtime has no wall clock, so the source is a trait). [`SystemSource`] is the real one; [`SeededSource`] is
/// deterministic, for tests and simulation.
pub trait UuidSource {
    /// Milliseconds since the Unix epoch.
    fn unix_millis(&mut self) -> u64;
    /// Fills `buf` with random bytes.
    fn fill_random(&mut self, buf: &mut [u8]);
}

/// The wall clock (`std::time::SystemTime`) and the operating system's random bytes
/// (`crossdb_sys::random_bytes`).
#[derive(Debug, Default)]
pub struct SystemSource;

impl UuidSource for SystemSource {
    fn unix_millis(&mut self) -> u64 {
        // Before 1970 can only mean a broken clock; the generator's monotonic rule then keeps order.
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn fill_random(&mut self, buf: &mut [u8]) {
        if let Err(e) = crossdb_sys::random_bytes(buf) {
            // The OS's random source failing is not recoverable for key generation.
            panic!("crossdb-types: the operating system's random source failed: {e}");
        }
    }
}

/// A deterministic source: a settable clock and a SplitMix64 stream from a seed
/// ([Steele, Lea and Flood, "Fast splittable pseudorandom number generators", OOPSLA 2014](https://doi.org/10.1145/2660193.2660195)).
#[derive(Debug, Clone)]
pub struct SeededSource {
    pub millis: u64,
    state: u64,
}

impl SeededSource {
    pub fn new(seed: u64, millis: u64) -> SeededSource {
        SeededSource {
            millis,
            state: seed,
        }
    }

    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

impl UuidSource for SeededSource {
    fn unix_millis(&mut self) -> u64 {
        self.millis
    }

    fn fill_random(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let r = self.next().to_le_bytes();
            chunk.copy_from_slice(&r[..chunk.len()]);
        }
    }
}

/// Generates UUIDv7 values with RFC 9562's method 1 (section 6.2, "Fixed Bit-Length Dedicated Counter"): the
/// 12-bit `rand_a` field is a counter, set to a random value with its top bit clear at each new millisecond (the
/// top bit gives the counter room to grow, as section 6.2 suggests) and incremented for each value in the same
/// millisecond. `rand_b`'s 62 bits are random for every value.
///
/// Values from one generator strictly increase: if the clock goes back, the last timestamp is kept, and if the
/// counter overflows, the timestamp is advanced by one millisecond and the counter re-seeded (section 6.2,
/// "Counter Rollover Handling", allows incrementing the timestamp ahead of the actual time).
#[derive(Debug)]
pub struct UuidV7Generator<S: UuidSource> {
    source: S,
    last_millis: u64,
    counter: u16,
    started: bool,
}

/// The largest 48-bit timestamp.
const MAX_MILLIS: u64 = (1 << 48) - 1;

impl<S: UuidSource> UuidV7Generator<S> {
    pub fn new(source: S) -> UuidV7Generator<S> {
        UuidV7Generator {
            source,
            last_millis: 0,
            counter: 0,
            started: false,
        }
    }

    pub fn source_mut(&mut self) -> &mut S {
        &mut self.source
    }

    fn seed_counter(&mut self) {
        let mut r = [0u8; 2];
        self.source.fill_random(&mut r);
        self.counter = u16::from_le_bytes(r) & 0x07FF; // 12 bits, top bit clear
    }

    /// The next UUIDv7. Fails only when the 48-bit timestamp would pass its maximum (year 10889).
    pub fn generate(&mut self) -> Result<Uuid, ValueError> {
        let now = self.source.unix_millis();
        if !self.started || now > self.last_millis {
            self.last_millis = now.max(if self.started { self.last_millis } else { 0 });
            self.started = true;
            self.seed_counter();
        } else if self.counter < 0x0FFF {
            self.counter += 1;
        } else {
            self.last_millis += 1;
            self.seed_counter();
        }
        if self.last_millis > MAX_MILLIS {
            return Err(ValueError::OutOfRange {
                ty: "UUID",
                reason: "the UUIDv7 timestamp passed 2^48 − 1 ms",
            });
        }
        let mut b = [0u8; 16];
        b[..6].copy_from_slice(&self.last_millis.to_be_bytes()[2..]);
        b[6] = 0x70 | (self.counter >> 8) as u8; // version 7, rand_a high bits
        b[7] = self.counter as u8;
        self.source.fill_random(&mut b[8..]);
        b[8] = (b[8] & 0x3F) | 0x80; // variant 10
        Ok(Uuid(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trips_and_rejects() {
        let t = "017f22e2-79b0-7cc3-98c4-dc0c0c07398f"; // RFC 9562 appendix A.6's UUIDv7 example
        let u = Uuid::parse(t).unwrap();
        assert_eq!(u.to_string(), t);
        assert_eq!(u.version(), 7);
        assert!(u.is_rfc_variant());
        assert_eq!(u.unix_millis(), 0x017F22E279B0);
        assert_eq!(
            Uuid::parse("017F22E2-79B0-7CC3-98C4-DC0C0C07398F").unwrap(),
            u
        );
        for bad in [
            "",
            "017f22e279b07cc398c4dc0c0c07398f",
            "017f22e2-79b0-7cc3-98c4-dc0c0c07398g",
            "017f22e2_79b0-7cc3-98c4-dc0c0c07398f",
        ] {
            assert!(Uuid::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn generated_values_are_v7_and_strictly_increase() {
        let mut g = UuidV7Generator::new(SeededSource::new(7, 1_765_000_000_000));
        let mut prev = g.generate().unwrap();
        for i in 0..20_000u64 {
            // The clock moves forward, stalls and goes back.
            g.source_mut().millis = 1_765_000_000_000 + (i / 3000) * 2 - (i % 7 == 0) as u64;
            let u = g.generate().unwrap();
            assert_eq!(u.version(), 7);
            assert!(u.is_rfc_variant());
            assert!(u > prev, "{prev} then {u}");
            prev = u;
        }
    }

    #[test]
    fn counter_overflow_advances_the_timestamp() {
        let mut g = UuidV7Generator::new(SeededSource::new(1, 1000));
        let first = g.generate().unwrap();
        let mut last = first;
        for _ in 0..5000 {
            last = g.generate().unwrap();
        }
        assert!(last.unix_millis() > first.unix_millis());
        assert_eq!(g.source_mut().millis, 1000);
    }

    #[test]
    fn the_system_source_works() {
        let mut g = UuidV7Generator::new(SystemSource);
        let a = g.generate().unwrap();
        let b = g.generate().unwrap();
        assert!(b > a);
        assert!(a.unix_millis() > 1_700_000_000_000);
    }
}
