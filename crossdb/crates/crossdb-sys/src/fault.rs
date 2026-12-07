//! Fault injection for the platform's file calls.
//!
//! Two ways in, sharing one [`Rule`] type:
//!
//! - [`FaultyFile`] wraps any [`FileIo`] and fails the calls its rules match. It is always compiled; unit tests of the
//!   layers above wrap a real file in it.
//! - With the Cargo feature `fault-injection`, the real calls in [`crate::DirectFile`] also consult a process-wide
//!   rule list ([`inject`]). That reaches code that opens its own files, such as the durability self-test, and a
//!   child process that must abort. Without the feature the hook is not compiled at all.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// A file operation that can be made to fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Op {
    Open,
    Read,
    Write,
    SyncData,
    SyncAll,
    Allocate,
    SetLen,
    SyncDir,
}

impl Op {
    pub fn label(self) -> &'static str {
        match self {
            Op::Open => "open",
            Op::Read => "read",
            Op::Write => "write",
            Op::SyncData => "sync_data",
            Op::SyncAll => "sync_all",
            Op::Allocate => "allocate",
            Op::SetLen => "set_len",
            Op::SyncDir => "sync_dir",
        }
    }
}

/// The error an injected fault returns. `std::io::Error::get_ref` downcasts to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectedFault {
    pub op: Op,
    pub path: PathBuf,
}

impl fmt::Display for InjectedFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "injected {} failure on {}",
            self.op.label(),
            self.path.display()
        )
    }
}

impl std::error::Error for InjectedFault {}

/// Whether an error came from fault injection.
pub fn is_injected(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<InjectedFault>())
}

/// Fails the matching calls: an operation, optionally only on paths under a prefix, after letting `skip` matching
/// calls through, for `times` calls (`u32::MAX`: for ever).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub op: Op,
    pub path_prefix: Option<PathBuf>,
    pub skip: u32,
    pub times: u32,
}

impl Rule {
    /// Fails every call of `op`, from the next one on.
    pub fn always(op: Op) -> Rule {
        Rule {
            op,
            path_prefix: None,
            skip: 0,
            times: u32::MAX,
        }
    }

    /// Fails only the `n`-th call of `op` (1-based).
    pub fn nth(op: Op, n: u32) -> Rule {
        Rule {
            op,
            path_prefix: None,
            skip: n.saturating_sub(1),
            times: 1,
        }
    }

    /// Restricts the rule to paths under `prefix`.
    pub fn under(mut self, prefix: impl Into<PathBuf>) -> Rule {
        self.path_prefix = Some(prefix.into());
        self
    }

    fn matches(&self, op: Op, path: &Path) -> bool {
        self.op == op
            && self
                .path_prefix
                .as_ref()
                .is_none_or(|prefix| path.starts_with(prefix))
    }
}

/// A rule and how far it has got.
#[derive(Debug)]
struct Armed {
    id: u64,
    rule: Rule,
    seen: u32,
    failed: u32,
}

impl Armed {
    /// Counts a matching call; `true` if it must fail.
    fn fire(&mut self) -> bool {
        if self.seen < self.rule.skip {
            self.seen += 1;
            return false;
        }
        if self.failed < self.rule.times {
            self.failed += 1;
            return true;
        }
        false
    }
}

fn check_rules(rules: &mut [Armed], op: Op, path: &Path) -> Option<io::Error> {
    let mut fail = false;
    for armed in rules.iter_mut().filter(|a| a.rule.matches(op, path)) {
        fail |= armed.fire();
    }
    fail.then(|| {
        io::Error::other(InjectedFault {
            op,
            path: path.to_path_buf(),
        })
    })
}

/// The file calls the layers above use. [`crate::DirectFile`] implements it; [`FaultyFile`] wraps one.
pub trait FileIo: Send + Sync {
    fn path(&self) -> &Path;
    fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize>;
    fn write_at(&self, buf: &[u8], at: u64) -> io::Result<usize>;
    fn sync_data(&self) -> io::Result<()>;
    fn sync_all(&self) -> io::Result<()>;
    fn allocate(&self, at: u64, len: u64) -> io::Result<()>;
    fn set_len(&self, len: u64) -> io::Result<()>;
    fn len(&self) -> io::Result<u64>;

    fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Reads exactly `buf.len()` bytes; a short read at the end of the file is `UnexpectedEof`.
    fn read_exact_at(&self, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
        while !buf.is_empty() {
            match self.read_at(buf, at)? {
                0 => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "read past the end of the file",
                    ));
                }
                n => {
                    buf = &mut buf[n..];
                    at += n as u64;
                }
            }
        }
        Ok(())
    }

    /// Writes all of `buf`.
    fn write_all_at(&self, mut buf: &[u8], mut at: u64) -> io::Result<()> {
        while !buf.is_empty() {
            match self.write_at(buf, at)? {
                0 => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "the OS wrote zero bytes",
                    ));
                }
                n => {
                    buf = &buf[n..];
                    at += n as u64;
                }
            }
        }
        Ok(())
    }
}

/// A [`FileIo`] that fails the calls its rules match and passes the rest to the wrapped file.
pub struct FaultyFile<F: FileIo> {
    inner: F,
    rules: Mutex<Vec<Armed>>,
}

impl<F: FileIo> FaultyFile<F> {
    pub fn new(inner: F) -> FaultyFile<F> {
        FaultyFile {
            inner,
            rules: Mutex::new(Vec::new()),
        }
    }

    pub fn with(self, rule: Rule) -> FaultyFile<F> {
        self.add(rule);
        self
    }

    pub fn add(&self, rule: Rule) {
        let mut rules = self.rules.lock().unwrap_or_else(|p| p.into_inner());
        let id = rules.len() as u64;
        rules.push(Armed {
            id,
            rule,
            seen: 0,
            failed: 0,
        });
    }

    pub fn into_inner(self) -> F {
        self.inner
    }

    fn gate(&self, op: Op) -> io::Result<()> {
        let mut rules = self.rules.lock().unwrap_or_else(|p| p.into_inner());
        match check_rules(&mut rules, op, self.inner.path()) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl<F: FileIo> FileIo for FaultyFile<F> {
    fn path(&self) -> &Path {
        self.inner.path()
    }
    fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
        self.gate(Op::Read)?;
        self.inner.read_at(buf, at)
    }
    fn write_at(&self, buf: &[u8], at: u64) -> io::Result<usize> {
        self.gate(Op::Write)?;
        self.inner.write_at(buf, at)
    }
    fn sync_data(&self) -> io::Result<()> {
        self.gate(Op::SyncData)?;
        self.inner.sync_data()
    }
    fn sync_all(&self) -> io::Result<()> {
        self.gate(Op::SyncAll)?;
        self.inner.sync_all()
    }
    fn allocate(&self, at: u64, len: u64) -> io::Result<()> {
        self.gate(Op::Allocate)?;
        self.inner.allocate(at, len)
    }
    fn set_len(&self, len: u64) -> io::Result<()> {
        self.gate(Op::SetLen)?;
        self.inner.set_len(len)
    }
    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }
}

static GLOBAL: Mutex<Vec<Armed>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Arms `rule` for every [`crate::DirectFile`] call in this process until the guard drops. Only takes effect when
/// the crate is built with the `fault-injection` feature ([`hook_compiled`]); use [`Rule::under`] so that tests
/// running in parallel do not see each other's faults.
#[must_use = "the rule is disarmed when the guard drops"]
pub fn inject(rule: Rule) -> InjectGuard {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    GLOBAL
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(Armed {
            id,
            rule,
            seen: 0,
            failed: 0,
        });
    InjectGuard { id }
}

/// Whether the real calls consult [`inject`]ed rules, that is, whether the `fault-injection` feature is on.
pub const fn hook_compiled() -> bool {
    cfg!(feature = "fault-injection")
}

/// Disarms its rule when dropped.
#[derive(Debug)]
pub struct InjectGuard {
    id: u64,
}

impl InjectGuard {
    /// Keeps the rule armed for the rest of the process.
    pub fn forever(self) {
        std::mem::forget(self);
    }
}

impl Drop for InjectGuard {
    fn drop(&mut self) {
        GLOBAL
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|a| a.id != self.id);
    }
}

/// The hook in the real calls.
#[cfg(feature = "fault-injection")]
pub(crate) fn hook(op: Op, path: &Path) -> io::Result<()> {
    let mut rules = GLOBAL.lock().unwrap_or_else(|p| p.into_inner());
    match check_rules(&mut rules, op, path) {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[cfg(not(feature = "fault-injection"))]
#[inline(always)]
pub(crate) fn hook(_op: Op, _path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An in-memory file, so these tests run under Miri.
    struct MemFile {
        path: PathBuf,
        data: Mutex<Vec<u8>>,
    }

    impl MemFile {
        fn new(path: &str) -> MemFile {
            MemFile {
                path: PathBuf::from(path),
                data: Mutex::new(Vec::new()),
            }
        }
    }

    impl FileIo for MemFile {
        fn path(&self) -> &Path {
            &self.path
        }
        fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
            let data = self.data.lock().unwrap();
            let at = (at as usize).min(data.len());
            let n = buf.len().min(data.len() - at);
            buf[..n].copy_from_slice(&data[at..at + n]);
            Ok(n)
        }
        fn write_at(&self, buf: &[u8], at: u64) -> io::Result<usize> {
            let mut data = self.data.lock().unwrap();
            let end = at as usize + buf.len();
            if data.len() < end {
                data.resize(end, 0);
            }
            data[at as usize..end].copy_from_slice(buf);
            Ok(buf.len())
        }
        fn sync_data(&self) -> io::Result<()> {
            Ok(())
        }
        fn sync_all(&self) -> io::Result<()> {
            Ok(())
        }
        fn allocate(&self, at: u64, len: u64) -> io::Result<()> {
            let mut data = self.data.lock().unwrap();
            let end = (at + len) as usize;
            if data.len() < end {
                data.resize(end, 0);
            }
            Ok(())
        }
        fn set_len(&self, len: u64) -> io::Result<()> {
            self.data.lock().unwrap().resize(len as usize, 0);
            Ok(())
        }
        fn len(&self) -> io::Result<u64> {
            Ok(self.data.lock().unwrap().len() as u64)
        }
    }

    #[test]
    fn the_nth_sync_fails_once_and_only_that_one() {
        let file = FaultyFile::new(MemFile::new("/db/wal")).with(Rule::nth(Op::SyncData, 2));
        assert!(file.sync_data().is_ok());
        let error = file.sync_data().unwrap_err();
        assert!(is_injected(&error));
        assert_eq!(error.to_string(), "injected sync_data failure on /db/wal");
        assert!(file.sync_data().is_ok());
    }

    #[test]
    fn rules_match_only_their_op_and_path() {
        let file = FaultyFile::new(MemFile::new("/db/wal"))
            .with(Rule::always(Op::Write).under("/other"))
            .with(Rule::always(Op::SyncAll).under("/db"));
        file.write_all_at(b"hello", 3).unwrap();
        let mut buf = [0u8; 8];
        file.read_exact_at(&mut buf, 0).unwrap();
        assert_eq!(&buf, b"\0\0\0hello");
        assert!(file.sync_data().is_ok());
        assert!(file.sync_all().is_err());
        assert!(file.sync_all().is_err());
        assert_eq!(
            file.read_exact_at(&mut [0u8; 9], 0).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn a_global_rule_is_disarmed_by_its_guard() {
        let path = Path::new("/fault-test/global/file");
        {
            let _guard = inject(Rule::always(Op::SyncData).under("/fault-test/global"));
            assert!(hook(Op::SyncData, Path::new("/elsewhere")).is_ok());
            assert_eq!(hook(Op::SyncData, path).is_err(), hook_compiled());
        }
        assert!(hook(Op::SyncData, path).is_ok());
    }
}
