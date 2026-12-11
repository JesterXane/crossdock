//! The run state file, format 1 (wiki ARCH-Run-State-Format; JAM-727 decisions 70 and 76): one file per instance,
//! holding what the runner can't work out again after its own restart.
//!
//! - [`InstanceState`], [`encode`] and [`decode`]: the format.
//! - [`Dir`]: the `<state>/instances/` directory: atomic saves, deletes, and loading every file at start, with
//!   unreadable files moved to `broken/`.
//! - [`check_slot`] and [`settle`]: the reattach rules (wiki "Reattaching at start").

use crate::api::{self, Exit, InstanceId, State, Volume};
use crate::slots::Plan;
use arch_artifact::manifest::{name_ok, release_ok};
use crossdb_prims::crc32c::crc32c;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const MAGIC: [u8; 4] = *b"CXRS";
pub const FORMAT: u16 = 1;
/// The file name extension, and the one of a file being written.
pub const EXT: &str = "cxs";
const TMP_EXT: &str = "cxs.tmp";
/// Where unreadable files are moved, inside the instances directory.
pub const BROKEN: &str = "broken";

/// One instance's state (wiki "File layout", fields 4 to 17).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceState {
    pub id: InstanceId,
    pub unit: String,
    pub release: String,
    pub slot: u32,
    pub uid_base: u32,
    pub address: [u8; 4],
    /// The number of the current run log; 0 before the first start.
    pub start: u32,
    pub restarts: u32,
    pub state: State,
    /// The host pid of init; non-zero exactly while the state is starting, running or stopping.
    pub init_pid: u32,
    /// [`Exit::None`] unless the state is exited; an exited instance may also have [`Exit::None`] (not known).
    pub exit: Exit,
    pub oom_kills: u64,
    pub volumes: Vec<Volume>,
}

/// A format 1 error (wiki table "Errors").
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Truncated,
    BadMagic,
    UnsupportedFormat(u16),
    ReservedNotZero,
    BadValue(&'static str),
    BadText(&'static str),
    BadOrder,
    BadChecksum,
    TrailingBytes(usize),
}

pub const CODES: &[&str] = &[
    "truncated",
    "bad-magic",
    "unsupported-format",
    "reserved-not-zero",
    "bad-value",
    "bad-text",
    "bad-order",
    "bad-checksum",
    "trailing-bytes",
];

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Error::Truncated => "truncated",
            Error::BadMagic => "bad-magic",
            Error::UnsupportedFormat(_) => "unsupported-format",
            Error::ReservedNotZero => "reserved-not-zero",
            Error::BadValue(_) => "bad-value",
            Error::BadText(_) => "bad-text",
            Error::BadOrder => "bad-order",
            Error::BadChecksum => "bad-checksum",
            Error::TrailingBytes(_) => "trailing-bytes",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnsupportedFormat(v) => write!(
                f,
                "unsupported-format: format {v}; this reader reads format {FORMAT}"
            ),
            Error::BadValue(w) | Error::BadText(w) => write!(f, "{}: {w}", self.code()),
            Error::TrailingBytes(n) => write!(f, "trailing-bytes: {n} bytes after the checksum"),
            _ => f.write_str(self.code()),
        }
    }
}

impl std::error::Error for Error {}

fn text(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn check_volumes(v: &[Volume]) -> Result<(), Error> {
    if v.len() > api::MAX_VOLUMES {
        return Err(Error::BadValue("more than 64 volumes"));
    }
    for x in v {
        if !api::absolute_path_ok(&x.host) || !api::absolute_path_ok(&x.mount) {
            return Err(Error::BadText("volume path"));
        }
    }
    if v.windows(2)
        .any(|w| w[0].mount.as_bytes() >= w[1].mount.as_bytes())
    {
        return Err(Error::BadOrder);
    }
    api::check_volumes(v).map_err(|e| match e {
        api::Error::BadValue(w) => Error::BadValue(w),
        _ => Error::BadOrder,
    })
}

impl InstanceState {
    /// Checks the field rules, so a writer never writes a file a reader refuses.
    pub fn validate(&self) -> Result<(), Error> {
        if self.id == [0; 16] {
            return Err(Error::BadValue("instance ID is all zero"));
        }
        if !name_ok(&self.unit, 1, 63) {
            return Err(Error::BadText("unit"));
        }
        if !release_ok(&self.release) {
            return Err(Error::BadText("release"));
        }
        let live = matches!(
            self.state,
            State::Starting | State::Running | State::Stopping
        );
        if live != (self.init_pid != 0) {
            return Err(Error::BadValue(
                "init pid must be set exactly while starting, running or stopping",
            ));
        }
        match self.exit {
            Exit::None => {}
            _ if self.state != State::Exited => {
                return Err(Error::BadValue(
                    "an exit is set but the state is not exited",
                ));
            }
            Exit::Signal(0) | Exit::Signal(65..) => {
                return Err(Error::BadValue("exit signal must be 1 to 64"));
            }
            _ => {}
        }
        check_volumes(&self.volumes)
    }
}

/// The file's bytes.
pub fn encode(s: &InstanceState) -> Result<Vec<u8>, Error> {
    s.validate()?;
    let mut b = Vec::with_capacity(96 + s.volumes.len() * 64);
    b.extend_from_slice(&MAGIC);
    b.extend_from_slice(&FORMAT.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&s.id);
    text(&mut b, &s.unit);
    text(&mut b, &s.release);
    b.extend_from_slice(&s.slot.to_le_bytes());
    b.extend_from_slice(&s.uid_base.to_le_bytes());
    b.extend_from_slice(&s.address);
    b.extend_from_slice(&s.start.to_le_bytes());
    b.extend_from_slice(&s.restarts.to_le_bytes());
    b.push(s.state as u8);
    b.extend_from_slice(&s.init_pid.to_le_bytes());
    let (kind, value) = match s.exit {
        Exit::None => (0, 0),
        Exit::Code(c) => (1, c),
        Exit::Signal(n) => (2, n),
    };
    b.push(kind);
    b.push(value);
    b.extend_from_slice(&s.oom_kills.to_le_bytes());
    b.extend_from_slice(&(s.volumes.len() as u16).to_le_bytes());
    for v in &s.volumes {
        text(&mut b, &v.host);
        text(&mut b, &v.mount);
        b.push(v.read_only as u8);
    }
    let crc = crc32c(&b);
    b.extend_from_slice(&crc.to_le_bytes());
    Ok(b)
}

struct Cur<'a>(&'a [u8]);

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if self.0.len() < n {
            return Err(Error::Truncated);
        }
        let (h, t) = self.0.split_at(n);
        self.0 = t;
        Ok(h)
    }
    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn text(&mut self, what: &'static str, ok: impl Fn(&str) -> bool) -> Result<String, Error> {
        let n = self.u16()? as usize;
        let s = std::str::from_utf8(self.take(n)?).map_err(|_| Error::BadText(what))?;
        if !ok(s) {
            return Err(Error::BadText(what));
        }
        Ok(s.to_string())
    }
}

/// Reads a file. With `named`, the ID must equal the one in the file's name (wiki field 4).
///
/// The checks run in the wiki's reading order: each field's own rule in field order, the rules that tie fields
/// together, the checksum, then trailing bytes. The first that fails gives the error.
pub fn decode(bytes: &[u8], named: Option<InstanceId>) -> Result<InstanceState, Error> {
    let mut c = Cur(bytes);
    if c.take(4)? != MAGIC {
        return Err(Error::BadMagic);
    }
    let format = c.u16()?;
    if format != FORMAT {
        return Err(Error::UnsupportedFormat(format));
    }
    if c.u16()? != 0 {
        return Err(Error::ReservedNotZero);
    }
    let id: InstanceId = c.take(16)?.try_into().unwrap();
    if id == [0; 16] {
        return Err(Error::BadValue("instance ID is all zero"));
    }
    if named.is_some_and(|n| n != id) {
        return Err(Error::BadValue("the ID disagrees with the file name"));
    }
    let unit = c.text("unit", |s| name_ok(s, 1, 63))?;
    let release = c.text("release", release_ok)?;
    let slot = c.u32()?;
    let uid_base = c.u32()?;
    let address: [u8; 4] = c.take(4)?.try_into().unwrap();
    let start = c.u32()?;
    let restarts = c.u32()?;
    let state = match c.u8()? {
        1 => State::Starting,
        2 => State::Running,
        3 => State::Stopping,
        4 => State::Exited,
        _ => return Err(Error::BadValue("unknown state")),
    };
    let init_pid = c.u32()?;
    let exit = match (c.u8()?, c.u8()?) {
        (0, 0) => Exit::None,
        (1, v) => Exit::Code(v),
        (2, v @ 1..=64) => Exit::Signal(v),
        (0 | 2, _) => return Err(Error::BadValue("exit value out of range")),
        _ => return Err(Error::BadValue("unknown exit kind")),
    };
    let oom_kills = c.u64()?;
    let n = c.u16()? as usize;
    if n > api::MAX_VOLUMES {
        return Err(Error::BadValue("more than 64 volumes"));
    }
    let mut volumes = Vec::with_capacity(n);
    for _ in 0..n {
        let host = c.text("volume host path", api::absolute_path_ok)?;
        let mount = c.text("volume mount path", api::absolute_path_ok)?;
        let read_only = match c.u8()? {
            0 => false,
            1 => true,
            _ => return Err(Error::BadValue("read-only flag is not 0 or 1")),
        };
        volumes.push(Volume {
            host,
            mount,
            read_only,
        });
    }
    let body = bytes.len() - c.0.len();
    let crc = c.u32()?;
    let s = InstanceState {
        id,
        unit,
        release,
        slot,
        uid_base,
        address,
        start,
        restarts,
        state,
        init_pid,
        exit,
        oom_kills,
        volumes,
    };
    s.validate()?;
    if crc32c(&bytes[..body]) != crc {
        return Err(Error::BadChecksum);
    }
    if !c.0.is_empty() {
        return Err(Error::TrailingBytes(c.0.len()));
    }
    Ok(s)
}

/// The canonical text model of a state, for golden files: one fact per line.
pub fn canonical(s: &InstanceState) -> String {
    let hex = arch_artifact::signed::hex;
    let [a, b, c, d] = s.address;
    let exit = match s.exit {
        Exit::None => "none".to_string(),
        Exit::Code(v) => format!("code {v}"),
        Exit::Signal(v) => format!("signal {v}"),
    };
    let mut out = format!(
        "id {}\nunit {}\nrelease {}\nslot {}\nuid-base {}\naddress {a}.{b}.{c}.{d}\nstart {}\nrestarts {}\n\
         state {}\ninit-pid {}\nexit {exit}\noom-kills {}\n",
        hex(&s.id),
        s.unit,
        s.release,
        s.slot,
        s.uid_base,
        s.start,
        s.restarts,
        s.state.as_str(),
        s.init_pid,
        s.oom_kills
    );
    for v in &s.volumes {
        out.push_str(&format!(
            "volume {} {} {}\n",
            v.host,
            v.mount,
            if v.read_only { "ro" } else { "rw" }
        ));
    }
    out
}

/// The instance ID as 32 lower-case hex digits, the file's name without its extension.
pub fn id_hex(id: &InstanceId) -> String {
    arch_artifact::signed::hex(id)
}

/// Reads 32 lower-case hex digits as an instance ID.
pub fn parse_id(stem: &str) -> Option<InstanceId> {
    if stem.len() != 32
        || !stem
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut id = [0u8; 16];
    for (i, out) in id.iter_mut().enumerate() {
        *out = u8::from_str_radix(&stem[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(id)
}

/// Syncs a directory, so a rename or delete in it is durable. Directories can't be opened as files on Windows,
/// where the runner never runs; there it does nothing.
fn sync_dir(dir: &Path) -> io::Result<()> {
    if cfg!(unix) {
        File::open(dir)?.sync_all()
    } else {
        Ok(())
    }
}

/// A file that failed to read at load, and where it was moved.
#[derive(Debug)]
pub struct Broken {
    pub file: PathBuf,
    pub moved_to: PathBuf,
    pub error: Error,
}

/// The `<state>/instances/` directory.
#[derive(Debug)]
pub struct Dir {
    path: PathBuf,
}

impl Dir {
    /// Opens the directory, making it (mode 0700) if it is missing.
    pub fn open(path: &Path) -> io::Result<Dir> {
        fs::create_dir_all(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Dir {
            path: path.to_path_buf(),
        })
    }

    pub fn file(&self, id: &InstanceId) -> PathBuf {
        self.path.join(format!("{}.{EXT}", id_hex(id)))
    }

    /// Writes the whole file again: `.tmp`, `fsync`, rename, `fsync` of the directory (wiki "Writing").
    pub fn save(&self, s: &InstanceState) -> io::Result<()> {
        let bytes = encode(s).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let tmp = self.path.join(format!("{}.{TMP_EXT}", id_hex(&s.id)));
        let mut f = File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, self.file(&s.id))?;
        sync_dir(&self.path)
    }

    /// Deletes an instance's file and syncs the directory (wiki "Deleting"). A missing file is not an error.
    pub fn delete(&self, id: &InstanceId) -> io::Result<()> {
        match fs::remove_file(self.file(id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        sync_dir(&self.path)
    }

    /// Reads every state file, in instance ID order. Leftover `.tmp` files are deleted; a `.cxs` file that fails to
    /// read (or whose name is not an ID) is moved to `broken/`, beside a `<name>.error` file holding its code.
    pub fn load(&self) -> io::Result<(Vec<InstanceState>, Vec<Broken>)> {
        let mut names: Vec<String> = Vec::new();
        for e in fs::read_dir(&self.path)? {
            let e = e?;
            if !e.file_type()?.is_file() {
                continue;
            }
            let Ok(name) = e.file_name().into_string() else {
                continue;
            };
            if name.ends_with(&format!(".{TMP_EXT}")) {
                fs::remove_file(e.path())?;
            } else if name.ends_with(&format!(".{EXT}")) {
                names.push(name);
            }
        }
        names.sort();
        let (mut good, mut broken) = (Vec::new(), Vec::new());
        for name in names {
            let file = self.path.join(&name);
            let stem = &name[..name.len() - EXT.len() - 1];
            let read = match parse_id(stem) {
                None => Err(Error::BadValue("the file name is not an instance ID")),
                Some(id) => decode(&fs::read(&file)?, Some(id)),
            };
            match read {
                Ok(s) => good.push(s),
                Err(error) => {
                    let dir = self.path.join(BROKEN);
                    fs::create_dir_all(&dir)?;
                    let moved_to = dir.join(&name);
                    fs::rename(&file, &moved_to)?;
                    fs::write(dir.join(format!("{name}.error")), format!("{error}\n"))?;
                    broken.push(Broken {
                        file,
                        moved_to,
                        error,
                    });
                }
            }
        }
        if !broken.is_empty() {
            sync_dir(&self.path)?;
        }
        Ok((good, broken))
    }
}

/// Reattach step 1: the stored slot must still give the same uid base and address under the current flags.
pub fn check_slot(s: &InstanceState, plan: &Plan) -> Result<(), String> {
    let id = id_hex(&s.id);
    if s.slot >= plan.max {
        return Err(format!(
            "instance {id} holds slot {} but --max-instances is {}: remove every instance before changing the flag",
            s.slot, plan.max
        ));
    }
    if s.uid_base != plan.uid_base(s.slot) || s.address != plan.address(s.slot) {
        let [a, b, c, d] = plan.address(s.slot);
        return Err(format!(
            "instance {id} in slot {} has uid base {} and address {}, but the flags now give uid base {} and \
             address {a}.{b}.{c}.{d}: remove every instance before changing --first-uid or --instance-subnet",
            s.slot,
            s.uid_base,
            s.address.map(|x| x.to_string()).join("."),
            plan.uid_base(s.slot)
        ));
    }
    Ok(())
}

/// What reattach step 2 found for one instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    /// Nothing was running (state exited).
    Idle,
    /// Its init is still running in its cgroup: the runner reattaches.
    Alive,
    /// It ended while the runner was down: now exited with an unknown exit, and an `exited` event is due.
    EndedWhileDown,
}

/// Reattach step 2 for one instance, given whether its init is still alive in its cgroup and the exit its run log
/// records ([`Exit::None`] if the log has no exit record). An instance that ended is changed to exited with that exit
/// (decision 80: init writes it); the caller saves it and records the event.
pub fn settle(s: &mut InstanceState, alive: bool, logged: Exit) -> Settled {
    if s.state == State::Exited {
        return Settled::Idle;
    }
    if alive {
        return Settled::Alive;
    }
    s.state = State::Exited;
    s.init_pid = 0;
    s.exit = logged;
    Settled::EndedWhileDown
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slots::Subnet;

    fn sample() -> InstanceState {
        InstanceState {
            id: [0xab; 16],
            unit: "orders".into(),
            release: "2026.12.09-1".into(),
            slot: 2,
            uid_base: 100_000 + 2 * 65_536,
            address: [10, 200, 0, 3],
            start: 3,
            restarts: 1,
            state: State::Running,
            init_pid: 4242,
            exit: Exit::None,
            oom_kills: 0,
            volumes: vec![Volume {
                host: "/var/lib/crossdock/orders".into(),
                mount: "/data".into(),
                read_only: false,
            }],
        }
    }

    #[test]
    fn a_state_round_trips_and_its_file_name_must_match() {
        let s = sample();
        let b = encode(&s).unwrap();
        assert_eq!(decode(&b, Some(s.id)).unwrap(), s);
        assert_eq!(decode(&b, None).unwrap(), s);
        assert_eq!(decode(&b, Some([1; 16])).unwrap_err().code(), "bad-value");
    }

    #[test]
    fn the_writer_refuses_what_the_reader_refuses() {
        let mut s = sample();
        s.init_pid = 0;
        assert_eq!(encode(&s).unwrap_err().code(), "bad-value");
        let mut s = sample();
        s.exit = Exit::Code(1);
        assert_eq!(encode(&s).unwrap_err().code(), "bad-value");
        let mut s = sample();
        s.volumes.push(Volume {
            host: "/x".into(),
            mount: "/a".into(),
            read_only: true,
        });
        assert_eq!(encode(&s).unwrap_err().code(), "bad-order");
        let mut s = sample();
        s.unit = "Orders".into();
        assert_eq!(encode(&s).unwrap_err().code(), "bad-text");
    }

    #[test]
    fn the_flags_must_still_give_the_stored_slot() {
        let subnet = Subnet::parse("10.200.0.0/24").unwrap();
        let plan = Plan::new(100_000, subnet, 8).unwrap();
        assert!(check_slot(&sample(), &plan).is_ok());
        let moved = Plan::new(200_000, subnet, 8).unwrap();
        assert!(
            check_slot(&sample(), &moved)
                .unwrap_err()
                .contains("--first-uid")
        );
        let other = Plan::new(100_000, Subnet::parse("10.201.0.0/24").unwrap(), 8).unwrap();
        assert!(check_slot(&sample(), &other).is_err());
        let small = Plan::new(100_000, subnet, 2).unwrap();
        assert!(
            check_slot(&sample(), &small)
                .unwrap_err()
                .contains("--max-instances")
        );
    }

    #[test]
    fn settle_marks_an_instance_that_ended_while_the_runner_was_down() {
        let mut s = sample();
        assert_eq!(settle(&mut s, true, Exit::None), Settled::Alive);
        assert_eq!(s, sample());
        assert_eq!(settle(&mut s, false, Exit::None), Settled::EndedWhileDown);
        assert_eq!(
            (s.state, s.init_pid, s.exit),
            (State::Exited, 0, Exit::None)
        );
        assert!(encode(&s).is_ok());
        assert_eq!(settle(&mut s, false, Exit::Code(3)), Settled::Idle);
        let mut t = sample();
        assert_eq!(
            settle(&mut t, false, Exit::Signal(9)),
            Settled::EndedWhileDown
        );
        assert_eq!(t.exit, Exit::Signal(9), "the exit init logged");
    }

    #[test]
    fn ids_parse_only_from_32_lower_case_hex_digits() {
        assert_eq!(parse_id(&id_hex(&[0xab; 16])), Some([0xab; 16]));
        assert_eq!(parse_id(&"AB".repeat(16)), None);
        assert_eq!(parse_id("ab"), None);
    }
}
