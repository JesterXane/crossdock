//! gRPC's length-prefixed messages, its status codes and its `grpc-timeout` field (wiki ARCH-RPC-Format,
//! "Framing", "Status codes" and "Deadlines and cancellation"; gRPC's PROTOCOL-HTTP2.md and statuscodes.md).

use std::fmt;
use std::time::Duration;

/// The default largest message: 4 MiB.
pub const DEFAULT_MAX_MESSAGE_BYTES: usize = 4 << 20;

/// A gRPC status code (statuscodes.md): 0 to 16. Codes outside that range are kept by number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Status(pub u32);

impl Status {
    pub const OK: Status = Status(0);
    pub const CANCELLED: Status = Status(1);
    pub const UNKNOWN: Status = Status(2);
    pub const INVALID_ARGUMENT: Status = Status(3);
    pub const DEADLINE_EXCEEDED: Status = Status(4);
    pub const NOT_FOUND: Status = Status(5);
    pub const ALREADY_EXISTS: Status = Status(6);
    pub const PERMISSION_DENIED: Status = Status(7);
    pub const RESOURCE_EXHAUSTED: Status = Status(8);
    pub const FAILED_PRECONDITION: Status = Status(9);
    pub const ABORTED: Status = Status(10);
    pub const OUT_OF_RANGE: Status = Status(11);
    pub const UNIMPLEMENTED: Status = Status(12);
    pub const INTERNAL: Status = Status(13);
    pub const UNAVAILABLE: Status = Status(14);
    pub const DATA_LOSS: Status = Status(15);
    pub const UNAUTHENTICATED: Status = Status(16);

    /// The code's name in statuscodes.md, or `None` outside 0 to 16.
    pub fn name(self) -> Option<&'static str> {
        const NAMES: [&str; 17] = [
            "OK",
            "CANCELLED",
            "UNKNOWN",
            "INVALID_ARGUMENT",
            "DEADLINE_EXCEEDED",
            "NOT_FOUND",
            "ALREADY_EXISTS",
            "PERMISSION_DENIED",
            "RESOURCE_EXHAUSTED",
            "FAILED_PRECONDITION",
            "ABORTED",
            "OUT_OF_RANGE",
            "UNIMPLEMENTED",
            "INTERNAL",
            "UNAVAILABLE",
            "DATA_LOSS",
            "UNAUTHENTICATED",
        ];
        NAMES.get(self.0 as usize).copied()
    }

    /// The JSON debug mode's problem type suffix: the name in lowercase with hyphens (`deadline-exceeded`).
    pub fn slug(self) -> String {
        match self.name() {
            Some(n) => n.to_ascii_lowercase().replace('_', "-"),
            None => format!("status-{}", self.0),
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(n) => write!(f, "{} {n}", self.0),
            None => write!(f, "{}", self.0),
        }
    }
}

/// A call's failure: its status and message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub status: Status,
    pub message: String,
    /// The server's retry pushback (rpc/1 revision 1.2, `grpc-retry-pushback-ms`): sent by a server whose handler
    /// set it, and passed to the caller by a client that received it. Only the resilience pipeline acts on it.
    pub pushback: Option<RetryPushback>,
}

impl Failure {
    pub fn new(status: Status, message: impl Into<String>) -> Failure {
        Failure {
            status,
            message: message.into(),
            pushback: None,
        }
    }

    /// The same failure with a retry pushback for the client (wiki ARCH-RPC-Format, "Retry pushback").
    pub fn with_pushback(mut self, pushback: RetryPushback) -> Failure {
        self.pushback = Some(pushback);
        self
    }
}

/// The trailer field of rpc/1 revision 1.2 (ARCH 13).
pub const RETRY_PUSHBACK_FIELD: &str = "grpc-retry-pushback-ms";

/// A server's retry pushback ([gRPC A6](https://github.com/grpc/proposal/blob/master/A6-client-retries.md),
/// "Pushback"; wiki ARCH-RPC-Format, "Retry pushback").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryPushback {
    /// Retry after exactly this many milliseconds.
    Wait(u32),
    /// Do not retry: a negative value, or one that is not a signed 32-bit decimal.
    NoRetry,
}

impl RetryPushback {
    /// Reads a field value: a signed 32-bit decimal in ASCII with no unnecessary leading zeros. A negative value, or
    /// one not of that form, is [`RetryPushback::NoRetry`], as A6 says.
    pub fn read(value: &[u8]) -> RetryPushback {
        let Ok(text) = std::str::from_utf8(value) else {
            return RetryPushback::NoRetry;
        };
        let digits = text.strip_prefix('-').unwrap_or(text);
        let well_formed = !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && !(digits.len() > 1 && digits.starts_with('0'))
            && !(text.starts_with('-') && digits == "0");
        match text.parse::<i32>() {
            Ok(v) if well_formed && v >= 0 => RetryPushback::Wait(v as u32),
            _ => RetryPushback::NoRetry,
        }
    }

    /// The field value a server writes: the milliseconds, or `-1` for "do not retry".
    pub fn write(self) -> String {
        match self {
            RetryPushback::Wait(ms) => ms.min(i32::MAX as u32).to_string(),
            RetryPushback::NoRetry => "-1".to_string(),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.status, self.message)
    }
}

impl std::error::Error for Failure {}

/// Appends a length-prefixed message: flag 0, then the length as a big-endian u32, then the message.
pub fn write_message(out: &mut Vec<u8>, message: &[u8]) {
    out.push(0);
    // A message over 4 GiB can't be framed; the size limit (at most u32::MAX) refuses it before this.
    out.extend_from_slice(&(message.len() as u32).to_be_bytes());
    out.extend_from_slice(message);
}

/// Splits a body into length-prefixed messages as its bytes arrive.
#[derive(Debug, Clone)]
pub struct Deframer {
    buf: Vec<u8>,
    max: usize,
}

impl Deframer {
    pub fn new(max_message_bytes: usize) -> Deframer {
        Deframer {
            buf: Vec::new(),
            max: max_message_bytes,
        }
    }

    /// Adds bytes of the body.
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole message, `Ok(None)` if more bytes are needed, or the failure for a bad prefix. A length over
    /// the limit fails as soon as the prefix is here, before the message's bytes.
    pub fn next_message(&mut self) -> Result<Option<Vec<u8>>, Failure> {
        if self.buf.len() < 5 {
            return Ok(None);
        }
        match self.buf[0] {
            0 => {}
            1 => {
                return Err(Failure::new(
                    Status::UNIMPLEMENTED,
                    "compressed messages are not supported",
                ));
            }
            f => {
                return Err(Failure::new(
                    Status::INTERNAL,
                    format!("compressed flag {f}"),
                ));
            }
        }
        let len = u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]) as usize;
        if len > self.max {
            return Err(Failure::new(
                Status::RESOURCE_EXHAUSTED,
                format!("a message of {len} bytes is over the limit of {}", self.max),
            ));
        }
        if self.buf.len() < 5 + len {
            return Ok(None);
        }
        let msg = self.buf[5..5 + len].to_vec();
        self.buf.drain(..5 + len);
        Ok(Some(msg))
    }

    /// At `END_STREAM`: a failure if a message was cut off.
    pub fn finish(&self) -> Result<(), Failure> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            Err(Failure::new(
                Status::INTERNAL,
                format!(
                    "the stream ended inside a message ({} bytes left)",
                    self.buf.len()
                ),
            ))
        }
    }
}

/// Splits a whole body: every message, or the first failure.
pub fn read_messages(body: &[u8], max_message_bytes: usize) -> Result<Vec<Vec<u8>>, Failure> {
    let mut d = Deframer::new(max_message_bytes);
    d.push(body);
    let mut out = Vec::new();
    while let Some(m) = d.next_message()? {
        out.push(m);
    }
    d.finish()?;
    Ok(out)
}

/// Reads `grpc-timeout`: 1 to 8 ASCII digits, then `H`, `M`, `S`, `m`, `u` or `n`.
pub fn parse_timeout(s: &str) -> Option<Duration> {
    let (digits, unit) = s.split_at(s.len().checked_sub(1)?);
    if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = digits.parse().ok()?;
    Some(match unit {
        "H" => Duration::from_secs(n * 3600),
        "M" => Duration::from_secs(n * 60),
        "S" => Duration::from_secs(n),
        "m" => Duration::from_millis(n),
        "u" => Duration::from_micros(n),
        "n" => Duration::from_nanos(n),
        _ => return None,
    })
}

/// Writes `grpc-timeout` for the time left: the finest unit whose value fits 8 digits, rounded up, so the server
/// never gets a shorter deadline than the client's.
pub fn format_timeout(left: Duration) -> String {
    const MAX: u128 = 99_999_999;
    let nanos = left.as_nanos();
    for (unit, per) in [
        ("n", 1u128),
        ("u", 1_000),
        ("m", 1_000_000),
        ("S", 1_000_000_000),
        ("M", 60_000_000_000),
        ("H", 3_600_000_000_000),
    ] {
        let v = nanos.div_ceil(per);
        if v <= MAX {
            return format!("{v}{unit}");
        }
    }
    format!("{MAX}H")
}

#[cfg(test)]
mod pushback_tests {
    use super::RetryPushback;

    #[test]
    fn pushback_values() {
        assert_eq!(RetryPushback::read(b"0"), RetryPushback::Wait(0));
        assert_eq!(RetryPushback::read(b"250"), RetryPushback::Wait(250));
        assert_eq!(
            RetryPushback::read(b"2147483647"),
            RetryPushback::Wait(2_147_483_647)
        );
        for bad in [
            "-1",
            "-0",
            "",
            "007",
            "1.5",
            " 1",
            "2147483648",
            "+1",
            "abc",
            "-2147483648",
        ] {
            assert_eq!(
                RetryPushback::read(bad.as_bytes()),
                RetryPushback::NoRetry,
                "{bad:?}"
            );
        }
        assert_eq!(RetryPushback::read(&[0xff]), RetryPushback::NoRetry);
        assert_eq!(RetryPushback::Wait(250).write(), "250");
        assert_eq!(RetryPushback::NoRetry.write(), "-1");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip_through_the_prefix() {
        let mut body = Vec::new();
        write_message(&mut body, b"ab");
        write_message(&mut body, b"");
        assert_eq!(body, [0, 0, 0, 0, 2, b'a', b'b', 0, 0, 0, 0, 0]);
        assert_eq!(read_messages(&body, 10), Ok(vec![b"ab".to_vec(), vec![]]));
    }

    #[test]
    fn bad_prefixes_have_their_statuses() {
        let status = |b: &[u8]| read_messages(b, 4).unwrap_err().status;
        assert_eq!(status(&[1, 0, 0, 0, 0]), Status::UNIMPLEMENTED);
        assert_eq!(status(&[2, 0, 0, 0, 0]), Status::INTERNAL);
        assert_eq!(status(&[0, 0, 0, 0, 5]), Status::RESOURCE_EXHAUSTED);
        assert_eq!(status(&[0, 0, 0, 0, 2, 1]), Status::INTERNAL);
        assert_eq!(status(&[0, 0]), Status::INTERNAL);
    }

    #[test]
    fn an_oversized_length_fails_before_its_bytes_arrive() {
        let mut d = Deframer::new(4);
        d.push(&[0, 0, 0, 1, 0]);
        assert_eq!(
            d.next_message().unwrap_err().status,
            Status::RESOURCE_EXHAUSTED
        );
    }

    #[test]
    fn timeouts_follow_the_grammar() {
        assert_eq!(parse_timeout("1S"), Some(Duration::from_secs(1)));
        assert_eq!(
            parse_timeout("99999999n"),
            Some(Duration::from_nanos(99_999_999))
        );
        assert_eq!(parse_timeout("2H"), Some(Duration::from_secs(7200)));
        for bad in ["", "S", "1", "123456789m", "1s", "-1S", "1.5S", " 1S"] {
            assert_eq!(parse_timeout(bad), None, "{bad:?}");
        }
        assert_eq!(format_timeout(Duration::from_millis(1500)), "1500000u");
        assert_eq!(format_timeout(Duration::from_nanos(5)), "5n");
        assert_eq!(format_timeout(Duration::from_secs(1000)), "1000000m");
        assert_eq!(format_timeout(Duration::from_nanos(100_000_001)), "100001u");
        assert_eq!(format_timeout(Duration::from_secs(400_000_000)), "6666667M");
    }

    #[test]
    fn statuses_have_names_and_slugs() {
        assert_eq!(Status::DEADLINE_EXCEEDED.to_string(), "4 DEADLINE_EXCEEDED");
        assert_eq!(Status::DEADLINE_EXCEEDED.slug(), "deadline-exceeded");
        assert_eq!(Status(17).name(), None);
        assert_eq!(Status(17).to_string(), "17");
    }
}
