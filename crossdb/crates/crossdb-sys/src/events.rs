//! Structured events for observability (rule 8).
//!
//! The platform layer reports what it found and what went wrong as typed [`Event`]s, not log strings. A caller
//! passes an [`EventSink`]; DB 11 (JAM-738) adds the exporter. Three sinks exist today: [`NoopSink`] (the default),
//! [`RecordingSink`] (tests) and [`WriterSink`] (one `key=value` line per event, used by the demo).

use std::fmt::Write as _;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::fs::FsInfo;

/// Where the direct-I/O alignment came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignmentSource {
    /// Linux `statx` with `STATX_DIOALIGN`.
    Statx,
    /// Windows `FILE_STORAGE_INFO` and, when available, `IOCTL_STORAGE_QUERY_PROPERTY`.
    StorageInfo,
    /// The OS gave nothing usable; found by trying 512, 1024, 2048 and 4096.
    Trial,
}

impl AlignmentSource {
    pub fn label(self) -> &'static str {
        match self {
            AlignmentSource::Statx => "statx",
            AlignmentSource::StorageInfo => "storage-info",
            AlignmentSource::Trial => "trial",
        }
    }
}

/// One reason the durability self-test failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageProblem {
    /// NFS, SMB/CIFS or any Windows network signal.
    NetworkFileSystem { detail: String },
    /// tmpfs or ramfs.
    VolatileFileSystem { name: String },
    /// A FUSE file system.
    FuseFileSystem,
    /// Opening with direct I/O was rejected.
    NoDirectIo { error: String },
    /// No alignment worked for direct I/O.
    NoAlignment,
    /// Preallocation (`fallocate` / allocation size) is not supported.
    PreallocationUnsupported { error: String },
    /// A step of the probe failed (create, write, flush, directory flush, re-read, delete).
    Io { step: &'static str, error: String },
    /// A re-read probe page differs from what was written.
    Mismatch { page: u32 },
}

impl StorageProblem {
    pub fn code(&self) -> &'static str {
        match self {
            StorageProblem::NetworkFileSystem { .. } => "network-file-system",
            StorageProblem::VolatileFileSystem { .. } => "volatile-file-system",
            StorageProblem::FuseFileSystem => "fuse-file-system",
            StorageProblem::NoDirectIo { .. } => "no-direct-io",
            StorageProblem::NoAlignment => "no-alignment",
            StorageProblem::PreallocationUnsupported { .. } => "preallocation-unsupported",
            StorageProblem::Io { .. } => "io-error",
            StorageProblem::Mismatch { .. } => "misread",
        }
    }

    pub fn describe(&self) -> String {
        match self {
            StorageProblem::NetworkFileSystem { detail } => {
                format!("network file system ({detail})")
            }
            StorageProblem::VolatileFileSystem { name } => {
                format!("volatile file system ({name}): data is lost on reboot")
            }
            StorageProblem::FuseFileSystem => {
                "FUSE file system: flush guarantees are unknown".to_string()
            }
            StorageProblem::NoDirectIo { error } => format!("direct I/O rejected: {error}"),
            StorageProblem::NoAlignment => "no direct-I/O alignment works".to_string(),
            StorageProblem::PreallocationUnsupported { error } => {
                format!("preallocation unsupported: {error}")
            }
            StorageProblem::Io { step, error } => format!("{step} failed: {error}"),
            StorageProblem::Mismatch { page } => {
                format!("probe page {page} read back different bytes")
            }
        }
    }
}

/// What the self-test did about a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureAction {
    /// The default: the database does not open.
    Refused,
    /// `DurabilityPolicy::Warn` was set: the database opens and this event is emitted on every open.
    Warned,
}

/// What happened after a failed flush. A flush is never retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushAction {
    /// Server mode: the process aborts, and recovery runs when it restarts.
    Abort,
    /// Embedded mode: the instance is poisoned; every call fails until it is reopened, which runs recovery.
    Poison,
}

/// The holder of a data directory's lock, as its holder record names it (DB 17a).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockHolder {
    pub pid: u32,
    pub host: String,
    /// `server` or `embedded`.
    pub mode: &'static str,
    /// The holder's CrossDB version.
    pub version: String,
    /// When the holder took the lock, in UTC (`2026-12-09T14:02:11Z`).
    pub since: String,
}

/// A structured platform event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The file system of a data directory.
    StorageDetected { dir: PathBuf, fs: FsInfo },
    /// The direct-I/O alignment chosen for a data directory.
    AlignmentDetermined {
        dir: PathBuf,
        memory_align: u32,
        offset_align: u32,
        logical_sector: Option<u32>,
        physical_sector: Option<u32>,
        source: AlignmentSource,
        /// Whether a transfer at half the alignment was rejected by the OS (`None`: not tried).
        half_rejected: Option<bool>,
    },
    /// `Storage::open` refused a data directory because another open file holds its lock (DB 17a). `holder` is
    /// `None` when the holder record is missing or does not decode; only the OS lock decides that the directory is
    /// held.
    DirectoryInUse {
        dir: PathBuf,
        holder: Option<LockHolder>,
    },
    /// The durability self-test passed.
    SelfTestPassed {
        dir: PathBuf,
        pages: u32,
        page_size: u32,
        micros: u64,
    },
    /// The durability self-test failed.
    SelfTestFailed {
        dir: PathBuf,
        problems: Vec<StorageProblem>,
        action: FailureAction,
    },
    /// A flush (`fdatasync`, `fsync`, `FlushFileBuffers`) failed.
    FlushFailed {
        path: PathBuf,
        error: String,
        os_code: Option<i32>,
        action: FlushAction,
    },
    /// An embedded instance refused a call because an earlier flush failed.
    InstancePoisoned { reason: String },
    /// The async runtime probed a completion interface (DB 3): `io_uring` on Linux, `iocp` on Windows.
    RuntimeProbe {
        interface: &'static str,
        available: bool,
        /// The kernel, features and operations found, or why the interface cannot be used.
        detail: String,
    },
    /// The reactor the async runtime runs on.
    RuntimeReactor {
        /// `io_uring`, `iocp` or `fallback`.
        reactor: &'static str,
        /// What the configuration asked for: `auto`, `io_uring`, `iocp` or `fallback`.
        requested: &'static str,
        cores: u32,
        pinned: bool,
        /// Why the fallback was chosen, when it was not requested.
        reason: Option<String>,
    },
    /// The SIMD tiers this CPU has and the one each primitive kernel uses (DB 4): built by
    /// `crossdb_prims::simd::dispatch_report` and emitted by the runtime at start, after `runtime.probe`.
    PrimsDispatch {
        /// `x86_64` or `aarch64`.
        arch: &'static str,
        /// Every CPU feature checked, and whether this CPU has it.
        features: Vec<(&'static str, bool)>,
        /// The tiers this CPU can run, scalar first.
        tiers: Vec<&'static str>,
        /// `(kernel, tier)` for each kernel family.
        kernels: Vec<(&'static str, &'static str)>,
    },
    /// A core runs without a registered resource (`buffers` or `files`) because registering it failed.
    RuntimeRegistrationSkipped {
        core: u32,
        resource: &'static str,
        error: String,
    },
}

impl Event {
    /// A stable, dotted event name.
    pub fn name(&self) -> &'static str {
        match self {
            Event::StorageDetected { .. } => "storage.detected",
            Event::AlignmentDetermined { .. } => "storage.alignment",
            Event::DirectoryInUse { .. } => "storage.in_use",
            Event::SelfTestPassed { .. } => "selftest.passed",
            Event::SelfTestFailed { .. } => "selftest.failed",
            Event::FlushFailed { .. } => "flush.failed",
            Event::InstancePoisoned { .. } => "instance.poisoned",
            Event::RuntimeProbe { .. } => "runtime.probe",
            Event::RuntimeReactor { .. } => "runtime.reactor",
            Event::RuntimeRegistrationSkipped { .. } => "runtime.registration_skipped",
            Event::PrimsDispatch { .. } => "prims.dispatch",
        }
    }

    /// The fields as `(key, value)` pairs, in a fixed order.
    pub fn fields(&self) -> Vec<(&'static str, String)> {
        let mut f = Vec::new();
        match self {
            Event::StorageDetected { dir, fs } => {
                f.push(("dir", dir.display().to_string()));
                f.push(("fs", fs.kind.label().to_string()));
                f.push(("fs_name", fs.name.clone()));
                f.push(("remote", fs.is_remote().to_string()));
                f.push(("volatile", fs.volatile.to_string()));
                if fs.is_remote() {
                    let signals: Vec<String> =
                        fs.remote_signals.iter().map(|s| s.to_string()).collect();
                    f.push(("remote_signals", signals.join(",")));
                }
            }
            Event::AlignmentDetermined {
                dir,
                memory_align,
                offset_align,
                logical_sector,
                physical_sector,
                source,
                half_rejected,
            } => {
                f.push(("dir", dir.display().to_string()));
                f.push(("memory_align", memory_align.to_string()));
                f.push(("offset_align", offset_align.to_string()));
                if let Some(v) = logical_sector {
                    f.push(("logical_sector", v.to_string()));
                }
                if let Some(v) = physical_sector {
                    f.push(("physical_sector", v.to_string()));
                }
                f.push(("source", source.label().to_string()));
                if let Some(v) = half_rejected {
                    f.push(("half_rejected", v.to_string()));
                }
            }
            Event::DirectoryInUse { dir, holder } => {
                f.push(("dir", dir.display().to_string()));
                match holder {
                    Some(h) => {
                        f.push(("pid", h.pid.to_string()));
                        f.push(("host", h.host.clone()));
                        f.push(("mode", h.mode.to_string()));
                        f.push(("version", h.version.clone()));
                        f.push(("since", h.since.clone()));
                    }
                    None => f.push(("holder", "unreadable".to_string())),
                }
            }
            Event::SelfTestPassed {
                dir,
                pages,
                page_size,
                micros,
            } => {
                f.push(("dir", dir.display().to_string()));
                f.push(("pages", pages.to_string()));
                f.push(("page_size", page_size.to_string()));
                f.push(("micros", micros.to_string()));
            }
            Event::SelfTestFailed {
                dir,
                problems,
                action,
            } => {
                f.push(("dir", dir.display().to_string()));
                let codes: Vec<&str> = problems.iter().map(|p| p.code()).collect();
                f.push(("problems", codes.join(",")));
                let details: Vec<String> = problems.iter().map(|p| p.describe()).collect();
                f.push(("detail", details.join("; ")));
                f.push((
                    "action",
                    match action {
                        FailureAction::Refused => "refused",
                        FailureAction::Warned => "warned",
                    }
                    .to_string(),
                ));
            }
            Event::FlushFailed {
                path,
                error,
                os_code,
                action,
            } => {
                f.push(("path", path.display().to_string()));
                f.push(("error", error.clone()));
                if let Some(code) = os_code {
                    f.push(("os_code", code.to_string()));
                }
                f.push((
                    "action",
                    match action {
                        FlushAction::Abort => "abort",
                        FlushAction::Poison => "poison",
                    }
                    .to_string(),
                ));
            }
            Event::InstancePoisoned { reason } => f.push(("reason", reason.clone())),
            Event::RuntimeProbe {
                interface,
                available,
                detail,
            } => {
                f.push(("interface", interface.to_string()));
                f.push(("available", available.to_string()));
                f.push(("detail", detail.clone()));
            }
            Event::RuntimeReactor {
                reactor,
                requested,
                cores,
                pinned,
                reason,
            } => {
                f.push(("reactor", reactor.to_string()));
                f.push(("requested", requested.to_string()));
                f.push(("cores", cores.to_string()));
                f.push(("pinned", pinned.to_string()));
                if let Some(r) = reason {
                    f.push(("reason", r.clone()));
                }
            }
            Event::PrimsDispatch {
                arch,
                features,
                tiers,
                kernels,
            } => {
                let list = |want: bool| {
                    let names: Vec<&str> = features
                        .iter()
                        .filter(|(_, has)| *has == want)
                        .map(|(n, _)| *n)
                        .collect();
                    if names.is_empty() {
                        "none".to_string()
                    } else {
                        names.join(",")
                    }
                };
                f.push(("arch", arch.to_string()));
                f.push(("features", list(true)));
                f.push(("missing", list(false)));
                f.push(("tiers", tiers.join(",")));
                let k: Vec<String> = kernels.iter().map(|(k, t)| format!("{k}:{t}")).collect();
                f.push(("kernels", k.join(",")));
            }
            Event::RuntimeRegistrationSkipped {
                core,
                resource,
                error,
            } => {
                f.push(("core", core.to_string()));
                f.push(("resource", resource.to_string()));
                f.push(("error", error.clone()));
            }
        }
        f
    }

    /// `event=<name> key=value ...`; values with spaces, quotes or `=` are quoted with `"` and `\` escapes.
    pub fn kv_line(&self) -> String {
        self.kv_line_mapped(|value| value)
    }

    /// [`Event::kv_line`], with every value passed through `map` before quoting (for example, to shorten paths for
    /// display).
    pub fn kv_line_mapped(&self, map: impl Fn(String) -> String) -> String {
        let mut line = format!("event={}", self.name());
        for (key, value) in self.fields() {
            let _ = write!(line, " {key}={}", quote(&map(value)));
        }
        line
    }
}

fn quote(value: &str) -> String {
    let plain = !value.is_empty()
        && !value
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '=' || c == '\\');
    if plain {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Receives events. Implementations must be cheap and must not fail the caller.
pub trait EventSink: Send + Sync {
    fn emit(&self, event: &Event);
}

/// Drops every event.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSink;

impl EventSink for NoopSink {
    fn emit(&self, _event: &Event) {}
}

/// Keeps every event, for tests.
#[derive(Debug, Default)]
pub struct RecordingSink {
    events: Mutex<Vec<Event>>,
}

impl RecordingSink {
    pub fn new() -> RecordingSink {
        RecordingSink::default()
    }

    /// A copy of the events so far, in order.
    pub fn events(&self) -> Vec<Event> {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// The names of the events so far, in order.
    pub fn names(&self) -> Vec<&'static str> {
        self.events().iter().map(|e| e.name()).collect()
    }
}

impl EventSink for RecordingSink {
    fn emit(&self, event: &Event) {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(event.clone());
    }
}

/// Writes one [`Event::kv_line`] per event to a writer, such as stderr.
pub struct WriterSink<W: Write + Send> {
    writer: Mutex<W>,
}

impl<W: Write + Send> WriterSink<W> {
    pub fn new(writer: W) -> WriterSink<W> {
        WriterSink {
            writer: Mutex::new(writer),
        }
    }

    pub fn into_inner(self) -> W {
        self.writer.into_inner().unwrap_or_else(|p| p.into_inner())
    }
}

impl WriterSink<std::io::Stderr> {
    pub fn stderr() -> WriterSink<std::io::Stderr> {
        WriterSink::new(std::io::stderr())
    }
}

impl<W: Write + Send> EventSink for WriterSink<W> {
    fn emit(&self, event: &Event) {
        let mut writer = self.writer.lock().unwrap_or_else(|p| p.into_inner());
        // An event that cannot be written is dropped: observability must never fail the engine.
        let _ = writeln!(writer, "{}", event.kv_line());
        let _ = writer.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::{FsInfo, magic};

    #[test]
    fn kv_lines_are_stable_and_quoted() {
        let event = Event::StorageDetected {
            dir: PathBuf::from("/data"),
            fs: FsInfo::from_linux_magic(magic::NFS),
        };
        assert_eq!(
            event.kv_line(),
            "event=storage.detected dir=/data fs=nfs fs_name=\"nfs (0x6969)\" remote=true volatile=false remote_signals=\"statfs f_type 0x6969\""
        );
        let failed = Event::SelfTestFailed {
            dir: PathBuf::from("/data"),
            problems: vec![
                StorageProblem::FuseFileSystem,
                StorageProblem::Mismatch { page: 3 },
            ],
            action: FailureAction::Refused,
        };
        assert_eq!(
            failed.kv_line(),
            "event=selftest.failed dir=/data problems=fuse-file-system,misread detail=\"FUSE file system: flush guarantees are unknown; probe page 3 read back different bytes\" action=refused"
        );
        assert_eq!(
            failed.kv_line_mapped(|v| v.replace("/data", "D")),
            failed.kv_line().replace("/data", "D")
        );
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote(""), "\"\"");
    }

    #[test]
    fn in_use_events_name_the_holder_or_say_it_is_unreadable() {
        let named = Event::DirectoryInUse {
            dir: PathBuf::from("/data"),
            holder: Some(LockHolder {
                pid: 4120,
                host: "db1".into(),
                mode: "embedded",
                version: "0.1.0".into(),
                since: "2026-12-09T14:02:11Z".into(),
            }),
        };
        assert_eq!(
            named.kv_line(),
            "event=storage.in_use dir=/data pid=4120 host=db1 mode=embedded version=0.1.0 since=2026-12-09T14:02:11Z"
        );
        let unknown = Event::DirectoryInUse {
            dir: PathBuf::from("/data"),
            holder: None,
        };
        assert_eq!(
            unknown.kv_line(),
            "event=storage.in_use dir=/data holder=unreadable"
        );
    }

    #[test]
    fn sinks_record_and_write() {
        let recording = RecordingSink::new();
        let poisoned = Event::InstancePoisoned {
            reason: "flush failed".into(),
        };
        recording.emit(&poisoned);
        assert_eq!(recording.names(), vec!["instance.poisoned"]);

        let writer = WriterSink::new(Vec::new());
        writer.emit(&poisoned);
        assert_eq!(
            String::from_utf8(writer.into_inner()).unwrap(),
            "event=instance.poisoned reason=\"flush failed\"\n"
        );
        NoopSink.emit(&poisoned);
    }

    #[test]
    fn runtime_events_have_stable_lines() {
        let dispatch = Event::PrimsDispatch {
            arch: "x86_64",
            features: vec![("sse4.2", true), ("avx2", true), ("avx512f", false)],
            tiers: vec!["scalar", "sse4.2", "avx2"],
            kernels: vec![("crc32c", "sse4.2"), ("compare", "avx2")],
        };
        assert_eq!(
            dispatch.kv_line(),
            "event=prims.dispatch arch=x86_64 features=sse4.2,avx2 missing=avx512f tiers=scalar,sse4.2,avx2 kernels=crc32c:sse4.2,compare:avx2"
        );
        let probe = Event::RuntimeProbe {
            interface: "io_uring",
            available: false,
            detail: "io_uring_setup failed: errno 1".into(),
        };
        assert_eq!(
            probe.kv_line(),
            "event=runtime.probe interface=io_uring available=false detail=\"io_uring_setup failed: errno 1\""
        );
        let chosen = Event::RuntimeReactor {
            reactor: "fallback",
            requested: "auto",
            cores: 4,
            pinned: true,
            reason: Some("io_uring unavailable".into()),
        };
        assert_eq!(
            chosen.kv_line(),
            "event=runtime.reactor reactor=fallback requested=auto cores=4 pinned=true reason=\"io_uring unavailable\""
        );
        let forced = Event::RuntimeReactor {
            reactor: "io_uring",
            requested: "io_uring",
            cores: 1,
            pinned: false,
            reason: None,
        };
        assert!(!forced.kv_line().contains("reason"));
        let skipped = Event::RuntimeRegistrationSkipped {
            core: 2,
            resource: "buffers",
            error: "ENOMEM".into(),
        };
        assert_eq!(
            skipped.kv_line(),
            "event=runtime.registration_skipped core=2 resource=buffers error=ENOMEM"
        );
    }
}
