//! The manifest of an artifact, format 1 (wiki ARCH-Artifact-Format, "Manifest"): the model, its canonical encoder and
//! its strict decoder.
//!
//! The decoder reads untrusted bytes (rule 19): every length is checked against what is left before anything is
//! allocated, every field is checked against the page's rules, and the result is re-encoded and compared with the
//! input, so only the one canonical encoding of a manifest is accepted.

use std::fmt;

/// The manifest's magic, field 1.
pub const MAGIC: [u8; 4] = *b"CXAM";
/// The only format this code reads and writes.
pub const FORMAT: u16 = 1;

/// Which seccomp allow-list the runner applies (field 6; ARCH 59 decision 15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runtime {
    /// A self-contained .NET app (`1`).
    DotnetSelfContained,
    /// A static native binary, Rust or musl (`2`).
    StaticNative,
}

/// A network protocol of a declared port (field 16).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Protocol {
    /// `1`.
    Tcp,
    /// `2`.
    Udp,
}

/// Resource limits, fields 10 to 15. They become cgroup v2 settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resources {
    pub cpu_weight: u16,
    /// Microseconds per period; 0 means no quota.
    pub cpu_quota_us: u32,
    pub cpu_period_us: u32,
    pub memory_max: u64,
    pub io_weight: u16,
    pub pids_max: u32,
}

/// A file of the artifact (wiki section "Files").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    /// Whether the mode is `0o555` rather than `0o444`.
    pub executable: bool,
    pub size: u64,
    pub sha512: [u8; 64],
}

/// An extra system call the unit may make beyond its runtime's allow-list, and why (field 18).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraSyscall {
    pub name: String,
    pub reason: String,
}

/// A decoded manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub unit: String,
    pub release: String,
    pub runtime: Runtime,
    pub entry: String,
    pub args: Vec<String>,
    /// Name and value pairs, names strictly ascending.
    pub env: Vec<(String, String)>,
    pub resources: Resources,
    /// Strictly ascending.
    pub ports: Vec<(Protocol, u16)>,
    pub identity: String,
    pub extra_syscalls: Vec<ExtraSyscall>,
    /// Paths strictly ascending.
    pub files: Vec<FileEntry>,
}

/// Why bytes are not a valid format 1 manifest. Each variant is a stable error code (see [`Error::code`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The input ends inside a field.
    Truncated {
        field: &'static str,
    },
    BadMagic,
    UnsupportedFormat(u16),
    ReservedNotZero,
    /// A text field has a byte outside its character set, or the wrong length.
    BadText {
        field: &'static str,
        index: usize,
    },
    /// A count is over its limit.
    TooMany {
        field: &'static str,
        count: u64,
    },
    /// A number is outside its range.
    OutOfRange {
        field: &'static str,
        value: u64,
    },
    /// A list is not strictly ascending (or has a duplicate).
    NotSorted {
        field: &'static str,
        index: usize,
    },
    /// A path breaks the path rules.
    BadPath {
        index: usize,
    },
    /// files [index]'s path has a directory that is itself a file of the list.
    PathPrefix {
        index: usize,
    },
    /// The entry point is not an executable file of the list.
    BadEntry,
    /// Bytes follow the last field.
    TrailingBytes,
    /// The bytes decode, but are not the canonical encoding of what they decode to.
    NotCanonical,
}

impl Error {
    /// The stable code of this error, as listed on the wiki page.
    pub fn code(&self) -> &'static str {
        match self {
            Error::Truncated { .. } => "truncated",
            Error::BadMagic => "bad-magic",
            Error::UnsupportedFormat(_) => "unsupported-format",
            Error::ReservedNotZero => "reserved-not-zero",
            Error::BadText { .. } => "bad-text",
            Error::TooMany { .. } => "too-many",
            Error::OutOfRange { .. } => "out-of-range",
            Error::NotSorted { .. } => "not-sorted",
            Error::BadPath { .. } => "bad-path",
            Error::PathPrefix { .. } => "path-prefix",
            Error::BadEntry => "bad-entry",
            Error::TrailingBytes => "trailing-bytes",
            Error::NotCanonical => "not-canonical",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Truncated { field } => write!(f, "truncated: input ends inside {field}"),
            Error::BadMagic => write!(f, "bad-magic: not an artifact manifest"),
            Error::UnsupportedFormat(v) => write!(
                f,
                "unsupported-format: format {v} (this reader knows format 1)"
            ),
            Error::ReservedNotZero => write!(f, "reserved-not-zero: a reserved field is not zero"),
            Error::BadText { field, index } => write!(
                f,
                "bad-text: {field} [{index}] has a bad length or character"
            ),
            Error::TooMany { field, count } => write!(f, "too-many: {count} entries in {field}"),
            Error::OutOfRange { field, value } => write!(f, "out-of-range: {field} = {value}"),
            Error::NotSorted { field, index } => write!(
                f,
                "not-sorted: {field} [{index}] is not after the one before"
            ),
            Error::BadPath { index } => write!(f, "bad-path: files [{index}] has a bad path"),
            Error::PathPrefix { index } => write!(
                f,
                "path-prefix: a directory of files [{index}] is itself a file"
            ),
            Error::BadEntry => write!(
                f,
                "bad-entry: the entry point is not an executable file of the artifact"
            ),
            Error::TrailingBytes => write!(f, "trailing-bytes: bytes follow the last field"),
            Error::NotCanonical => write!(
                f,
                "not-canonical: not the canonical encoding of the manifest it decodes to"
            ),
        }
    }
}

impl std::error::Error for Error {}

// Character sets (wiki table "Text").
fn is_name(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
}
fn is_release(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}
fn is_env_name(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'
}
fn is_identity(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-')
}
fn is_syscall(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
}
fn is_path_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'@')
}
fn is_arg(b: u8) -> bool {
    (0x20..=0x7e).contains(&b)
}

fn text_ok(s: &str, min: usize, max: usize, allowed: fn(u8) -> bool) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(allowed)
}

/// Every error code a format 1 manifest reader reports.
pub const CODES: &[&str] = &[
    "truncated",
    "bad-magic",
    "unsupported-format",
    "reserved-not-zero",
    "bad-text",
    "too-many",
    "out-of-range",
    "not-sorted",
    "bad-path",
    "path-prefix",
    "bad-entry",
    "trailing-bytes",
    "not-canonical",
];

/// The canonical text model of a manifest, one fact per line, for golden files: what every later reader must read a
/// format 1 file to.
pub fn canonical(m: &Manifest) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let _ = writeln!(s, "unit {}", m.unit);
    let _ = writeln!(s, "release {}", m.release);
    let runtime = match m.runtime {
        Runtime::DotnetSelfContained => "dotnet-self-contained",
        Runtime::StaticNative => "static-native",
    };
    let _ = writeln!(s, "runtime {runtime}");
    let _ = writeln!(s, "entry {}", m.entry);
    for (i, a) in m.args.iter().enumerate() {
        let _ = writeln!(s, "arg {i}: {a}");
    }
    for (n, v) in &m.env {
        let _ = writeln!(s, "env {n}={v}");
    }
    let r = &m.resources;
    let _ = writeln!(s, "cpu-weight {}", r.cpu_weight);
    let _ = writeln!(s, "cpu-quota-us {}", r.cpu_quota_us);
    let _ = writeln!(s, "cpu-period-us {}", r.cpu_period_us);
    let _ = writeln!(s, "memory-max {}", r.memory_max);
    let _ = writeln!(s, "io-weight {}", r.io_weight);
    let _ = writeln!(s, "pids-max {}", r.pids_max);
    for (proto, port) in &m.ports {
        let p = match proto {
            Protocol::Tcp => "tcp",
            Protocol::Udp => "udp",
        };
        let _ = writeln!(s, "port {p} {port}");
    }
    let _ = writeln!(s, "identity {}", m.identity);
    for x in &m.extra_syscalls {
        let _ = writeln!(s, "syscall {}: {}", x.name, x.reason);
    }
    for f in &m.files {
        let mode = if f.executable { "555" } else { "444" };
        let _ = writeln!(s, "file {mode} {} {} {}", f.size, hex(&f.sha512), f.path);
    }
    s
}

/// Name text (wiki table "Text"), `min` to `max` bytes. Shared with the run API (ARCH-Run-API-Format).
pub fn name_ok(s: &str, min: usize, max: usize) -> bool {
    text_ok(s, min, max, is_name)
}

/// Release text, 1 to 64 bytes.
pub fn release_ok(s: &str) -> bool {
    text_ok(s, 1, 64, is_release)
}

/// One path component: 1 to 255 path characters, not `.` or `..`.
pub fn component_ok(c: &str) -> bool {
    (1..=255).contains(&c.len()) && c != "." && c != ".." && c.bytes().all(is_path_char)
}

/// Argument text (bytes 0x20 to 0x7E), at most `max` bytes.
pub fn arg_text_ok(s: &str, max: usize) -> bool {
    text_ok(s, 0, max, is_arg)
}

/// Whether `p` follows the path rules: 1 to 4096 bytes of components joined by `/`, each 1 to 255 path characters,
/// none `.` or `..`.
pub fn path_ok(p: &str) -> bool {
    (1..=4096).contains(&p.len()) && p.split('/').all(component_ok)
}

impl Manifest {
    /// Checks every rule of the page that the encoding alone does not enforce. [`Manifest::encode`] refuses a manifest
    /// that fails, so a writer cannot produce bytes a reader would refuse.
    pub fn validate(&self) -> Result<(), Error> {
        let bad = |field, index| Error::BadText { field, index };
        if !text_ok(&self.unit, 1, 63, is_name) || !self.unit.as_bytes()[0].is_ascii_lowercase() {
            return Err(bad("unit", 0));
        }
        if !text_ok(&self.release, 1, 64, is_release) {
            return Err(bad("release", 0));
        }
        if self.args.len() > 256 {
            return Err(Error::TooMany {
                field: "args",
                count: self.args.len() as u64,
            });
        }
        for (i, a) in self.args.iter().enumerate() {
            if !text_ok(a, 0, 4096, is_arg) {
                return Err(bad("args", i));
            }
        }
        if self.env.len() > 256 {
            return Err(Error::TooMany {
                field: "env",
                count: self.env.len() as u64,
            });
        }
        for (i, (n, v)) in self.env.iter().enumerate() {
            if !text_ok(n, 1, 128, is_env_name)
                || n.as_bytes()[0].is_ascii_digit()
                || !text_ok(v, 0, 4096, is_arg)
            {
                return Err(bad("env", i));
            }
            if i > 0 && self.env[i - 1].0.as_bytes() >= n.as_bytes() {
                return Err(Error::NotSorted {
                    field: "env",
                    index: i,
                });
            }
        }
        let r = &self.resources;
        let range = |field, v: u64, lo: u64, hi: u64| {
            if (lo..=hi).contains(&v) {
                Ok(())
            } else {
                Err(Error::OutOfRange { field, value: v })
            }
        };
        range("cpu weight", r.cpu_weight.into(), 1, 10000)?;
        range("cpu period", r.cpu_period_us.into(), 1000, 1_000_000)?;
        if r.memory_max == 0 || !r.memory_max.is_multiple_of(4096) {
            return Err(Error::OutOfRange {
                field: "memory max",
                value: r.memory_max,
            });
        }
        range("io weight", r.io_weight.into(), 1, 10000)?;
        range("pids max", r.pids_max.into(), 1, u32::MAX.into())?;
        if self.ports.len() > 256 {
            return Err(Error::TooMany {
                field: "ports",
                count: self.ports.len() as u64,
            });
        }
        for (i, p) in self.ports.iter().enumerate() {
            range("port", p.1.into(), 1, 65535)?;
            if i > 0 && self.ports[i - 1] >= *p {
                return Err(Error::NotSorted {
                    field: "ports",
                    index: i,
                });
            }
        }
        if !text_ok(&self.identity, 1, 253, is_identity) {
            return Err(bad("identity", 0));
        }
        if self.extra_syscalls.len() > 64 {
            return Err(Error::TooMany {
                field: "extra syscalls",
                count: self.extra_syscalls.len() as u64,
            });
        }
        for (i, s) in self.extra_syscalls.iter().enumerate() {
            if !text_ok(&s.name, 1, 64, is_syscall) || !text_ok(&s.reason, 1, 512, is_arg) {
                return Err(bad("extra syscalls", i));
            }
            if i > 0 && self.extra_syscalls[i - 1].name.as_bytes() >= s.name.as_bytes() {
                return Err(Error::NotSorted {
                    field: "extra syscalls",
                    index: i,
                });
            }
        }
        if self.files.is_empty() || self.files.len() > 1_000_000 {
            return Err(Error::TooMany {
                field: "files",
                count: self.files.len() as u64,
            });
        }
        for (i, f) in self.files.iter().enumerate() {
            if !path_ok(&f.path) {
                return Err(Error::BadPath { index: i });
            }
            if i > 0 && self.files[i - 1].path.as_bytes() >= f.path.as_bytes() {
                return Err(Error::NotSorted {
                    field: "files",
                    index: i,
                });
            }
        }
        // No file may also be the directory of another. Sorting does not put the two next to each other ("a",
        // "a-x", "a/b": '-' sorts before '/'), so look up every directory prefix of every path.
        let paths: std::collections::HashSet<&str> =
            self.files.iter().map(|f| f.path.as_str()).collect();
        for (i, f) in self.files.iter().enumerate() {
            for (at, _) in f.path.match_indices('/') {
                if paths.contains(&f.path[..at]) {
                    return Err(Error::PathPrefix { index: i });
                }
            }
        }
        if !self
            .files
            .iter()
            .any(|f| f.path == self.entry && f.executable)
        {
            return Err(Error::BadEntry);
        }
        Ok(())
    }

    /// The canonical encoding. Fails only if [`Manifest::validate`] fails.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        Ok(self.encode_unchecked())
    }

    /// The encoding without the rule checks, for golden files and tests that need bytes a reader must refuse. Text
    /// and list lengths are truncated to their field widths.
    pub fn encode_unchecked(&self) -> Vec<u8> {
        let mut w = Vec::with_capacity(64 + self.files.len() * 100);
        w.extend_from_slice(&MAGIC);
        w.extend_from_slice(&FORMAT.to_le_bytes());
        w.extend_from_slice(&0u16.to_le_bytes());
        let text = |w: &mut Vec<u8>, s: &str| {
            w.extend_from_slice(&(s.len() as u16).to_le_bytes());
            w.extend_from_slice(s.as_bytes());
        };
        text(&mut w, &self.unit);
        text(&mut w, &self.release);
        w.push(match self.runtime {
            Runtime::DotnetSelfContained => 1,
            Runtime::StaticNative => 2,
        });
        text(&mut w, &self.entry);
        w.extend_from_slice(&(self.args.len() as u16).to_le_bytes());
        for a in &self.args {
            text(&mut w, a);
        }
        w.extend_from_slice(&(self.env.len() as u16).to_le_bytes());
        for (n, v) in &self.env {
            text(&mut w, n);
            text(&mut w, v);
        }
        let r = &self.resources;
        w.extend_from_slice(&r.cpu_weight.to_le_bytes());
        w.extend_from_slice(&r.cpu_quota_us.to_le_bytes());
        w.extend_from_slice(&r.cpu_period_us.to_le_bytes());
        w.extend_from_slice(&r.memory_max.to_le_bytes());
        w.extend_from_slice(&r.io_weight.to_le_bytes());
        w.extend_from_slice(&r.pids_max.to_le_bytes());
        w.extend_from_slice(&(self.ports.len() as u16).to_le_bytes());
        for (proto, port) in &self.ports {
            w.push(match proto {
                Protocol::Tcp => 1,
                Protocol::Udp => 2,
            });
            w.extend_from_slice(&port.to_le_bytes());
        }
        text(&mut w, &self.identity);
        w.extend_from_slice(&(self.extra_syscalls.len() as u16).to_le_bytes());
        for s in &self.extra_syscalls {
            text(&mut w, &s.name);
            text(&mut w, &s.reason);
        }
        w.extend_from_slice(&(self.files.len() as u32).to_le_bytes());
        for f in &self.files {
            text(&mut w, &f.path);
            w.extend_from_slice(&(if f.executable { 0o555u16 } else { 0o444u16 }).to_le_bytes());
            w.extend_from_slice(&f.size.to_le_bytes());
            w.extend_from_slice(&f.sha512);
        }
        w
    }

    /// Decodes and checks a manifest (wiki "Reading order", steps 5 and 6). The caller has already checked the
    /// signature over `bytes`.
    pub fn decode(bytes: &[u8]) -> Result<Manifest, Error> {
        let mut r = Reader { b: bytes, at: 0 };
        if r.take(4, "magic")? != MAGIC {
            return Err(Error::BadMagic);
        }
        let format = r.u16("format")?;
        if format != FORMAT {
            return Err(Error::UnsupportedFormat(format));
        }
        if r.u16("reserved")? != 0 {
            return Err(Error::ReservedNotZero);
        }
        let unit = r.text("unit", 0)?;
        let release = r.text("release", 0)?;
        let runtime = match r.u8("runtime")? {
            1 => Runtime::DotnetSelfContained,
            2 => Runtime::StaticNative,
            v => {
                return Err(Error::OutOfRange {
                    field: "runtime",
                    value: v.into(),
                });
            }
        };
        let entry = r.text("entry", 0)?;
        let n = r.count16("args", 256)?;
        let mut args = Vec::with_capacity(n);
        for i in 0..n {
            args.push(r.text("args", i)?);
        }
        let n = r.count16("env", 256)?;
        let mut env = Vec::with_capacity(n);
        for i in 0..n {
            env.push((r.text("env", i)?, r.text("env", i)?));
        }
        let resources = Resources {
            cpu_weight: r.u16("cpu weight")?,
            cpu_quota_us: r.u32("cpu quota")?,
            cpu_period_us: r.u32("cpu period")?,
            memory_max: r.u64("memory max")?,
            io_weight: r.u16("io weight")?,
            pids_max: r.u32("pids max")?,
        };
        let n = r.count16("ports", 256)?;
        let mut ports = Vec::with_capacity(n);
        for _ in 0..n {
            let proto = match r.u8("ports")? {
                1 => Protocol::Tcp,
                2 => Protocol::Udp,
                v => {
                    return Err(Error::OutOfRange {
                        field: "protocol",
                        value: v.into(),
                    });
                }
            };
            ports.push((proto, r.u16("ports")?));
        }
        let identity = r.text("identity", 0)?;
        let n = r.count16("extra syscalls", 64)?;
        let mut extra_syscalls = Vec::with_capacity(n);
        for i in 0..n {
            extra_syscalls.push(ExtraSyscall {
                name: r.text("extra syscalls", i)?,
                reason: r.text("extra syscalls", i)?,
            });
        }
        let n = r.u32("files")? as usize;
        if n == 0 || n > 1_000_000 {
            return Err(Error::TooMany {
                field: "files",
                count: n as u64,
            });
        }
        // Each file takes at least 2 + 1 + 2 + 8 + 64 bytes: refuse a count the input cannot hold before allocating.
        if n > r.left() / 77 {
            return Err(Error::Truncated { field: "files" });
        }
        let mut files = Vec::with_capacity(n);
        for i in 0..n {
            let path = r.text("files", i)?;
            let executable = match r.u16("mode")? {
                0o444 => false,
                0o555 => true,
                v => {
                    return Err(Error::OutOfRange {
                        field: "mode",
                        value: v.into(),
                    });
                }
            };
            let size = r.u64("size")?;
            let sha512 = r.take(64, "sha512")?.try_into().expect("64 bytes");
            files.push(FileEntry {
                path,
                executable,
                size,
                sha512,
            });
        }
        if r.left() != 0 {
            return Err(Error::TrailingBytes);
        }
        let m = Manifest {
            unit,
            release,
            runtime,
            entry,
            args,
            env,
            resources,
            ports,
            identity,
            extra_syscalls,
            files,
        };
        m.validate()?;
        // Fixed widths and strict ordering make the encoding unique, so this cannot differ today; it stays as the
        // page's step 6, so a future field with more than one encoding cannot slip through.
        if m.encode()? != bytes {
            return Err(Error::NotCanonical);
        }
        Ok(m)
    }
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn left(&self) -> usize {
        self.b.len() - self.at
    }
    fn take(&mut self, n: usize, field: &'static str) -> Result<&'a [u8], Error> {
        if self.left() < n {
            return Err(Error::Truncated { field });
        }
        let s = &self.b[self.at..self.at + n];
        self.at += n;
        Ok(s)
    }
    fn u8(&mut self, field: &'static str) -> Result<u8, Error> {
        Ok(self.take(1, field)?[0])
    }
    fn u16(&mut self, field: &'static str) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(
            self.take(2, field)?.try_into().expect("2 bytes"),
        ))
    }
    fn u32(&mut self, field: &'static str) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(
            self.take(4, field)?.try_into().expect("4 bytes"),
        ))
    }
    fn u64(&mut self, field: &'static str) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(
            self.take(8, field)?.try_into().expect("8 bytes"),
        ))
    }
    fn count16(&mut self, field: &'static str, max: usize) -> Result<usize, Error> {
        let n = self.u16(field)? as usize;
        if n > max {
            return Err(Error::TooMany {
                field,
                count: n as u64,
            });
        }
        Ok(n)
    }
    /// Text: a u16 length, then ASCII bytes. Character sets are checked by `validate`; here only that the bytes are
    /// ASCII, so they form a `String` without a UTF-8 decision.
    fn text(&mut self, field: &'static str, index: usize) -> Result<String, Error> {
        let n = self.u16(field)? as usize;
        let b = self.take(n, field)?;
        if !b.is_ascii() {
            return Err(Error::BadText { field, index });
        }
        Ok(b.iter().map(|&c| c as char).collect())
    }
}
