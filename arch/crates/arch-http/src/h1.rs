//! HTTP/1.1 ([RFC 9112](https://www.rfc-editor.org/rfc/rfc9112)): request parsing, framing, streamed content and
//! the connection loop.

use crate::body::{Body, BodyError, BodySource};
use crate::io::{Reader, Writer};
use crate::local::{Either, LocalBoxFuture, Shutdown, race};
use crate::{
    Headers, Limits, ProtocolError, Request, Response, ServerConfig, Version, is_tchar,
    valid_field_value,
};
use crossdb_rt::Runtime;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

/// A parsed request head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Head {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    /// From an absolute-form target, if the request used one.
    pub target_authority: Option<String>,
    pub version: Version,
    pub headers: Headers,
}

fn bad(m: impl Into<String>) -> ProtocolError {
    ProtocolError::BadRequest(m.into())
}

/// Finds the end of the header section: the index just past the empty line, or `None` if it is not buffered yet.
fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

/// Splits `target` into path and query, checking the request-target forms of RFC 9112 §3.2.
fn split_target(
    method: &str,
    target: &str,
) -> Result<(String, Option<String>, Option<String>), ProtocolError> {
    if !target.bytes().all(|b| (0x21..=0x7e).contains(&b)) || target.contains('#') {
        return Err(bad(
            "the request target has a character a URI does not allow",
        ));
    }
    let (authority, rest) = if target.starts_with('/') {
        (None, target)
    } else if target == "*" {
        if method != "OPTIONS" {
            return Err(bad("the asterisk form is only for OPTIONS"));
        }
        return Ok(("*".into(), None, None));
    } else {
        // absolute-form (§3.2.2): a server MUST accept it.
        let lower = target.to_ascii_lowercase();
        let after = if lower.starts_with("http://") {
            &target[7..]
        } else if lower.starts_with("https://") {
            &target[8..]
        } else {
            return Err(bad(
                "the request target is not in origin form or absolute form",
            ));
        };
        let slash = after.find(['/', '?']).unwrap_or(after.len());
        let auth = &after[..slash];
        if auth.is_empty() {
            return Err(bad("the absolute-form target has no authority"));
        }
        let rest = &after[slash..];
        (
            Some(auth.to_string()),
            if rest.is_empty() { "/" } else { rest },
        )
    };
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q.to_string())),
        None => (rest, None),
    };
    let path = if path.is_empty() { "/" } else { path };
    Ok((path.to_string(), query, authority))
}

/// Whether `v` is a plausible `Host` value (RFC 9110 §7.2: `uri-host [ ":" port ]`): the characters of a reg-name,
/// IPv4 address or bracketed IP literal, and a port of digits. An empty value is allowed (RFC 9112 §3.2).
fn valid_host(v: &[u8]) -> bool {
    let ok = |b: u8| b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=%:[]".contains(&b);
    v.iter().all(|&b| ok(b))
}

/// Parses a request head from the start of `buf` (leading empty lines skipped, RFC 9112 §2.2). Returns the head and
/// the bytes it used, `Ok(None)` if more bytes are needed, or the error to answer with.
pub(crate) fn parse_head(
    buf: &[u8],
    limits: &Limits,
) -> Result<Option<(Head, usize)>, ProtocolError> {
    let mut skip = 0;
    while buf[skip..].starts_with(b"\r\n") {
        skip += 2;
    }
    let data = &buf[skip..];
    let end = match head_end(data) {
        Some(e) => e,
        None => {
            let line_len = data.iter().position(|&b| b == b'\n').unwrap_or(data.len());
            if line_len > limits.target_bytes + 64 && !data[..line_len].contains(&b'\n') {
                // The request line alone is past the limit: the target is too long.
                let target_len = data
                    .split(|&b| b == b' ')
                    .nth(1)
                    .map_or(line_len, <[u8]>::len);
                if target_len > limits.target_bytes {
                    return Err(ProtocolError::UriTooLong {
                        limit: limits.target_bytes,
                    });
                }
            }
            if data.len() > limits.header_bytes {
                return Err(ProtocolError::HeaderFieldsTooLarge(format!(
                    "the header section is larger than {} bytes",
                    limits.header_bytes
                )));
            }
            return Ok(None);
        }
    };
    if end > limits.header_bytes {
        return Err(ProtocolError::HeaderFieldsTooLarge(format!(
            "the header section is larger than {} bytes",
            limits.header_bytes
        )));
    }
    // Every line, each with its CR; the empty line that ends the section is left out.
    let text = &data[..end - 2];
    let mut lines = text.split(|&b| b == b'\n');
    let last_line = text.iter().filter(|&&b| b == b'\n').count();
    let request_line = lines.next().unwrap_or(&[]);
    let request_line = request_line.strip_suffix(b"\r").unwrap_or(request_line);
    let mut parts = request_line.split(|&b| b == b' ');
    let (method, target, version) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(m), Some(t), Some(v), None) if !m.is_empty() && !t.is_empty() => (m, t, v),
        _ => return Err(bad("the request line is not 'method SP target SP version'")),
    };
    if !method.iter().all(|&b| is_tchar(b)) {
        return Err(bad("the method is not a token"));
    }
    if target.len() > limits.target_bytes {
        return Err(ProtocolError::UriTooLong {
            limit: limits.target_bytes,
        });
    }
    // HTTP-version = "HTTP" "/" DIGIT "." DIGIT (RFC 9112 §2.3).
    let version = match version {
        [b'H', b'T', b'T', b'P', b'/', maj, b'.', min]
            if maj.is_ascii_digit() && min.is_ascii_digit() =>
        {
            match (maj, min) {
                (b'1', b'0') => Version::Http10,
                (b'1', _) => Version::Http11,
                _ => {
                    return Err(ProtocolError::VersionNotSupported(format!(
                        "HTTP/{}.{} is not supported over this connection",
                        *maj as char, *min as char
                    )));
                }
            }
        }
        _ => return Err(bad("the HTTP version is malformed")),
    };
    let method = String::from_utf8(method.to_vec()).map_err(|_| bad("the method is not ASCII"))?;
    let target = std::str::from_utf8(target).map_err(|_| bad("the request target is not ASCII"))?;
    let (path, query, target_authority) = split_target(&method, target)?;
    let mut headers = Headers::new();
    for line in lines.take(last_line - 1) {
        let line = match line.strip_suffix(b"\r") {
            Some(l) => l,
            None => return Err(bad("a header line does not end with CRLF")),
        };
        if line.first().is_some_and(|&b| b == b' ' || b == b'\t') {
            // RFC 9112 §5.2: a server MUST reject obs-fold with 400 or replace it; we reject.
            return Err(bad("obsolete line folding is not accepted"));
        }
        let colon = line
            .iter()
            .position(|&b| b == b':')
            .ok_or_else(|| bad("a header line has no colon"))?;
        let name = &line[..colon];
        if name.is_empty() || !name.iter().all(|&b| is_tchar(b)) {
            // Includes whitespace before the colon, which RFC 9112 §5.1 says a server MUST reject with 400.
            return Err(bad("a header field name is not a token"));
        }
        let mut value = &line[colon + 1..];
        while let [b' ' | b'\t', rest @ ..] = value {
            value = rest;
        }
        while let [rest @ .., b' ' | b'\t'] = value {
            value = rest;
        }
        if !valid_field_value(value) {
            return Err(bad(
                "a header field value has a character a field value does not allow",
            ));
        }
        if headers.len() >= limits.header_count {
            return Err(ProtocolError::HeaderFieldsTooLarge(format!(
                "more than {} header fields",
                limits.header_count
            )));
        }
        headers.append(
            std::str::from_utf8(name).unwrap_or_default(),
            value.to_vec(),
        );
    }
    Ok(Some((
        Head {
            method,
            path,
            query,
            target_authority,
            version,
            headers,
        },
        skip + end,
    )))
}

/// How the request content is delimited (RFC 9112 §6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Framing {
    None,
    Length(u64),
    Chunked,
}

/// The comma-separated elements of every field named `name`, trimmed, empty elements dropped (RFC 9110 §5.6.1).
fn list<'a>(headers: &'a Headers, name: &'a str) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    for v in headers.get_all(name) {
        for e in v.split(|&b| b == b',') {
            let e = e.trim_ascii();
            if !e.is_empty() {
                out.push(e);
            }
        }
    }
    out
}

/// The request's framing, its `Host`, and whether it asks for 100-continue.
pub(crate) fn framing(head: &Head, limit: u64) -> Result<Framing, ProtocolError> {
    let hosts: Vec<&[u8]> = head.headers.get_all("host").collect();
    if hosts.len() > 1 || hosts.first().is_some_and(|h| !valid_host(h)) {
        return Err(bad(
            "the request has more than one Host field or an invalid one",
        ));
    }
    if head.version == Version::Http11 && hosts.is_empty() {
        return Err(bad("an HTTP/1.1 request must have a Host field"));
    }
    let te = list(&head.headers, "transfer-encoding");
    let has_cl = head.headers.get("content-length").is_some();
    if head.headers.get("transfer-encoding").is_some() {
        if has_cl {
            return Err(bad(
                "the request has both Transfer-Encoding and Content-Length",
            ));
        }
        if head.version == Version::Http10 {
            return Err(bad(
                "Transfer-Encoding is not allowed in an HTTP/1.0 request",
            ));
        }
        let chunked = |e: &&[u8]| e.eq_ignore_ascii_case(b"chunked");
        match te.last() {
            Some(last) if chunked(last) => {}
            _ => return Err(bad("chunked is not the final transfer coding")),
        }
        if te.iter().filter(|e| chunked(e)).count() > 1 {
            return Err(bad("chunked is applied more than once"));
        }
        if let Some(other) = te.iter().find(|e| !chunked(e)) {
            return Err(ProtocolError::NotImplemented(format!(
                "the transfer coding '{}' is not supported",
                String::from_utf8_lossy(other)
            )));
        }
        return Ok(Framing::Chunked);
    }
    if has_cl {
        let values = list(&head.headers, "content-length");
        let first = values
            .first()
            .ok_or_else(|| bad("Content-Length is empty"))?;
        if !values.iter().all(|v| v == first)
            || !first.iter().all(u8::is_ascii_digit)
            || first.len() > 19
        {
            return Err(bad("Content-Length is not one valid decimal length"));
        }
        let n: u64 = std::str::from_utf8(first)
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| bad("Content-Length is invalid"))?;
        if n > limit {
            return Err(ProtocolError::PayloadTooLarge { limit });
        }
        return Ok(if n == 0 {
            Framing::None
        } else {
            Framing::Length(n)
        });
    }
    Ok(Framing::None)
}

fn wants_close(head: &Head) -> bool {
    head.version == Version::Http10
        || list(&head.headers, "connection")
            .iter()
            .any(|t| t.eq_ignore_ascii_case(b"close"))
}

fn expects_continue(head: &Head) -> bool {
    head.version == Version::Http11
        && head
            .headers
            .get("expect")
            .is_some_and(|v| v.eq_ignore_ascii_case(b"100-continue"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chunk {
    Size,
    Data(u64),
    DataEnd,
    Done,
}

/// The request content's reading state, shared between the connection and the handler's [`Body`].
struct BodyState<R: Runtime> {
    reader: Reader<R>,
    writer: Writer<R>,
    framing: Framing,
    remaining: u64,
    chunk: Chunk,
    received: u64,
    limit: u64,
    /// 100 Continue is owed on the first read.
    send_continue: bool,
    /// The final response head was sent: 100 Continue may no longer be sent.
    final_sent: bool,
    done: bool,
    failed: bool,
}

type Slot<R> = Rc<RefCell<Option<BodyState<R>>>>;

impl<R: Runtime> BodyState<R> {
    async fn read_line(&mut self, max: usize) -> Result<Vec<u8>, BodyError> {
        loop {
            if let Some(i) = self.reader.buffered().windows(2).position(|w| w == b"\r\n") {
                if i > max {
                    break;
                }
                let line = self.reader.buffered()[..i].to_vec();
                self.reader.consume(i + 2);
                return Ok(line);
            }
            if self.reader.buffered().len() > max + 1 {
                break;
            }
            match self.reader.fill().await {
                Ok(0) | Err(_) => return Err(BodyError::Incomplete),
                Ok(_) => {}
            }
        }
        Err(BodyError::Malformed("a chunk line is too long".into()))
    }

    fn count(&mut self, n: usize) -> Result<(), BodyError> {
        self.received += n as u64;
        if self.received > self.limit {
            return Err(BodyError::TooLarge { limit: self.limit });
        }
        Ok(())
    }

    async fn next(&mut self) -> Option<Result<Vec<u8>, BodyError>> {
        if self.done {
            return None;
        }
        if self.failed {
            return Some(Err(BodyError::Incomplete));
        }
        if self.send_continue {
            self.send_continue = false;
            if !self.final_sent
                && self
                    .writer
                    .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                    .await
                    .is_err()
            {
                self.failed = true;
                return Some(Err(BodyError::Incomplete));
            }
        }
        let r = self.step().await;
        match &r {
            Some(Err(_)) => self.failed = true,
            None => self.done = true,
            Some(Ok(_)) => {}
        }
        r
    }

    async fn step(&mut self) -> Option<Result<Vec<u8>, BodyError>> {
        match self.framing {
            Framing::None => None,
            Framing::Length(_) => {
                if self.remaining == 0 {
                    return None;
                }
                match self
                    .reader
                    .take_some(self.remaining.min(64 * 1024) as usize)
                    .await
                {
                    Ok(p) if p.is_empty() => Some(Err(BodyError::Incomplete)),
                    Ok(p) => {
                        self.remaining -= p.len() as u64;
                        Some(Ok(p))
                    }
                    Err(_) => Some(Err(BodyError::Incomplete)),
                }
            }
            Framing::Chunked => loop {
                match self.chunk {
                    Chunk::Done => return None,
                    Chunk::Size => {
                        let line = match self.read_line(1024).await {
                            Ok(l) => l,
                            Err(e) => return Some(Err(e)),
                        };
                        // chunk-size [ chunk-ext ] (RFC 9112 §7.1); extensions are ignored (§7.1.1).
                        let size = line
                            .split(|&b| b == b';')
                            .next()
                            .unwrap_or(&[])
                            .trim_ascii_end();
                        if size.is_empty()
                            || size.len() > 15
                            || !size.iter().all(u8::is_ascii_hexdigit)
                        {
                            return Some(Err(BodyError::Malformed("invalid chunk size".into())));
                        }
                        let n = u64::from_str_radix(std::str::from_utf8(size).unwrap_or("0"), 16)
                            .unwrap_or(0);
                        if n == 0 {
                            // The trailer section (§7.1.2): read and discarded, within the header limits.
                            let mut total = 0usize;
                            loop {
                                let l = match self.read_line(16 * 1024).await {
                                    Ok(l) => l,
                                    Err(e) => return Some(Err(e)),
                                };
                                if l.is_empty() {
                                    break;
                                }
                                total += l.len() + 2;
                                if total > 16 * 1024 {
                                    return Some(Err(BodyError::Malformed(
                                        "the trailer section is too large".into(),
                                    )));
                                }
                            }
                            self.chunk = Chunk::Done;
                            return None;
                        }
                        if self.received + n > self.limit {
                            return Some(Err(BodyError::TooLarge { limit: self.limit }));
                        }
                        self.chunk = Chunk::Data(n);
                    }
                    Chunk::Data(left) => {
                        let p = match self.reader.take_some(left.min(64 * 1024) as usize).await {
                            Ok(p) if p.is_empty() => return Some(Err(BodyError::Incomplete)),
                            Ok(p) => p,
                            Err(_) => return Some(Err(BodyError::Incomplete)),
                        };
                        if let Err(e) = self.count(p.len()) {
                            return Some(Err(e));
                        }
                        let left = left - p.len() as u64;
                        self.chunk = if left == 0 {
                            Chunk::DataEnd
                        } else {
                            Chunk::Data(left)
                        };
                        return Some(Ok(p));
                    }
                    Chunk::DataEnd => match self.read_line(0).await {
                        Ok(l) if l.is_empty() => self.chunk = Chunk::Size,
                        Ok(_) => {
                            return Some(Err(BodyError::Malformed(
                                "chunk data is not followed by CRLF".into(),
                            )));
                        }
                        Err(e) => return Some(Err(e)),
                    },
                }
            },
        }
    }
}

/// The handler's view of the request content.
struct H1Body<R: Runtime> {
    slot: Slot<R>,
    len: Option<u64>,
}

impl<R: Runtime> BodySource for H1Body<R> {
    fn next(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, BodyError>>> {
        Box::pin(async move {
            // Take the state out while reading, so nothing else can touch the connection meanwhile.
            let mut state = match self.slot.borrow_mut().take() {
                Some(s) => s,
                None => return Some(Err(BodyError::Incomplete)),
            };
            let r = state.next().await;
            *self.slot.borrow_mut() = Some(state);
            r
        })
    }

    fn len(&self) -> Option<u64> {
        self.len
    }
}

/// Writes an IMF-fixdate `Date` and the framing fields, then the response.
fn head_bytes(resp: &Response, date: &str, extra: &[(&str, String)]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {} {}\r\n",
        resp.status,
        crate::reason(resp.status)
    )
    .into_bytes();
    for (n, v) in resp.headers.iter() {
        if matches!(
            n,
            "content-length" | "transfer-encoding" | "connection" | "date" | "keep-alive"
        ) {
            continue;
        }
        out.extend_from_slice(n.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(v);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"date: ");
    out.extend_from_slice(date.as_bytes());
    out.extend_from_slice(b"\r\n");
    for (n, v) in extra {
        out.extend_from_slice(n.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(v.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out
}

/// Sends `resp`. Returns false if the connection must close (a write failed, or the content could not be framed).
async fn write_response<R: Runtime>(
    writer: &Writer<R>,
    mut resp: Response,
    head_only: bool,
    version: Version,
    close: bool,
    date: &str,
) -> bool {
    let no_body_status = resp.status < 200 || resp.status == 204 || resp.status == 304;
    let len = resp.body.len();
    let mut extra: Vec<(&str, String)> = Vec::new();
    let mut close = close;
    let chunked = !no_body_status && len.is_none() && version == Version::Http11;
    if !no_body_status {
        match len {
            Some(n) => extra.push(("content-length", n.to_string())),
            None if chunked && !head_only => extra.push(("transfer-encoding", "chunked".into())),
            None if head_only => {}
            None => close = true,
        }
    }
    if close {
        extra.push(("connection", "close".into()));
    }
    let mut out = head_bytes(&resp, date, &extra);
    if head_only || no_body_status {
        return writer.write_all(&out).await.is_ok() && !close;
    }
    if !resp.body.is_stream() {
        if let Some(Ok(b)) = resp.body.chunk().await {
            out.extend_from_slice(&b);
        }
        return writer.write_all(&out).await.is_ok() && !close;
    }
    if writer.write_all(&out).await.is_err() {
        return false;
    }
    let mut sent = 0u64;
    while let Some(piece) = resp.body.chunk().await {
        let piece = match piece {
            Ok(p) => p,
            // The content failed mid-way: closing without the last chunk tells the client it is incomplete.
            Err(_) => return false,
        };
        if piece.is_empty() {
            continue;
        }
        sent += piece.len() as u64;
        if len.is_some_and(|n| sent > n) {
            return false;
        }
        let ok = if chunked {
            let mut frame = format!("{:x}\r\n", piece.len()).into_bytes();
            frame.extend_from_slice(&piece);
            frame.extend_from_slice(b"\r\n");
            writer.write_all(&frame).await
        } else {
            writer.write_all(&piece).await
        };
        if ok.is_err() {
            return false;
        }
    }
    if len.is_some_and(|n| sent != n) {
        return false;
    }
    if chunked && writer.write_all(b"0\r\n\r\n").await.is_err() {
        return false;
    }
    !close
}

/// After a response with `Connection: close`, reads and discards what the client still sends, for up to 2 s or
/// 1 MiB, so closing does not reset the connection before the client has read the response.
async fn linger<R: Runtime>(rt: &R, reader: &mut Reader<R>) {
    let deadline = rt.now() + Duration::from_secs(2);
    let mut total = 0usize;
    while total < (1 << 20) {
        let left = deadline.saturating_sub(rt.now());
        if left.is_zero() {
            return;
        }
        match race(reader.take_some(64 * 1024), rt.sleep(left)).await {
            Either::Left(Ok(p)) if !p.is_empty() => total += p.len(),
            _ => return,
        }
    }
}

async fn answer_error<R: Runtime>(
    rt: &R,
    reader: &mut Reader<R>,
    writer: &Writer<R>,
    cfg: &ServerConfig,
    e: &ProtocolError,
) {
    let resp = (cfg.errors)(e);
    let date = crate::date::imf_fixdate((cfg.wall_secs)());
    let _ = write_response(writer, resp, false, Version::Http11, true, &date).await;
    linger(rt, reader).await;
}

/// Serves one HTTP/1.1 connection until it closes. `reader` may already hold the first bytes.
pub(crate) async fn serve<R: Runtime>(
    rt: R,
    mut reader: Reader<R>,
    writer: Writer<R>,
    cfg: Rc<ServerConfig>,
    shutdown: Shutdown,
) {
    let limits = &cfg.limits;
    loop {
        // Wait for the next request's first byte: idle limit, or a stop request.
        if reader.buffered().is_empty() {
            if shutdown.is_stopping() {
                return;
            }
            match race(reader.fill(), race(rt.sleep(limits.idle), shutdown.wait())).await {
                Either::Left(Ok(n)) if n > 0 => {}
                _ => return,
            }
        }
        let started = rt.now();
        let (head, used) = loop {
            match parse_head(reader.buffered(), limits) {
                Ok(Some(h)) => break h,
                Ok(None) => {}
                Err(e) => return answer_error(&rt, &mut reader, &writer, &cfg, &e).await,
            }
            let left = (started + limits.header_read).saturating_sub(rt.now());
            match race(reader.fill(), rt.sleep(left)).await {
                Either::Left(Ok(n)) if n > 0 => {}
                Either::Left(_) => return,
                Either::Right(()) => {
                    return answer_error(
                        &rt,
                        &mut reader,
                        &writer,
                        &cfg,
                        &ProtocolError::RequestTimeout,
                    )
                    .await;
                }
            }
        };
        reader.consume(used);
        let body_limit = cfg.body_limit_for(&head.method, &head.path, &head.headers);
        let framing = match framing(&head, body_limit) {
            Ok(f) => f,
            Err(e) => return answer_error(&rt, &mut reader, &writer, &cfg, &e).await,
        };
        let client_close = wants_close(&head);
        let head_only = head.method == "HEAD";
        let version = head.version;
        let send_continue = expects_continue(&head) && framing != Framing::None;
        let slot: Slot<R> = Rc::new(RefCell::new(Some(BodyState {
            reader,
            writer: writer.clone(),
            framing,
            remaining: match framing {
                Framing::Length(n) => n,
                _ => 0,
            },
            chunk: Chunk::Size,
            received: 0,
            limit: body_limit,
            send_continue,
            final_sent: false,
            done: framing == Framing::None,
            failed: false,
        })));
        let body = match framing {
            Framing::None => Body::empty(),
            Framing::Length(n) => Body::stream(H1Body {
                slot: Rc::clone(&slot),
                len: Some(n),
            }),
            Framing::Chunked => Body::stream(H1Body {
                slot: Rc::clone(&slot),
                len: None,
            }),
        };
        let authority = head
            .target_authority
            .clone()
            .or_else(|| head.headers.get_str("host").map(str::to_string));
        let req = Request {
            method: head.method,
            path: head.path,
            query: head.query,
            authority,
            version,
            headers: head.headers,
            body,
        };
        let resp = (cfg.handler)(req).await;
        // Decide now whether this is the connection's last response.
        let (unfinished, continue_owed) = match slot.borrow_mut().as_mut() {
            Some(s) => {
                s.final_sent = true;
                (!s.done, s.send_continue)
            }
            None => (true, false),
        };
        let close = client_close || shutdown.is_stopping() || (unfinished && continue_owed);
        let date = crate::date::imf_fixdate((cfg.wall_secs)());
        let keep = write_response(&writer, resp, head_only, version, close, &date).await;
        // Take the connection back from the request body.
        let mut state = match slot.borrow_mut().take() {
            Some(s) => s,
            None => return,
        };
        if !keep {
            linger(&rt, &mut state.reader).await;
            return;
        }
        if !state.done {
            // Read and discard the rest of the content, within the body limit.
            state.send_continue = false;
            loop {
                match state.next().await {
                    None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => return,
                }
            }
        }
        reader = state.reader;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(s: &str) -> Result<Option<(Head, usize)>, ProtocolError> {
        parse_head(s.as_bytes(), &Limits::default())
    }

    fn ok(s: &str) -> Head {
        head(s).unwrap().unwrap().0
    }

    #[test]
    fn parses_a_request_head() {
        let (h, used) =
            head("\r\nGET /a/b?x=1&y HTTP/1.1\r\nHost: example.com\r\nX-A:  v  \r\n\r\nrest")
                .unwrap()
                .unwrap();
        assert_eq!(h.method, "GET");
        assert_eq!(h.path, "/a/b");
        assert_eq!(h.query.as_deref(), Some("x=1&y"));
        assert_eq!(h.version, Version::Http11);
        assert_eq!(h.headers.get("x-a"), Some(&b"v"[..]));
        assert_eq!(h.headers.get_str("HOST"), Some("example.com"));
        assert_eq!(
            used,
            "\r\nGET /a/b?x=1&y HTTP/1.1\r\nHost: example.com\r\nX-A:  v  \r\n\r\n".len()
        );
        assert!(head("GET / HTTP/1.1\r\nHost: a\r\n").unwrap().is_none());
    }

    #[test]
    fn target_forms() {
        let h = ok("GET http://example.com:8080/p?q HTTP/1.1\r\nHost: x\r\n\r\n");
        assert_eq!(
            (
                h.path.as_str(),
                h.query.as_deref(),
                h.target_authority.as_deref()
            ),
            ("/p", Some("q"), Some("example.com:8080"))
        );
        assert_eq!(
            ok("GET HTTPS://e.com HTTP/1.1\r\nHost: x\r\n\r\n").path,
            "/"
        );
        assert_eq!(ok("OPTIONS * HTTP/1.1\r\nHost: x\r\n\r\n").path, "*");
        for bad in [
            "GET * HTTP/1.1",
            "GET e.com:80 HTTP/1.1",
            "GET /a#f HTTP/1.1",
            "GET http:/// HTTP/1.1",
        ] {
            assert!(
                matches!(
                    head(&format!("{bad}\r\nHost: x\r\n\r\n")),
                    Err(ProtocolError::BadRequest(_))
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn malformed_heads_are_refused() {
        for bad in [
            "GET  / HTTP/1.1\r\n\r\n",
            "GET / HTTP/1.1 \r\n\r\n",
            "G(T / HTTP/1.1\r\n\r\n",
            "GET / HTTP/1\r\n\r\n",
            "GET / http/1.1\r\n\r\n",
            "GET / HTTP/1.1\r\nHost : a\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: a\r\n folded\r\n\r\n",
            "GET / HTTP/1.1\r\nNoColon\r\n\r\n",
            "GET / HTTP/1.1\r\nA: b\nC: d\r\n\r\n",
            "GET / HTTP/1.1\r\nA: b\x00c\r\n\r\n",
        ] {
            assert!(
                matches!(head(bad), Err(ProtocolError::BadRequest(_))),
                "{bad:?}"
            );
        }
        assert!(matches!(
            head("GET / HTTP/2.0\r\n\r\n"),
            Err(ProtocolError::VersionNotSupported(_))
        ));
        assert_eq!(ok("GET / HTTP/1.0\r\n\r\n").version, Version::Http10);
        assert_eq!(
            ok("GET / HTTP/1.9\r\nHost: a\r\n\r\n").version,
            Version::Http11
        );
        // obs-text is allowed in values (RFC 9110 §5.5).
        let obs = parse_head(
            b"GET / HTTP/1.1\r\nA: \xe9t\xe9\r\n\r\n",
            &Limits::default(),
        )
        .unwrap()
        .unwrap()
        .0;
        assert_eq!(obs.headers.get("a"), Some(&b"\xe9t\xe9"[..]));
    }

    #[test]
    fn limits_give_414_and_431() {
        let long = format!("GET /{} HTTP/1.1\r\nHost: a\r\n\r\n", "a".repeat(9000));
        assert!(matches!(head(&long), Err(ProtocolError::UriTooLong { .. })));
        let partial = format!("GET /{}", "a".repeat(9000));
        assert!(matches!(
            head(&partial),
            Err(ProtocolError::UriTooLong { .. })
        ));
        let big = format!(
            "GET / HTTP/1.1\r\nHost: a\r\nX: {}\r\n\r\n",
            "a".repeat(17000)
        );
        assert!(matches!(
            head(&big),
            Err(ProtocolError::HeaderFieldsTooLarge(_))
        ));
        let many: String = (0..101).map(|i| format!("X-{i}: v\r\n")).collect();
        assert!(matches!(
            head(&format!("GET / HTTP/1.1\r\n{many}\r\n")),
            Err(ProtocolError::HeaderFieldsTooLarge(_))
        ));
    }

    #[test]
    fn framing_rules() {
        let l = Limits::default();
        let f = |s: &str| framing(&ok(s), l.body_bytes);
        assert_eq!(
            f("POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\r\n"),
            Ok(Framing::Length(5))
        );
        assert_eq!(
            f("POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 5, 5\r\n\r\n"),
            Ok(Framing::Length(5))
        );
        assert_eq!(
            f("POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: Chunked\r\n\r\n"),
            Ok(Framing::Chunked)
        );
        assert_eq!(f("GET / HTTP/1.1\r\nHost: a\r\n\r\n"), Ok(Framing::None));
        assert!(
            matches!(
                f("GET / HTTP/1.1\r\n\r\n"),
                Err(ProtocolError::BadRequest(_))
            ),
            "no Host"
        );
        assert!(matches!(
            f("GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n"),
            Err(ProtocolError::BadRequest(_))
        ));
        assert!(matches!(
            f("GET / HTTP/1.1\r\nHost: a b\r\n\r\n"),
            Err(ProtocolError::BadRequest(_))
        ));
        assert_eq!(
            f("GET / HTTP/1.0\r\n\r\n"),
            Ok(Framing::None),
            "HTTP/1.0 needs no Host"
        );
        assert!(matches!(
            f("POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 5, 6\r\n\r\n"),
            Err(ProtocolError::BadRequest(_))
        ));
        assert!(matches!(
            f("POST / HTTP/1.1\r\nHost: a\r\nContent-Length: -1\r\n\r\n"),
            Err(ProtocolError::BadRequest(_))
        ));
        assert!(matches!(
            f(
                "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n"
            ),
            Err(ProtocolError::BadRequest(_))
        ));
        assert!(matches!(
            f("POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked, gzip\r\n\r\n"),
            Err(ProtocolError::BadRequest(_))
        ));
        assert!(matches!(
            f("POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: gzip, chunked\r\n\r\n"),
            Err(ProtocolError::NotImplemented(_))
        ));
        assert!(matches!(
            f("POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked, chunked\r\n\r\n"),
            Err(ProtocolError::BadRequest(_))
        ));
        assert!(matches!(
            f("POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 2000000\r\n\r\n"),
            Err(ProtocolError::PayloadTooLarge { .. })
        ));
    }
}
