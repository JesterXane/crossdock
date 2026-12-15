//! Streamed message content (wiki ARCH-Chassis-HTTP-Format, "Bodies are streamed"; decision 18), which may end with
//! trailer fields (JAM-674 decision 39).

use crate::Headers;
use crate::local::{LocalBoxFuture, Notify};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;

/// Why reading content failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyError {
    /// More content than the body limit (413, `chassis-payload-too-large`).
    TooLarge { limit: u64 },
    /// The content's framing was invalid, for example a malformed chunk (400).
    Malformed(String),
    /// The peer closed the connection before the content ended.
    Incomplete,
    /// The peer reset the stream (HTTP/2 RST_STREAM) with this error code before the content ended.
    Reset(u32),
}

impl fmt::Display for BodyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BodyError::TooLarge { limit } => write!(f, "the content is larger than {limit} bytes"),
            BodyError::Malformed(m) => write!(f, "malformed content: {m}"),
            BodyError::Incomplete => f.write_str("the content ended early"),
            BodyError::Reset(code) => write!(f, "the stream was reset with error code {code}"),
        }
    }
}

impl std::error::Error for BodyError {}

/// A source of content pieces. `next` returns `None` at the end.
pub trait BodySource {
    fn next(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, BodyError>>>;

    /// The content's total length, if known before it is read.
    fn len(&self) -> Option<u64> {
        None
    }

    /// Whether the content is known to be empty.
    fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }

    /// The trailer fields that ended the content, once `next` has returned `None`. Called at most once.
    fn trailers(&mut self) -> Option<Headers> {
        None
    }
}

enum Inner {
    Empty,
    Full(Option<Vec<u8>>, u64),
    Stream(Box<dyn BodySource>),
}

/// Request or response content: empty, a whole buffer, or a stream, optionally ended by trailer fields. HTTP/2 sends
/// and receives trailers; HTTP/1.1 responses drop them.
pub struct Body {
    inner: Inner,
    /// The trailers of an empty or whole body, and those a stream gave at its end.
    trailers: Option<Headers>,
    /// Whether the content has been read to its end.
    ended: bool,
}

impl Default for Body {
    fn default() -> Body {
        Body::empty()
    }
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.inner {
            Inner::Empty => f.write_str("Body::Empty"),
            Inner::Full(_, n) => write!(f, "Body::Full({n} bytes)"),
            Inner::Stream(_) => f.write_str("Body::Stream"),
        }
    }
}

impl From<Vec<u8>> for Body {
    fn from(v: Vec<u8>) -> Body {
        Body::full(v)
    }
}

impl From<&str> for Body {
    fn from(s: &str) -> Body {
        Body::full(s.as_bytes().to_vec())
    }
}

impl From<String> for Body {
    fn from(s: String) -> Body {
        Body::full(s.into_bytes())
    }
}

impl Body {
    pub fn empty() -> Body {
        Body {
            inner: Inner::Empty,
            trailers: None,
            ended: false,
        }
    }

    pub fn full(bytes: Vec<u8>) -> Body {
        let n = bytes.len() as u64;
        if n == 0 {
            return Body::empty();
        }
        Body {
            inner: Inner::Full(Some(bytes), n),
            trailers: None,
            ended: false,
        }
    }

    pub fn stream(source: impl BodySource + 'static) -> Body {
        Body {
            inner: Inner::Stream(Box::new(source)),
            trailers: None,
            ended: false,
        }
    }

    /// This empty or whole body, ended by `trailers`. A streamed body gives its trailers through its source
    /// ([`BodySender::finish`]), so they are ignored here.
    pub fn with_trailers(mut self, trailers: Headers) -> Body {
        if !self.is_stream() {
            self.trailers = Some(trailers);
        }
        self
    }

    /// Whether the body is known, before it is read, to end with trailers: an empty or whole body given some with
    /// [`Body::with_trailers`]. A stream may end with trailers too, which is known only at its end.
    pub fn has_trailers(&self) -> bool {
        self.trailers.is_some() && !self.ended
    }

    /// A streamed body fed through a [`BodySender`]. The channel holds one piece: `send` waits until the reader
    /// has taken the previous one, so a slow reader slows the writer.
    pub fn channel() -> (BodySender, Body) {
        let shared = Rc::new(Channel {
            state: RefCell::new(ChannelState {
                queue: VecDeque::new(),
                closed: false,
                error: None,
                trailers: None,
                receiver_gone: false,
            }),
            notify: Notify::new(),
        });
        (
            BodySender {
                shared: Rc::clone(&shared),
            },
            Body::stream(ChannelReceiver { shared }),
        )
    }

    /// The content's length, if known: 0 for empty, the buffer's length, or the stream's declared length.
    pub fn len(&self) -> Option<u64> {
        match &self.inner {
            Inner::Empty => Some(0),
            Inner::Full(_, n) => Some(*n),
            Inner::Stream(s) => s.len(),
        }
    }

    /// Whether this body is known to be empty.
    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }

    /// Whether the content is streamed (its pieces arrive over time) rather than held whole.
    pub fn is_stream(&self) -> bool {
        matches!(self.inner, Inner::Stream(_))
    }

    /// The next piece of content, or `None` at the end.
    pub async fn chunk(&mut self) -> Option<Result<Vec<u8>, BodyError>> {
        if self.ended {
            return None;
        }
        let next = match &mut self.inner {
            Inner::Empty => None,
            Inner::Full(b, _) => b.take().map(Ok),
            Inner::Stream(s) => {
                let next = s.next().await;
                if next.is_none() {
                    self.trailers = s.trailers();
                }
                next
            }
        };
        if next.is_none() {
            self.ended = true;
        }
        next
    }

    /// The trailer fields that ended the content, once [`Body::chunk`] has returned `None` (or [`Body::bytes`] has
    /// read it all). `None` before the end, after a failure, or when the content had none. Taking them leaves none.
    pub fn trailers(&mut self) -> Option<Headers> {
        if self.ended {
            self.trailers.take()
        } else {
            None
        }
    }

    /// Reads all the content, failing with [`BodyError::TooLarge`] past `limit` bytes.
    pub async fn bytes(&mut self, limit: u64) -> Result<Vec<u8>, BodyError> {
        if self.len().is_some_and(|n| n > limit) {
            return Err(BodyError::TooLarge { limit });
        }
        let mut out = Vec::new();
        while let Some(piece) = self.chunk().await {
            let piece = piece?;
            if out.len() as u64 + piece.len() as u64 > limit {
                return Err(BodyError::TooLarge { limit });
            }
            out.extend_from_slice(&piece);
        }
        Ok(out)
    }
}

struct ChannelState {
    queue: VecDeque<Result<Vec<u8>, BodyError>>,
    closed: bool,
    error: Option<BodyError>,
    trailers: Option<Headers>,
    receiver_gone: bool,
}

struct Channel {
    state: RefCell<ChannelState>,
    notify: Rc<Notify>,
}

/// The writing half of [`Body::channel`]. Dropping it ends the content; [`BodySender::finish`] ends it with trailer
/// fields and [`BodySender::fail`] with an error.
pub struct BodySender {
    shared: Rc<Channel>,
}

/// The reader of a [`Body::channel`] has gone (the response was abandoned).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiverGone;

impl BodySender {
    /// Sends one piece, waiting until the reader has taken the previous one.
    pub async fn send(&self, piece: Vec<u8>) -> Result<(), ReceiverGone> {
        loop {
            {
                let mut s = self.shared.state.borrow_mut();
                if s.receiver_gone {
                    return Err(ReceiverGone);
                }
                if s.queue.is_empty() {
                    s.queue.push_back(Ok(piece));
                    drop(s);
                    self.shared.notify.notify();
                    return Ok(());
                }
            }
            self.shared.notify.notified().await;
        }
    }

    /// Ends the content with trailer fields: the reader gets them after the pieces already sent.
    pub fn finish(self, trailers: Headers) {
        self.shared.state.borrow_mut().trailers = Some(trailers);
    }

    /// Whether the reader has gone, so nothing sent would be read.
    pub fn is_closed(&self) -> bool {
        self.shared.state.borrow().receiver_gone
    }

    /// Ends the content with an error: the reader gets it after the pieces already sent.
    pub fn fail(self, error: BodyError) {
        self.shared.state.borrow_mut().error = Some(error);
    }
}

impl Drop for BodySender {
    fn drop(&mut self) {
        self.shared.state.borrow_mut().closed = true;
        self.shared.notify.notify();
    }
}

struct ChannelReceiver {
    shared: Rc<Channel>,
}

impl Drop for ChannelReceiver {
    fn drop(&mut self) {
        self.shared.state.borrow_mut().receiver_gone = true;
        self.shared.notify.notify();
    }
}

impl BodySource for ChannelReceiver {
    fn next(&mut self) -> LocalBoxFuture<'_, Option<Result<Vec<u8>, BodyError>>> {
        Box::pin(async move {
            loop {
                {
                    let mut s = self.shared.state.borrow_mut();
                    if let Some(p) = s.queue.pop_front() {
                        drop(s);
                        self.shared.notify.notify();
                        return Some(p);
                    }
                    if s.closed {
                        return s.error.take().map(Err);
                    }
                }
                self.shared.notify.notified().await;
            }
        })
    }

    fn trailers(&mut self) -> Option<Headers> {
        let mut s = self.shared.state.borrow_mut();
        if s.error.is_some() {
            return None;
        }
        s.trailers.take()
    }
}
