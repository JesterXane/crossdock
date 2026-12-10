//! The holder record, format `lock-holder/1` (DB 17a, JAM-953; rule 14). Specified on the wiki page
//! CrossDB-Lock-Holder-Format.
//!
//! The process that holds a data directory's lock writes this record into `crossdb.lock`, so a refused process can
//! name the holder. The record only names; it never decides. Only the OS lock decides whether the directory is held,
//! so a record left behind by a killed holder is never trusted.
//!
//! Layout (little-endian). The whole record is one header, sealed with `crc32c/1`:
//!
//! | Offset | Size | Field |
//! | -- | -- | -- |
//! | 0 | 32 | DB 10's file prefix: magic `CDBLOCK1`, checksum, file version 1, header length, write epoch |
//! | 32 | 4 | PID (`u32`) |
//! | 36 | 1 | mode: 1 server, 2 embedded |
//! | 37 | 3 | reserved, zero |
//! | 40 | 8 | start time: nanoseconds since the Unix epoch, UTC (`i64`) |
//! | 48 | 2 | host name length `h` (`u16`, at most 255) |
//! | 50 | 2 | version length `v` (`u16`, at most 255) |
//! | 52 | 4 | reserved, zero |
//! | 56 | `h` | host name, UTF-8 |
//! | 56 + `h` | `v` | CrossDB version, UTF-8 |
//! | 56 + `h` + `v` | to a multiple of 8 | padding, zero |
//!
//! The header length is exactly `56 + h + v` rounded up to a multiple of 8, and the input is exactly that long.

use std::fmt;

use crossdb_prims::format::{CURRENT_EPOCH, Checksum, FilePrefix, FormatError, Problem};

use crate::storage::Mode;

/// The magic of `lock-holder` files.
pub const MAGIC: &[u8; 8] = b"CDBLOCK1";
/// The file version this binary writes and reads.
pub const VERSION: u16 = 1;
/// The checksum of every `lock-holder/1` record.
pub const CHECKSUM: Checksum = Checksum::Crc32c;
/// The length of the fixed fields, prefix included.
pub const FIXED_LEN: usize = 56;
/// The longest host name or version a record holds, in bytes.
pub const MAX_TEXT: usize = 255;
/// The longest record: the fixed fields and two texts of [`MAX_TEXT`] bytes, rounded up to a multiple of 8.
pub const MAX_LEN: usize = (FIXED_LEN + 2 * MAX_TEXT).next_multiple_of(8);

/// Who holds a data directory: the fields of a `lock-holder/1` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HolderRecord {
    pub pid: u32,
    pub mode: Mode,
    /// When the holder took the lock: nanoseconds since the Unix epoch, UTC.
    pub started_unix_nanos: i64,
    /// At most [`MAX_TEXT`] bytes of UTF-8.
    pub host: String,
    /// The holder's CrossDB version; at most [`MAX_TEXT`] bytes of UTF-8.
    pub version: String,
}

impl fmt::Display for HolderRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "PID {} on {} ({}, crossdb {}, since {})",
            self.pid,
            self.host,
            mode_label(self.mode),
            self.version,
            utc_civil(self.started_unix_nanos)
        )
    }
}

/// `server` or `embedded`.
pub fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Server => "server",
        Mode::Embedded => "embedded",
    }
}

fn mode_code(mode: Mode) -> u8 {
    match mode {
        Mode::Server => 1,
        Mode::Embedded => 2,
    }
}

/// Cuts `text` to at most [`MAX_TEXT`] bytes, at a character boundary.
fn clip(text: &str) -> &str {
    if text.len() <= MAX_TEXT {
        return text;
    }
    let mut end = MAX_TEXT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl HolderRecord {
    /// The record's bytes. A host name or version longer than [`MAX_TEXT`] bytes is cut at a character boundary.
    pub fn encode(&self) -> Vec<u8> {
        let host = clip(&self.host).as_bytes();
        let version = clip(&self.version).as_bytes();
        let len = (FIXED_LEN + host.len() + version.len()).next_multiple_of(8);
        let mut out = vec![0u8; len];
        out[32..36].copy_from_slice(&self.pid.to_le_bytes());
        out[36] = mode_code(self.mode);
        out[40..48].copy_from_slice(&self.started_unix_nanos.to_le_bytes());
        out[48..50].copy_from_slice(&(host.len() as u16).to_le_bytes());
        out[50..52].copy_from_slice(&(version.len() as u16).to_le_bytes());
        out[FIXED_LEN..FIXED_LEN + host.len()].copy_from_slice(host);
        out[FIXED_LEN + host.len()..FIXED_LEN + host.len() + version.len()]
            .copy_from_slice(version);
        FilePrefix {
            magic: *MAGIC,
            version: VERSION,
            header_len: len as u16,
            write_epoch: CURRENT_EPOCH,
        }
        .write(&mut out, CHECKSUM);
        out
    }

    /// Decodes a whole record. Every malformed input is a [`FormatError`] naming the byte offset and the field;
    /// nothing panics.
    pub fn decode(bytes: &[u8]) -> Result<HolderRecord, FormatError> {
        let prefix = FilePrefix::read(bytes, MAGIC, CHECKSUM, 0)?;
        if prefix.version != VERSION {
            return Err(fail(
                16,
                "file version",
                Problem::UnknownVersion {
                    version: prefix.version.into(),
                    newest: VERSION.into(),
                },
            ));
        }
        let len = usize::from(prefix.header_len);
        if len < FIXED_LEN {
            return Err(fail(
                18,
                "header_len",
                Problem::TooSmall {
                    value: len as u64,
                    minimum: FIXED_LEN as u64,
                },
            ));
        }
        if bytes.len() != len {
            return Err(fail(
                18,
                "header_len",
                Problem::LengthMismatch {
                    stored: len as u64,
                    computed: bytes.len() as u64,
                },
            ));
        }
        let mode = match bytes[36] {
            1 => Mode::Server,
            2 => Mode::Embedded,
            other => {
                return Err(fail(
                    36,
                    "mode",
                    Problem::NotAllowed {
                        value: other.into(),
                    },
                ));
            }
        };
        zero(bytes, 37, 40)?;
        zero(bytes, 52, 56)?;
        let host_len = usize::from(u16::from_le_bytes([bytes[48], bytes[49]]));
        let version_len = usize::from(u16::from_le_bytes([bytes[50], bytes[51]]));
        for (at, field, value) in [(48, "host_len", host_len), (50, "version_len", version_len)] {
            if value > MAX_TEXT {
                return Err(fail(
                    at,
                    field,
                    Problem::NotAllowed {
                        value: value as u64,
                    },
                ));
            }
        }
        let end = FIXED_LEN + host_len + version_len;
        if end.next_multiple_of(8) != len {
            return Err(fail(
                18,
                "header_len",
                Problem::LengthMismatch {
                    stored: len as u64,
                    computed: end.next_multiple_of(8) as u64,
                },
            ));
        }
        zero(bytes, end, len)?;
        let host = text(bytes, FIXED_LEN, host_len, "host")?;
        let version = text(bytes, FIXED_LEN + host_len, version_len, "version")?;
        let mut pid = [0u8; 4];
        pid.copy_from_slice(&bytes[32..36]);
        let mut started = [0u8; 8];
        started.copy_from_slice(&bytes[40..48]);
        Ok(HolderRecord {
            pid: u32::from_le_bytes(pid),
            mode,
            started_unix_nanos: i64::from_le_bytes(started),
            host,
            version,
        })
    }
}

/// The records of the `lock-holder/1` golden files (`crates/crossdb-io/golden/lock-holder/v1`), by file name: every
/// later decoder must read each file as exactly this record.
pub fn golden_examples() -> Vec<(&'static str, HolderRecord)> {
    vec![
        (
            "embedded.lock",
            HolderRecord {
                pid: 4120,
                mode: Mode::Embedded,
                started_unix_nanos: 1_796_824_931_000_000_000,
                host: "db1".into(),
                version: "0.1.0".into(),
            },
        ),
        (
            // Host and version leave 7 bytes of padding; the start time is before 1970.
            "server-padded.lock",
            HolderRecord {
                pid: u32::MAX,
                mode: Mode::Server,
                started_unix_nanos: -1,
                host: "h".into(),
                version: "".into(),
            },
        ),
        (
            // Both texts at their longest, with multi-byte UTF-8.
            "longest.lock",
            HolderRecord {
                pid: 1,
                mode: Mode::Embedded,
                started_unix_nanos: i64::MAX,
                host: "é".repeat(127) + "x",
                version: "v".repeat(MAX_TEXT),
            },
        ),
    ]
}

fn fail(at: usize, field: &'static str, problem: Problem) -> FormatError {
    FormatError {
        offset: at as u64,
        field,
        problem,
    }
}

/// Fails unless `bytes[from..to]` are all zero.
fn zero(bytes: &[u8], from: usize, to: usize) -> Result<(), FormatError> {
    match bytes[from..to].iter().position(|&b| b != 0) {
        None => Ok(()),
        Some(i) => Err(fail(
            from + i,
            "reserved",
            Problem::NonZeroReserved {
                value: bytes[from + i].into(),
            },
        )),
    }
}

fn text(bytes: &[u8], at: usize, len: usize, field: &'static str) -> Result<String, FormatError> {
    std::str::from_utf8(&bytes[at..at + len])
        .map(str::to_owned)
        .map_err(|e| {
            fail(
                at + e.valid_up_to(),
                field,
                Problem::NotUtf8 {
                    valid_up_to: e.valid_up_to() as u64,
                },
            )
        })
}

/// `(year, month, day)` of `days` since 1970-01-01 in the proleptic Gregorian calendar: Howard Hinnant's
/// `civil_from_days` ("chrono-Compatible Low-Level Date Algorithms",
/// <https://howardhinnant.github.io/date_algorithms.html#civil_from_days>). [`utc_civil`] passes at most ±106,752
/// days, far from any overflow.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11], March = 0
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// `nanos` since the Unix epoch as UTC civil time to the second, `YYYY-MM-DDTHH:MM:SSZ` (RFC 3339's `Z` form),
/// rounding toward the past. Every `i64` lies between 1677-09-21 and 2262-04-11, so the year always has 4 digits.
/// Leap seconds do not exist in Unix time (POSIX "Seconds Since the Epoch"), so none is ever shown.
pub fn utc_civil(nanos: i64) -> String {
    let secs = nanos.div_euclid(1_000_000_000);
    let days = secs.div_euclid(86_400);
    let of_day = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        of_day / 3_600,
        of_day % 3_600 / 60,
        of_day % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_prims::format::FILE_CHECKSUM_AT;

    /// Hinnant's `days_from_civil`, the inverse of [`civil_from_days`], for the round-trip test only.
    fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
        let y = if month <= 2 { year - 1 } else { year };
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let m = i64::from(month);
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    fn example() -> HolderRecord {
        HolderRecord {
            pid: 4120,
            mode: Mode::Embedded,
            started_unix_nanos: 1_796_824_931_000_000_000,
            host: "db1".into(),
            version: "0.1.0".into(),
        }
    }

    #[test]
    fn known_instants_format_as_utc_civil_time() {
        assert_eq!(utc_civil(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_civil(-1), "1969-12-31T23:59:59Z");
        // 2000 is a leap year (divisible by 400); 1900 is not (divisible by 100).
        assert_eq!(
            utc_civil(951_782_400 * 1_000_000_000),
            "2000-02-29T00:00:00Z"
        );
        assert_eq!(
            utc_civil(951_868_800 * 1_000_000_000),
            "2000-03-01T00:00:00Z"
        );
        assert_eq!(
            utc_civil(-2_203_977_600 * 1_000_000_000),
            "1900-02-28T00:00:00Z"
        );
        assert_eq!(
            utc_civil(-2_203_891_200 * 1_000_000_000),
            "1900-03-01T00:00:00Z"
        );
        assert_eq!(utc_civil(1_796_824_931_000_000_000), "2026-12-09T14:02:11Z");
        // The ends of `i64` nanoseconds.
        assert_eq!(utc_civil(i64::MIN), "1677-09-21T00:12:43Z");
        assert_eq!(utc_civil(i64::MAX), "2262-04-11T23:47:16Z");
    }

    #[test]
    fn civil_dates_round_trip_over_every_day_of_the_i64_range() {
        let first = i64::MIN.div_euclid(1_000_000_000).div_euclid(86_400);
        let last = i64::MAX.div_euclid(1_000_000_000).div_euclid(86_400);
        let mut previous = civil_from_days(first - 1);
        for days in first..=last {
            let (y, m, d) = civil_from_days(days);
            assert!((1..=12).contains(&m) && (1..=31).contains(&d), "{days}");
            assert_eq!(days_from_civil(y, m, d), days);
            // Consecutive days are consecutive dates: the next day of the month, or the 1st of the next month.
            let next_of_previous = (previous.0, previous.1, previous.2 + 1);
            let first_of_next = if previous.1 == 12 {
                (previous.0 + 1, 1, 1)
            } else {
                (previous.0, previous.1 + 1, 1)
            };
            assert!(
                (y, m, d) == next_of_previous || (y, m, d) == first_of_next,
                "{days}"
            );
            previous = (y, m, d);
        }
    }

    #[test]
    fn a_record_round_trips_and_names_its_holder() {
        let record = example();
        let bytes = record.encode();
        assert_eq!(bytes.len(), 64);
        assert_eq!(&bytes[..8], MAGIC);
        assert_eq!(HolderRecord::decode(&bytes).unwrap(), record);
        assert_eq!(
            record.to_string(),
            "PID 4120 on db1 (embedded, crossdb 0.1.0, since 2026-12-09T14:02:11Z)"
        );
    }

    #[test]
    fn long_texts_are_cut_at_a_character_boundary() {
        let mut record = example();
        record.host = "é".repeat(200); // 400 bytes
        record.version = "v".repeat(300);
        let bytes = record.encode();
        assert_eq!(bytes.len(), MAX_LEN);
        let back = HolderRecord::decode(&bytes).unwrap();
        assert_eq!(back.host, "é".repeat(127));
        assert_eq!(back.version, "v".repeat(255));
    }

    /// Re-seals a record after a test changed its bytes, so the change reaches the field checks.
    fn reseal(bytes: &mut [u8]) {
        CHECKSUM.seal(bytes, FILE_CHECKSUM_AT);
    }

    #[test]
    fn every_malformed_record_is_rejected_with_its_offset_and_field() {
        let good = example().encode();
        let reject = |bytes: &[u8]| HolderRecord::decode(bytes).unwrap_err();

        // Every truncation, including the empty input.
        for len in 0..good.len() {
            reject(&good[..len]);
        }
        // A trailing byte.
        let mut longer = good.clone();
        longer.push(0);
        assert_eq!(reject(&longer).field, "header_len");

        // Every single-bit flip is caught (by the checksum or an earlier field check).
        for at in 0..good.len() {
            for bit in 0..8 {
                let mut bad = good.clone();
                bad[at] ^= 1 << bit;
                reject(&bad);
            }
        }

        let resealed = |at: usize, value: u8| {
            let mut bad = good.clone();
            bad[at] = value;
            reseal(&mut bad);
            HolderRecord::decode(&bad).unwrap_err()
        };
        let e = resealed(16, 2);
        assert_eq!((e.offset, e.field), (16, "file version"));
        assert!(matches!(
            e.problem,
            Problem::UnknownVersion { version: 2, .. }
        ));
        for mode in [0u8, 3, 255] {
            let e = resealed(36, mode);
            assert_eq!((e.offset, e.field), (36, "mode"));
        }
        for at in [37, 38, 39, 52, 53, 54, 55] {
            let e = resealed(at, 1);
            assert_eq!((e.offset, e.field), (at as u64, "reserved"), "{at}");
        }
        let e = resealed(48, 4); // host length 4 no longer matches the header length's padding
        assert_eq!(e.field, "header_len");
        let e = resealed(49, 1); // host length 259
        assert_eq!((e.offset, e.field), (48, "host_len"));
        let e = resealed(56, 0xFF);
        assert_eq!((e.offset, e.field), (56, "host"));
        assert!(matches!(e.problem, Problem::NotUtf8 { valid_up_to: 0 }));
        let e = resealed(59, 0xC3); // a lead byte with no continuation, in the version
        assert_eq!((e.offset, e.field), (59, "version"));

        // Padding: host "db" leaves one zero byte at 63.
        let mut padded = example();
        padded.host = "db".into();
        let mut bad = padded.encode();
        assert_eq!(HolderRecord::decode(&bad).unwrap(), padded);
        bad[63] = 1;
        reseal(&mut bad);
        let e = reject(&bad);
        assert_eq!((e.offset, e.field), (63, "reserved"));

        // A header length below the fixed fields.
        let mut short = good[..48].to_vec();
        short[18..20].copy_from_slice(&48u16.to_le_bytes());
        reseal(&mut short);
        let e = reject(&short);
        assert!(matches!(e.problem, Problem::TooSmall { minimum: 56, .. }));
    }
}
