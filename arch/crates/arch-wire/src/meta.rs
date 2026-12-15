//! Call metadata (wiki ARCH-RPC-Format, "Metadata" and "Commands"): the `traceparent`, `crossdock-identity`,
//! `priority` and `idempotency-key` header fields, and since revision 1.1 (ARCH 8) `baggage`, `crossdock-actor`,
//! `crossdock-correlation-id`, `crossdock-tenant` and `crossdock-cell`. They are parsed and written here, by
//! [`Metadata::read`] and [`Metadata::header_fields`], so every client, server and the native channel share one
//! reading of each.

use crossdb_types::uuid::Uuid;

use crate::text::{hex, parse_hex, parse_uuid, uuid_text};

/// The largest `crossdock-identity` value, in bytes.
pub const MAX_IDENTITY_BYTES: usize = 4096;

/// The largest `baggage` value, in bytes (W3C Baggage, section 3.3.2).
pub const MAX_BAGGAGE_BYTES: usize = 8192;

/// The most list-members in a `baggage` value (W3C Baggage, section 3.3.2).
pub const MAX_BAGGAGE_MEMBERS: usize = 64;

/// The largest value of `crossdock-actor`, `crossdock-correlation-id`, `crossdock-tenant` and `crossdock-cell`, in
/// bytes, not counting the quotes and escapes of its String.
pub const MAX_CONTEXT_STRING_BYTES: usize = 1024;

/// The metadata a call carries to its handler.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    pub traceparent: Option<TraceParent>,
    /// `crossdock-identity`: opaque bytes until ARCH 19 and ARCH 20 define them.
    pub identity: Option<Vec<u8>>,
    /// `baggage` (revision 1.1): W3C Baggage, kept as its text and passed on unchanged.
    pub baggage: Option<String>,
    /// `crossdock-actor` (revision 1.1): who the change is made for; the change log records it (rule 7).
    pub actor: Option<String>,
    /// `crossdock-correlation-id` (revision 1.1): groups the changes of one request in the change log (rule 7).
    pub correlation_id: Option<String>,
    /// `crossdock-tenant` (revision 1.1): unused until a later ticket defines tenants.
    pub tenant: Option<String>,
    /// `crossdock-cell` (revision 1.1): unused until a later ticket defines cells.
    pub cell: Option<String>,
    /// `idempotency-key`, for an `@command` method. A client sets it from parameter 1, never from here.
    pub idempotency_key: Option<Uuid>,
    pub priority: Priority,
}

impl Metadata {
    /// Reads the metadata header fields of a request, given each field's value by name. A malformed or oversized
    /// value is dropped, as if absent, so a bad header never fails a call.
    pub fn read<'h>(get: impl Fn(&str) -> Option<&'h [u8]>) -> Metadata {
        let text = |name: &str| get(name).and_then(|v| std::str::from_utf8(v).ok());
        Metadata {
            traceparent: text("traceparent").and_then(TraceParent::parse),
            identity: get("crossdock-identity").and_then(parse_identity),
            baggage: text("baggage").and_then(parse_baggage),
            actor: text("crossdock-actor").and_then(parse_context_string),
            correlation_id: text("crossdock-correlation-id").and_then(parse_context_string),
            tenant: text("crossdock-tenant").and_then(parse_context_string),
            cell: text("crossdock-cell").and_then(parse_context_string),
            idempotency_key: text("idempotency-key").and_then(parse_idempotency_key),
            priority: text("priority").map(Priority::parse).unwrap_or_default(),
        }
    }

    /// The metadata header fields a client writes, in the order of the Request table. `idempotency_key` is the
    /// command's parameter 1 (`None` for any other method); the `idempotency_key` field here is never sent. A value a
    /// reader would drop is left out, so what is sent reads back unchanged.
    pub fn header_fields(&self, idempotency_key: Option<&Uuid>) -> Vec<(&'static str, Vec<u8>)> {
        let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();
        if let Some(t) = &self.traceparent {
            out.push(("traceparent", t.text().into_bytes()));
        }
        if let Some(id) = self.identity.as_deref().and_then(parse_identity) {
            out.push(("crossdock-identity", id));
        }
        if let Some(b) = self.baggage.as_deref().and_then(parse_baggage) {
            out.push(("baggage", b.into_bytes()));
        }
        for (name, v) in [
            ("crossdock-actor", &self.actor),
            ("crossdock-correlation-id", &self.correlation_id),
            ("crossdock-tenant", &self.tenant),
            ("crossdock-cell", &self.cell),
        ] {
            if let Some(t) = v.as_deref().and_then(context_string_text) {
                out.push((name, t.into_bytes()));
            }
        }
        if let Some(key) = idempotency_key {
            out.push(("idempotency-key", idempotency_key_text(key).into_bytes()));
        }
        if let Some(p) = self.priority.text() {
            out.push(("priority", p.into_bytes()));
        }
        out
    }

    /// What a remote reader would see of this metadata: written as header fields and read back. The in-process
    /// adapter passes this to the callee, so a value the wire would drop is dropped there too.
    pub fn as_sent(&self, idempotency_key: Option<&Uuid>) -> Metadata {
        let fields = self.header_fields(idempotency_key);
        Metadata::read(|name| {
            fields
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.as_slice())
        })
    }
}

/// A W3C Trace Context `traceparent`, version `00` ([W3C Trace Context](https://www.w3.org/TR/trace-context/)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceParent {
    pub trace_id: [u8; 16],
    pub parent_id: [u8; 8],
    pub flags: u8,
}

impl TraceParent {
    /// Reads `00-<32 hex>-<16 hex>-<2 hex>`, lowercase, with the trace and parent IDs not all zero. Anything else is
    /// `None`: a malformed value is dropped as if absent, so a bad trace header never fails a call.
    pub fn parse(s: &str) -> Option<TraceParent> {
        let b = s.as_bytes();
        if b.len() != 55 || &b[0..3] != b"00-" || b[35] != b'-' || b[52] != b'-' {
            return None;
        }
        let trace_id: [u8; 16] = parse_hex(&s[3..35], true)?.try_into().ok()?;
        let parent_id: [u8; 8] = parse_hex(&s[36..52], true)?.try_into().ok()?;
        let flags = parse_hex(&s[53..55], true)?[0];
        if trace_id == [0; 16] || parent_id == [0; 8] {
            return None;
        }
        Some(TraceParent {
            trace_id,
            parent_id,
            flags,
        })
    }

    /// The header value.
    pub fn text(&self) -> String {
        format!(
            "00-{}-{}-{}",
            hex(&self.trace_id),
            hex(&self.parent_id),
            hex(&[self.flags])
        )
    }
}

/// RFC 9218's priority parameters ([RFC 9218 §4](https://www.rfc-editor.org/rfc/rfc9218#section-4)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Priority {
    /// Urgency, 0 (most urgent) to 7; default 3.
    pub urgency: u8,
    /// Incremental; default false.
    pub incremental: bool,
}

impl Default for Priority {
    fn default() -> Priority {
        Priority {
            urgency: 3,
            incremental: false,
        }
    }
}

impl Priority {
    /// Reads the `priority` field, an RFC 9651 Dictionary ([RFC 9651 §4.2.2](https://www.rfc-editor.org/rfc/rfc9651#section-4.2.2)).
    /// Unknown parameters are ignored, as RFC 9218 §4 requires, and so is a `u` that is not an integer from 0 to 7
    /// or an `i` that is not a boolean. A field that is not a valid Dictionary reads as the defaults.
    pub fn parse(s: &str) -> Priority {
        let mut p = Priority::default();
        let Some(members) = sf::dictionary(s) else {
            return p;
        };
        for (key, item) in members {
            match (key.as_str(), item) {
                ("u", sf::Member::Item(sf::Bare::Integer(n))) if (0..=7).contains(&n) => {
                    p.urgency = n as u8;
                }
                ("i", sf::Member::Item(sf::Bare::Boolean(b))) => p.incremental = b,
                _ => {}
            }
        }
        p
    }

    /// The header value, or `None` for the defaults (which need no field).
    pub fn text(&self) -> Option<String> {
        match (self.urgency, self.incremental) {
            (3, false) => None,
            (u, false) => Some(format!("u={u}")),
            (3, true) => Some("i".to_owned()),
            (u, true) => Some(format!("u={u}, i")),
        }
    }
}

/// Reads `idempotency-key`: an RFC 9651 String ([RFC 9651 §3.3.3](https://www.rfc-editor.org/rfc/rfc9651#section-3.3.3))
/// holding a UUID in lowercase hyphenated form. Anything else is `None`, which the server treats as a missing key.
pub fn parse_idempotency_key(s: &str) -> Option<Uuid> {
    let text = sf::string_field(s)?;
    if text.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    parse_uuid(&text).map(Uuid)
}

/// The `idempotency-key` value of `key`: `"0192f8a0-…"`.
pub fn idempotency_key_text(key: &Uuid) -> String {
    format!("\"{}\"", uuid_text(&key.0))
}

/// Reads `crossdock-identity`; `None` when it is over [`MAX_IDENTITY_BYTES`].
pub fn parse_identity(value: &[u8]) -> Option<Vec<u8>> {
    (value.len() <= MAX_IDENTITY_BYTES).then(|| value.to_vec())
}

/// Reads `baggage`: the W3C Baggage header (W3C Candidate Recommendation Snapshot, 30 May 2024). The value must match
/// the `baggage-string` grammar of section 3.3.1 and hold at most [`MAX_BAGGAGE_MEMBERS`] list-members and
/// [`MAX_BAGGAGE_BYTES`] bytes (section 3.3.2); otherwise it is `None` and the whole field is dropped. A valid value is
/// returned unchanged: its members are not interpreted here.
pub fn parse_baggage(s: &str) -> Option<String> {
    if s.len() > MAX_BAGGAGE_BYTES {
        return None;
    }
    let b = s.as_bytes();
    let mut i = 0;
    let ows = |i: &mut usize| {
        while matches!(b.get(*i), Some(b' ' | b'\t')) {
            *i += 1;
        }
    };
    // key = token (RFC 7230 section 3.2.6).
    let key = |i: &mut usize| {
        let start = *i;
        while matches!(b.get(*i), Some(&c) if c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c))
        {
            *i += 1;
        }
        *i > start
    };
    // value = *baggage-octet: %x21 / %x23-2B / %x2D-3A / %x3C-5B / %x5D-7E.
    let value = |i: &mut usize| {
        while matches!(b.get(*i), Some(&c) if c == 0x21 || (0x23..=0x2b).contains(&c) || (0x2d..=0x3a).contains(&c)
            || (0x3c..=0x5b).contains(&c) || (0x5d..=0x7e).contains(&c))
        {
            *i += 1;
        }
    };
    let mut members = 0;
    loop {
        // list-member = key OWS "=" OWS value *( OWS ";" OWS property )
        if !key(&mut i) {
            return None;
        }
        ows(&mut i);
        if b.get(i) != Some(&b'=') {
            return None;
        }
        i += 1;
        ows(&mut i);
        value(&mut i);
        members += 1;
        loop {
            let at = i;
            ows(&mut i);
            if b.get(i) != Some(&b';') {
                i = at;
                break;
            }
            i += 1;
            ows(&mut i);
            // property = key OWS "=" OWS value / key OWS
            if !key(&mut i) {
                return None;
            }
            let after_key = i;
            ows(&mut i);
            if b.get(i) == Some(&b'=') {
                i += 1;
                ows(&mut i);
                value(&mut i);
            } else {
                i = after_key;
            }
        }
        ows(&mut i);
        if i == b.len() {
            break;
        }
        if b[i] != b',' {
            return None;
        }
        i += 1;
        ows(&mut i);
    }
    (members <= MAX_BAGGAGE_MEMBERS).then(|| s.to_owned())
}

/// Reads `crossdock-actor`, `crossdock-correlation-id`, `crossdock-tenant` or `crossdock-cell`: an RFC 9651 String
/// ([RFC 9651 §3.3.3](https://www.rfc-editor.org/rfc/rfc9651#section-3.3.3)) whose value is at most
/// [`MAX_CONTEXT_STRING_BYTES`] bytes and is not empty or only spaces. Anything else is `None`.
pub fn parse_context_string(s: &str) -> Option<String> {
    sf::string_field(s).filter(|v| context_string_ok(v))
}

/// The header value of a context string, `"…"` with `\"` and `\\` escaped; `None` for a value
/// [`parse_context_string`] would drop (over the size, empty or only spaces, or not printable ASCII).
pub fn context_string_text(v: &str) -> Option<String> {
    if !context_string_ok(v) || !v.bytes().all(|c| (0x20..=0x7e).contains(&c)) {
        return None;
    }
    Some(format!(
        "\"{}\"",
        v.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn context_string_ok(v: &str) -> bool {
    v.len() <= MAX_CONTEXT_STRING_BYTES && v.bytes().any(|c| c != b' ')
}

/// The parts of RFC 9651 (Structured Field Values) that the metadata fields use: parsing a Dictionary and a String
/// field, following the parsing algorithms of §4.2.
mod sf {
    /// A bare item (§3.3).
    #[derive(Debug, Clone, PartialEq)]
    pub enum Bare {
        Integer(i64),
        Decimal,
        String(String),
        Token,
        Bytes,
        Boolean(bool),
        Date,
        DisplayString,
    }

    /// A Dictionary member's value: an item, or an inner list (its items aren't needed).
    #[derive(Debug, Clone, PartialEq)]
    pub enum Member {
        Item(Bare),
        InnerList,
    }

    struct P<'a> {
        b: &'a [u8],
        i: usize,
    }

    impl P<'_> {
        fn peek(&self) -> Option<u8> {
            self.b.get(self.i).copied()
        }

        fn eat(&mut self, c: u8) -> bool {
            if self.peek() == Some(c) {
                self.i += 1;
                true
            } else {
                false
            }
        }

        fn sp(&mut self) {
            while self.peek() == Some(b' ') {
                self.i += 1;
            }
        }

        fn ows(&mut self) {
            while matches!(self.peek(), Some(b' ' | b'\t')) {
                self.i += 1;
            }
        }

        /// §4.2.3.3: lcalpha or `*`, then lcalpha, DIGIT, `_`, `-`, `.` or `*`.
        fn key(&mut self) -> Option<String> {
            let start = self.i;
            match self.peek() {
                Some(c) if c.is_ascii_lowercase() || c == b'*' => self.i += 1,
                _ => return None,
            }
            while matches!(self.peek(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-.*".contains(&c))
            {
                self.i += 1;
            }
            Some(String::from_utf8_lossy(&self.b[start..self.i]).into_owned())
        }

        /// §4.2.3.2: `;key[=value]`, repeated.
        fn params(&mut self) -> Option<()> {
            while self.eat(b';') {
                self.sp();
                self.key()?;
                if self.eat(b'=') {
                    self.bare()?;
                }
            }
            Some(())
        }

        /// §4.2.3.1.
        fn bare(&mut self) -> Option<Bare> {
            match self.peek()? {
                b'-' | b'0'..=b'9' => self.number(),
                b'"' => self.string().map(Bare::String),
                b'*' | b'A'..=b'Z' | b'a'..=b'z' => {
                    self.i += 1;
                    while matches!(self.peek(), Some(c) if is_tchar(c) || c == b':' || c == b'/') {
                        self.i += 1;
                    }
                    Some(Bare::Token)
                }
                b':' => {
                    self.i += 1;
                    while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || b"+/=".contains(&c))
                    {
                        self.i += 1;
                    }
                    self.eat(b':').then_some(Bare::Bytes)
                }
                b'?' => {
                    self.i += 1;
                    let v = match self.peek()? {
                        b'0' => false,
                        b'1' => true,
                        _ => return None,
                    };
                    self.i += 1;
                    Some(Bare::Boolean(v))
                }
                b'@' => {
                    self.i += 1;
                    matches!(self.number()?, Bare::Integer(_)).then_some(Bare::Date)
                }
                b'%' => {
                    self.i += 1;
                    self.display_string().then_some(Bare::DisplayString)
                }
                _ => None,
            }
        }

        /// §4.2.4: at most 15 integer digits, or a decimal of at most 12 integer and 3 fraction digits.
        fn number(&mut self) -> Option<Bare> {
            let neg = self.eat(b'-');
            let start = self.i;
            let mut dot = None;
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    self.i += 1;
                } else if c == b'.' && dot.is_none() {
                    dot = Some(self.i);
                    self.i += 1;
                } else {
                    break;
                }
            }
            let digits = &self.b[start..self.i];
            match dot {
                None => {
                    if digits.is_empty() || digits.len() > 15 {
                        return None;
                    }
                    let n: i64 = std::str::from_utf8(digits).ok()?.parse().ok()?;
                    Some(Bare::Integer(if neg { -n } else { n }))
                }
                Some(d) => {
                    let (int, frac) = (d - start, self.i - d - 1);
                    ((1..=12).contains(&int) && (1..=3).contains(&frac)).then_some(Bare::Decimal)
                }
            }
        }

        /// §4.2.5: printable ASCII, with `\"` and `\\` escapes only.
        fn string(&mut self) -> Option<String> {
            if !self.eat(b'"') {
                return None;
            }
            let mut out = String::new();
            loop {
                let c = self.peek()?;
                self.i += 1;
                match c {
                    b'"' => return Some(out),
                    b'\\' => {
                        let e = self.peek()?;
                        if e != b'"' && e != b'\\' {
                            return None;
                        }
                        self.i += 1;
                        out.push(e as char);
                    }
                    0x20..=0x7e => out.push(c as char),
                    _ => return None,
                }
            }
        }

        /// §4.2.10: `"` then printable ASCII and lowercase `%xx` escapes of UTF-8, then `"`.
        fn display_string(&mut self) -> bool {
            if !self.eat(b'"') {
                return false;
            }
            let mut bytes = Vec::new();
            loop {
                let Some(c) = self.peek() else { return false };
                self.i += 1;
                match c {
                    b'"' => return String::from_utf8(bytes).is_ok(),
                    b'%' => {
                        let Some(h) = self.b.get(self.i..self.i + 2) else {
                            return false;
                        };
                        let Some(v) = std::str::from_utf8(h)
                            .ok()
                            .and_then(|h| crate::text::parse_hex(h, true))
                        else {
                            return false;
                        };
                        bytes.push(v[0]);
                        self.i += 2;
                    }
                    0x20..=0x7e => bytes.push(c),
                    _ => return false,
                }
            }
        }

        /// §4.2.1.2: `(` items separated by SP `)`, then parameters.
        fn inner_list(&mut self) -> Option<()> {
            self.eat(b'(').then_some(())?;
            loop {
                self.sp();
                if self.eat(b')') {
                    return self.params();
                }
                self.bare()?;
                self.params()?;
                if !matches!(self.peek(), Some(b' ' | b')')) {
                    return None;
                }
            }
        }
    }

    fn is_tchar(c: u8) -> bool {
        c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c)
    }

    /// Parses a Dictionary field (§4.2, §4.2.2). A key that appears twice keeps its last value, as §4.2.2 says.
    pub fn dictionary(s: &str) -> Option<Vec<(String, Member)>> {
        let mut p = P {
            b: s.as_bytes(),
            i: 0,
        };
        let mut out: Vec<(String, Member)> = Vec::new();
        p.sp();
        while p.i < p.b.len() {
            let key = p.key()?;
            let member = if p.eat(b'=') {
                if p.peek() == Some(b'(') {
                    p.inner_list()?;
                    Member::InnerList
                } else {
                    let b = p.bare()?;
                    p.params()?;
                    Member::Item(b)
                }
            } else {
                p.params()?;
                Member::Item(Bare::Boolean(true))
            };
            out.retain(|(k, _)| *k != key);
            out.push((key, member));
            p.ows();
            if p.i == p.b.len() {
                break;
            }
            if !p.eat(b',') {
                return None;
            }
            p.ows();
            if p.i == p.b.len() {
                return None; // a trailing comma
            }
        }
        Some(out)
    }

    /// Parses an Item field whose bare item is a String, with no parameters.
    pub fn string_field(s: &str) -> Option<String> {
        let mut p = P {
            b: s.as_bytes(),
            i: 0,
        };
        p.sp();
        let v = p.string()?;
        p.sp();
        (p.i == p.b.len()).then_some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_traceparent_is_read_strictly() {
        let s = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let t = TraceParent::parse(s).unwrap();
        assert_eq!(t.flags, 1);
        assert_eq!(t.text(), s);
        for bad in [
            "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-",
            "",
        ] {
            assert_eq!(TraceParent::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn priority_follows_rfc_9218() {
        assert_eq!(Priority::parse(""), Priority::default());
        assert_eq!(
            Priority::parse("u=5, i"),
            Priority {
                urgency: 5,
                incremental: true
            }
        );
        assert_eq!(
            Priority::parse("i=?0, u=0"),
            Priority {
                urgency: 0,
                incremental: false
            }
        );
        // Unknown parameters and out-of-range values are ignored.
        assert_eq!(
            Priority::parse("u=9, x=(a b);q=1, y=\"s\""),
            Priority::default()
        );
        assert_eq!(
            Priority::parse("u=1;a=2"),
            Priority {
                urgency: 1,
                incremental: false
            }
        );
        // A repeated key keeps its last value.
        assert_eq!(Priority::parse("u=1, u=2").urgency, 2);
        // A malformed field reads as the defaults.
        for bad in ["u=1,", "U=1", "u=1 i", "u=", "u=\"x", ", u=1"] {
            assert_eq!(Priority::parse(bad), Priority::default(), "{bad}");
        }
        for p in [
            Priority::default(),
            Priority {
                urgency: 0,
                incremental: true,
            },
            Priority {
                urgency: 3,
                incremental: true,
            },
        ] {
            assert_eq!(Priority::parse(&p.text().unwrap_or_default()), p);
        }
    }

    #[test]
    fn an_idempotency_key_is_a_lowercase_uuid_string() {
        let k = Uuid([
            0x01, 0x92, 0xf8, 0xa0, 0x7b, 0x1c, 0x7c, 0xc3, 0x9a, 0x4e, 0x2f, 0x1d, 0x3c, 0x5b,
            0x6a, 0x70,
        ]);
        let t = idempotency_key_text(&k);
        assert_eq!(t, "\"0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a70\"");
        assert_eq!(parse_idempotency_key(&t), Some(k));
        assert_eq!(parse_idempotency_key(&format!(" {t} ")), Some(k));
        for bad in [
            "0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a70",
            "\"0192F8A0-7B1C-7CC3-9A4E-2F1D3C5B6A70\"",
            "\"0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a7\"",
            "\"0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a70\";a=1",
        ] {
            assert_eq!(parse_idempotency_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_identity_is_at_most_4_kib() {
        assert!(parse_identity(&[0; MAX_IDENTITY_BYTES]).is_some());
        assert!(parse_identity(&[0; MAX_IDENTITY_BYTES + 1]).is_none());
    }

    #[test]
    fn baggage_follows_the_w3c_grammar_and_limits() {
        for ok in [
            "userId=alice",
            "userId=alice,serverNode=DF%2028,isProduction=false",
            "k = v ; p1 ; p2 = x , k2=",
            "key1=value1;property1;property2, key2 = value2, key3=value3; propertyKey=propertyValue",
        ] {
            assert_eq!(parse_baggage(ok).as_deref(), Some(ok), "{ok}");
        }
        for bad in [
            "", " k=v", "k", "k=v,", "=v", "k=v w", "k=\"v\"", "k=v\\", "k=v;;p", "k(1)=v",
        ] {
            assert_eq!(parse_baggage(bad), None, "{bad:?}");
        }
        let members = |n: usize| {
            (0..n)
                .map(|i| format!("k{i}=v"))
                .collect::<Vec<_>>()
                .join(",")
        };
        assert!(parse_baggage(&members(MAX_BAGGAGE_MEMBERS)).is_some());
        assert!(parse_baggage(&members(MAX_BAGGAGE_MEMBERS + 1)).is_none());
        let long = |n: usize| format!("k={}", "v".repeat(n - 2));
        assert!(parse_baggage(&long(MAX_BAGGAGE_BYTES)).is_some());
        assert!(parse_baggage(&long(MAX_BAGGAGE_BYTES + 1)).is_none());
    }

    #[test]
    fn context_strings_are_rfc_9651_strings_of_at_most_1_kib() {
        assert_eq!(
            parse_context_string("\"ops@example\"").as_deref(),
            Some("ops@example")
        );
        assert_eq!(
            parse_context_string("\"a \\\"b\\\" \\\\ c\"").as_deref(),
            Some("a \"b\" \\ c")
        );
        for bad in [
            "ops",
            "\"\"",
            "\"   \"",
            "\"a\";p=1",
            "\"\\x\"",
            "\"\u{e9}\"",
        ] {
            assert_eq!(parse_context_string(bad), None, "{bad:?}");
        }
        let at = "a".repeat(MAX_CONTEXT_STRING_BYTES);
        let over = "a".repeat(MAX_CONTEXT_STRING_BYTES + 1);
        assert!(parse_context_string(&format!("\"{at}\"")).is_some());
        assert!(parse_context_string(&format!("\"{over}\"")).is_none());
        for v in ["a \"b\" \\ c", at.as_str()] {
            let t = context_string_text(v).unwrap();
            assert_eq!(parse_context_string(&t).as_deref(), Some(v));
        }
        for v in ["", "  ", over.as_str(), "caf\u{e9}", "tab\there"] {
            assert_eq!(context_string_text(v), None, "{v:?}");
        }
    }

    #[test]
    fn metadata_written_as_headers_reads_back_and_drops_what_a_reader_would() {
        let key = Uuid([9; 16]);
        let m = Metadata {
            traceparent: TraceParent::parse(
                "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            ),
            identity: Some(b"id".to_vec()),
            baggage: Some("k=v".into()),
            actor: Some("ops@example".into()),
            correlation_id: Some("req-1".into()),
            tenant: Some("t1".into()),
            cell: Some("c1".into()),
            idempotency_key: Some(Uuid([1; 16])),
            priority: Priority {
                urgency: 1,
                incremental: false,
            },
        };
        let names: Vec<&str> = m
            .header_fields(Some(&key))
            .iter()
            .map(|(n, _)| *n)
            .collect();
        assert_eq!(
            names,
            [
                "traceparent",
                "crossdock-identity",
                "baggage",
                "crossdock-actor",
                "crossdock-correlation-id",
                "crossdock-tenant",
                "crossdock-cell",
                "idempotency-key",
                "priority"
            ]
        );
        let back = m.as_sent(Some(&key));
        assert_eq!(
            back,
            Metadata {
                idempotency_key: Some(key),
                ..m.clone()
            }
        );
        let bad = Metadata {
            baggage: Some("k".into()),
            actor: Some("".into()),
            tenant: Some("caf\u{e9}".into()),
            ..m
        };
        let back = bad.as_sent(None);
        assert_eq!((back.baggage, back.actor, back.tenant), (None, None, None));
        assert_eq!(back.idempotency_key, None);
        assert_eq!(back.cell.as_deref(), Some("c1"));
    }
}
