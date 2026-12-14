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

/// How a fuzz target failed (DB 6, JAM-733).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FuzzCrashKind {
    /// The target panicked; the fuzz process caught it.
    Panic,
    /// The process died: an abort, a stack overflow or a fatal signal.
    Abort,
    /// One execution ran past the time limit.
    Timeout,
    /// One execution went past the memory limit, or an allocation failed.
    OutOfMemory,
}

impl FuzzCrashKind {
    pub fn label(self) -> &'static str {
        match self {
            FuzzCrashKind::Panic => "panic",
            FuzzCrashKind::Abort => "abort",
            FuzzCrashKind::Timeout => "timeout",
            FuzzCrashKind::OutOfMemory => "oom",
        }
    }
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
    /// Progress of one fuzz process (DB 6), emitted periodically.
    FuzzProgress {
        target: &'static str,
        /// Executions so far in this process.
        execs: u64,
        /// Executions per second over the last interval.
        execs_per_sec: u64,
        /// Coverage counters reached at least once.
        edges_hit: u64,
        /// Coverage counters in the instrumented code.
        edges_total: u64,
        corpus_size: u64,
    },
    /// An input reached new coverage and joined the corpus.
    FuzzNewInput {
        target: &'static str,
        /// New coverage features (counter and hit-count bucket) the input reached.
        edges_new: u64,
        size: u64,
    },
    /// A fuzz target failed. The input is saved under its hash.
    FuzzCrash {
        target: &'static str,
        kind: FuzzCrashKind,
        /// XXH3-64 of the crashing input, which names its regression file.
        input_hash: u64,
        /// The size of the input after shrinking.
        minimized_size: u64,
    },
    /// A logic oracle found results that disagree.
    LogicMismatch {
        /// `tlp`, `norec`, `pqs` or `diff`.
        oracle: &'static str,
        /// The engine whose result was wrong, for example `crossdb`, `sqlite` or `postgres`.
        engine: String,
        /// XXH3-64 of the query text.
        query_hash: u64,
    },
    /// A property test failed; its choice sequence was shrunk.
    PropFailed {
        property: String,
        seed: u64,
        /// Bytes in the shrunk choice sequence.
        shrunk_size: u64,
    },
    /// A page failed its checks on a read (DB 13, JAM-740). `page` is `class:index` (for example `16:1`); `problem` is
    /// `checksum`, `misdirected` or the header field that is wrong; `found` is the page the bytes name, when
    /// misdirected.
    PageChecksumFailed {
        file: String,
        page: String,
        offset: u64,
        problem: String,
        found: Option<String>,
    },
    /// A page that failed its checks has an image in the doublewrite file: a torn or damaged page that can be
    /// repaired. `sequence` is the doublewrite batch holding the newest image.
    PageTornDetected {
        file: String,
        page: String,
        offset: u64,
        sequence: u64,
    },
    /// A page was rewritten in place from its doublewrite image and flushed.
    PageTornRepaired {
        file: String,
        page: String,
        sequence: u64,
    },
    /// A page that failed its checks and could not be repaired was recorded in the quarantine log. `code` is the
    /// registry name of the failure (for example `PageChecksumMismatch`).
    PageQuarantined {
        file: String,
        page: String,
        code: String,
    },
    /// A quarantined page was released by `PageStore::release`.
    PageReleased {
        file: String,
        page: String,
        reason: String,
    },
    /// The Unicode tables this binary was built with (DB 24): built by `crossdb_unicode::collation::telemetry`.
    UnicodeTables {
        /// The Unicode Character Database version, for example `18.0.0`.
        unicode_version: &'static str,
        /// The CLDR release the collation data comes from, for example `49`.
        cldr_version: &'static str,
        /// The sort-key format collated keys are written in, `uca-sortkey/1`.
        sort_key_format: &'static str,
        /// The number of compiled CLDR tailorings.
        tailorings: u32,
    },
    /// The current version of every shipped collation (DB 24): `(name, version)`, the version written
    /// `<format>:<hash in hex>`.
    CollationVersions {
        versions: Vec<(&'static str, String)>,
    },
    /// An index whose keys were built under a collation version that is no longer current (DB 24); it must be
    /// rebuilt before it is used.
    CollationIndexStale {
        index: u64,
        collation: String,
        recorded_version: String,
        /// The name's version now; `None` when the name no longer resolves.
        current_version: Option<String>,
        /// `version-changed` or `no-longer-resolves`.
        reason: &'static str,
    },
    /// A write-ahead log segment no longer needed was renamed to a future segment's name for reuse (DB 16, JAM-743).
    WalSegmentRecycled { from: String, to: String },
    /// A retention hold was set: the log is kept from `lsn` onward for `name`.
    WalHoldSet { name: String, lsn: u64 },
    /// A retention hold was released; `lsn` is where it stood.
    WalHoldReleased { name: String, lsn: u64 },
    /// One retention hold keeps more than `limit` segments (the WAL option `hold_blocking_segments`): `segments` are
    /// kept only because of it.
    WalHoldBlocking {
        name: String,
        lsn: u64,
        segments: u64,
        limit: u64,
    },
    /// DB 17: crash recovery started. `checkpoint` is the latest checkpoint record's LSN (0 for none) and `start`
    /// the LSN where analysis reads from.
    RecoveryStarted { checkpoint: u64, start: u64 },
    /// DB 17: crash recovery finished: `losers` transactions undone, `records_redone` records applied to
    /// `pages_redone` pages, `log_bytes` of log read, in `duration_us` microseconds.
    RecoveryFinished {
        losers: u64,
        records_redone: u64,
        pages_redone: u64,
        log_bytes: u64,
        duration_us: u64,
    },
    /// DB 17: recovery rolled back transaction `txn`, which had not committed: `clrs` compensation records, then its
    /// abort record at `abort_lsn`.
    RecoveryLoserUndone { txn: u64, clrs: u64, abort_lsn: u64 },
    /// DB 17: a checkpoint record was written at `lsn` and named by the control file. `trigger` is `time`, `log`,
    /// `shutdown`, `recovery` or `request`.
    CheckpointTaken {
        lsn: u64,
        begin: u64,
        trigger: &'static str,
        txns: u64,
        pages: u64,
    },
    /// DB 28a: write transaction `txn` committed: its commit record is at `lsn` (0 when it changed nothing and wrote
    /// no record), it published `pages` pages, and `durability` is `durable` or `relaxed`.
    TxnCommit {
        txn: u64,
        lsn: u64,
        pages: u64,
        durability: &'static str,
    },
    /// DB 28a: write transaction `txn` rolled back: `clrs` compensation records, then its abort record at
    /// `abort_lsn` (0 when it changed nothing and wrote no record).
    TxnRollback { txn: u64, clrs: u64, abort_lsn: u64 },
    /// DB 28a: a write transaction waited `waited_ms` milliseconds for the writer's turn and gave up (`WriterBusy`).
    TxnBusy { waited_ms: u64 },
    /// DB 28a: a read transaction `age_ms` milliseconds old passed the age limit of `limit_ms` and its snapshot was
    /// released (`SnapshotTooOld`).
    TxnSnapshotTooOld { age_ms: u64, limit_ms: u64 },
    /// DB 14: write transaction `txn` spilled its first private page of size class `class` to `file` in `spill/`:
    /// its changes no longer fit the buffer pool's budget.
    BufferSpill { txn: u64, class: u8, file: String },
    /// DB 14: a page of `needed` bytes found no room: every frame that could be evicted is pinned, `pinned` bytes of
    /// the `budget` (`OutOfMemory`).
    BufferFull {
        needed: u64,
        budget: u64,
        pinned: u64,
    },
    /// DB 28: the version store (row undo and page copies) passed its byte limit: `bytes` of `limit`, while the
    /// oldest pinned snapshot is `oldest_age_ms` milliseconds old. Once per crossing; nothing is aborted.
    TxnVersionStoreLarge {
        bytes: u64,
        limit: u64,
        oldest_age_ms: u64,
    },
    /// DB 28: the background pruner removed `versions` row versions (`bytes` bytes) that no pinned snapshot can see.
    MvccPruned { versions: u64, bytes: u64 },
    /// DB 18: the online build of index object `index` finished and the index is ready: `entries` entries, after
    /// `rounds` catch-up rounds, in `ms` milliseconds (decisions 25 and 122 to 124).
    OnlineBuildDone {
        index: u64,
        entries: u64,
        rounds: u32,
        ms: u64,
    },
    /// DB 18: the online build of index object `index` did not finish, and its `pages` pages were freed: on open
    /// after a crash, or when the build failed (decision 124).
    OnlineBuildAbandoned { index: u64, pages: u64 },
    /// DB 18: a user's write split leaf `leaf` of the tree with root page `tree` (0 when unknown) `splits` times while
    /// the scheduler was on: an ordinary split the forecasts did not pre-empt (decisions 59 and 184). `forecast` says
    /// whether the leaf was forecast. `per_million` is the engine-wide fallback rate so far, in fallbacks per million
    /// writes counted while the scheduler was on.
    BtreeSplitFallback {
        leaf: u64,
        tree: u64,
        splits: u64,
        forecast: bool,
        per_million: u64,
    },
    /// DB 18: the scheduler rebuilt sources `first` to `last` of the adjacency index of edge table `edge_table` in
    /// `direction` (`out` or `in`): `pages_written` new CSR pages replaced `pages_freed` old ones and took in
    /// `delta_merged` delta entries (decisions 49, 59 and 239).
    CsrRebuilt {
        edge_table: u64,
        direction: &'static str,
        first: u64,
        last: u64,
        pages_written: u64,
        pages_freed: u64,
        delta_merged: u64,
    },
    /// DB 18: a scheduler decision, its undo, or the scheduler being switched off or on (decisions 40 and 176 to
    /// 180). `kind` is the job (`presplit`, `merge_deltas`, `compress`, `replace`, `undo`, `switch`); `pages` the
    /// pages it changed; `records` the records it moved; `reason` a short code; `urgency_milli` the job's urgency in
    /// thousandths of a period (`None` for the fixed low priority); `rate_milli` and `error_milli` the forecast rate
    /// and error that triggered it, in thousandths; `lsn` its system transaction's commit LSN (0 when it changed
    /// nothing); `undoes` the decision an undo reverses.
    Decision {
        id: u64,
        kind: &'static str,
        pages: Vec<u64>,
        records: u64,
        reason: &'static str,
        urgency_milli: Option<u64>,
        rate_milli: i64,
        error_milli: u64,
        lsn: u64,
        undoes: Option<u64>,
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
            Event::FuzzProgress { .. } => "fuzz.progress",
            Event::FuzzNewInput { .. } => "fuzz.new_input",
            Event::FuzzCrash { .. } => "fuzz.crash",
            Event::LogicMismatch { .. } => "logic.mismatch",
            Event::PropFailed { .. } => "prop.failed",
            Event::PageChecksumFailed { .. } => "page.checksum_failed",
            Event::PageTornDetected { .. } => "page.torn_detected",
            Event::PageTornRepaired { .. } => "page.torn_repaired",
            Event::PageQuarantined { .. } => "page.quarantined",
            Event::PageReleased { .. } => "page.released",
            Event::UnicodeTables { .. } => "unicode.tables",
            Event::CollationVersions { .. } => "collation.versions",
            Event::CollationIndexStale { .. } => "collation.index_stale",
            Event::WalSegmentRecycled { .. } => "wal.segment_recycled",
            Event::WalHoldSet { .. } => "wal.hold_set",
            Event::WalHoldReleased { .. } => "wal.hold_released",
            Event::WalHoldBlocking { .. } => "wal.hold_blocking",
            Event::RecoveryStarted { .. } => "recovery.started",
            Event::RecoveryFinished { .. } => "recovery.finished",
            Event::RecoveryLoserUndone { .. } => "recovery.loser_undone",
            Event::CheckpointTaken { .. } => "checkpoint.taken",
            Event::TxnCommit { .. } => "txn.commit",
            Event::TxnRollback { .. } => "txn.rollback",
            Event::TxnBusy { .. } => "txn.busy",
            Event::TxnSnapshotTooOld { .. } => "txn.snapshot_too_old",
            Event::BufferSpill { .. } => "buffer.spill",
            Event::BufferFull { .. } => "buffer.full",
            Event::TxnVersionStoreLarge { .. } => "txn.version_store_large",
            Event::MvccPruned { .. } => "mvcc.pruned",
            Event::OnlineBuildDone { .. } => "btree.online_build_done",
            Event::OnlineBuildAbandoned { .. } => "btree.online_build_abandoned",
            Event::BtreeSplitFallback { .. } => "btree.split_fallback",
            Event::CsrRebuilt { .. } => "graph.csr_rebuilt",
            Event::Decision { .. } => "crossdb.decisions",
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
            Event::FuzzProgress {
                target,
                execs,
                execs_per_sec,
                edges_hit,
                edges_total,
                corpus_size,
            } => {
                f.push(("target", target.to_string()));
                f.push(("execs", execs.to_string()));
                f.push(("execs_per_sec", execs_per_sec.to_string()));
                f.push(("edges_hit", edges_hit.to_string()));
                f.push(("edges_total", edges_total.to_string()));
                f.push(("corpus_size", corpus_size.to_string()));
            }
            Event::FuzzNewInput {
                target,
                edges_new,
                size,
            } => {
                f.push(("target", target.to_string()));
                f.push(("edges_new", edges_new.to_string()));
                f.push(("size", size.to_string()));
            }
            Event::FuzzCrash {
                target,
                kind,
                input_hash,
                minimized_size,
            } => {
                f.push(("target", target.to_string()));
                f.push(("kind", kind.label().to_string()));
                f.push(("input_hash", format!("{input_hash:016x}")));
                f.push(("minimized_size", minimized_size.to_string()));
            }
            Event::LogicMismatch {
                oracle,
                engine,
                query_hash,
            } => {
                f.push(("oracle", oracle.to_string()));
                f.push(("engine", engine.clone()));
                f.push(("query_hash", format!("{query_hash:016x}")));
            }
            Event::PropFailed {
                property,
                seed,
                shrunk_size,
            } => {
                f.push(("property", property.clone()));
                f.push(("seed", seed.to_string()));
                f.push(("shrunk_size", shrunk_size.to_string()));
            }
            Event::PageChecksumFailed {
                file,
                page,
                offset,
                problem,
                found,
            } => {
                f.push(("file", file.clone()));
                f.push(("page", page.clone()));
                f.push(("offset", offset.to_string()));
                f.push(("problem", problem.clone()));
                if let Some(found) = found {
                    f.push(("found", found.clone()));
                }
            }
            Event::PageTornDetected {
                file,
                page,
                offset,
                sequence,
            } => {
                f.push(("file", file.clone()));
                f.push(("page", page.clone()));
                f.push(("offset", offset.to_string()));
                f.push(("sequence", sequence.to_string()));
            }
            Event::PageTornRepaired {
                file,
                page,
                sequence,
            } => {
                f.push(("file", file.clone()));
                f.push(("page", page.clone()));
                f.push(("sequence", sequence.to_string()));
            }
            Event::PageQuarantined { file, page, code } => {
                f.push(("file", file.clone()));
                f.push(("page", page.clone()));
                f.push(("code", code.clone()));
            }
            Event::PageReleased { file, page, reason } => {
                f.push(("file", file.clone()));
                f.push(("page", page.clone()));
                f.push(("reason", reason.clone()));
            }
            Event::UnicodeTables {
                unicode_version,
                cldr_version,
                sort_key_format,
                tailorings,
            } => {
                f.push(("unicode_version", unicode_version.to_string()));
                f.push(("cldr_version", cldr_version.to_string()));
                f.push(("sort_key_format", sort_key_format.to_string()));
                f.push(("tailorings", tailorings.to_string()));
            }
            Event::CollationVersions { versions } => {
                for (name, version) in versions {
                    f.push((name, version.clone()));
                }
            }
            Event::CollationIndexStale {
                index,
                collation,
                recorded_version,
                current_version,
                reason,
            } => {
                f.push(("index", index.to_string()));
                f.push(("collation", collation.clone()));
                f.push(("recorded_version", recorded_version.clone()));
                if let Some(v) = current_version {
                    f.push(("current_version", v.clone()));
                }
                f.push(("reason", reason.to_string()));
            }
            Event::WalSegmentRecycled { from, to } => {
                f.push(("from", from.clone()));
                f.push(("to", to.clone()));
            }
            Event::WalHoldSet { name, lsn } | Event::WalHoldReleased { name, lsn } => {
                f.push(("name", name.clone()));
                f.push(("lsn", lsn.to_string()));
            }
            Event::WalHoldBlocking {
                name,
                lsn,
                segments,
                limit,
            } => {
                f.push(("name", name.clone()));
                f.push(("lsn", lsn.to_string()));
                f.push(("segments", segments.to_string()));
                f.push(("limit", limit.to_string()));
            }
            Event::RecoveryStarted { checkpoint, start } => {
                f.push(("checkpoint", checkpoint.to_string()));
                f.push(("start", start.to_string()));
            }
            Event::RecoveryFinished {
                losers,
                records_redone,
                pages_redone,
                log_bytes,
                duration_us,
            } => {
                f.push(("losers", losers.to_string()));
                f.push(("records_redone", records_redone.to_string()));
                f.push(("pages_redone", pages_redone.to_string()));
                f.push(("log_bytes", log_bytes.to_string()));
                f.push(("duration_us", duration_us.to_string()));
            }
            Event::RecoveryLoserUndone {
                txn,
                clrs,
                abort_lsn,
            } => {
                f.push(("txn", txn.to_string()));
                f.push(("clrs", clrs.to_string()));
                f.push(("abort_lsn", abort_lsn.to_string()));
            }
            Event::CheckpointTaken {
                lsn,
                begin,
                trigger,
                txns,
                pages,
            } => {
                f.push(("lsn", lsn.to_string()));
                f.push(("begin", begin.to_string()));
                f.push(("trigger", trigger.to_string()));
                f.push(("txns", txns.to_string()));
                f.push(("pages", pages.to_string()));
            }
            Event::TxnCommit {
                txn,
                lsn,
                pages,
                durability,
            } => {
                f.push(("txn", txn.to_string()));
                f.push(("lsn", lsn.to_string()));
                f.push(("pages", pages.to_string()));
                f.push(("durability", durability.to_string()));
            }
            Event::TxnRollback {
                txn,
                clrs,
                abort_lsn,
            } => {
                f.push(("txn", txn.to_string()));
                f.push(("clrs", clrs.to_string()));
                f.push(("abort_lsn", abort_lsn.to_string()));
            }
            Event::TxnBusy { waited_ms } => f.push(("waited_ms", waited_ms.to_string())),
            Event::TxnSnapshotTooOld { age_ms, limit_ms } => {
                f.push(("age_ms", age_ms.to_string()));
                f.push(("limit_ms", limit_ms.to_string()));
            }
            Event::BufferSpill { txn, class, file } => {
                f.push(("txn", txn.to_string()));
                f.push(("class", class.to_string()));
                f.push(("file", file.clone()));
            }
            Event::BufferFull {
                needed,
                budget,
                pinned,
            } => {
                f.push(("needed", needed.to_string()));
                f.push(("budget", budget.to_string()));
                f.push(("pinned", pinned.to_string()));
            }
            Event::TxnVersionStoreLarge {
                bytes,
                limit,
                oldest_age_ms,
            } => {
                f.push(("bytes", bytes.to_string()));
                f.push(("limit", limit.to_string()));
                f.push(("oldest_age_ms", oldest_age_ms.to_string()));
            }
            Event::MvccPruned { versions, bytes } => {
                f.push(("versions", versions.to_string()));
                f.push(("bytes", bytes.to_string()));
            }
            Event::OnlineBuildDone {
                index,
                entries,
                rounds,
                ms,
            } => {
                f.push(("index", index.to_string()));
                f.push(("entries", entries.to_string()));
                f.push(("rounds", rounds.to_string()));
                f.push(("ms", ms.to_string()));
            }
            Event::OnlineBuildAbandoned { index, pages } => {
                f.push(("index", index.to_string()));
                f.push(("pages", pages.to_string()));
            }
            Event::BtreeSplitFallback {
                leaf,
                tree,
                splits,
                forecast,
                per_million,
            } => {
                f.push(("leaf", leaf.to_string()));
                f.push(("tree", tree.to_string()));
                f.push(("splits", splits.to_string()));
                f.push(("forecast", forecast.to_string()));
                f.push(("per_million", per_million.to_string()));
            }
            Event::CsrRebuilt {
                edge_table,
                direction,
                first,
                last,
                pages_written,
                pages_freed,
                delta_merged,
            } => {
                f.push(("edge_table", edge_table.to_string()));
                f.push(("direction", direction.to_string()));
                f.push(("first", first.to_string()));
                f.push(("last", last.to_string()));
                f.push(("pages_written", pages_written.to_string()));
                f.push(("pages_freed", pages_freed.to_string()));
                f.push(("delta_merged", delta_merged.to_string()));
            }
            Event::Decision {
                id,
                kind,
                pages,
                records,
                reason,
                urgency_milli,
                rate_milli,
                error_milli,
                lsn,
                undoes,
            } => {
                f.push(("id", id.to_string()));
                f.push(("kind", kind.to_string()));
                f.push((
                    "pages",
                    pages
                        .iter()
                        .map(u64::to_string)
                        .collect::<Vec<_>>()
                        .join(","),
                ));
                f.push(("records", records.to_string()));
                f.push(("reason", reason.to_string()));
                f.push((
                    "urgency_milli",
                    urgency_milli.map_or_else(|| "none".to_string(), |u| u.to_string()),
                ));
                f.push(("rate_milli", rate_milli.to_string()));
                f.push(("error_milli", error_milli.to_string()));
                f.push(("lsn", lsn.to_string()));
                f.push((
                    "undoes",
                    undoes.map_or_else(|| "none".to_string(), |u| u.to_string()),
                ));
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
    fn unicode_events_have_stable_kv_lines() {
        let tables = Event::UnicodeTables {
            unicode_version: "18.0.0",
            cldr_version: "49",
            sort_key_format: "uca-sortkey/1",
            tailorings: 13,
        };
        assert_eq!(
            tables.kv_line(),
            "event=unicode.tables unicode_version=18.0.0 cldr_version=49 sort_key_format=uca-sortkey/1 tailorings=13"
        );
        let versions = Event::CollationVersions {
            versions: vec![("und", "2:ab".into()), ("sv", "2:cd".into())],
        };
        assert_eq!(
            versions.kv_line(),
            "event=collation.versions und=2:ab sv=2:cd"
        );
        let gone = Event::CollationIndexStale {
            index: 7,
            collation: "xx-u-co-old".into(),
            recorded_version: "2:ab".into(),
            current_version: None,
            reason: "no-longer-resolves",
        };
        assert_eq!(
            gone.kv_line(),
            "event=collation.index_stale index=7 collation=xx-u-co-old recorded_version=2:ab reason=no-longer-resolves"
        );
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
    #[test]
    fn fuzz_events_have_stable_lines() {
        let progress = Event::FuzzProgress {
            target: "varint",
            execs: 1_000_000,
            execs_per_sec: 250_000,
            edges_hit: 412,
            edges_total: 9000,
            corpus_size: 37,
        };
        assert_eq!(
            progress.kv_line(),
            "event=fuzz.progress target=varint execs=1000000 execs_per_sec=250000 edges_hit=412 edges_total=9000 \
             corpus_size=37"
        );
        let new = Event::FuzzNewInput {
            target: "varint",
            edges_new: 3,
            size: 11,
        };
        assert_eq!(
            new.kv_line(),
            "event=fuzz.new_input target=varint edges_new=3 size=11"
        );
        for (kind, label) in [
            (FuzzCrashKind::Panic, "panic"),
            (FuzzCrashKind::Abort, "abort"),
            (FuzzCrashKind::Timeout, "timeout"),
            (FuzzCrashKind::OutOfMemory, "oom"),
        ] {
            let crash = Event::FuzzCrash {
                target: "planted",
                kind,
                input_hash: 0xAB,
                minimized_size: 9,
            };
            assert_eq!(
                crash.kv_line(),
                format!(
                    "event=fuzz.crash target=planted kind={label} input_hash=00000000000000ab minimized_size=9"
                )
            );
        }
        let mismatch = Event::LogicMismatch {
            oracle: "tlp",
            engine: "crossdb".to_string(),
            query_hash: u64::MAX,
        };
        assert_eq!(
            mismatch.kv_line(),
            "event=logic.mismatch oracle=tlp engine=crossdb query_hash=ffffffffffffffff"
        );
        let prop = Event::PropFailed {
            property: "varint round trip".to_string(),
            seed: 42,
            shrunk_size: 2,
        };
        assert_eq!(
            prop.kv_line(),
            "event=prop.failed property=\"varint round trip\" seed=42 shrunk_size=2"
        );
    }
}
