//! The HTTP/2 server connection (RFC 9113): stream states (§5.1), flow control (§5.2, §6.9), SETTINGS (§6.5),
//! request validation (§8.1, §8.2, §8.3) and graceful shutdown with GOAWAY (§6.8).
//!
//! One connection is three kinds of task on one core: a frame reader (it only reads frames into a queue, so its
//! I/O is never cancelled half-way), the connection loop (it applies frames to the shared state and starts a task
//! per stream), and a frame writer (it sends whatever the others queue). Stream tasks run the handler and queue
//! their response frames within the peer's flow-control windows.

use super::{
    DEFAULT_MAX_FRAME, DEFAULT_WINDOW, FrameHeader, MAX_WINDOW, code, flag, frame, goaway, headers,
    kind, rst_stream, setting, settings, unpad, window_update,
};
use crate::body::{Body, BodyError, BodySource};
use crate::hpack::{Decoder, Encoder};
use crate::io::{Reader, Writer};
use crate::local::{Either, LocalBoxFuture, Notify, Shutdown, race};
use crate::{Headers, ProtocolError, Request, Response, ServerConfig, Version, is_tchar};
use crossdb_rt::{JoinHandle, Runtime};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

/// Queued output past which stream tasks wait before queuing more DATA.
const OUT_CAP: usize = 1 << 20;
/// Frames read ahead before the reader waits for the connection loop.
const READ_AHEAD: usize = 64;

struct Stream {
    recv: VecDeque<Vec<u8>>,
    /// The peer sent END_STREAM (or the stream was reset).
    recv_done: bool,
    recv_err: Option<BodyError>,
    recv_window: i64,
    received: u64,
    content_length: Option<u64>,
    /// The request's content limit (`ServerConfig::body_limit_for`).
    limit: u64,
    send_window: i64,
    reset: bool,
}

struct State {
    out: VecDeque<Vec<u8>>,
    out_bytes: usize,
    streams: HashMap<u32, Stream>,
    conn_send: i64,
    conn_recv: i64,
    peer_initial: i64,
    peer_max_frame: usize,
    /// The writer should finish once the queue is empty.
    closing: bool,
    /// A write failed: the connection is gone.
    dead: bool,
    encoder: Encoder,
    local_initial: i64,
}

type Shared = Rc<RefCell<State>>;

impl State {
    fn push(&mut self, bytes: Vec<u8>) {
        self.out_bytes += bytes.len();
        self.out.push_back(bytes);
    }

    fn control(&mut self, f: impl FnOnce(&mut Vec<u8>)) {
        let mut b = Vec::new();
        f(&mut b);
        self.push(b);
    }

    /// Gives `n` octets back to the connection's receive window.
    fn credit_conn(&mut self, n: usize) {
        if n > 0 {
            self.conn_recv += n as i64;
            self.control(|b| window_update(b, 0, n as u32));
        }
    }

    fn reset_stream(&mut self, id: u32, error: u32) {
        if let Some(s) = self.streams.get_mut(&id) {
            s.reset = true;
            s.recv_done = true;
            s.recv_err.get_or_insert(BodyError::Incomplete);
        }
        self.control(|b| rst_stream(b, id, error));
    }
}

/// What the reader task hands the connection loop.
enum Input {
    Frame(FrameHeader, Vec<u8>),
    /// The peer closed the connection or a read failed.
    Closed,
    TooLarge,
}

/// The handler's view of a stream's request content.
struct H2Body {
    shared: Shared,
    notify: Rc<Notify>,
    id: u32,
    len: Option<u64>,
}

impl BodySource for H2Body {
    fn next(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, BodyError>>> {
        Box::pin(async move {
            loop {
                {
                    let mut st = self.shared.borrow_mut();
                    let st = &mut *st;
                    let s = match st.streams.get_mut(&self.id) {
                        Some(s) => s,
                        None => return Some(Err(BodyError::Incomplete)),
                    };
                    if let Some(p) = s.recv.pop_front() {
                        let n = p.len();
                        // Reopen the windows as the handler consumes content (decision 18: backpressure).
                        let reopen_stream = !s.recv_done && n > 0;
                        if reopen_stream {
                            s.recv_window += n as i64;
                        }
                        if reopen_stream {
                            let id = self.id;
                            st.control(|b| window_update(b, id, n as u32));
                        }
                        st.credit_conn(n);
                        self.notify.notify();
                        return Some(Ok(p));
                    }
                    if let Some(e) = s.recv_err.take() {
                        return Some(Err(e));
                    }
                    if s.recv_done {
                        return if s.reset {
                            Some(Err(BodyError::Incomplete))
                        } else {
                            None
                        };
                    }
                }
                self.notify.notified().await;
            }
        })
    }

    fn len(&self) -> Option<u64> {
        self.len
    }
}

/// A request's header fields, checked against RFC 9113 §8.2 and §8.3.1. `Err(())` means malformed: a stream error
/// of type PROTOCOL_ERROR (§8.1.1).
struct Pseudo {
    method: String,
    path: String,
    authority: Option<String>,
    headers: Headers,
}

fn validate(fields: Vec<(Vec<u8>, Vec<u8>)>) -> Result<Pseudo, ()> {
    let (mut method, mut scheme, mut path, mut authority) = (None, None, None, None);
    let mut regular = false;
    let mut headers = Headers::new();
    for (n, v) in fields {
        // §8.2.1: no NUL, CR or LF anywhere; no leading or trailing whitespace.
        if v.iter().any(|&b| b == 0 || b == b'\r' || b == b'\n')
            || v.first().is_some_and(|&b| b == b' ' || b == b'\t')
            || v.last().is_some_and(|&b| b == b' ' || b == b'\t')
        {
            return Err(());
        }
        let text = |v: Vec<u8>| String::from_utf8(v).map_err(|_| ());
        if let Some(p) = n.strip_prefix(b":") {
            if regular {
                return Err(());
            }
            let slot = match p {
                b"method" => &mut method,
                b"scheme" => &mut scheme,
                b"path" => &mut path,
                b"authority" => &mut authority,
                _ => return Err(()),
            };
            if slot.is_some() {
                return Err(());
            }
            *slot = Some(text(v)?);
            continue;
        }
        regular = true;
        // §8.2: names are tokens with no uppercase; §8.2.2: no connection-specific fields.
        if n.is_empty() || !n.iter().all(|&b| is_tchar(b) && !b.is_ascii_uppercase()) {
            return Err(());
        }
        match &n[..] {
            b"connection" | b"proxy-connection" | b"keep-alive" | b"transfer-encoding"
            | b"upgrade" => return Err(()),
            b"te" if v != b"trailers" => return Err(()),
            _ => {}
        }
        headers.append(std::str::from_utf8(&n).map_err(|_| ())?, v);
    }
    let method = method.ok_or(())?;
    scheme.ok_or(())?;
    let path = path.ok_or(())?;
    if !(path.starts_with('/') || (path == "*" && method == "OPTIONS")) {
        return Err(());
    }
    if !method.bytes().all(is_tchar) || method.is_empty() {
        return Err(());
    }
    Ok(Pseudo {
        method,
        path,
        authority,
        headers,
    })
}

fn content_length(h: &Headers) -> Result<Option<u64>, ()> {
    let mut found: Option<u64> = None;
    for v in h.get_all("content-length") {
        for e in v.split(|&b| b == b',') {
            let e = e.trim_ascii();
            if e.is_empty() || e.len() > 19 || !e.iter().all(u8::is_ascii_digit) {
                return Err(());
            }
            let n: u64 = std::str::from_utf8(e)
                .map_err(|_| ())?
                .parse()
                .map_err(|_| ())?;
            if found.is_some_and(|f| f != n) {
                return Err(());
            }
            found = Some(n);
        }
    }
    Ok(found)
}

/// Waits until `cond` holds, re-checking at every notify.
async fn until(notify: &Rc<Notify>, mut cond: impl FnMut() -> bool) {
    while !cond() {
        notify.notified().await;
    }
}

/// Whether stream `id` can no longer be answered: the connection is gone, or the stream was reset or removed.
fn gone(shared: &Shared, id: u32) -> bool {
    let st = shared.borrow();
    st.dead || st.streams.get(&id).is_none_or(|s| s.reset)
}

/// The fields of a response's header or trailer section that HTTP/2 may carry: connection-specific fields (§8.2.2)
/// and the ones the server sets itself are left out, and so are pseudo-header fields in trailers (§8.1).
fn sendable(name: &str, trailer: bool) -> bool {
    !(matches!(
        name,
        "connection"
            | "keep-alive"
            | "transfer-encoding"
            | "upgrade"
            | "proxy-connection"
            | "date"
            | "content-length"
    ) || (trailer && name.starts_with(':')))
}

/// Queues a header block (a response's headers or its trailers) on stream `id`, unless the stream is gone.
fn queue_block(shared: &Shared, id: u32, fields: &[(Vec<u8>, Vec<u8>)], end_stream: bool) -> bool {
    let mut st = shared.borrow_mut();
    if st.dead || st.streams.get(&id).is_none_or(|s| s.reset) {
        return false;
    }
    let mut block = Vec::new();
    st.encoder.encode(
        fields.iter().map(|(n, v)| (n.as_slice(), v.as_slice())),
        &mut block,
    );
    let mut out = Vec::new();
    headers(&mut out, id, &block, end_stream, st.peer_max_frame);
    st.push(out);
    true
}

/// Sends a response on stream `id`, within the flow-control windows. A body that ends with trailers ends the stream
/// with a HEADERS frame holding them (§8.1; JAM-674 decision 39). If the stream is reset or the connection dies
/// while the body is awaited, the body is dropped (decision 40).
async fn respond(
    shared: &Shared,
    notify: &Rc<Notify>,
    id: u32,
    mut resp: Response,
    head_only: bool,
    date: String,
) {
    let no_body_status = resp.status < 200 || resp.status == 204 || resp.status == 304;
    let len = resp.body.len();
    let trailers_known = resp.body.has_trailers();
    let body = !(head_only || no_body_status || (len == Some(0) && !trailers_known));
    let status = resp.status.to_string();
    let mut fields: Vec<(Vec<u8>, Vec<u8>)> = vec![(b":status".to_vec(), status.into_bytes())];
    for (n, v) in resp.headers.iter() {
        if sendable(n, false) {
            fields.push((n.as_bytes().to_vec(), v.to_vec()));
        }
    }
    fields.push((b"date".to_vec(), date.into_bytes()));
    if let (Some(n), false) = (len, no_body_status) {
        fields.push((b"content-length".to_vec(), n.to_string().into_bytes()));
    }
    if !queue_block(shared, id, &fields, !body) {
        return;
    }
    notify.notify();
    if !body {
        return;
    }
    let mut ended = false;
    loop {
        let next = match race(resp.body.chunk(), until(notify, || gone(shared, id))).await {
            Either::Left(next) => next,
            Either::Right(()) => return,
        };
        let Some(piece) = next else { break };
        let piece = match piece {
            Ok(p) => p,
            Err(_) => {
                shared.borrow_mut().reset_stream(id, code::INTERNAL_ERROR);
                notify.notify();
                return;
            }
        };
        let last = !resp.body.is_stream() && !trailers_known;
        let mut at = 0;
        while at < piece.len() || (last && piece.is_empty() && !ended) {
            let mut n = 0;
            until(notify, || {
                let st = shared.borrow();
                match st.streams.get(&id) {
                    _ if st.dead => true,
                    None => true,
                    Some(s) if s.reset => true,
                    Some(s) => {
                        let avail = s
                            .send_window
                            .min(st.conn_send)
                            .min(st.peer_max_frame as i64);
                        n = avail.max(0) as usize;
                        (n > 0 || piece.is_empty()) && st.out_bytes < OUT_CAP
                    }
                }
            })
            .await;
            let mut st = shared.borrow_mut();
            if st.dead || st.streams.get(&id).is_none_or(|s| s.reset) {
                return;
            }
            let take = n.min(piece.len() - at);
            let end = last && at + take == piece.len();
            let mut out = Vec::new();
            frame(
                &mut out,
                kind::DATA,
                if end { flag::END_STREAM } else { 0 },
                id,
                &piece[at..at + take],
            );
            st.conn_send -= take as i64;
            if let Some(s) = st.streams.get_mut(&id) {
                s.send_window -= take as i64;
            }
            st.push(out);
            drop(st);
            notify.notify();
            at += take;
            if end {
                ended = true;
                break;
            }
        }
        if ended {
            break;
        }
    }
    if !ended {
        match resp.body.trailers() {
            Some(t) => {
                let fields: Vec<(Vec<u8>, Vec<u8>)> = t
                    .iter()
                    .filter(|(n, _)| sendable(n, true))
                    .map(|(n, v)| (n.as_bytes().to_vec(), v.to_vec()))
                    .collect();
                queue_block(shared, id, &fields, true);
            }
            None => {
                let mut st = shared.borrow_mut();
                if !st.dead && st.streams.get(&id).is_some_and(|s| !s.reset) {
                    let mut out = Vec::new();
                    frame(&mut out, kind::DATA, flag::END_STREAM, id, &[]);
                    st.push(out);
                }
            }
        }
        notify.notify();
    }
}

/// Runs the handler for stream `id` and sends its response. If the client resets the stream first, the handler's
/// future is dropped (JAM-674 decision 40); a connection that dies drops it too, when its tasks are aborted.
async fn run_stream(
    shared: Shared,
    notify: Rc<Notify>,
    id: u32,
    req: Result<Request, ProtocolError>,
    cfg: Rc<ServerConfig>,
    head_only: bool,
) {
    let resp = match req {
        Ok(req) => match race((cfg.handler)(req), until(&notify, || gone(&shared, id))).await {
            Either::Left(resp) => Some(resp),
            Either::Right(()) => None,
        },
        Err(e) => Some((cfg.errors)(&e)),
    };
    if let Some(resp) = resp {
        let date = crate::date::imf_fixdate((cfg.wall_secs)());
        respond(&shared, &notify, id, resp, head_only, date).await;
    }
    let mut st = shared.borrow_mut();
    if let Some(s) = st.streams.get(&id) {
        if !s.recv_done && !s.reset {
            // §8.1: the response is complete before the request; tell the client to stop sending.
            st.control(|b| rst_stream(b, id, code::NO_ERROR));
        }
        let leftover: usize = st
            .streams
            .get(&id)
            .map_or(0, |s| s.recv.iter().map(Vec::len).sum());
        st.streams.remove(&id);
        st.credit_conn(leftover);
    }
    drop(st);
    notify.notify();
}

struct Block {
    stream: u32,
    end_stream: bool,
    buf: Vec<u8>,
}

/// The connection loop's own state.
struct Ctx<R: Runtime> {
    rt: R,
    shared: Shared,
    notify: Rc<Notify>,
    cfg: Rc<ServerConfig>,
    decoder: Decoder,
    block: Option<Block>,
    last_stream: u32,
    seen_settings: bool,
    goaway_sent: bool,
    peer_goaway: bool,
    tasks: Vec<JoinHandle<()>>,
}

impl<R: Runtime> Ctx<R> {
    /// Applies one frame. `Err(code)` is a connection error.
    fn on_frame(&mut self, h: FrameHeader, p: Vec<u8>) -> Result<(), u32> {
        if !self.seen_settings {
            // §3.4: the preface's SETTINGS frame comes first.
            if h.kind != kind::SETTINGS || h.flags & flag::ACK != 0 {
                return Err(code::PROTOCOL_ERROR);
            }
            self.seen_settings = true;
        }
        if let Some(b) = &self.block {
            // §6.10: only CONTINUATION frames of the same stream may follow an unfinished header block.
            if h.kind != kind::CONTINUATION || h.stream != b.stream {
                return Err(code::PROTOCOL_ERROR);
            }
        }
        match h.kind {
            kind::DATA => self.on_data(h, &p),
            kind::HEADERS => {
                if h.stream == 0 {
                    return Err(code::PROTOCOL_ERROR);
                }
                let mut frag = unpad(h.flags, &p).ok_or(code::PROTOCOL_ERROR)?;
                if h.flags & flag::PRIORITY != 0 {
                    if frag.len() < 5 {
                        return Err(code::FRAME_SIZE_ERROR);
                    }
                    frag = &frag[5..];
                }
                self.block = Some(Block {
                    stream: h.stream,
                    end_stream: h.flags & flag::END_STREAM != 0,
                    buf: frag.to_vec(),
                });
                if h.flags & flag::END_HEADERS != 0 {
                    self.finish_block()?;
                }
                Ok(())
            }
            kind::CONTINUATION => {
                let b = self.block.as_mut().ok_or(code::PROTOCOL_ERROR)?;
                b.buf.extend_from_slice(&p);
                if b.buf.len() > 4 * self.cfg.limits.h2_max_header_list as usize + 4096 {
                    return Err(code::ENHANCE_YOUR_CALM);
                }
                if h.flags & flag::END_HEADERS != 0 {
                    self.finish_block()?;
                }
                Ok(())
            }
            kind::PRIORITY => {
                if h.stream == 0 {
                    return Err(code::PROTOCOL_ERROR);
                }
                if p.len() != 5 {
                    let mut st = self.shared.borrow_mut();
                    st.reset_stream(h.stream, code::FRAME_SIZE_ERROR);
                }
                Ok(())
            }
            kind::RST_STREAM => {
                if h.stream == 0 {
                    return Err(code::PROTOCOL_ERROR);
                }
                if p.len() != 4 {
                    return Err(code::FRAME_SIZE_ERROR);
                }
                if h.stream > self.last_stream {
                    return Err(code::PROTOCOL_ERROR);
                }
                let error = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
                if let Some(s) = self.shared.borrow_mut().streams.get_mut(&h.stream) {
                    s.reset = true;
                    s.recv_done = true;
                    s.recv_err.get_or_insert(BodyError::Reset(error));
                }
                Ok(())
            }
            kind::SETTINGS => self.on_settings(h, &p),
            kind::PUSH_PROMISE => Err(code::PROTOCOL_ERROR),
            kind::PING => {
                if h.stream != 0 {
                    return Err(code::PROTOCOL_ERROR);
                }
                if p.len() != 8 {
                    return Err(code::FRAME_SIZE_ERROR);
                }
                if h.flags & flag::ACK == 0 {
                    self.shared
                        .borrow_mut()
                        .control(|b| frame(b, kind::PING, flag::ACK, 0, &p));
                }
                Ok(())
            }
            kind::GOAWAY => {
                if h.stream != 0 {
                    return Err(code::PROTOCOL_ERROR);
                }
                if p.len() < 8 {
                    return Err(code::FRAME_SIZE_ERROR);
                }
                self.peer_goaway = true;
                Ok(())
            }
            kind::WINDOW_UPDATE => {
                if p.len() != 4 {
                    return Err(code::FRAME_SIZE_ERROR);
                }
                let inc = i64::from(u32::from_be_bytes([p[0], p[1], p[2], p[3]]) & 0x7fff_ffff);
                let mut st = self.shared.borrow_mut();
                if h.stream == 0 {
                    if inc == 0 {
                        return Err(code::PROTOCOL_ERROR);
                    }
                    st.conn_send += inc;
                    if st.conn_send > MAX_WINDOW {
                        return Err(code::FLOW_CONTROL_ERROR);
                    }
                    return Ok(());
                }
                if h.stream > self.last_stream {
                    return Err(code::PROTOCOL_ERROR);
                }
                let mut error = None;
                if let Some(s) = st.streams.get_mut(&h.stream) {
                    if inc == 0 {
                        error = Some(code::PROTOCOL_ERROR);
                    } else {
                        s.send_window += inc;
                        if s.send_window > MAX_WINDOW {
                            error = Some(code::FLOW_CONTROL_ERROR);
                        }
                    }
                }
                if let Some(e) = error {
                    st.reset_stream(h.stream, e);
                }
                Ok(())
            }
            // §4.1: unknown frame types are ignored.
            _ => Ok(()),
        }
    }

    fn on_settings(&mut self, h: FrameHeader, p: &[u8]) -> Result<(), u32> {
        if h.stream != 0 {
            return Err(code::PROTOCOL_ERROR);
        }
        if h.flags & flag::ACK != 0 {
            return if p.is_empty() {
                Ok(())
            } else {
                Err(code::FRAME_SIZE_ERROR)
            };
        }
        if !p.len().is_multiple_of(6) {
            return Err(code::FRAME_SIZE_ERROR);
        }
        let mut st = self.shared.borrow_mut();
        for e in p.as_chunks::<6>().0 {
            let id = u16::from_be_bytes([e[0], e[1]]);
            let v = u32::from_be_bytes([e[2], e[3], e[4], e[5]]);
            match id {
                setting::ENABLE_PUSH if v > 1 => return Err(code::PROTOCOL_ERROR),
                setting::INITIAL_WINDOW_SIZE => {
                    let v = i64::from(v);
                    if v > MAX_WINDOW {
                        return Err(code::FLOW_CONTROL_ERROR);
                    }
                    let delta = v - st.peer_initial;
                    st.peer_initial = v;
                    for s in st.streams.values_mut() {
                        s.send_window += delta;
                        if s.send_window > MAX_WINDOW {
                            return Err(code::FLOW_CONTROL_ERROR);
                        }
                    }
                }
                setting::MAX_FRAME_SIZE => {
                    if !(16_384..=16_777_215).contains(&v) {
                        return Err(code::PROTOCOL_ERROR);
                    }
                    st.peer_max_frame = v as usize;
                }
                // HEADER_TABLE_SIZE needs nothing: the encoder never uses the dynamic table. Unknown settings are
                // ignored (§6.5.2).
                _ => {}
            }
        }
        st.control(|b| frame(b, kind::SETTINGS, flag::ACK, 0, &[]));
        Ok(())
    }

    fn on_data(&mut self, h: FrameHeader, p: &[u8]) -> Result<(), u32> {
        if h.stream == 0 {
            return Err(code::PROTOCOL_ERROR);
        }
        let mut st = self.shared.borrow_mut();
        let st = &mut *st;
        // §6.9.1: the whole payload, padding included, counts against the windows.
        st.conn_recv -= p.len() as i64;
        if st.conn_recv < 0 {
            return Err(code::FLOW_CONTROL_ERROR);
        }
        let data = unpad(h.flags, p).ok_or(code::PROTOCOL_ERROR)?;
        let pad = p.len() - data.len();
        let s = match st.streams.get_mut(&h.stream) {
            Some(s) if !s.recv_done => s,
            Some(_) => {
                st.credit_conn(p.len());
                st.reset_stream(h.stream, code::STREAM_CLOSED);
                return Ok(());
            }
            None if h.stream > self.last_stream => return Err(code::PROTOCOL_ERROR),
            None => {
                st.credit_conn(p.len());
                st.control(|b| rst_stream(b, h.stream, code::STREAM_CLOSED));
                return Ok(());
            }
        };
        s.recv_window -= p.len() as i64;
        if s.recv_window < 0 {
            return Err(code::FLOW_CONTROL_ERROR);
        }
        s.received += data.len() as u64;
        let limit = s.limit;
        let mut malformed = s.content_length.is_some_and(|cl| s.received > cl);
        let mut keep = 0;
        if !malformed {
            if s.received > limit {
                s.recv_err.get_or_insert(BodyError::TooLarge { limit });
            } else if !data.is_empty() {
                s.recv.push_back(data.to_vec());
                keep = data.len();
            }
        }
        // Padding, and content past the limit, are given back at once.
        if pad + data.len() - keep > 0 && !s.recv_done {
            s.recv_window += (pad + data.len() - keep) as i64;
        }
        let end = h.flags & flag::END_STREAM != 0;
        if end {
            s.recv_done = true;
            malformed |= s.content_length.is_some_and(|cl| s.received != cl);
        }
        let give_back = pad + data.len() - keep;
        if give_back > 0 && !end {
            let id = h.stream;
            st.control(|b| window_update(b, id, give_back as u32));
        }
        st.credit_conn(give_back);
        if malformed {
            // §8.1.1: content that does not match content-length is malformed.
            st.reset_stream(h.stream, code::PROTOCOL_ERROR);
        }
        Ok(())
    }

    fn finish_block(&mut self) -> Result<(), u32> {
        let Block {
            stream: id,
            end_stream,
            buf,
        } = self.block.take().ok_or(code::PROTOCOL_ERROR)?;
        let limits = &self.cfg.limits;
        let decoded = self
            .decoder
            .decode(&buf, limits.h2_max_header_list as usize)
            .map_err(|_| code::COMPRESSION_ERROR)?;
        let mut st = self.shared.borrow_mut();
        if let Some(s) = st.streams.get_mut(&id) {
            if s.recv_done {
                st.reset_stream(id, code::STREAM_CLOSED);
                return Ok(());
            }
            // Trailers (§8.1): they end the stream, carry no pseudo-header fields, and are discarded.
            let bad = !end_stream || decoded.fields.iter().any(|(n, _)| n.starts_with(b":"));
            s.recv_done = true;
            let short = s.content_length.is_some_and(|cl| s.received != cl);
            if bad || short {
                st.reset_stream(id, code::PROTOCOL_ERROR);
            }
            return Ok(());
        }
        if id % 2 == 0 {
            return Err(code::PROTOCOL_ERROR);
        }
        if id <= self.last_stream {
            return Err(code::STREAM_CLOSED);
        }
        self.last_stream = id;
        if self.goaway_sent
            || self.peer_goaway
            || st.streams.len() >= limits.h2_max_streams as usize
        {
            st.control(|b| rst_stream(b, id, code::REFUSED_STREAM));
            return Ok(());
        }
        let local_initial = st.local_initial;
        let peer_initial = st.peer_initial;
        let req = if decoded.too_large {
            Err(Err(ProtocolError::HeaderFieldsTooLarge(format!(
                "the header list is larger than {} octets",
                limits.h2_max_header_list
            ))))
        } else {
            match validate(decoded.fields) {
                Err(()) => Err(Ok(())),
                Ok(p) => {
                    let path = p.path.split_once('?').map_or(p.path.as_str(), |(a, _)| a);
                    let limit = self.cfg.body_limit_for(&p.method, path, &p.headers);
                    match content_length(&p.headers) {
                        Err(()) => Err(Ok(())),
                        Ok(Some(n)) if n > limit => {
                            Err(Err(ProtocolError::PayloadTooLarge { limit }))
                        }
                        Ok(Some(n)) if end_stream && n != 0 => Err(Ok(())),
                        Ok(cl) => Ok((p, cl, limit)),
                    }
                }
            }
        };
        let (req, cl, limit) = match req {
            // Malformed: a stream error (§8.1.1).
            Err(Ok(())) => {
                st.control(|b| rst_stream(b, id, code::PROTOCOL_ERROR));
                return Ok(());
            }
            Err(Err(e)) => (Err(e), None, limits.body_bytes),
            Ok((p, cl, limit)) => (Ok(p), cl, limit),
        };
        st.streams.insert(
            id,
            Stream {
                recv: VecDeque::new(),
                recv_done: end_stream,
                recv_err: None,
                recv_window: local_initial,
                received: 0,
                content_length: cl,
                limit,
                send_window: peer_initial,
                reset: false,
            },
        );
        drop(st);
        let head_only = req.as_ref().is_ok_and(|p| p.method == "HEAD");
        let req = req.map(|p| {
            let (path, query) = match p.path.split_once('?') {
                Some((a, b)) => (a.to_string(), Some(b.to_string())),
                None => (p.path.clone(), None),
            };
            let authority = p
                .authority
                .or_else(|| p.headers.get_str("host").map(str::to_string));
            let body = if end_stream {
                Body::empty()
            } else {
                Body::stream(H2Body {
                    shared: Rc::clone(&self.shared),
                    notify: Rc::clone(&self.notify),
                    id,
                    len: cl,
                })
            };
            Request {
                method: p.method,
                path,
                query,
                authority,
                version: Version::Http2,
                headers: p.headers,
                body,
            }
        });
        let task = self.rt.spawn(run_stream(
            Rc::clone(&self.shared),
            Rc::clone(&self.notify),
            id,
            req,
            Rc::clone(&self.cfg),
            head_only,
        ));
        self.tasks.retain(|t| !t.is_finished());
        self.tasks.push(task);
        Ok(())
    }
}

/// Serves one HTTP/2 connection whose preface has been read and consumed.
pub(crate) async fn serve<R: Runtime>(
    rt: R,
    mut reader: Reader<R>,
    writer: Writer<R>,
    cfg: Rc<ServerConfig>,
    shutdown: Shutdown,
) {
    let limits = cfg.limits.clone();
    let notify = Notify::new();
    let shared: Shared = Rc::new(RefCell::new(State {
        out: VecDeque::new(),
        out_bytes: 0,
        streams: HashMap::new(),
        conn_send: DEFAULT_WINDOW,
        conn_recv: DEFAULT_WINDOW,
        peer_initial: DEFAULT_WINDOW,
        peer_max_frame: DEFAULT_MAX_FRAME,
        closing: false,
        dead: false,
        encoder: Encoder,
        local_initial: i64::from(limits.h2_initial_window),
    }));
    shared.borrow_mut().control(|b| {
        settings(
            b,
            &[
                (setting::HEADER_TABLE_SIZE, limits.h2_header_table),
                (setting::ENABLE_PUSH, 0),
                (setting::MAX_CONCURRENT_STREAMS, limits.h2_max_streams),
                (setting::INITIAL_WINDOW_SIZE, limits.h2_initial_window),
                (setting::MAX_FRAME_SIZE, limits.h2_max_frame),
                (setting::MAX_HEADER_LIST_SIZE, limits.h2_max_header_list),
            ],
        )
    });

    // The writer: sends queued frames in order.
    let writer_task = {
        let shared = Rc::clone(&shared);
        let notify = Rc::clone(&notify);
        rt.spawn(async move {
            loop {
                let batch = {
                    let mut st = shared.borrow_mut();
                    if st.out.is_empty() {
                        if st.closing || st.dead {
                            return;
                        }
                        None
                    } else {
                        let mut b = Vec::with_capacity(st.out_bytes);
                        for f in st.out.drain(..) {
                            b.extend_from_slice(&f);
                        }
                        st.out_bytes = 0;
                        Some(b)
                    }
                };
                match batch {
                    Some(b) => {
                        notify.notify();
                        if writer.write_all(&b).await.is_err() {
                            shared.borrow_mut().dead = true;
                            notify.notify();
                            return;
                        }
                    }
                    None => notify.notified().await,
                }
            }
        })
    };

    // The reader: frames into a queue.
    let inbox: Rc<RefCell<VecDeque<Input>>> = Rc::new(RefCell::new(VecDeque::new()));
    let reader_task = {
        let inbox = Rc::clone(&inbox);
        let notify = Rc::clone(&notify);
        let max = limits.h2_max_frame as usize;
        rt.spawn(async move {
            loop {
                until(&notify, || inbox.borrow().len() < READ_AHEAD).await;
                let input = match reader.need(9).await {
                    Err(_) => Input::Closed,
                    Ok(()) => {
                        let h = FrameHeader::parse(
                            reader.buffered()[..9].try_into().unwrap_or(&[0; 9]),
                        );
                        if h.len > max {
                            Input::TooLarge
                        } else {
                            match reader.need(9 + h.len).await {
                                Err(_) => Input::Closed,
                                Ok(()) => {
                                    let p = reader.buffered()[9..9 + h.len].to_vec();
                                    reader.consume(9 + h.len);
                                    Input::Frame(h, p)
                                }
                            }
                        }
                    }
                };
                let stop = !matches!(input, Input::Frame(..));
                inbox.borrow_mut().push_back(input);
                notify.notify();
                if stop {
                    return;
                }
            }
        })
    };

    let mut ctx = Ctx {
        rt: rt.clone(),
        shared: Rc::clone(&shared),
        notify: Rc::clone(&notify),
        cfg: Rc::clone(&cfg),
        decoder: Decoder::new(limits.h2_header_table as usize),
        block: None,
        last_stream: 0,
        seen_settings: false,
        goaway_sent: false,
        peer_goaway: false,
        tasks: Vec::new(),
    };
    let mut idle_since = rt.now();
    let mut error: Option<u32> = None;
    'conn: loop {
        // Apply every frame read so far.
        loop {
            let next = inbox.borrow_mut().pop_front();
            match next {
                None => break,
                Some(Input::Frame(h, p)) => {
                    if let Err(e) = ctx.on_frame(h, p) {
                        error = Some(e);
                        break 'conn;
                    }
                }
                Some(Input::TooLarge) => {
                    error = Some(code::FRAME_SIZE_ERROR);
                    break 'conn;
                }
                Some(Input::Closed) => break 'conn,
            }
        }
        notify.notify();
        let (dead, open) = {
            let st = shared.borrow();
            (st.dead, st.streams.len())
        };
        if dead {
            break;
        }
        if open > 0 {
            idle_since = rt.now();
        }
        if shutdown.is_stopping() && !ctx.goaway_sent {
            ctx.goaway_sent = true;
            let last = ctx.last_stream;
            shared
                .borrow_mut()
                .control(|b| goaway(b, last, code::NO_ERROR, b""));
            notify.notify();
        }
        if (ctx.goaway_sent || ctx.peer_goaway) && open == 0 && ctx.block.is_none() {
            break;
        }
        let idle_left = (idle_since + limits.idle).saturating_sub(rt.now());
        if open == 0 && idle_left.is_zero() {
            if !ctx.goaway_sent {
                let last = ctx.last_stream;
                shared
                    .borrow_mut()
                    .control(|b| goaway(b, last, code::NO_ERROR, b""));
            }
            break;
        }
        let wait = notify.notified();
        if inbox.borrow().is_empty() {
            // Once GOAWAY is sent, the shutdown has been seen: waiting on it again would complete at once, and the
            // loop would spin without yielding, starving the core and the server's drain timer.
            if ctx.goaway_sent {
                if open == 0 {
                    let _ = race(wait, rt.sleep(idle_left)).await;
                } else {
                    wait.await;
                }
            } else if open == 0 {
                let _ = race(wait, race(shutdown.wait(), rt.sleep(idle_left))).await;
            } else {
                let _ = race(wait, shutdown.wait()).await;
            }
        }
    }
    if let Some(e) = error {
        let last = ctx.last_stream;
        shared.borrow_mut().control(|b| goaway(b, last, e, b""));
    }
    shared.borrow_mut().closing = true;
    notify.notify();
    let _ = writer_task.await;
    reader_task.abort();
    for t in ctx.tasks.drain(..) {
        t.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(list: &[(&str, &str)]) -> Vec<(Vec<u8>, Vec<u8>)> {
        list.iter()
            .map(|(n, v)| (n.as_bytes().to_vec(), v.as_bytes().to_vec()))
            .collect()
    }

    #[test]
    fn request_header_rules() {
        let ok = validate(f(&[
            (":method", "GET"),
            (":scheme", "http"),
            (":path", "/a?b"),
            (":authority", "x"),
            ("accept", "*/*"),
        ]))
        .unwrap();
        assert_eq!(
            (
                ok.method.as_str(),
                ok.path.as_str(),
                ok.authority.as_deref()
            ),
            ("GET", "/a?b", Some("x"))
        );
        let base = [(":method", "GET"), (":scheme", "http"), (":path", "/")];
        let with = |extra: (&str, &str)| {
            let mut l = base.to_vec();
            l.push(extra);
            validate(f(&l)).is_err()
        };
        assert!(with(("Accept", "x")), "uppercase name");
        assert!(with(("connection", "close")));
        assert!(with(("transfer-encoding", "chunked")));
        assert!(with(("te", "gzip")));
        assert!(!with(("te", "trailers")));
        assert!(with((":status", "200")), "response pseudo-header");
        assert!(with((":method", "GET")), "repeated pseudo-header");
        assert!(with(("x", " v")), "leading whitespace");
        assert!(with(("x", "a\nb")));
        assert!(
            validate(f(&[
                (":method", "GET"),
                ("accept", "x"),
                (":scheme", "http"),
                (":path", "/")
            ]))
            .is_err(),
            "pseudo after regular"
        );
        assert!(
            validate(f(&[(":method", "GET"), (":scheme", "http")])).is_err(),
            "no :path"
        );
        assert!(validate(f(&[(":method", "GET"), (":scheme", "http"), (":path", "")])).is_err());
        assert!(
            validate(f(&[
                (":method", "GET"),
                (":scheme", "http"),
                (":path", "*")
            ]))
            .is_err()
        );
        assert!(
            validate(f(&[
                (":method", "OPTIONS"),
                (":scheme", "http"),
                (":path", "*")
            ]))
            .is_ok()
        );
    }

    #[test]
    fn content_length_rules() {
        let mut h = Headers::new();
        assert_eq!(content_length(&h), Ok(None));
        h.append("content-length", "5");
        h.append("content-length", "5, 5");
        assert_eq!(content_length(&h), Ok(Some(5)));
        h.append("content-length", "6");
        assert_eq!(content_length(&h), Err(()));
    }
}
