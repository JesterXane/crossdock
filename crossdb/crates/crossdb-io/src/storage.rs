//! [`Storage`]: a data directory that passed (or was allowed past) the durability self-test, and [`DurableFile`]:
//! a file in it whose flush failures are handled by the instance's [`Mode`].
//!
//! Only one open file at a time holds a data directory (DB 17a, JAM-953): [`Storage::open`] takes the OS lock on
//! [`LOCK_FILE`] once the self-test lets the directory open, and holds it until the last clone of the [`Storage`] is dropped. The holder
//! writes a [`HolderRecord`] into the lock file, so a refused process can name it.

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crossdb_sys::events::{Event, EventSink, FailureAction, FlushAction, LockHolder};
use crossdb_sys::lock::{self, FileLock, TryLock};
use crossdb_sys::{DirectFile, FileIo, OpenOptions, WindowsIo, sync_dir};

use crate::holder::{self, HolderRecord};
use crate::selftest::{self, Alignment, SelfTestReport};

/// The lock file in the root of every data directory. CrossDB never deletes it: deleting it while a holder runs
/// would let a second process lock a new file of the same name.
pub const LOCK_FILE: &str = "crossdb.lock";

/// What to do when the self-test fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DurabilityPolicy {
    /// The default: the directory does not open.
    #[default]
    Refuse,
    /// Open anyway, and emit the failure as a warning event on every open. For development on storage the engine
    /// cannot vouch for; never for data that matters.
    Warn,
}

/// How the engine runs, which decides what a failed flush does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A standalone server process: a failed flush emits its event and aborts the process. Recovery runs when it
    /// restarts.
    Server,
    /// Embedded in a host application: a failed flush poisons the instance. Every later call fails until the
    /// directory is opened again, which runs recovery. The host process keeps running.
    Embedded,
}

/// The open options of a data directory. The durability policy is set here and nowhere else (no environment
/// variable, no config file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageOptions {
    pub mode: Mode,
    pub durability: DurabilityPolicy,
    pub windows_io: WindowsIo,
}

impl StorageOptions {
    pub fn new(mode: Mode) -> StorageOptions {
        StorageOptions {
            mode,
            durability: DurabilityPolicy::Refuse,
            windows_io: WindowsIo::Synchronous,
        }
    }

    pub fn durability(mut self, durability: DurabilityPolicy) -> StorageOptions {
        self.durability = durability;
        self
    }

    pub fn windows_io(mut self, io: WindowsIo) -> StorageOptions {
        self.windows_io = io;
        self
    }
}

/// Why a data directory did not open.
#[derive(Debug)]
pub enum OpenError {
    /// The directory does not exist or is not a directory.
    Directory(io::Error),
    /// The self-test failed and the policy is [`DurabilityPolicy::Refuse`].
    Refused(Box<SelfTestReport>),
    /// Another open file, in this process or another, holds the directory's lock. `holder` is `None` when the holder
    /// record is missing or does not decode; only the OS lock decides that the directory is held.
    InUse { holder: Option<HolderRecord> },
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenError::Directory(error) => write!(f, "the data directory cannot be used: {error}"),
            OpenError::Refused(report) => {
                let details: Vec<String> = report.problems.iter().map(|p| p.describe()).collect();
                write!(
                    f,
                    "the durability self-test failed in {}: {}",
                    report.dir.display(),
                    details.join("; ")
                )
            }
            OpenError::InUse { holder: Some(h) } => write!(f, "in use by {h}"),
            OpenError::InUse { holder: None } => {
                write!(f, "in use by another process (holder record unreadable)")
            }
        }
    }
}

impl std::error::Error for OpenError {}

/// The error every call returns once an embedded instance is poisoned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Poisoned {
    pub reason: String,
}

impl fmt::Display for Poisoned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the instance is poisoned ({}); reopen the data directory to recover",
            self.reason
        )
    }
}

impl std::error::Error for Poisoned {}

/// Whether an error means the instance is poisoned.
pub fn is_poisoned(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Poisoned>())
}

/// Shared by a [`Storage`] and all its files.
struct Health {
    poisoned: AtomicBool,
    reason: Mutex<Option<String>>,
}

impl Health {
    fn check(&self, sink: &dyn EventSink) -> io::Result<()> {
        if !self.poisoned.load(Ordering::Acquire) {
            return Ok(());
        }
        let reason = self
            .reason
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .unwrap_or_default();
        sink.emit(&Event::InstancePoisoned {
            reason: reason.clone(),
        });
        Err(io::Error::other(Poisoned { reason }))
    }

    fn poison(&self, reason: String) {
        let mut slot = self.reason.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_none() {
            *slot = Some(reason);
        }
        self.poisoned.store(true, Ordering::Release);
    }
}

/// An open data directory.
#[derive(Clone)]
pub struct Storage {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    options: StorageOptions,
    report: SelfTestReport,
    health: Health,
    sink: Arc<dyn EventSink>,
    /// Held until the last clone of the [`Storage`] is dropped.
    _lock: FileLock,
}

impl Storage {
    /// Opens `dir`: runs the self-test, emits its events, applies the durability policy, then takes the directory's
    /// lock, refusing with [`OpenError::InUse`] when another open file holds it.
    pub fn open(
        dir: &Path,
        options: StorageOptions,
        sink: Arc<dyn EventSink>,
    ) -> Result<Storage, OpenError> {
        let metadata = std::fs::metadata(dir).map_err(OpenError::Directory)?;
        if !metadata.is_dir() {
            return Err(OpenError::Directory(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("{} is not a directory", dir.display()),
            )));
        }
        // The self-test runs first, so storage it refuses is refused for its real reason, never for a lock the
        // storage cannot provide (approved by the user, 2026-12-09). Its probe file has a unique name, so concurrent
        // opens cannot collide before the lock decides.
        let report = selftest::run(dir, options.windows_io);
        emit_report(&*sink, &report, options.durability);
        if !report.passed() && options.durability == DurabilityPolicy::Refuse {
            return Err(OpenError::Refused(Box::new(report)));
        }
        let lock = take_lock(dir, options.mode, &*sink)?;
        Ok(Storage {
            inner: Arc::new(Inner {
                dir: dir.to_path_buf(),
                options,
                report,
                health: Health {
                    poisoned: AtomicBool::new(false),
                    reason: Mutex::new(None),
                },
                sink,
                _lock: lock,
            }),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    pub fn options(&self) -> StorageOptions {
        self.inner.options
    }

    pub fn report(&self) -> &SelfTestReport {
        &self.inner.report
    }

    /// The sink the directory's events go to: the one passed to [`Storage::open`]. Layers above report their own
    /// events through it (DB 13's page events).
    pub fn events(&self) -> &dyn EventSink {
        &*self.inner.sink
    }

    /// The same sink, shared: for a thread or runtime that reports its own events (DB 18's prefetcher).
    pub fn events_arc(&self) -> Arc<dyn EventSink> {
        Arc::clone(&self.inner.sink)
    }

    /// The alignment found by the self-test; `None` only when [`DurabilityPolicy::Warn`] let a directory without
    /// working direct I/O open.
    pub fn alignment(&self) -> Option<Alignment> {
        self.inner.report.alignment
    }

    pub fn is_poisoned(&self) -> bool {
        self.inner.health.poisoned.load(Ordering::Acquire)
    }

    /// `Ok` while the instance is healthy; once it is poisoned, the error every call returns ([`Poisoned`]), and
    /// an `instance.poisoned` event. For layers above that serve data from memory and must stop when the files do
    /// (DB 18 decision 99).
    pub fn check(&self) -> io::Result<()> {
        self.inner.health.check(&*self.inner.sink)
    }

    /// Opens `name` inside the directory.
    pub fn open_file(&self, name: &str, options: &OpenOptions) -> io::Result<DurableFile> {
        self.inner.health.check(&*self.inner.sink)?;
        let options = options.clone().windows_io(self.inner.options.windows_io);
        let file = DirectFile::open(&self.inner.dir.join(name), &options)?;
        Ok(self.wrap(file))
    }

    /// Puts any [`FileIo`] (for example a [`crossdb_sys::fault::FaultyFile`]) under this instance's flush handling.
    pub fn wrap(&self, file: impl FileIo + 'static) -> DurableFile {
        DurableFile {
            file: Box::new(file),
            storage: self.clone(),
        }
    }

    /// Flushes the directory's entries (after creating, renaming or deleting a file).
    pub fn sync_dir(&self) -> io::Result<()> {
        self.inner.health.check(&*self.inner.sink)?;
        let dir = self.inner.dir.clone();
        sync_dir(&dir).map_err(|error| self.flush_failed(&dir, error))
    }

    /// Creates the subfolder `name` of the directory if it does not exist, and flushes the directory's entries so the
    /// subfolder survives a crash (DB 16: the write-ahead log's `wal/` folder).
    pub fn create_subdir(&self, name: &str) -> io::Result<()> {
        self.inner.health.check(&*self.inner.sink)?;
        match std::fs::create_dir(self.inner.dir.join(name)) {
            Ok(()) => self.sync_dir(),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Flushes the entries of the subfolder `name` (after creating, renaming or deleting a file in it).
    pub fn sync_subdir(&self, name: &str) -> io::Result<()> {
        self.inner.health.check(&*self.inner.sink)?;
        let dir = self.inner.dir.join(name);
        sync_dir(&dir).map_err(|error| self.flush_failed(&dir, error))
    }

    /// [`Storage::rename`] inside the subfolder `sub`: renames `sub/from` to `sub/to`, replacing `to` if it exists,
    /// then flushes the subfolder's entries.
    pub fn rename_in(&self, sub: &str, from: &str, to: &str) -> io::Result<()> {
        self.inner.health.check(&*self.inner.sink)?;
        let dir = self.inner.dir.join(sub);
        std::fs::rename(dir.join(from), dir.join(to))?;
        self.sync_subdir(sub)
    }

    /// Renames `from` to `to` inside the directory, replacing `to` if it exists, then flushes the directory's entries.
    /// After it returns, `to` holds `from`'s bytes; a crash before then leaves `to` as it was or with `from`'s bytes,
    /// never a mix. `from`'s bytes must already be flushed. This is the pattern of PostgreSQL's `durable_rename`
    /// (`src/backend/storage/file/fd.c`).
    pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.inner.health.check(&*self.inner.sink)?;
        std::fs::rename(self.inner.dir.join(from), self.inner.dir.join(to))?;
        self.sync_dir()
    }

    /// A flush failed: emit the event, then abort (server) or poison (embedded). Never retried.
    fn flush_failed(&self, path: &Path, error: io::Error) -> io::Error {
        let action = match self.inner.options.mode {
            Mode::Server => FlushAction::Abort,
            Mode::Embedded => FlushAction::Poison,
        };
        self.inner.sink.emit(&Event::FlushFailed {
            path: path.to_path_buf(),
            error: error.to_string(),
            os_code: error.raw_os_error(),
            action,
        });
        match action {
            FlushAction::Abort => std::process::abort(),
            FlushAction::Poison => {
                let reason = format!("flush of {} failed: {error}", path.display());
                self.inner.health.poison(reason.clone());
                io::Error::other(Poisoned { reason })
            }
        }
    }
}

/// Takes `dir`'s lock and writes this process's holder record, or reads the holder's record and refuses.
fn take_lock(dir: &Path, mode: Mode, sink: &dyn EventSink) -> Result<FileLock, OpenError> {
    let path = dir.join(LOCK_FILE);
    let context = |error: io::Error| {
        OpenError::Directory(io::Error::new(
            error.kind(),
            format!("lock file {}: {error}", path.display()),
        ))
    };
    let file = open_lock_file(&path).map_err(context)?;
    match lock::try_lock(file).map_err(context)? {
        TryLock::Locked(held) => {
            let record = HolderRecord {
                pid: std::process::id(),
                mode,
                started_unix_nanos: unix_nanos_now(),
                host: lock::host_name().unwrap_or_default(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            };
            write_record(held.file(), &record.encode()).map_err(context)?;
            Ok(held)
        }
        TryLock::Held(mut file) => {
            let holder = read_record(&mut file);
            sink.emit(&Event::DirectoryInUse {
                dir: dir.to_path_buf(),
                holder: holder.as_ref().map(|h| LockHolder {
                    pid: h.pid,
                    host: h.host.clone(),
                    mode: holder::mode_label(h.mode),
                    version: h.version.clone(),
                    since: holder::utc_civil(h.started_unix_nanos),
                }),
            });
            Err(OpenError::InUse { holder })
        }
    }
}

/// Opens (or creates) the lock file for reading and writing. On Windows other processes may read and write it, so a
/// refused process can read the record, but not delete or rename it while it is open.
fn open_lock_file(path: &Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_SHARE_WRITE: u32 = 0x2;
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    options.open(path)
}

/// Replaces the lock file's contents with `bytes`. A reader that races this write sees a record that does not
/// decode, which names no holder; it never changes who holds the lock.
fn write_record(mut file: &File, bytes: &[u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.flush()
}

/// The holder record, or `None` when it is missing, longer than any record, or does not decode.
fn read_record(file: &mut File) -> Option<HolderRecord> {
    let mut bytes = Vec::with_capacity(holder::MAX_LEN + 1);
    file.seek(SeekFrom::Start(0)).ok()?;
    file.take(holder::MAX_LEN as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    HolderRecord::decode(&bytes).ok()
}

/// Nanoseconds since the Unix epoch, clamped to `i64`.
fn unix_nanos_now() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_nanos()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_nanos()).map_or(i64::MIN, |n| -n),
    }
}

fn emit_report(sink: &dyn EventSink, report: &SelfTestReport, policy: DurabilityPolicy) {
    if let Some(fs) = &report.fs {
        sink.emit(&Event::StorageDetected {
            dir: report.dir.clone(),
            fs: fs.clone(),
        });
    }
    if let Some(a) = report.alignment {
        sink.emit(&Event::AlignmentDetermined {
            dir: report.dir.clone(),
            memory_align: a.memory,
            offset_align: a.offset,
            logical_sector: a.logical_sector,
            physical_sector: a.physical_sector,
            source: a.source,
            half_rejected: a.half_rejected,
        });
    }
    if report.passed() {
        sink.emit(&Event::SelfTestPassed {
            dir: report.dir.clone(),
            pages: report.pages,
            page_size: report.page_size,
            micros: report.micros,
        });
    } else {
        sink.emit(&Event::SelfTestFailed {
            dir: report.dir.clone(),
            problems: report.problems.clone(),
            action: match policy {
                DurabilityPolicy::Refuse => FailureAction::Refused,
                DurabilityPolicy::Warn => FailureAction::Warned,
            },
        });
    }
}

/// A file in a [`Storage`]. Reads and writes pass through; a failed flush is handled by the instance's [`Mode`], and
/// once the instance is poisoned every call fails.
pub struct DurableFile {
    file: Box<dyn FileIo>,
    storage: Storage,
}

impl DurableFile {
    fn health(&self) -> io::Result<()> {
        self.storage.inner.health.check(&*self.storage.inner.sink)
    }

    pub fn storage(&self) -> &Storage {
        &self.storage
    }
}

impl FileIo for DurableFile {
    fn path(&self) -> &Path {
        self.file.path()
    }

    fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
        self.health()?;
        self.file.read_at(buf, at)
    }

    fn write_at(&self, buf: &[u8], at: u64) -> io::Result<usize> {
        self.health()?;
        self.file.write_at(buf, at)
    }

    fn sync_data(&self) -> io::Result<()> {
        self.health()?;
        self.file
            .sync_data()
            .map_err(|error| self.storage.flush_failed(self.file.path(), error))
    }

    fn sync_all(&self) -> io::Result<()> {
        self.health()?;
        self.file
            .sync_all()
            .map_err(|error| self.storage.flush_failed(self.file.path(), error))
    }

    fn allocate(&self, at: u64, len: u64) -> io::Result<()> {
        self.health()?;
        self.file.allocate(at, len)
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.health()?;
        self.file.set_len(len)
    }

    fn len(&self) -> io::Result<u64> {
        self.health()?;
        self.file.len()
    }
}
