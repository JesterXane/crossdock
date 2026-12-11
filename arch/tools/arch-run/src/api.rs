//! The run API, format 1 (wiki ARCH-Run-API-Format; JAM-727 decision 48): frames, messages, their canonical encoding
//! and every check a reader makes. Both the runner and its clients use this module, so a writer can never produce
//! bytes a reader refuses: [`encode`] decodes what it wrote and returns the reader's error, if any.

use arch_artifact::manifest::{arg_text_ok, component_ok, name_ok, release_ok};
use std::collections::BTreeSet;
use std::fmt;
use std::io::{self, Read};

pub const MAGIC: [u8; 4] = *b"CXRP";
pub const FORMAT: u16 = 1;
/// The smallest body: the 8-byte header.
pub const MIN_BODY: usize = 8;
/// The largest body, 4 MiB.
pub const MAX_BODY: usize = 4 << 20;
pub const MAX_GRACE_MS: u32 = 3_600_000;
pub const MAX_VOLUMES: usize = 64;
pub const MAX_SECRETS: usize = 256;
pub const MAX_SECRET_BYTES: usize = 1 << 20;
pub const MAX_STATUS: usize = 65_536;
pub const MAX_MESSAGE: usize = 1024;
/// The runner keeps this many events for `watch` (the page's Limits).
pub const EVENT_RING: usize = 4096;

/// A 16-byte instance ID chosen by the node agent (decision 47); never all zero.
pub type InstanceId = [u8; 16];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub host: String,
    pub mount: String,
    pub read_only: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Secret {
    pub name: String,
    pub value: Vec<u8>,
}

/// Never prints a secret's value (decision 17).
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Secret {{ name: {:?}, value: <{} bytes> }}",
            self.name,
            self.value.len()
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Start {
        id: InstanceId,
        unit: String,
        release: String,
        volumes: Vec<Volume>,
        secrets: Vec<Secret>,
    },
    Stop {
        id: InstanceId,
        grace_ms: u32,
    },
    Restart {
        id: InstanceId,
        grace_ms: u32,
    },
    /// `None` asks for every instance.
    Status(Option<InstanceId>),
    Watch {
        after: u64,
    },
    Remove {
        id: InstanceId,
    },
}

/// How an instance ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    None,
    Code(u8),
    Signal(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Starting = 1,
    Running = 2,
    Stopping = 3,
    Exited = 4,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Starting => "starting",
            State::Running => "running",
            State::Stopping => "stopping",
            State::Exited => "exited",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusEntry {
    pub id: InstanceId,
    pub unit: String,
    pub release: String,
    pub state: State,
    pub pid: u32,
    pub exit: Exit,
    pub restarts: u32,
    pub oom_kills: u64,
    pub memory_current: u64,
    pub cpu_usage_us: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Ok(InstanceId),
    Started {
        id: InstanceId,
        pid: u32,
        first_uid: u32,
        address: [u8; 4],
    },
    Status(Vec<StatusEntry>),
    Error {
        code: String,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    Started { pid: u32 },
    Exited(Exit),
    OomKilled { count: u64 },
    StartFailed { code: String, message: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub seq: u64,
    pub id: InstanceId,
    pub kind: EventKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Request(Request),
    Reply(Reply),
    Event(Event),
    Gap { oldest: u64 },
}

/// Which side sends a message: requests come from clients, everything else from the runner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Client,
    Runner,
}

/// A decoding error: one of the page's codes from `bad-frame` to `too-many`. Every one closes the connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    BadFrame(String),
    BadMagic,
    UnsupportedFormat(u16),
    ReservedNotZero,
    UnknownKind(u8),
    Truncated(&'static str),
    TrailingBytes(usize),
    BadText(&'static str),
    BadValue(&'static str),
    NotSorted(&'static str),
    TooMany(&'static str),
}

/// Every code a format 1 reader reports (the page's Errors table, the rows that close the connection).
pub const CODES: &[&str] = &[
    "bad-frame",
    "bad-magic",
    "unsupported-format",
    "reserved-not-zero",
    "unknown-kind",
    "truncated",
    "trailing-bytes",
    "bad-text",
    "bad-value",
    "not-sorted",
    "too-many",
];

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Error::BadFrame(_) => "bad-frame",
            Error::BadMagic => "bad-magic",
            Error::UnsupportedFormat(_) => "unsupported-format",
            Error::ReservedNotZero => "reserved-not-zero",
            Error::UnknownKind(_) => "unknown-kind",
            Error::Truncated(_) => "truncated",
            Error::TrailingBytes(_) => "trailing-bytes",
            Error::BadText(_) => "bad-text",
            Error::BadValue(_) => "bad-value",
            Error::NotSorted(_) => "not-sorted",
            Error::TooMany(_) => "too-many",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = self.code();
        match self {
            Error::BadFrame(why) => write!(f, "{code}: {why}"),
            Error::BadMagic => write!(f, "{code}: the body does not start with CXRP"),
            Error::UnsupportedFormat(v) => {
                write!(f, "{code}: format {v}; this reader reads format {FORMAT}")
            }
            Error::ReservedNotZero => write!(f, "{code}: the reserved byte is not 0"),
            Error::UnknownKind(k) => write!(f, "{code}: kind {k}"),
            Error::Truncated(field) => write!(f, "{code}: the body ends inside {field}"),
            Error::TrailingBytes(n) => write!(f, "{code}: {n} bytes after the last field"),
            Error::BadText(field) => write!(f, "{code}: {field}"),
            Error::BadValue(field) => write!(f, "{code}: {field}"),
            Error::NotSorted(field) => write!(f, "{code}: {field} is not strictly ascending"),
            Error::TooMany(field) => write!(f, "{code}: {field} is over its limit"),
        }
    }
}

impl std::error::Error for Error {}

// ---- frames ----

/// Reads one frame's body. `Ok(None)` when the peer closed the connection before the first byte of a frame; a close
/// anywhere inside a frame is `bad-frame`. The length is checked before the body is allocated.
pub fn read_frame(r: &mut impl Read) -> io::Result<Result<Option<Vec<u8>>, Error>> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match r.read(&mut len[got..]) {
            Ok(0) if got == 0 => return Ok(Ok(None)),
            Ok(0) => {
                return Ok(Err(Error::BadFrame(
                    "the connection closed inside the length".into(),
                )));
            }
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let n = u32::from_le_bytes(len) as usize;
    if !(MIN_BODY..=MAX_BODY).contains(&n) {
        return Ok(Err(Error::BadFrame(format!(
            "length {n} is outside {MIN_BODY} to {MAX_BODY}"
        ))));
    }
    let mut body = vec![0u8; n];
    match r.read_exact(&mut body) {
        Ok(()) => Ok(Ok(Some(body))),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(Err(Error::BadFrame(
            "the connection closed inside the body".into(),
        ))),
        Err(e) => Err(e),
    }
}

/// Decodes a whole frame held in memory (golden files and fuzzing): the length must match the bytes that follow.
pub fn decode_frame(bytes: &[u8], from: Option<Side>) -> Result<Message, Error> {
    let mut r = bytes;
    let body = match read_frame(&mut r) {
        Ok(Ok(Some(b))) => b,
        Ok(Ok(None)) => return Err(Error::BadFrame("no frame".into())),
        Ok(Err(e)) => return Err(e),
        Err(e) => return Err(Error::BadFrame(e.to_string())),
    };
    if !r.is_empty() {
        return Err(Error::TrailingBytes(r.len()));
    }
    decode(&body, from)
}

// ---- decoding ----

struct Cursor<'a> {
    b: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize, field: &'static str) -> Result<&'a [u8], Error> {
        if self.b.len() < n {
            return Err(Error::Truncated(field));
        }
        let (h, t) = self.b.split_at(n);
        self.b = t;
        Ok(h)
    }
    fn u8(&mut self, f: &'static str) -> Result<u8, Error> {
        Ok(self.take(1, f)?[0])
    }
    fn u16(&mut self, f: &'static str) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.take(2, f)?.try_into().unwrap()))
    }
    fn u32(&mut self, f: &'static str) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.take(4, f)?.try_into().unwrap()))
    }
    fn i32(&mut self, f: &'static str) -> Result<i32, Error> {
        Ok(i32::from_le_bytes(self.take(4, f)?.try_into().unwrap()))
    }
    fn u64(&mut self, f: &'static str) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.take(8, f)?.try_into().unwrap()))
    }
    fn id(&mut self) -> Result<InstanceId, Error> {
        let id: InstanceId = self.take(16, "instance ID")?.try_into().unwrap();
        if id == [0; 16] {
            return Err(Error::BadValue("instance ID is all zero"));
        }
        Ok(id)
    }
    fn text(&mut self, f: &'static str, ok: impl Fn(&str) -> bool) -> Result<String, Error> {
        let n = self.u16(f)? as usize;
        let raw = self.take(n, f)?;
        // Every character set is ASCII, so a valid UTF-8 check first loses nothing.
        let s = std::str::from_utf8(raw).map_err(|_| Error::BadText(f))?;
        if !ok(s) {
            return Err(Error::BadText(f));
        }
        Ok(s.to_string())
    }
    /// A count, refused as truncated if the remaining bytes can't hold `count` items of at least `min` bytes.
    fn count(&mut self, n: usize, max: usize, min: usize, f: &'static str) -> Result<usize, Error> {
        if n > max {
            return Err(Error::TooMany(f));
        }
        if n.saturating_mul(min) > self.b.len() {
            return Err(Error::Truncated(f));
        }
        Ok(n)
    }
}

fn unit_text(s: &str) -> bool {
    name_ok(s, 1, 63)
}

fn code_text(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
}

fn message_text(s: &str) -> bool {
    arg_text_ok(s, MAX_MESSAGE)
}

/// The page's "absolute path": `/` then components joined by single `/`, 2 to 4096 bytes.
pub fn absolute_path_ok(s: &str) -> bool {
    (2..=4096).contains(&s.len()) && s.starts_with('/') && s[1..].split('/').all(component_ok)
}

fn under(path: &str, root: &str) -> bool {
    path == root || (path.starts_with(root) && path.as_bytes()[root.len()] == b'/')
}

/// The run API's volume rules: sorted by mount path, none reserved, none inside another (wiki ARCH-Run-API-Format).
pub fn check_volumes(v: &[Volume]) -> Result<(), Error> {
    for w in v.windows(2) {
        if w[0].mount.as_bytes() >= w[1].mount.as_bytes() {
            return Err(Error::NotSorted("volumes"));
        }
    }
    let mounts: BTreeSet<&str> = v.iter().map(|x| x.mount.as_str()).collect();
    for x in v {
        if ["/proc", "/dev", "/sys", "/run/secrets"]
            .iter()
            .any(|r| under(&x.mount, r))
        {
            return Err(Error::BadValue("a volume's mount path is reserved"));
        }
        // Every proper ancestor of this mount path, checked against the set (a sorted neighbour check would miss
        // "/a" and "/a/b" with "/a-b" between them).
        let m = x.mount.as_str();
        for (i, b) in m.bytes().enumerate().skip(1) {
            if b == b'/' && mounts.contains(&m[..i]) {
                return Err(Error::BadValue(
                    "a volume's mount path is inside another volume's",
                ));
            }
        }
    }
    Ok(())
}

fn check_secrets(s: &[Secret]) -> Result<(), Error> {
    for w in s.windows(2) {
        if w[0].name.as_bytes() >= w[1].name.as_bytes() {
            return Err(Error::NotSorted("secrets"));
        }
    }
    if s.iter().map(|x| x.value.len()).sum::<usize>() > MAX_SECRET_BYTES {
        return Err(Error::TooMany("secret values"));
    }
    Ok(())
}

fn exit(c: &mut Cursor<'_>, allow_none: bool) -> Result<Exit, Error> {
    let kind = c.u8("exit")?;
    let value = c.i32("exit value")?;
    match (kind, value) {
        (0, 0) if allow_none => Ok(Exit::None),
        (1, 0..=255) => Ok(Exit::Code(value as u8)),
        (2, 1..=64) => Ok(Exit::Signal(value as u8)),
        _ => Err(Error::BadValue("exit")),
    }
}

fn grace(c: &mut Cursor<'_>) -> Result<u32, Error> {
    let g = c.u32("grace")?;
    if g > MAX_GRACE_MS {
        return Err(Error::BadValue("grace is over 3,600,000 ms"));
    }
    Ok(g)
}

/// Decodes one body. With `from` set, a kind from the other side is `unknown-kind`.
pub fn decode(body: &[u8], from: Option<Side>) -> Result<Message, Error> {
    let mut c = Cursor { b: body };
    if c.take(4, "magic")? != MAGIC {
        return Err(Error::BadMagic);
    }
    let format = c.u16("format")?;
    if format != FORMAT {
        return Err(Error::UnsupportedFormat(format));
    }
    let kind = c.u8("kind")?;
    let known = matches!(kind, 1..=6 | 128..=133);
    let side = if kind < 128 {
        Side::Client
    } else {
        Side::Runner
    };
    if !known || from.is_some_and(|f| f != side) {
        return Err(Error::UnknownKind(kind));
    }
    if c.u8("reserved")? != 0 {
        return Err(Error::ReservedNotZero);
    }
    let m = match kind {
        1 => {
            let id = c.id()?;
            let unit = c.text("unit", unit_text)?;
            let release = c.text("release", release_ok)?;
            let n = c.u16("volumes")? as usize;
            let n = c.count(n, MAX_VOLUMES, 9, "volumes")?;
            let mut volumes = Vec::with_capacity(n);
            for _ in 0..n {
                let host = c.text("volume host path", absolute_path_ok)?;
                let mount = c.text("volume mount path", absolute_path_ok)?;
                let read_only = match c.u8("volume read-only")? {
                    0 => false,
                    1 => true,
                    _ => return Err(Error::BadValue("volume read-only")),
                };
                volumes.push(Volume {
                    host,
                    mount,
                    read_only,
                });
            }
            check_volumes(&volumes)?;
            let n = c.u16("secrets")? as usize;
            let n = c.count(n, MAX_SECRETS, 7, "secrets")?;
            let mut secrets = Vec::with_capacity(n);
            let mut total = 0usize;
            for _ in 0..n {
                let name = c.text("secret name", component_ok)?;
                let len = c.u32("secret value")? as usize;
                total = total.saturating_add(len);
                if total > MAX_SECRET_BYTES {
                    return Err(Error::TooMany("secret values"));
                }
                let value = c.take(len, "secret value")?.to_vec();
                secrets.push(Secret { name, value });
            }
            check_secrets(&secrets)?;
            Message::Request(Request::Start {
                id,
                unit,
                release,
                volumes,
                secrets,
            })
        }
        2 => Message::Request(Request::Stop {
            id: c.id()?,
            grace_ms: grace(&mut c)?,
        }),
        3 => Message::Request(Request::Restart {
            id: c.id()?,
            grace_ms: grace(&mut c)?,
        }),
        4 => match c.u8("selector")? {
            0 => Message::Request(Request::Status(None)),
            1 => Message::Request(Request::Status(Some(c.id()?))),
            _ => return Err(Error::BadValue("selector")),
        },
        5 => Message::Request(Request::Watch {
            after: c.u64("after")?,
        }),
        6 => Message::Request(Request::Remove { id: c.id()? }),
        128 => Message::Reply(Reply::Ok(c.id()?)),
        129 => {
            let id = c.id()?;
            let pid = c.u32("pid")?;
            let first_uid = c.u32("first host user ID")?;
            let address = c.take(4, "address")?.try_into().unwrap();
            if pid == 0 {
                return Err(Error::BadValue("pid"));
            }
            Message::Reply(Reply::Started {
                id,
                pid,
                first_uid,
                address,
            })
        }
        130 => {
            let n = c.u32("status count")? as usize;
            let n = c.count(n, MAX_STATUS, 60, "status entries")?;
            let mut entries = Vec::with_capacity(n);
            for _ in 0..n {
                let id = c.id()?;
                let unit = c.text("unit", unit_text)?;
                let release = c.text("release", release_ok)?;
                let state = match c.u8("state")? {
                    1 => State::Starting,
                    2 => State::Running,
                    3 => State::Stopping,
                    4 => State::Exited,
                    _ => return Err(Error::BadValue("state")),
                };
                let pid = c.u32("pid")?;
                let exit = exit(&mut c, true)?;
                let exited = state == State::Exited;
                if (pid == 0) != exited || (exit == Exit::None) == exited {
                    return Err(Error::BadValue("pid and exit must match the state"));
                }
                entries.push(StatusEntry {
                    id,
                    unit,
                    release,
                    state,
                    pid,
                    exit,
                    restarts: c.u32("restarts")?,
                    oom_kills: c.u64("oom kills")?,
                    memory_current: c.u64("memory current")?,
                    cpu_usage_us: c.u64("cpu usage")?,
                });
            }
            for w in entries.windows(2) {
                if w[0].id >= w[1].id {
                    return Err(Error::NotSorted("status entries"));
                }
            }
            Message::Reply(Reply::Status(entries))
        }
        131 => Message::Reply(Reply::Error {
            code: c.text("error code", code_text)?,
            message: c.text("error message", message_text)?,
        }),
        132 => {
            let seq = c.u64("sequence")?;
            if seq == 0 {
                return Err(Error::BadValue("sequence"));
            }
            let id = c.id()?;
            let kind = match c.u8("event kind")? {
                1 => {
                    let pid = c.u32("pid")?;
                    if pid == 0 {
                        return Err(Error::BadValue("pid"));
                    }
                    EventKind::Started { pid }
                }
                2 => EventKind::Exited(exit(&mut c, false)?),
                3 => EventKind::OomKilled {
                    count: c.u64("oom kills")?,
                },
                4 => EventKind::StartFailed {
                    code: c.text("error code", code_text)?,
                    message: c.text("error message", message_text)?,
                },
                _ => return Err(Error::BadValue("event kind")),
            };
            Message::Event(Event { seq, id, kind })
        }
        133 => {
            let oldest = c.u64("oldest")?;
            if oldest == 0 {
                return Err(Error::BadValue("oldest"));
            }
            Message::Gap { oldest }
        }
        _ => unreachable!("known kinds are matched above"),
    };
    if !c.b.is_empty() {
        return Err(Error::TrailingBytes(c.b.len()));
    }
    Ok(m)
}

// ---- encoding ----

struct Out(Vec<u8>);

impl Out {
    fn text(&mut self, s: &str) {
        // Lengths over u16 are caught by the decode in `encode`: the truncated length makes the bytes disagree.
        self.0.extend_from_slice(&(s.len() as u16).to_le_bytes());
        self.0.extend_from_slice(s.as_bytes());
    }
    fn exit(&mut self, e: Exit) {
        let (k, v): (u8, i32) = match e {
            Exit::None => (0, 0),
            Exit::Code(c) => (1, c as i32),
            Exit::Signal(s) => (2, s as i32),
        };
        self.0.push(k);
        self.0.extend_from_slice(&v.to_le_bytes());
    }
}

fn kind_of(m: &Message) -> u8 {
    match m {
        Message::Request(Request::Start { .. }) => 1,
        Message::Request(Request::Stop { .. }) => 2,
        Message::Request(Request::Restart { .. }) => 3,
        Message::Request(Request::Status(_)) => 4,
        Message::Request(Request::Watch { .. }) => 5,
        Message::Request(Request::Remove { .. }) => 6,
        Message::Reply(Reply::Ok(_)) => 128,
        Message::Reply(Reply::Started { .. }) => 129,
        Message::Reply(Reply::Status(_)) => 130,
        Message::Reply(Reply::Error { .. }) => 131,
        Message::Event(_) => 132,
        Message::Gap { .. } => 133,
    }
}

/// The body of `m` with no checks. Only for building refused inputs in tests; use [`encode`].
pub fn encode_body_unchecked(m: &Message) -> Vec<u8> {
    let mut o = Out(Vec::with_capacity(64));
    o.0.extend_from_slice(&MAGIC);
    o.0.extend_from_slice(&FORMAT.to_le_bytes());
    o.0.push(kind_of(m));
    o.0.push(0);
    match m {
        Message::Request(r) => match r {
            Request::Start {
                id,
                unit,
                release,
                volumes,
                secrets,
            } => {
                o.0.extend_from_slice(id);
                o.text(unit);
                o.text(release);
                o.0.extend_from_slice(&(volumes.len() as u16).to_le_bytes());
                for v in volumes {
                    o.text(&v.host);
                    o.text(&v.mount);
                    o.0.push(v.read_only as u8);
                }
                o.0.extend_from_slice(&(secrets.len() as u16).to_le_bytes());
                for s in secrets {
                    o.text(&s.name);
                    o.0.extend_from_slice(&(s.value.len() as u32).to_le_bytes());
                    o.0.extend_from_slice(&s.value);
                }
            }
            Request::Stop { id, grace_ms } | Request::Restart { id, grace_ms } => {
                o.0.extend_from_slice(id);
                o.0.extend_from_slice(&grace_ms.to_le_bytes());
            }
            Request::Status(None) => o.0.push(0),
            Request::Status(Some(id)) => {
                o.0.push(1);
                o.0.extend_from_slice(id);
            }
            Request::Watch { after } => o.0.extend_from_slice(&after.to_le_bytes()),
            Request::Remove { id } => o.0.extend_from_slice(id),
        },
        Message::Reply(r) => match r {
            Reply::Ok(id) => o.0.extend_from_slice(id),
            Reply::Started {
                id,
                pid,
                first_uid,
                address,
            } => {
                o.0.extend_from_slice(id);
                o.0.extend_from_slice(&pid.to_le_bytes());
                o.0.extend_from_slice(&first_uid.to_le_bytes());
                o.0.extend_from_slice(address);
            }
            Reply::Status(entries) => {
                o.0.extend_from_slice(&(entries.len() as u32).to_le_bytes());
                for e in entries {
                    o.0.extend_from_slice(&e.id);
                    o.text(&e.unit);
                    o.text(&e.release);
                    o.0.push(e.state as u8);
                    o.0.extend_from_slice(&e.pid.to_le_bytes());
                    o.exit(e.exit);
                    o.0.extend_from_slice(&e.restarts.to_le_bytes());
                    o.0.extend_from_slice(&e.oom_kills.to_le_bytes());
                    o.0.extend_from_slice(&e.memory_current.to_le_bytes());
                    o.0.extend_from_slice(&e.cpu_usage_us.to_le_bytes());
                }
            }
            Reply::Error { code, message } => {
                o.text(code);
                o.text(message);
            }
        },
        Message::Event(e) => {
            o.0.extend_from_slice(&e.seq.to_le_bytes());
            o.0.extend_from_slice(&e.id);
            match &e.kind {
                EventKind::Started { pid } => {
                    o.0.push(1);
                    o.0.extend_from_slice(&pid.to_le_bytes());
                }
                EventKind::Exited(x) => {
                    o.0.push(2);
                    o.exit(*x);
                }
                EventKind::OomKilled { count } => {
                    o.0.push(3);
                    o.0.extend_from_slice(&count.to_le_bytes());
                }
                EventKind::StartFailed { code, message } => {
                    o.0.push(4);
                    o.text(code);
                    o.text(message);
                }
            }
        }
        Message::Gap { oldest } => o.0.extend_from_slice(&oldest.to_le_bytes()),
    }
    o.0
}

/// The whole frame of `m`, refused with the reader's error if a reader would refuse it or read something else.
pub fn encode(m: &Message) -> Result<Vec<u8>, Error> {
    let body = encode_body_unchecked(m);
    if body.len() > MAX_BODY {
        return Err(Error::BadFrame(format!(
            "the body would be {} bytes",
            body.len()
        )));
    }
    let back = decode(&body, None)?;
    if &back != m {
        // Only a text over 65,535 bytes or a count over its field's width gets here; both are over a limit.
        return Err(Error::TooMany("a text or count is over its field's width"));
    }
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

// ---- text model (golden files) ----

fn hex(b: &[u8]) -> String {
    arch_artifact::signed::hex(b)
}

fn exit_text(e: Exit) -> String {
    match e {
        Exit::None => "none".into(),
        Exit::Code(c) => format!("code {c}"),
        Exit::Signal(s) => format!("signal {s}"),
    }
}

/// The canonical text model of a message, one fact per line, for golden files. Secret values are printed as hex
/// here: golden files hold only test values.
pub fn canonical(m: &Message) -> String {
    let mut s = String::new();
    let mut line = |l: String| {
        s.push_str(&l);
        s.push('\n');
    };
    match m {
        Message::Request(r) => match r {
            Request::Start {
                id,
                unit,
                release,
                volumes,
                secrets,
            } => {
                line("start".into());
                line(format!("id {}", hex(id)));
                line(format!("unit {unit}"));
                line(format!("release {release}"));
                for v in volumes {
                    line(format!(
                        "volume {} {} {}",
                        v.host,
                        v.mount,
                        if v.read_only { "ro" } else { "rw" }
                    ));
                }
                for x in secrets {
                    line(format!("secret {} {}", x.name, hex(&x.value)));
                }
            }
            Request::Stop { id, grace_ms } => {
                line("stop".into());
                line(format!("id {}", hex(id)));
                line(format!("grace-ms {grace_ms}"));
            }
            Request::Restart { id, grace_ms } => {
                line("restart".into());
                line(format!("id {}", hex(id)));
                line(format!("grace-ms {grace_ms}"));
            }
            Request::Status(sel) => {
                line("status".into());
                match sel {
                    None => line("all".into()),
                    Some(id) => line(format!("id {}", hex(id))),
                }
            }
            Request::Watch { after } => {
                line("watch".into());
                line(format!("after {after}"));
            }
            Request::Remove { id } => {
                line("remove".into());
                line(format!("id {}", hex(id)));
            }
        },
        Message::Reply(r) => match r {
            Reply::Ok(id) => {
                line("ok".into());
                line(format!("id {}", hex(id)));
            }
            Reply::Started {
                id,
                pid,
                first_uid,
                address,
            } => {
                line("started".into());
                line(format!("id {}", hex(id)));
                line(format!("pid {pid}"));
                line(format!("first-uid {first_uid}"));
                line(format!(
                    "address {}.{}.{}.{}",
                    address[0], address[1], address[2], address[3]
                ));
            }
            Reply::Status(entries) => {
                line(format!("status {}", entries.len()));
                for e in entries {
                    line(format!(
                        "entry {} {} {} {} pid {} exit {} restarts {} oom-kills {} memory {} cpu-us {}",
                        hex(&e.id),
                        e.unit,
                        e.release,
                        e.state.as_str(),
                        e.pid,
                        exit_text(e.exit),
                        e.restarts,
                        e.oom_kills,
                        e.memory_current,
                        e.cpu_usage_us
                    ));
                }
            }
            Reply::Error { code, message } => {
                line("error".into());
                line(format!("code {code}"));
                line(format!("message {message}"));
            }
        },
        Message::Event(e) => {
            line("event".into());
            line(format!("seq {}", e.seq));
            line(format!("id {}", hex(&e.id)));
            match &e.kind {
                EventKind::Started { pid } => line(format!("started pid {pid}")),
                EventKind::Exited(x) => line(format!("exited {}", exit_text(*x))),
                EventKind::OomKilled { count } => line(format!("oom-killed {count}")),
                EventKind::StartFailed { code, message } => {
                    line(format!("start-failed {code}"));
                    line(format!("message {message}"));
                }
            }
        }
        Message::Gap { oldest } => {
            line("gap".into());
            line(format!("oldest {oldest}"));
        }
    }
    s
}
