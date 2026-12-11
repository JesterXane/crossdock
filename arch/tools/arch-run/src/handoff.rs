//! What the runner tells an instance's init stage (fd 3, JAM-727 decisions 43 and 44) and what init tells the runner
//! back (fd 4, decision 64).
//!
//! Neither is a rule 14 format: both ends are the same `arch-run` binary, started from the same file, and nothing is
//! stored or sent off the machine. So there is no version, wiki page or golden file. The encodings are still exact:
//! a decoder refuses truncated input, trailing bytes and out-of-range values, and the tests round-trip every field.

use crate::api::{Exit, Secret, Volume};
use std::fmt;

/// One classic BPF instruction (`struct sock_filter`), as the runner compiled it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

/// The instance's network inside its namespace (decision 65). `None` for an instance with no network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Net {
    /// The inner end of the veth pair, already moved into the namespace.
    pub interface: String,
    pub address: [u8; 4],
    pub prefix: u8,
    pub gateway: [u8; 4],
}

/// Everything init needs, sent once on fd 3 after the uid and gid maps are written and init is in its cgroup.
#[derive(Clone, PartialEq, Eq)]
pub struct Handoff {
    /// Set as the host name (decision 54).
    pub hostname: String,
    /// The host directory built from store links that becomes `/`.
    pub root: String,
    pub volumes: Vec<Volume>,
    pub secrets: Vec<Secret>,
    /// The entry's path inside the root, without the leading `/`.
    pub entry: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// The user and group the entry runs as inside the namespace (decision 52).
    pub uid: u32,
    pub gid: u32,
    pub net: Option<Net>,
    pub seccomp: Vec<Insn>,
    /// `arch-run record` (decisions 99 and 104): the entry installs `seccomp` as a user-notification filter with a
    /// listener, which the recorder copies with `pidfd_getfd`, instead of as the enforcing filter.
    pub record: bool,
    /// The run log's size cap (`--log-max-bytes`): init writes the log (decision 80).
    pub log_max_bytes: u64,
}

/// Secrets' values never appear (decision 17): [`Secret`]'s own `Debug` hides them.
impl fmt::Debug for Handoff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handoff")
            .field("hostname", &self.hostname)
            .field("root", &self.root)
            .field("volumes", &self.volumes)
            .field("secrets", &self.secrets)
            .field("entry", &self.entry)
            .field("args", &self.args)
            .field("env", &self.env)
            .field("uid", &self.uid)
            .field("gid", &self.gid)
            .field("net", &self.net)
            .field(
                "seccomp",
                &format_args!("<{} instructions>", self.seccomp.len()),
            )
            .field("record", &self.record)
            .field("log_max_bytes", &self.log_max_bytes)
            .finish()
    }
}

/// The largest handoff a decoder accepts: the run API's 4 MiB frame bounds everything in it.
pub const MAX_HANDOFF: usize = 8 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError(pub &'static str);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "handoff: {}", self.0)
    }
}

impl std::error::Error for DecodeError {}

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError("truncated"));
        }
        let (h, t) = self.0.split_at(n);
        self.0 = t;
        Ok(h)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> Result<&'a [u8], DecodeError> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn str(&mut self) -> Result<String, DecodeError> {
        std::str::from_utf8(self.bytes()?)
            .map(str::to_string)
            .map_err(|_| DecodeError("text is not UTF-8"))
    }
    /// A count, refused if the rest of the input could not hold `count` items of at least `min` bytes each.
    fn count(&mut self, min: usize) -> Result<usize, DecodeError> {
        let n = self.u32()? as usize;
        if n.saturating_mul(min) > self.0.len() {
            return Err(DecodeError("count larger than the input"));
        }
        Ok(n)
    }
    fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError("flag is not 0 or 1")),
        }
    }
}

impl Handoff {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        w.str(&self.hostname);
        w.str(&self.root);
        w.u32(self.volumes.len() as u32);
        for v in &self.volumes {
            w.str(&v.host);
            w.str(&v.mount);
            w.u8(v.read_only as u8);
        }
        w.u32(self.secrets.len() as u32);
        for s in &self.secrets {
            w.str(&s.name);
            w.bytes(&s.value);
        }
        w.str(&self.entry);
        w.u32(self.args.len() as u32);
        for a in &self.args {
            w.str(a);
        }
        w.u32(self.env.len() as u32);
        for (k, v) in &self.env {
            w.str(k);
            w.str(v);
        }
        w.u32(self.uid);
        w.u32(self.gid);
        match &self.net {
            None => w.u8(0),
            Some(n) => {
                w.u8(1);
                w.str(&n.interface);
                w.0.extend_from_slice(&n.address);
                w.u8(n.prefix);
                w.0.extend_from_slice(&n.gateway);
            }
        }
        w.u32(self.seccomp.len() as u32);
        for i in &self.seccomp {
            w.u16(i.code);
            w.u8(i.jt);
            w.u8(i.jf);
            w.u32(i.k);
        }
        w.u8(self.record as u8);
        w.u64(self.log_max_bytes);
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Handoff, DecodeError> {
        if b.len() > MAX_HANDOFF {
            return Err(DecodeError("larger than 8 MiB"));
        }
        let mut r = R(b);
        let hostname = r.str()?;
        let root = r.str()?;
        let mut volumes = Vec::new();
        for _ in 0..r.count(9)? {
            volumes.push(Volume {
                host: r.str()?,
                mount: r.str()?,
                read_only: r.bool()?,
            });
        }
        let mut secrets = Vec::new();
        for _ in 0..r.count(8)? {
            secrets.push(Secret {
                name: r.str()?,
                value: r.bytes()?.to_vec(),
            });
        }
        let entry = r.str()?;
        let mut args = Vec::new();
        for _ in 0..r.count(4)? {
            args.push(r.str()?);
        }
        let mut env = Vec::new();
        for _ in 0..r.count(8)? {
            env.push((r.str()?, r.str()?));
        }
        let uid = r.u32()?;
        let gid = r.u32()?;
        let net = match r.u8()? {
            0 => None,
            1 => {
                let interface = r.str()?;
                let address = r.take(4)?.try_into().unwrap();
                let prefix = r.u8()?;
                if prefix > 32 {
                    return Err(DecodeError("prefix over 32"));
                }
                let gateway = r.take(4)?.try_into().unwrap();
                Some(Net {
                    interface,
                    address,
                    prefix,
                    gateway,
                })
            }
            _ => return Err(DecodeError("network tag is not 0 or 1")),
        };
        let n = r.count(8)?;
        let mut seccomp = Vec::with_capacity(n);
        for _ in 0..n {
            seccomp.push(Insn {
                code: r.u16()?,
                jt: r.u8()?,
                jf: r.u8()?,
                k: r.u32()?,
            });
        }
        let record = r.bool()?;
        let log_max_bytes = r.u64()?;
        if !r.0.is_empty() {
            return Err(DecodeError("trailing bytes"));
        }
        Ok(Handoff {
            hostname,
            root,
            volumes,
            secrets,
            entry,
            args,
            env,
            uid,
            gid,
            net,
            seccomp,
            record,
            log_max_bytes,
        })
    }
}

/// What init writes on fd 4 (decision 64). Each record is written with one `write` of under 4,096 bytes
/// (`PIPE_BUF`), so records from init and from the entry's child before exec never interleave (`man 7 pipe`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Setting up the instance failed before the entry ran; the text says which step and why.
    SetupFailed(String),
    /// Init forked the entry and now waits on fd 6 for the runner's go-ahead before it reaps anything (decision
    /// 105). Until then the entry, even one that has already ended, stays init's child, so the runner reads its host
    /// pid from `/proc/<init>/task/<init>/children` without a race.
    EntryStarted,
    /// The entry ended.
    Exited(Exit),
}

/// The longest setup-failure text; longer text is cut at a character boundary.
pub const MAX_STATUS_TEXT: usize = 3_000;

impl Status {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        match self {
            Status::SetupFailed(t) => {
                let mut end = t.len().min(MAX_STATUS_TEXT);
                while !t.is_char_boundary(end) {
                    end -= 1;
                }
                w.u8(1);
                w.u16(end as u16);
                w.0.extend_from_slice(&t.as_bytes()[..end]);
            }
            Status::EntryStarted => w.u8(3),
            Status::Exited(e) => {
                w.u8(2);
                match e {
                    Exit::Code(c) => {
                        w.u8(1);
                        w.u8(*c);
                    }
                    Exit::Signal(s) => {
                        w.u8(2);
                        w.u8(*s);
                    }
                    Exit::None => panic!("an exit status needs a code or a signal"),
                }
            }
        }
        w.0
    }

    /// Decodes every record in what was read from fd 4 before it reached end of file.
    pub fn decode_all(b: &[u8]) -> Result<Vec<Status>, DecodeError> {
        let mut r = R(b);
        let mut out = Vec::new();
        while !r.0.is_empty() {
            out.push(Self::decode_one(&mut r)?);
        }
        Ok(out)
    }

    /// Decodes the first record of `b`, for a reader that has not reached end of file: `None` while `b` holds only
    /// part of a record, else the record and its length in bytes.
    pub fn decode_next(b: &[u8]) -> Result<Option<(Status, usize)>, DecodeError> {
        let mut r = R(b);
        match Self::decode_one(&mut r) {
            Ok(s) => Ok(Some((s, b.len() - r.0.len()))),
            Err(DecodeError("truncated")) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn decode_one(r: &mut R<'_>) -> Result<Status, DecodeError> {
        Ok(match r.u8()? {
            1 => {
                let n = r.u16()? as usize;
                if n > MAX_STATUS_TEXT {
                    return Err(DecodeError("status text over the limit"));
                }
                let t = std::str::from_utf8(r.take(n)?)
                    .map_err(|_| DecodeError("status text is not UTF-8"))?;
                Status::SetupFailed(t.to_string())
            }
            2 => {
                let (kind, v) = (r.u8()?, r.u8()?);
                Status::Exited(match (kind, v) {
                    (1, c) => Exit::Code(c),
                    (2, s @ 1..=64) => Exit::Signal(s),
                    _ => return Err(DecodeError("bad exit")),
                })
            }
            3 => Status::EntryStarted,
            _ => return Err(DecodeError("unknown status record")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Handoff {
        Handoff {
            hostname: "orders".into(),
            root: "/var/lib/arch-run/roots/ab/rootfs".into(),
            volumes: vec![
                Volume {
                    host: "/srv/orders".into(),
                    mount: "/data".into(),
                    read_only: false,
                },
                Volume {
                    host: "/srv/ref".into(),
                    mount: "/ref".into(),
                    read_only: true,
                },
            ],
            secrets: vec![Secret {
                name: "db-password".into(),
                value: b"hunter2\x00\xff".to_vec(),
            }],
            entry: "bin/orders".into(),
            args: vec!["--port".into(), "8080".into(), String::new()],
            env: vec![("A".into(), "1".into()), ("EMPTY".into(), String::new())],
            uid: 1000,
            gid: 1000,
            net: Some(Net {
                interface: "eth0".into(),
                address: [10, 200, 0, 2],
                prefix: 24,
                gateway: [10, 200, 0, 1],
            }),
            seccomp: vec![
                Insn {
                    code: 0x20,
                    jt: 0,
                    jf: 0,
                    k: 4,
                },
                Insn {
                    code: 0x06,
                    jt: 1,
                    jf: 2,
                    k: 0x7fff_0000,
                },
            ],
            record: false,
            log_max_bytes: 1 << 30,
        }
    }

    #[test]
    fn a_handoff_round_trips() {
        let h = sample();
        assert_eq!(Handoff::decode(&h.encode()).unwrap(), h);
        let mut bare = sample();
        bare.net = None;
        bare.volumes.clear();
        bare.secrets.clear();
        bare.seccomp.clear();
        assert_eq!(Handoff::decode(&bare.encode()).unwrap(), bare);
        let mut recording = sample();
        recording.record = true;
        assert_eq!(Handoff::decode(&recording.encode()).unwrap(), recording);
    }

    #[test]
    fn the_record_flag_is_only_0_or_1() {
        let mut b = sample().encode();
        // The flag is the byte before the 8-byte log cap.
        let at = b.len() - 9;
        assert_eq!(b[at], 0);
        b[at] = 2;
        assert_eq!(
            Handoff::decode(&b).unwrap_err(),
            DecodeError("flag is not 0 or 1")
        );
    }

    #[test]
    fn truncated_and_trailing_input_is_refused() {
        let b = sample().encode();
        for n in 0..b.len() {
            assert!(
                Handoff::decode(&b[..n]).is_err(),
                "prefix of {n} bytes decoded"
            );
        }
        let mut t = b.clone();
        t.push(0);
        assert_eq!(
            Handoff::decode(&t).unwrap_err(),
            DecodeError("trailing bytes")
        );
    }

    #[test]
    fn a_huge_count_is_refused_before_allocating() {
        let mut w = W(Vec::new());
        w.str("h");
        w.str("/r");
        w.u32(u32::MAX);
        assert_eq!(
            Handoff::decode(&w.0).unwrap_err(),
            DecodeError("count larger than the input")
        );
    }

    #[test]
    fn secret_values_never_appear_in_debug_output() {
        let d = format!("{:?}", sample());
        assert!(!d.contains("hunter2"), "{d}");
        assert!(d.contains("db-password"));
    }

    #[test]
    fn status_records_round_trip_and_cut_long_text() {
        let all = vec![
            Status::SetupFailed("mount /proc: Operation not permitted".into()),
            Status::Exited(Exit::Code(0)),
            Status::Exited(Exit::Code(255)),
            Status::Exited(Exit::Signal(9)),
            Status::EntryStarted,
        ];
        let bytes: Vec<u8> = all.iter().flat_map(Status::encode).collect();
        assert_eq!(Status::decode_all(&bytes).unwrap(), all);
        let long = "é".repeat(MAX_STATUS_TEXT);
        let enc = Status::SetupFailed(long).encode();
        assert!(enc.len() < 4096);
        match &Status::decode_all(&enc).unwrap()[0] {
            Status::SetupFailed(t) => assert_eq!(t.len(), MAX_STATUS_TEXT),
            other => panic!("{other:?}"),
        }
        assert!(Status::decode_all(&[2, 2, 0]).is_err());
        assert!(Status::decode_all(&[9]).is_err());
        // A reader that has not reached end of file waits for the rest of a record.
        let enc = Status::SetupFailed("abc".into()).encode();
        assert_eq!(Status::decode_next(&enc[..4]).unwrap(), None);
        let mut two = enc.clone();
        two.extend(Status::EntryStarted.encode());
        assert_eq!(
            Status::decode_next(&two).unwrap(),
            Some((Status::SetupFailed("abc".into()), enc.len()))
        );
        assert_eq!(
            Status::decode_next(&two[enc.len()..]).unwrap(),
            Some((Status::EntryStarted, 1))
        );
        assert!(Status::decode_next(&[9]).is_err());
        assert!(Status::decode_all(&[1, 5, 0, b'a']).is_err());
    }
}
