//! The multiplexed HTTP/2 client (RFC 9113; JAM-674 decision 41): one connection with prior knowledge (§3.3), many
//! concurrent streams on it, streamed bodies both ways, flow control (§5.2, §6.9), trailers (§8.1), RST_STREAM and
//! GOAWAY (§6.4, §6.8).
//!
//! A connection is two tasks on one core: a reader, which applies every frame it reads to the shared state, and a
//! writer, which sends what the others queue. Each request whose content is streamed gets a third task that sends
//! the content within the server's windows. [`Client`] is a cloneable handle; the connection closes with GOAWAY once
//! the last handle and the last response are gone.
//!
//! Cancellation is by dropping: dropping the future of [`Client::send`], or the response's body before its end,
//! sends RST_STREAM with CANCEL (§8.1, "a client can cancel"). A reset or refusal from the server surfaces as
//! [`ClientError::Reset`] before the response, or [`BodyError::Reset`] while reading its body, with the error code.

use super::{
    DEFAULT_MAX_FRAME, DEFAULT_WINDOW, FrameHeader, MAX_WINDOW, PREFACE, code, flag, frame, goaway,
    headers, kind, rst_stream, setting, settings, unpad, window_update,
};
use crate::body::{Body, BodyError, BodySource};
use crate::hpack::{Decoder, Encoder};
use crate::io::{Reader, Writer};
use crate::local::{LocalBoxFuture, Notify};
use crate::{Headers, Limits, Request, Response, is_tchar, valid_field_value};
use crossdb_rt::{JoinHandle, Runtime};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::rc::Rc;

/// Queued output past which content senders wait before queuing more DATA.
const OUT_CAP: usize = 1 << 20;

/// Why a request got no response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The server reset the stream with this error code before responding (RST_STREAM, §6.4). A stream the server
    /// refused, with REFUSED_STREAM or because it is above a GOAWAY's last stream identifier (§6.8), has code
    /// REFUSED_STREAM (7): the server did not process it.
    Reset(u32),
    /// The connection is closed, or closed before the response arrived.
    Closed(String),
    /// The request cannot be sent: a field name or value that HTTP/2 does not allow (§8.2).
    BadRequest(String),
    /// The server's response broke RFC 9113 (§8.1.1: malformed), for example a missing `:status`.
    Malformed(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Reset(c) => write!(f, "the server reset the stream with error code {c}"),
            ClientError::Closed(m) => write!(f, "the connection is closed: {m}"),
            ClientError::BadRequest(m) => write!(f, "the request cannot be sent: {m}"),
            ClientError::Malformed(m) => write!(f, "the response is malformed: {m}"),
        }
    }
}

impl std::error::Error for ClientError {}

/// One stream's state.
struct CStream {
    /// The response's status and header fields, or why there is none.
    head: Option<Result<(u16, Headers), ClientError>>,
    /// The response's final header section has arrived (it may since have been taken from `head`).
    responded: bool,
    recv: VecDeque<Vec<u8>>,
    /// The server sent END_STREAM, or the stream was reset.
    recv_done: bool,
    recv_err: Option<BodyError>,
    trailers: Option<Headers>,
    recv_window: i64,
    received: u64,
    content_length: Option<u64>,
    send_window: i64,
    /// The client sent END_STREAM, or the stream was reset.
    sent_end: bool,
    /// The stream was reset, by either side.
    reset: bool,
}

struct CState {
    out: VecDeque<Vec<u8>>,
    out_bytes: usize,
    streams: HashMap<u32, CStream>,
    next_id: u32,
    conn_send: i64,
    conn_recv: i64,
    peer_initial: i64,
    peer_max_frame: usize,
    peer_max_streams: u32,
    local_initial: i64,
    encoder: Encoder,
    /// The last stream identifier of a GOAWAY the server sent: no new stream may start.
    goaway: Option<u32>,
    /// The server's first SETTINGS has arrived. Streams start only after it, so they respect its
    /// SETTINGS_MAX_CONCURRENT_STREAMS instead of risking REFUSED_STREAM (§5.1.2).
    settled: bool,
    /// Why the connection is gone.
    dead: Option<String>,
    /// The writer should finish once the queue is empty.
    closing: bool,
}

type Shared = Rc<RefCell<CState>>;

impl CState {
    fn push(&mut self, bytes: Vec<u8>) {
        self.out_bytes += bytes.len();
        self.out.push_back(bytes);
    }

    fn control(&mut self, f: impl FnOnce(&mut Vec<u8>)) {
        let mut b = Vec::new();
        f(&mut b);
        self.push(b);
    }

    fn credit_conn(&mut self, n: usize) {
        if n > 0 {
            self.conn_recv += n as i64;
            self.control(|b| window_update(b, 0, n as u32));
        }
    }

    /// Ends every stream: the connection is gone.
    fn die(&mut self, why: &str) {
        if self.dead.is_none() {
            self.dead = Some(why.to_string());
        }
        for s in self.streams.values_mut() {
            fail_stream(
                s,
                BodyError::Incomplete,
                ClientError::Closed(why.to_string()),
            );
        }
    }

    /// Resets stream `id` from this side with `error`.
    fn reset(&mut self, id: u32, error: u32) {
        if let Some(s) = self.streams.get_mut(&id) {
            fail_stream(s, BodyError::Reset(error), ClientError::Reset(error));
        }
        self.control(|b| rst_stream(b, id, error));
    }

    fn open_streams(&self) -> usize {
        self.streams
            .values()
            .filter(|s| !(s.recv_done && s.sent_end))
            .count()
    }
}

/// Marks a stream as ended by a failure: before its response, `before`; while reading the body, `during`.
fn fail_stream(s: &mut CStream, during: BodyError, before: ClientError) {
    if s.head.is_none() {
        s.head = Some(Err(before));
    }
    if !s.recv_done {
        s.recv_err.get_or_insert(during);
    }
    s.recv_done = true;
    s.sent_end = true;
    s.reset = true;
}

/// The connection behind every [`Client`] handle and every response still being read.
struct Conn {
    shared: Shared,
    notify: Rc<Notify>,
    reader: JoinHandle<()>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        let mut st = self.shared.borrow_mut();
        if st.dead.is_none() {
            let last = 0;
            st.control(|b| goaway(b, last, code::NO_ERROR, b""));
        }
        st.closing = true;
        drop(st);
        self.notify.notify();
        self.reader.abort();
    }
}

/// A multiplexed HTTP/2 client connection (cleartext, prior knowledge). Clones share the connection.
pub struct Client<R: Runtime> {
    rt: R,
    conn: Rc<Conn>,
    limits: Limits,
}

impl<R: Runtime> Clone for Client<R> {
    fn clone(&self) -> Client<R> {
        Client {
            rt: self.rt.clone(),
            conn: Rc::clone(&self.conn),
            limits: self.limits.clone(),
        }
    }
}

/// Waits until `cond` holds, re-checking at every notify.
async fn until(notify: &Rc<Notify>, mut cond: impl FnMut() -> bool) {
    while !cond() {
        notify.notified().await;
    }
}

impl<R: Runtime> Client<R> {
    /// Connects to `addr` and sends the connection preface and SETTINGS (§3.4). `limits` gives this client's own
    /// settings: `h2_initial_window`, `h2_max_frame`, `h2_header_table` and `h2_max_header_list`.
    pub async fn connect(rt: &R, addr: SocketAddr, limits: Limits) -> io::Result<Client<R>> {
        let stream = Rc::new(rt.connect(addr).await?);
        let reader = Reader::new(rt.clone(), Rc::clone(&stream));
        let writer = Writer::new(rt.clone(), stream);
        let notify = Notify::new();
        let shared: Shared = Rc::new(RefCell::new(CState {
            out: VecDeque::new(),
            out_bytes: 0,
            streams: HashMap::new(),
            next_id: 1,
            conn_send: DEFAULT_WINDOW,
            conn_recv: DEFAULT_WINDOW,
            peer_initial: DEFAULT_WINDOW,
            peer_max_frame: DEFAULT_MAX_FRAME,
            // §5.1.2: unlimited until the server's SETTINGS say otherwise.
            peer_max_streams: u32::MAX,
            local_initial: i64::from(limits.h2_initial_window),
            encoder: Encoder,
            goaway: None,
            settled: false,
            dead: None,
            closing: false,
        }));
        {
            let mut st = shared.borrow_mut();
            st.push(PREFACE.to_vec());
            st.control(|b| {
                settings(
                    b,
                    &[
                        (setting::HEADER_TABLE_SIZE, limits.h2_header_table),
                        (setting::ENABLE_PUSH, 0),
                        (setting::INITIAL_WINDOW_SIZE, limits.h2_initial_window),
                        (setting::MAX_FRAME_SIZE, limits.h2_max_frame),
                        (setting::MAX_HEADER_LIST_SIZE, limits.h2_max_header_list),
                    ],
                )
            });
        }
        // The writer: sends queued frames in order.
        {
            let shared = Rc::clone(&shared);
            let notify = Rc::clone(&notify);
            drop(rt.spawn(async move {
                loop {
                    let batch = {
                        let mut st = shared.borrow_mut();
                        if st.out.is_empty() {
                            if st.closing || st.dead.is_some() {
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
                                shared.borrow_mut().die("a write failed");
                                notify.notify();
                                return;
                            }
                        }
                        None => notify.notified().await,
                    }
                }
            }));
        }
        let reader = rt.spawn(read_loop(
            reader,
            Rc::clone(&shared),
            Rc::clone(&notify),
            limits.clone(),
        ));
        notify.notify();
        Ok(Client {
            rt: rt.clone(),
            conn: Rc::new(Conn {
                shared,
                notify,
                reader,
            }),
            limits,
        })
    }

    /// Whether the connection can no longer start streams: it is closed, or the server sent GOAWAY.
    pub fn is_closed(&self) -> bool {
        let st = self.conn.shared.borrow();
        st.dead.is_some() || st.goaway.is_some() || st.closing
    }

    /// The streams open on the connection now.
    pub fn open_streams(&self) -> usize {
        self.conn.shared.borrow().open_streams()
    }

    /// Sends `req` on a new stream and waits for the response's header section. `req.path` and `req.query` form
    /// `:path`; `req.authority` is `:authority`; `:scheme` is `http`. The request's content is sent as it is read,
    /// within the server's windows. The response's content is read through its [`Body`], which ends with the
    /// response's trailers, if any.
    ///
    /// The call waits for the server's first SETTINGS, and while the server's SETTINGS_MAX_CONCURRENT_STREAMS
    /// streams are open. Dropping its future
    /// sends RST_STREAM CANCEL for a stream already started.
    pub async fn send(&self, req: Request) -> Result<Response, ClientError> {
        let Request {
            method,
            path,
            query,
            authority,
            headers: fields_in,
            mut body,
            ..
        } = req;
        let mut target = path;
        if let Some(q) = query {
            target.push('?');
            target.push_str(&q);
        }
        if method.is_empty() || !method.bytes().all(is_tchar) {
            return Err(ClientError::BadRequest(format!(
                "{method:?} is not a method"
            )));
        }
        if target.is_empty() || target.bytes().any(|b| b <= b' ' || b == 0x7f) {
            return Err(ClientError::BadRequest(format!("{target:?} is not a path")));
        }
        let mut fields: Vec<(Vec<u8>, Vec<u8>)> = vec![
            (b":method".to_vec(), method.into_bytes()),
            (b":scheme".to_vec(), b"http".to_vec()),
            (b":path".to_vec(), target.into_bytes()),
        ];
        if let Some(a) = authority {
            fields.push((b":authority".to_vec(), a.into_bytes()));
        }
        let len = body.len();
        for (n, v) in fields_in.iter() {
            if matches!(
                n,
                "connection"
                    | "keep-alive"
                    | "transfer-encoding"
                    | "upgrade"
                    | "proxy-connection"
                    | "host"
                    | "content-length"
            ) {
                continue;
            }
            if n.is_empty() || !n.bytes().all(|b| is_tchar(b) && !b.is_ascii_uppercase()) {
                return Err(ClientError::BadRequest(format!(
                    "{n:?} is not a field name"
                )));
            }
            if n == "te" && v != b"trailers" {
                return Err(ClientError::BadRequest("te must be \"trailers\"".into()));
            }
            if !valid_field_value(v) {
                return Err(ClientError::BadRequest(format!(
                    "the value of {n} is not valid"
                )));
            }
            fields.push((n.as_bytes().to_vec(), v.to_vec()));
        }
        if let Some(n) = len.filter(|&n| n > 0) {
            fields.push((b"content-length".to_vec(), n.to_string().into_bytes()));
        }
        let shared = &self.conn.shared;
        let notify = &self.conn.notify;

        // Wait for a free stream.
        let mut refused = None;
        until(notify, || {
            let st = shared.borrow();
            if let Some(why) = &st.dead {
                refused = Some(ClientError::Closed(why.clone()));
                return true;
            }
            if st.goaway.is_some() || st.closing {
                refused = Some(ClientError::Reset(code::REFUSED_STREAM));
                return true;
            }
            if !st.settled {
                return false;
            }
            if st.next_id > 0x7fff_ffff {
                refused = Some(ClientError::Closed(
                    "the stream identifiers are used up".into(),
                ));
                return true;
            }
            (st.open_streams() as u64) < u64::from(st.peer_max_streams)
        })
        .await;
        if let Some(e) = refused {
            return Err(e);
        }

        let empty = len == Some(0);
        let id = {
            let mut st = shared.borrow_mut();
            let st = &mut *st;
            let id = st.next_id;
            st.next_id += 2;
            st.streams.insert(
                id,
                CStream {
                    head: None,
                    responded: false,
                    recv: VecDeque::new(),
                    recv_done: false,
                    recv_err: None,
                    trailers: None,
                    recv_window: st.local_initial,
                    received: 0,
                    content_length: None,
                    send_window: st.peer_initial,
                    sent_end: empty,
                    reset: false,
                },
            );
            let mut block = Vec::new();
            st.encoder.encode(
                fields.iter().map(|(n, v)| (n.as_slice(), v.as_slice())),
                &mut block,
            );
            let mut out = Vec::new();
            headers(&mut out, id, &block, empty, st.peer_max_frame);
            st.push(out);
            id
        };
        notify.notify();
        let mut guard = Guard {
            conn: Rc::clone(&self.conn),
            id,
            sender: None,
        };
        if !empty {
            let shared = Rc::clone(shared);
            let notify = Rc::clone(notify);
            guard.sender = Some(self.rt.spawn(async move {
                send_content(&shared, &notify, id, &mut body).await;
            }));
        }

        // Wait for the response's header section.
        let mut head = None;
        until(notify, || {
            let mut st = shared.borrow_mut();
            match st.streams.get_mut(&id) {
                None => {
                    head = Some(Err(ClientError::Closed("the stream is gone".into())));
                    true
                }
                Some(s) => match s.head.take() {
                    Some(h) => {
                        head = Some(h);
                        true
                    }
                    None => false,
                },
            }
        })
        .await;
        let (status, headers) = match head {
            Some(Ok(h)) => h,
            Some(Err(e)) => return Err(e),
            None => return Err(ClientError::Closed("the stream is gone".into())),
        };
        let content_length = headers
            .get_str("content-length")
            .and_then(|v| v.parse::<u64>().ok());
        if let Some(s) = shared.borrow_mut().streams.get_mut(&id) {
            s.content_length = content_length;
        }
        Ok(Response {
            status,
            headers,
            body: Body::stream(ResponseBody {
                guard,
                len: content_length,
                trailers: None,
            }),
        })
    }
}

/// Sends a request's content on stream `id` within the windows, then END_STREAM. A failure reading the content
/// resets the stream with CANCEL.
async fn send_content(shared: &Shared, notify: &Rc<Notify>, id: u32, body: &mut Body) {
    let gone = |st: &CState| {
        st.dead.is_some() || st.streams.get(&id).is_none_or(|s| s.reset || s.sent_end)
    };
    while let Some(piece) = body.chunk().await {
        let piece = match piece {
            Ok(p) => p,
            Err(_) => {
                let mut st = shared.borrow_mut();
                if !gone(&st) {
                    st.reset(id, code::CANCEL);
                }
                drop(st);
                notify.notify();
                return;
            }
        };
        let mut at = 0;
        while at < piece.len() {
            let mut n = 0;
            until(notify, || {
                let st = shared.borrow();
                if gone(&st) {
                    return true;
                }
                let Some(s) = st.streams.get(&id) else {
                    return true;
                };
                let avail = s
                    .send_window
                    .min(st.conn_send)
                    .min(st.peer_max_frame as i64);
                n = avail.max(0) as usize;
                n > 0 && st.out_bytes < OUT_CAP
            })
            .await;
            let mut st = shared.borrow_mut();
            if gone(&st) {
                return;
            }
            let take = n.min(piece.len() - at);
            let mut out = Vec::new();
            frame(&mut out, kind::DATA, 0, id, &piece[at..at + take]);
            st.conn_send -= take as i64;
            if let Some(s) = st.streams.get_mut(&id) {
                s.send_window -= take as i64;
            }
            st.push(out);
            drop(st);
            notify.notify();
            at += take;
        }
    }
    let mut st = shared.borrow_mut();
    if !gone(&st) {
        let mut out = Vec::new();
        frame(&mut out, kind::DATA, flag::END_STREAM, id, &[]);
        st.push(out);
        if let Some(s) = st.streams.get_mut(&id) {
            s.sent_end = true;
        }
    }
    drop(st);
    notify.notify();
}

/// Owns a stream: when it is dropped before both sides have ended, the stream is reset with CANCEL. It also keeps
/// the connection open while a response is read.
struct Guard {
    conn: Rc<Conn>,
    id: u32,
    sender: Option<JoinHandle<()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(t) = self.sender.take() {
            t.abort();
        }
        let mut guard = self.conn.shared.borrow_mut();
        let st = &mut *guard;
        if let Some(s) = st.streams.remove(&self.id) {
            if !(s.recv_done && s.sent_end) && !s.reset && st.dead.is_none() {
                st.control(|b| rst_stream(b, self.id, code::CANCEL));
            }
            // Content received but never read goes back to the connection window.
            let leftover: usize = s.recv.iter().map(Vec::len).sum();
            if st.dead.is_none() {
                st.credit_conn(leftover);
            }
        }
        drop(guard);
        self.conn.notify.notify();
    }
}

/// A response's content as it arrives on its stream.
struct ResponseBody {
    guard: Guard,
    len: Option<u64>,
    trailers: Option<Headers>,
}

impl BodySource for ResponseBody {
    fn next(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, BodyError>>> {
        Box::pin(async move {
            let shared = Rc::clone(&self.guard.conn.shared);
            let notify = Rc::clone(&self.guard.conn.notify);
            let id = self.guard.id;
            loop {
                {
                    let mut st = shared.borrow_mut();
                    let st = &mut *st;
                    let Some(s) = st.streams.get_mut(&id) else {
                        return Some(Err(BodyError::Incomplete));
                    };
                    if let Some(p) = s.recv.pop_front() {
                        let n = p.len();
                        if !s.recv_done && n > 0 {
                            s.recv_window += n as i64;
                            st.control(|b| window_update(b, id, n as u32));
                        }
                        st.credit_conn(n);
                        notify.notify();
                        return Some(Ok(p));
                    }
                    if let Some(e) = s.recv_err.take() {
                        return Some(Err(e));
                    }
                    if s.recv_done {
                        if s.reset {
                            return Some(Err(BodyError::Incomplete));
                        }
                        self.trailers = s.trailers.take();
                        return None;
                    }
                }
                notify.notified().await;
            }
        })
    }

    fn len(&self) -> Option<u64> {
        self.len
    }

    fn trailers(&mut self) -> Option<Headers> {
        self.trailers.take()
    }
}

/// A header block being received: HEADERS, then CONTINUATION frames (§6.10).
struct Block {
    stream: u32,
    end_stream: bool,
    buf: Vec<u8>,
}

/// Reads frames and applies them until the connection ends.
async fn read_loop<R: Runtime>(
    mut reader: Reader<R>,
    shared: Shared,
    notify: Rc<Notify>,
    limits: Limits,
) {
    let mut decoder = Decoder::new(limits.h2_header_table as usize);
    let mut block: Option<Block> = None;
    let mut seen_settings = false;
    let max = limits.h2_max_frame as usize;
    loop {
        let (h, p) = match reader.need(9).await {
            Err(_) => {
                shared.borrow_mut().die("the server closed the connection");
                notify.notify();
                return;
            }
            Ok(()) => {
                let h = FrameHeader::parse(reader.buffered()[..9].try_into().unwrap_or(&[0; 9]));
                if h.len > max {
                    fail_conn(
                        &shared,
                        &notify,
                        code::FRAME_SIZE_ERROR,
                        "a frame is too large",
                    );
                    return;
                }
                if reader.need(9 + h.len).await.is_err() {
                    shared.borrow_mut().die("the server closed the connection");
                    notify.notify();
                    return;
                }
                let p = reader.buffered()[9..9 + h.len].to_vec();
                reader.consume(9 + h.len);
                (h, p)
            }
        };
        let r = on_frame(
            &shared,
            &mut decoder,
            &mut block,
            &mut seen_settings,
            &limits,
            h,
            p,
        );
        notify.notify();
        if let Err((code, why)) = r {
            fail_conn(&shared, &notify, code, why);
            return;
        }
        if shared.borrow().dead.is_some() {
            return;
        }
    }
}

/// A connection error (§5.4.1): GOAWAY with `error`, then the connection closes.
fn fail_conn(shared: &Shared, notify: &Rc<Notify>, error: u32, why: &str) {
    let mut st = shared.borrow_mut();
    st.control(|b| goaway(b, 0, error, b""));
    st.closing = true;
    st.die(why);
    drop(st);
    notify.notify();
}

type FrameResult = Result<(), (u32, &'static str)>;

fn on_frame(
    shared: &Shared,
    decoder: &mut Decoder,
    block: &mut Option<Block>,
    seen_settings: &mut bool,
    limits: &Limits,
    h: FrameHeader,
    p: Vec<u8>,
) -> FrameResult {
    const PROTOCOL: u32 = code::PROTOCOL_ERROR;
    if !*seen_settings && h.kind != kind::SETTINGS {
        return Err((PROTOCOL, "the server's first frame is not SETTINGS"));
    }
    if let Some(b) = block.as_mut() {
        // §6.10: only CONTINUATION frames of the same stream may follow an unfinished header block.
        if h.kind != kind::CONTINUATION || h.stream != b.stream {
            return Err((PROTOCOL, "a header block was interrupted"));
        }
        b.buf.extend_from_slice(&p);
        if b.buf.len() > limits.h2_max_header_list as usize * 2 + 4096 {
            return Err((code::ENHANCE_YOUR_CALM, "a header block is too large"));
        }
        if h.flags & flag::END_HEADERS != 0 {
            let b = block.take().unwrap_or(Block {
                stream: 0,
                end_stream: false,
                buf: Vec::new(),
            });
            return on_block(shared, decoder, limits, b);
        }
        return Ok(());
    }
    match h.kind {
        kind::DATA => {
            if h.stream == 0 {
                return Err((PROTOCOL, "DATA on stream 0"));
            }
            let data = unpad(h.flags, &p).ok_or((PROTOCOL, "bad padding"))?;
            let mut st = shared.borrow_mut();
            let st = &mut *st;
            st.conn_recv -= p.len() as i64;
            if st.conn_recv < 0 {
                return Err((
                    code::FLOW_CONTROL_ERROR,
                    "the connection window was exceeded",
                ));
            }
            let end = h.flags & flag::END_STREAM != 0;
            let padding = p.len() - data.len();
            match st.streams.get_mut(&h.stream) {
                Some(s) if !s.recv_done => {
                    s.recv_window -= p.len() as i64;
                    if s.recv_window < 0 {
                        fail_stream(
                            s,
                            BodyError::Reset(code::FLOW_CONTROL_ERROR),
                            ClientError::Reset(code::FLOW_CONTROL_ERROR),
                        );
                        let id = h.stream;
                        st.control(|b| rst_stream(b, id, code::FLOW_CONTROL_ERROR));
                        st.credit_conn(p.len());
                        return Ok(());
                    }
                    if !s.responded {
                        // DATA before the response's headers: malformed (§8.1).
                        fail_stream(
                            s,
                            BodyError::Malformed("DATA before HEADERS".into()),
                            ClientError::Malformed("DATA before HEADERS".into()),
                        );
                        let id = h.stream;
                        st.control(|b| rst_stream(b, id, code::PROTOCOL_ERROR));
                        st.credit_conn(p.len());
                        return Ok(());
                    }
                    s.received += data.len() as u64;
                    if !data.is_empty() {
                        s.recv.push_back(data.to_vec());
                    }
                    if end {
                        s.recv_done = true;
                        if s.content_length.is_some_and(|cl| cl != s.received) {
                            s.recv_err = Some(BodyError::Malformed(
                                "the content does not match content-length".into(),
                            ));
                        }
                    }
                    // Padding is not content: give its octets back at once (§6.9.1).
                    if padding > 0 {
                        s.recv_window += padding as i64;
                        let id = h.stream;
                        if !end {
                            st.control(|b| window_update(b, id, padding as u32));
                        }
                        st.credit_conn(padding);
                    }
                }
                _ => {
                    // A stream this client has dropped or finished: its octets still count against the
                    // connection window, so they go straight back.
                    st.credit_conn(p.len());
                    if h.stream >= st.next_id {
                        return Err((PROTOCOL, "DATA on an idle stream"));
                    }
                }
            }
            Ok(())
        }
        kind::HEADERS => {
            if h.stream == 0 {
                return Err((PROTOCOL, "HEADERS on stream 0"));
            }
            let frag = unpad(h.flags, &p).ok_or((PROTOCOL, "bad padding"))?;
            let frag = if h.flags & flag::PRIORITY != 0 {
                frag.get(5..)
                    .ok_or((code::FRAME_SIZE_ERROR, "short HEADERS"))?
            } else {
                frag
            };
            let b = Block {
                stream: h.stream,
                end_stream: h.flags & flag::END_STREAM != 0,
                buf: frag.to_vec(),
            };
            if h.flags & flag::END_HEADERS != 0 {
                on_block(shared, decoder, limits, b)
            } else {
                *block = Some(b);
                Ok(())
            }
        }
        kind::PRIORITY => {
            if h.stream == 0 {
                return Err((PROTOCOL, "PRIORITY on stream 0"));
            }
            if p.len() != 5 {
                let id = h.stream;
                shared.borrow_mut().reset(id, code::FRAME_SIZE_ERROR);
            }
            Ok(())
        }
        kind::RST_STREAM => {
            if h.stream == 0 {
                return Err((PROTOCOL, "RST_STREAM on stream 0"));
            }
            if p.len() != 4 {
                return Err((code::FRAME_SIZE_ERROR, "RST_STREAM is not 4 octets"));
            }
            let error = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
            let mut st = shared.borrow_mut();
            if h.stream >= st.next_id {
                return Err((PROTOCOL, "RST_STREAM on an idle stream"));
            }
            if let Some(s) = st.streams.get_mut(&h.stream) {
                // A reset after the whole response arrived (for example NO_ERROR, §8.1) changes nothing read.
                if !s.recv_done {
                    fail_stream(s, BodyError::Reset(error), ClientError::Reset(error));
                }
                s.sent_end = true;
                s.reset = true;
            }
            Ok(())
        }
        kind::SETTINGS => {
            if h.stream != 0 {
                return Err((PROTOCOL, "SETTINGS on a stream"));
            }
            if h.flags & flag::ACK != 0 {
                if !p.is_empty() {
                    return Err((code::FRAME_SIZE_ERROR, "a SETTINGS ACK with a payload"));
                }
                return Ok(());
            }
            if !p.len().is_multiple_of(6) {
                return Err((
                    code::FRAME_SIZE_ERROR,
                    "SETTINGS is not a multiple of 6 octets",
                ));
            }
            *seen_settings = true;
            let mut st = shared.borrow_mut();
            let st = &mut *st;
            st.settled = true;
            for e in p.as_chunks::<6>().0 {
                let id = u16::from_be_bytes([e[0], e[1]]);
                let v = u32::from_be_bytes([e[2], e[3], e[4], e[5]]);
                match id {
                    setting::ENABLE_PUSH if v > 1 => {
                        return Err((PROTOCOL, "ENABLE_PUSH is not 0 or 1"));
                    }
                    setting::INITIAL_WINDOW_SIZE => {
                        if i64::from(v) > MAX_WINDOW {
                            return Err((
                                code::FLOW_CONTROL_ERROR,
                                "INITIAL_WINDOW_SIZE is too large",
                            ));
                        }
                        let delta = i64::from(v) - st.peer_initial;
                        st.peer_initial = i64::from(v);
                        for s in st.streams.values_mut() {
                            s.send_window += delta;
                            if s.send_window > MAX_WINDOW {
                                return Err((
                                    code::FLOW_CONTROL_ERROR,
                                    "a stream window overflowed",
                                ));
                            }
                        }
                    }
                    setting::MAX_FRAME_SIZE => {
                        if !(16_384..=16_777_215).contains(&v) {
                            return Err((PROTOCOL, "MAX_FRAME_SIZE is out of range"));
                        }
                        st.peer_max_frame = v as usize;
                    }
                    setting::MAX_CONCURRENT_STREAMS => st.peer_max_streams = v,
                    // The encoder never uses the dynamic table, so any table size suits it.
                    _ => {}
                }
            }
            st.control(|b| frame(b, kind::SETTINGS, flag::ACK, 0, &[]));
            Ok(())
        }
        kind::PUSH_PROMISE => Err((PROTOCOL, "PUSH_PROMISE although push is disabled")),
        kind::PING => {
            if h.stream != 0 {
                return Err((PROTOCOL, "PING on a stream"));
            }
            if p.len() != 8 {
                return Err((code::FRAME_SIZE_ERROR, "PING is not 8 octets"));
            }
            if h.flags & flag::ACK == 0 {
                shared
                    .borrow_mut()
                    .control(|b| frame(b, kind::PING, flag::ACK, 0, &p));
            }
            Ok(())
        }
        kind::GOAWAY => {
            if h.stream != 0 {
                return Err((PROTOCOL, "GOAWAY on a stream"));
            }
            if p.len() < 8 {
                return Err((code::FRAME_SIZE_ERROR, "GOAWAY is shorter than 8 octets"));
            }
            let last = u32::from_be_bytes([p[0], p[1], p[2], p[3]]) & 0x7fff_ffff;
            let mut st = shared.borrow_mut();
            st.goaway = Some(st.goaway.map_or(last, |g| g.min(last)));
            // §6.8: streams above `last` were not processed, so they are refused.
            for (&id, s) in st.streams.iter_mut() {
                if id > last {
                    fail_stream(
                        s,
                        BodyError::Reset(code::REFUSED_STREAM),
                        ClientError::Reset(code::REFUSED_STREAM),
                    );
                }
            }
            Ok(())
        }
        kind::WINDOW_UPDATE => {
            if p.len() != 4 {
                return Err((code::FRAME_SIZE_ERROR, "WINDOW_UPDATE is not 4 octets"));
            }
            let inc = i64::from(u32::from_be_bytes([p[0], p[1], p[2], p[3]]) & 0x7fff_ffff);
            let mut st = shared.borrow_mut();
            if h.stream == 0 {
                if inc == 0 {
                    return Err((PROTOCOL, "a WINDOW_UPDATE of 0"));
                }
                st.conn_send += inc;
                if st.conn_send > MAX_WINDOW {
                    return Err((code::FLOW_CONTROL_ERROR, "the connection window overflowed"));
                }
                return Ok(());
            }
            let id = h.stream;
            let mut bad = None;
            if let Some(s) = st.streams.get_mut(&id) {
                if inc == 0 {
                    bad = Some(PROTOCOL);
                } else {
                    s.send_window += inc;
                    if s.send_window > MAX_WINDOW {
                        bad = Some(code::FLOW_CONTROL_ERROR);
                    }
                }
            }
            if let Some(e) = bad {
                st.reset(id, e);
            }
            Ok(())
        }
        // §5.5: frames of unknown types are ignored. A CONTINUATION outside a header block is not.
        kind::CONTINUATION => Err((PROTOCOL, "CONTINUATION without HEADERS")),
        _ => Ok(()),
    }
}

/// Applies a complete header block: a response's header section, an informational (1xx) one, or its trailers.
fn on_block(shared: &Shared, decoder: &mut Decoder, limits: &Limits, b: Block) -> FrameResult {
    // The block is decoded even for a stream this client has dropped, to keep the HPACK state in step (§4.3).
    let decoded = decoder
        .decode(&b.buf, limits.h2_max_header_list as usize)
        .map_err(|_| (code::COMPRESSION_ERROR, "a header block does not decode"))?;
    let mut st = shared.borrow_mut();
    let st = &mut *st;
    let id = b.stream;
    if id >= st.next_id || id.is_multiple_of(2) {
        return Err((
            code::PROTOCOL_ERROR,
            "HEADERS on a stream this client did not open",
        ));
    }
    let Some(s) = st.streams.get_mut(&id) else {
        return Ok(());
    };
    if s.recv_done {
        if !s.reset {
            st.reset(id, code::STREAM_CLOSED);
        }
        return Ok(());
    }
    let malformed = |st: &mut CState, why: &str| {
        if let Some(s) = st.streams.get_mut(&id) {
            fail_stream(
                s,
                BodyError::Malformed(why.to_string()),
                ClientError::Malformed(why.to_string()),
            );
        }
        st.control(|bb| rst_stream(bb, id, code::PROTOCOL_ERROR));
    };
    if decoded.too_large {
        let why = format!(
            "the header list is larger than {} octets",
            limits.h2_max_header_list
        );
        malformed(st, &why);
        return Ok(());
    }
    if s.responded {
        // Trailers (§8.1): they end the stream and carry no pseudo-header fields.
        if !b.end_stream || decoded.fields.iter().any(|(n, _)| n.starts_with(b":")) {
            malformed(st, "the trailers are malformed");
            return Ok(());
        }
        let mut t = Headers::new();
        for (n, v) in decoded.fields {
            t.append(&String::from_utf8_lossy(&n), v);
        }
        s.trailers = Some(t);
        s.recv_done = true;
        if s.content_length.is_some_and(|cl| cl != s.received) {
            s.recv_err = Some(BodyError::Malformed(
                "the content does not match content-length".into(),
            ));
        }
        return Ok(());
    }
    // A response's header section (§8.3.2): `:status` first, then regular fields.
    let mut status = None;
    let mut fields = Headers::new();
    let mut regular = false;
    for (n, v) in decoded.fields {
        if n == b":status" {
            if regular || status.is_some() {
                malformed(st, "a misplaced or repeated :status");
                return Ok(());
            }
            let code = std::str::from_utf8(&v)
                .ok()
                .filter(|t| t.len() == 3 && t.bytes().all(|c| c.is_ascii_digit()))
                .and_then(|t| t.parse::<u16>().ok());
            match code {
                Some(c) if c >= 100 => status = Some(c),
                _ => {
                    malformed(st, "a :status that is not a 3-digit code");
                    return Ok(());
                }
            }
        } else if n.starts_with(b":") {
            malformed(st, "an unknown pseudo-header field");
            return Ok(());
        } else {
            regular = true;
            fields.append(&String::from_utf8_lossy(&n), v);
        }
    }
    let Some(status) = status else {
        malformed(st, "no :status");
        return Ok(());
    };
    if status < 200 {
        // An informational response (§8.1): another header section follows. It cannot end the stream.
        if b.end_stream {
            malformed(st, "an informational response ended the stream");
        }
        return Ok(());
    }
    let Some(s) = st.streams.get_mut(&id) else {
        return Ok(());
    };
    s.head = Some(Ok((status, fields)));
    s.responded = true;
    if b.end_stream {
        s.recv_done = true;
    }
    Ok(())
}
