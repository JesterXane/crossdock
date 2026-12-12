//! A minimal HTTP/1.1 and HTTP/2 client (decision 16): one request at a time per connection, whole responses. It
//! is for the chassis demo and tests, not a general-purpose client.

use crate::h2::{
    self, DEFAULT_MAX_FRAME, DEFAULT_WINDOW, FrameHeader, MAX_WINDOW, flag, kind, setting,
};
use crate::hpack::{Decoder, Encoder};
use crate::io::{Reader, Writer};
use crate::{Headers, Version};
use crossdb_rt::Runtime;
use std::io;
use std::net::SocketAddr;
use std::rc::Rc;

/// Request content: none, one buffer, or pieces sent as they come (chunked on HTTP/1.1, several DATA frames on
/// HTTP/2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientBody {
    None,
    Bytes(Vec<u8>),
    Pieces(Vec<Vec<u8>>),
}

#[derive(Debug, Clone)]
pub struct ClientRequest {
    pub method: String,
    /// The path and query.
    pub target: String,
    pub authority: String,
    pub headers: Vec<(String, String)>,
    pub body: ClientBody,
    /// HTTP/1.1 only: send `Expect: 100-continue` and wait for 100 Continue before the content.
    pub expect_continue: bool,
}

impl ClientRequest {
    pub fn get(target: &str, authority: &str) -> ClientRequest {
        ClientRequest {
            method: "GET".into(),
            target: target.into(),
            authority: authority.into(),
            headers: Vec::new(),
            body: ClientBody::None,
            expect_continue: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClientResponse {
    pub version: Version,
    pub status: u16,
    pub headers: Headers,
    pub body: Vec<u8>,
    /// HTTP/2: the stream was reset with this error code after (or instead of the end of) the response.
    pub reset: Option<u32>,
}

fn invalid(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m.to_string())
}

/// An HTTP/1.1 client connection.
pub struct H1Client<R: Runtime> {
    reader: Reader<R>,
    writer: Writer<R>,
}

impl<R: Runtime> H1Client<R> {
    pub async fn connect(rt: &R, addr: SocketAddr) -> io::Result<H1Client<R>> {
        let stream = Rc::new(rt.connect(addr).await?);
        Ok(H1Client {
            reader: Reader::new(rt.clone(), Rc::clone(&stream)),
            writer: Writer::new(rt.clone(), stream),
        })
    }

    /// Sends raw bytes (for tests that need a malformed request).
    pub async fn send_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer.write_all(bytes).await
    }

    /// Reads the next response (after [`H1Client::send_raw`]).
    pub async fn receive(&mut self) -> io::Result<ClientResponse> {
        self.read_response("GET", false).await
    }

    pub async fn send(&mut self, req: &ClientRequest) -> io::Result<ClientResponse> {
        let mut head = format!(
            "{} {} HTTP/1.1\r\nhost: {}\r\n",
            req.method, req.target, req.authority
        );
        for (n, v) in &req.headers {
            head.push_str(&format!("{n}: {v}\r\n"));
        }
        match &req.body {
            ClientBody::None => {}
            ClientBody::Bytes(b) => head.push_str(&format!("content-length: {}\r\n", b.len())),
            ClientBody::Pieces(_) => head.push_str("transfer-encoding: chunked\r\n"),
        }
        if req.expect_continue {
            head.push_str("expect: 100-continue\r\n");
        }
        head.push_str("\r\n");
        self.writer.write_all(head.as_bytes()).await?;
        if req.expect_continue && req.body != ClientBody::None {
            let first = self.read_response(&req.method, true).await?;
            if first.status != 100 {
                return Ok(first);
            }
        }
        // A server may answer before reading all the content and close; the response is still read.
        let _ = self.write_body(&req.body).await;
        self.read_response(&req.method, false).await
    }

    async fn write_body(&self, body: &ClientBody) -> io::Result<()> {
        match body {
            ClientBody::None => Ok(()),
            ClientBody::Bytes(b) => self.writer.write_all(b).await,
            ClientBody::Pieces(pieces) => {
                for p in pieces.iter().filter(|p| !p.is_empty()) {
                    let mut f = format!("{:x}\r\n", p.len()).into_bytes();
                    f.extend_from_slice(p);
                    f.extend_from_slice(b"\r\n");
                    self.writer.write_all(&f).await?;
                }
                self.writer.write_all(b"0\r\n\r\n").await
            }
        }
    }

    async fn line(&mut self) -> io::Result<Vec<u8>> {
        loop {
            if let Some(i) = self.reader.buffered().windows(2).position(|w| w == b"\r\n") {
                let l = self.reader.buffered()[..i].to_vec();
                self.reader.consume(i + 2);
                return Ok(l);
            }
            if self.reader.buffered().len() > 64 * 1024 {
                return Err(invalid("response line too long"));
            }
            if self.reader.fill().await? == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
        }
    }

    /// Reads one response. With `interim`, a 100 response is returned instead of skipped.
    async fn read_response(&mut self, method: &str, interim: bool) -> io::Result<ClientResponse> {
        loop {
            let status_line = self.line().await?;
            let text = String::from_utf8_lossy(&status_line).to_string();
            let mut parts = text.splitn(3, ' ');
            let version = match parts.next() {
                Some("HTTP/1.1") => Version::Http11,
                Some("HTTP/1.0") => Version::Http10,
                _ => return Err(invalid("not an HTTP/1.x status line")),
            };
            let status: u16 = parts
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| invalid("bad status"))?;
            let mut headers = Headers::new();
            loop {
                let l = self.line().await?;
                if l.is_empty() {
                    break;
                }
                let colon = l
                    .iter()
                    .position(|&b| b == b':')
                    .ok_or_else(|| invalid("bad header line"))?;
                let name = String::from_utf8_lossy(&l[..colon]).to_string();
                headers.append(&name, l[colon + 1..].trim_ascii().to_vec());
            }
            if (100..200).contains(&status) {
                if interim && status == 100 {
                    return Ok(ClientResponse {
                        version,
                        status,
                        headers,
                        body: Vec::new(),
                        reset: None,
                    });
                }
                continue;
            }
            let mut body = Vec::new();
            let no_body = method == "HEAD" || status == 204 || status == 304;
            if !no_body {
                if headers
                    .get("transfer-encoding")
                    .is_some_and(|v| v.eq_ignore_ascii_case(b"chunked"))
                {
                    loop {
                        let size_line = self.line().await?;
                        let size = size_line.split(|&b| b == b';').next().unwrap_or(&[]);
                        let n = usize::from_str_radix(std::str::from_utf8(size).unwrap_or(""), 16)
                            .map_err(|_| invalid("bad chunk size"))?;
                        if n == 0 {
                            while !self.line().await?.is_empty() {}
                            break;
                        }
                        self.reader.need(n + 2).await?;
                        body.extend_from_slice(&self.reader.buffered()[..n]);
                        self.reader.consume(n + 2);
                    }
                } else if let Some(cl) = headers.get_str("content-length") {
                    let n: usize = cl.parse().map_err(|_| invalid("bad content-length"))?;
                    self.reader.need(n).await?;
                    body.extend_from_slice(&self.reader.buffered()[..n]);
                    self.reader.consume(n);
                } else {
                    loop {
                        let p = self.reader.take_some(64 * 1024).await?;
                        if p.is_empty() {
                            break;
                        }
                        body.extend_from_slice(&p);
                    }
                }
            }
            return Ok(ClientResponse {
                version,
                status,
                headers,
                body,
                reset: None,
            });
        }
    }
}

/// An HTTP/2 client connection with prior knowledge (RFC 9113 §3.3).
pub struct H2Client<R: Runtime> {
    reader: Reader<R>,
    writer: Writer<R>,
    decoder: Decoder,
    encoder: Encoder,
    next_stream: u32,
    conn_send: i64,
    peer_initial: i64,
    peer_max_frame: usize,
    /// The server's settings, as received.
    pub server_settings: Vec<(u16, u32)>,
    /// The last GOAWAY received: (last stream ID, error code).
    pub goaway: Option<(u32, u32)>,
}

impl<R: Runtime> H2Client<R> {
    pub async fn connect(rt: &R, addr: SocketAddr) -> io::Result<H2Client<R>> {
        let stream = Rc::new(rt.connect(addr).await?);
        let c = H2Client {
            reader: Reader::new(rt.clone(), Rc::clone(&stream)),
            writer: Writer::new(rt.clone(), stream),
            decoder: Decoder::new(4096),
            encoder: Encoder,
            next_stream: 1,
            conn_send: DEFAULT_WINDOW,
            peer_initial: DEFAULT_WINDOW,
            peer_max_frame: DEFAULT_MAX_FRAME,
            server_settings: Vec::new(),
            goaway: None,
        };
        let mut out = h2::PREFACE.to_vec();
        // Open our receive windows fully, so responses never wait on this client.
        h2::settings(
            &mut out,
            &[
                (setting::ENABLE_PUSH, 0),
                (setting::INITIAL_WINDOW_SIZE, MAX_WINDOW as u32),
            ],
        );
        h2::window_update(&mut out, 0, (MAX_WINDOW - DEFAULT_WINDOW) as u32);
        c.writer.write_all(&out).await?;
        Ok(c)
    }

    /// Sends raw bytes (for tests).
    pub async fn send_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer.write_all(bytes).await
    }

    /// Reads one frame and answers SETTINGS and PING.
    pub async fn read_frame(&mut self) -> io::Result<(FrameHeader, Vec<u8>)> {
        self.reader.need(9).await?;
        let h = FrameHeader::parse(
            self.reader.buffered()[..9]
                .try_into()
                .map_err(|_| invalid("short"))?,
        );
        self.reader.need(9 + h.len).await?;
        let p = self.reader.buffered()[9..9 + h.len].to_vec();
        self.reader.consume(9 + h.len);
        match h.kind {
            kind::SETTINGS if h.flags & flag::ACK == 0 => {
                for e in p.as_chunks::<6>().0 {
                    let id = u16::from_be_bytes([e[0], e[1]]);
                    let v = u32::from_be_bytes([e[2], e[3], e[4], e[5]]);
                    self.server_settings.push((id, v));
                    match id {
                        setting::INITIAL_WINDOW_SIZE => self.peer_initial = i64::from(v),
                        setting::MAX_FRAME_SIZE => self.peer_max_frame = v as usize,
                        _ => {}
                    }
                }
                let mut out = Vec::new();
                h2::frame(&mut out, kind::SETTINGS, flag::ACK, 0, &[]);
                // Best effort: the server may already be closing; the frame read is still returned.
                let _ = self.writer.write_all(&out).await;
            }
            kind::PING if h.flags & flag::ACK == 0 => {
                let mut out = Vec::new();
                h2::frame(&mut out, kind::PING, flag::ACK, 0, &p);
                let _ = self.writer.write_all(&out).await;
            }
            kind::GOAWAY if p.len() >= 8 => {
                let last = u32::from_be_bytes([p[0], p[1], p[2], p[3]]) & 0x7fff_ffff;
                let err = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
                self.goaway = Some((last, err));
            }
            kind::WINDOW_UPDATE if h.stream == 0 && p.len() == 4 => {
                self.conn_send +=
                    i64::from(u32::from_be_bytes([p[0], p[1], p[2], p[3]]) & 0x7fff_ffff);
            }
            _ => {}
        }
        Ok((h, p))
    }

    pub async fn send(&mut self, req: &ClientRequest) -> io::Result<ClientResponse> {
        let id = self.next_stream;
        self.next_stream += 2;
        let mut fields: Vec<(Vec<u8>, Vec<u8>)> = vec![
            (b":method".to_vec(), req.method.as_bytes().to_vec()),
            (b":scheme".to_vec(), b"http".to_vec()),
            (b":path".to_vec(), req.target.as_bytes().to_vec()),
            (b":authority".to_vec(), req.authority.as_bytes().to_vec()),
        ];
        for (n, v) in &req.headers {
            fields.push((n.to_ascii_lowercase().into_bytes(), v.as_bytes().to_vec()));
        }
        let pieces: Vec<Vec<u8>> = match &req.body {
            ClientBody::None => Vec::new(),
            ClientBody::Bytes(b) => {
                fields.push((b"content-length".to_vec(), b.len().to_string().into_bytes()));
                vec![b.clone()]
            }
            ClientBody::Pieces(p) => p.clone(),
        };
        let mut block = Vec::new();
        self.encoder.encode(
            fields.iter().map(|(n, v)| (n.as_slice(), v.as_slice())),
            &mut block,
        );
        let mut out = Vec::new();
        h2::headers(&mut out, id, &block, pieces.is_empty(), self.peer_max_frame);
        self.writer.write_all(&out).await?;

        let mut stream_send = self.peer_initial;
        let mut resp = ClientResponse {
            version: Version::Http2,
            status: 0,
            headers: Headers::new(),
            body: Vec::new(),
            reset: None,
        };
        let mut done = false;
        let mut got_headers = false;
        // Send the content within the windows, reading frames whenever a window is closed.
        let data: Vec<u8> = pieces.concat();
        let piece_ends: Vec<usize> = pieces
            .iter()
            .scan(0, |acc, p| {
                *acc += p.len();
                Some(*acc)
            })
            .collect();
        let mut at = 0usize;
        let mut sent_end = pieces.is_empty();
        while !sent_end && !done {
            let window = stream_send
                .min(self.conn_send)
                .min(self.peer_max_frame as i64);
            if window > 0 || at == data.len() {
                // Send up to the next piece boundary, so each piece is its own DATA frame or frames.
                let boundary = piece_ends
                    .iter()
                    .copied()
                    .find(|&e| e > at)
                    .unwrap_or(data.len());
                let take = (boundary - at).min(window.max(0) as usize);
                let end = at + take == data.len();
                let mut out = Vec::new();
                h2::frame(
                    &mut out,
                    kind::DATA,
                    if end { flag::END_STREAM } else { 0 },
                    id,
                    &data[at..at + take],
                );
                self.writer.write_all(&out).await?;
                stream_send -= take as i64;
                self.conn_send -= take as i64;
                at += take;
                sent_end = end;
                continue;
            }
            let (h, p) = self.read_frame().await?;
            if h.kind == kind::WINDOW_UPDATE && h.stream == id && p.len() == 4 {
                stream_send +=
                    i64::from(u32::from_be_bytes([p[0], p[1], p[2], p[3]]) & 0x7fff_ffff);
            }
            done = self
                .on_response_frame(id, h, p, &mut resp, &mut got_headers)
                .await?;
        }
        while !done {
            let (h, p) = self.read_frame().await?;
            done = self
                .on_response_frame(id, h, p, &mut resp, &mut got_headers)
                .await?;
        }
        Ok(resp)
    }

    /// Applies a frame of stream `id`; true once the response is complete.
    async fn on_response_frame(
        &mut self,
        id: u32,
        h: FrameHeader,
        p: Vec<u8>,
        resp: &mut ClientResponse,
        got: &mut bool,
    ) -> io::Result<bool> {
        if h.kind == kind::GOAWAY && self.goaway.is_some_and(|(last, _)| last < id) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "the server refused the stream with GOAWAY",
            ));
        }
        if h.stream != id {
            return Ok(false);
        }
        match h.kind {
            kind::HEADERS => {
                let frag = h2::unpad(h.flags, &p).ok_or_else(|| invalid("bad padding"))?;
                let frag = if h.flags & flag::PRIORITY != 0 {
                    &frag[5.min(frag.len())..]
                } else {
                    frag
                };
                let mut block = frag.to_vec();
                let mut flags = h.flags;
                while flags & flag::END_HEADERS == 0 {
                    // CONTINUATION frames of the same stream follow directly (RFC 9113 §6.10).
                    let (c, cp) = self.read_frame().await?;
                    if c.kind != kind::CONTINUATION || c.stream != id {
                        return Err(invalid("a header block was not continued"));
                    }
                    block.extend_from_slice(&cp);
                    flags = c.flags;
                }
                let decoded = self
                    .decoder
                    .decode(&block, 1 << 20)
                    .map_err(|_| invalid("bad header block"))?;
                if !*got {
                    *got = true;
                    for (n, v) in decoded.fields {
                        if n == b":status" {
                            resp.status = std::str::from_utf8(&v)
                                .ok()
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                        } else {
                            resp.headers.append(&String::from_utf8_lossy(&n), v);
                        }
                    }
                }
                Ok(h.flags & flag::END_STREAM != 0)
            }
            kind::DATA => {
                let d = h2::unpad(h.flags, &p).ok_or_else(|| invalid("bad padding"))?;
                resp.body.extend_from_slice(d);
                Ok(h.flags & flag::END_STREAM != 0)
            }
            kind::RST_STREAM if p.len() == 4 => {
                let c = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
                resp.reset = Some(c);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
