//! crossdb-sys on DB 11's error model and telemetry (JAM-738).
//!
//! - Every error type here implements [`Diagnostic`]: its registry [`Code`] and its fields.
//! - [`TelemetrySink`] is an [`EventSink`] that hands each [`Event`] to a [`Telemetry`] hub as a log record named
//!   after the event, with the event's fields as string attributes. With the hub's console exporter in key=value
//!   style, each line is byte-identical to [`Event::kv_line`].

use std::sync::Arc;

use crossdb_diag::error::{Diagnostic, Field};
use crossdb_diag::telemetry::Severity;
use crossdb_diag::{Code, Telemetry};

use crate::aligned::AlignError;
use crate::events::{Event, EventSink, StorageProblem};

impl std::fmt::Display for StorageProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

/// `StorageProblem` also has an inherent `code()` that returns its short label (for example `misread`). A bare
/// `p.code()` picks that one; call `Diagnostic::code(&p)` for the registry code.
impl Diagnostic for StorageProblem {
    fn code(&self) -> Code {
        match self {
            StorageProblem::NetworkFileSystem { .. } => Code::StorageNetworkFileSystem,
            StorageProblem::VolatileFileSystem { .. } => Code::StorageVolatileFileSystem,
            StorageProblem::FuseFileSystem => Code::StorageFuseFileSystem,
            StorageProblem::NoDirectIo { .. } => Code::StorageNoDirectIo,
            StorageProblem::NoAlignment => Code::StorageNoAlignment,
            StorageProblem::PreallocationUnsupported { .. } => {
                Code::StoragePreallocationUnsupported
            }
            StorageProblem::Io { .. } => Code::StorageProbeFailed,
            StorageProblem::Mismatch { .. } => Code::StorageProbeMismatch,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        out.push(Field::new("problem", StorageProblem::code(self)));
        match self {
            StorageProblem::Io { step, .. } => out.push(Field::new("step", *step)),
            StorageProblem::Mismatch { page } => out.push(Field::new("page", *page)),
            _ => {}
        }
    }
}

impl Diagnostic for AlignError {
    fn code(&self) -> Code {
        Code::InvalidArgument
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if let AlignError::BadAlignment { len, align } = self {
            out.push(Field::new("len", *len));
            out.push(Field::new("align", *align));
        }
    }
}

#[cfg(target_os = "linux")]
impl std::fmt::Display for crate::uring::PushError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the io_uring submission queue is full")
    }
}

#[cfg(target_os = "linux")]
impl Diagnostic for crate::uring::PushError {
    fn code(&self) -> Code {
        Code::QueueFull
    }
}

impl Event {
    /// The severity the event is logged at: failures are `ERROR`, a skipped registration is `WARN`, the rest
    /// `INFO`.
    pub fn severity(&self) -> Severity {
        match self {
            Event::SelfTestFailed { .. }
            | Event::FlushFailed { .. }
            | Event::InstancePoisoned { .. }
            // The open is refused.
            | Event::DirectoryInUse { .. }
            // DB 6: a found failure (a fuzz crash, oracles that disagree, a failed property).
            | Event::FuzzCrash { .. }
            | Event::LogicMismatch { .. }
            | Event::PropFailed { .. }
            // DB 13: bytes on disk were wrong and could not be repaired.
            | Event::PageChecksumFailed { .. }
            | Event::PageQuarantined { .. } => Severity::Error,
            // DB 13: a damaged page that the doublewrite file can repair.
            // DB 24: an index that must be rebuilt before it is used.
            Event::RuntimeRegistrationSkipped { .. }
            | Event::PageTornDetected { .. }
            | Event::CollationIndexStale { .. } => Severity::Warn,
            // DB 16: one retention hold keeps too much of the log.
            Event::WalHoldBlocking { .. } => Severity::Warn,
            // DB 28a: the caller got a transient error (WriterBusy, SnapshotTooOld); nothing was lost.
            Event::TxnBusy { .. } | Event::TxnSnapshotTooOld { .. } => Severity::Warn,
            // DB 14: a page found no room in the buffer pool (OutOfMemory).
            Event::BufferFull { .. } => Severity::Warn,
            // DB 28: the version store is large; a long reader is holding versions.
            Event::TxnVersionStoreLarge { .. } => Severity::Warn,
            // Exhaustive on purpose: a new event does not compile until its severity is chosen.
            Event::StorageDetected { .. }
            | Event::AlignmentDetermined { .. }
            | Event::SelfTestPassed { .. }
            | Event::RuntimeProbe { .. }
            | Event::RuntimeReactor { .. }
            | Event::PrimsDispatch { .. }
            | Event::FuzzProgress { .. }
            | Event::FuzzNewInput { .. }
            | Event::PageTornRepaired { .. }
            | Event::PageReleased { .. }
            | Event::UnicodeTables { .. }
            | Event::CollationVersions { .. }
            | Event::WalSegmentRecycled { .. }
            | Event::WalHoldSet { .. }
            | Event::WalHoldReleased { .. }
            | Event::RecoveryStarted { .. }
            | Event::RecoveryFinished { .. }
            | Event::RecoveryLoserUndone { .. }
            | Event::CheckpointTaken { .. }
            | Event::TxnCommit { .. }
            | Event::TxnRollback { .. }
            | Event::BufferSpill { .. }
            | Event::MvccPruned { .. }
            | Event::OnlineBuildDone { .. }
            | Event::BtreeSplitFallback { .. }
            | Event::CsrRebuilt { .. }
            | Event::Decision { .. } => Severity::Info,
            Event::OnlineBuildAbandoned { .. } => Severity::Warn,
        }
    }

    /// The event's fields as telemetry fields (string values, in [`Event::fields`] order).
    pub fn telemetry_fields(&self) -> Vec<Field> {
        self.fields()
            .into_iter()
            .map(|(k, v)| Field::new(k, v))
            .collect()
    }
}

/// Hands every event to a telemetry hub.
pub struct TelemetrySink(pub Arc<Telemetry>);

impl EventSink for TelemetrySink {
    fn emit(&self, event: &Event) {
        self.0.event(
            event.severity(),
            event.name(),
            event.telemetry_fields(),
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{FailureAction, FlushAction};
    use crossdb_diag::console::{ConsoleExporter, Style};
    use crossdb_diag::telemetry::Config;
    use std::path::PathBuf;

    /// A writer the test can read after the exporter, which owns its copy, has written.
    #[derive(Clone, Default)]
    struct Shared(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Shared {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn events() -> Vec<Event> {
        vec![
            Event::SelfTestPassed {
                dir: PathBuf::from("/data dir"),
                pages: 64,
                page_size: 4096,
                micros: 1234,
            },
            Event::SelfTestFailed {
                dir: PathBuf::from("/data"),
                problems: vec![
                    StorageProblem::NoAlignment,
                    StorageProblem::Io {
                        step: "write",
                        error: "Input/output error (os error 5)".into(),
                    },
                ],
                action: FailureAction::Refused,
            },
            Event::FlushFailed {
                path: PathBuf::from("/data/wal"),
                error: "say \"no\"".into(),
                os_code: Some(5),
                action: FlushAction::Abort,
            },
            Event::InstancePoisoned {
                reason: "a=b".into(),
            },
            Event::RuntimeProbe {
                interface: "io_uring",
                available: false,
                detail: String::new(),
            },
            Event::RuntimeReactor {
                reactor: "fallback",
                requested: "auto",
                cores: 4,
                pinned: true,
                reason: Some("io_uring: kernel 5.4".into()),
            },
            Event::RuntimeRegistrationSkipped {
                core: 2,
                resource: "buffers",
                error: "ENOMEM".into(),
            },
            Event::DirectoryInUse {
                dir: PathBuf::from("/data"),
                holder: Some(crate::events::LockHolder {
                    pid: 4242,
                    host: "db host".into(),
                    mode: "server",
                    version: "0.1.0".into(),
                    since: "2026-12-09T14:02:11Z".into(),
                }),
            },
            Event::DirectoryInUse {
                dir: PathBuf::from("/data"),
                holder: None,
            },
            Event::FuzzProgress {
                target: "varint",
                execs: 1_000_000,
                execs_per_sec: 250_000,
                edges_hit: 412,
                edges_total: 9000,
                corpus_size: 37,
            },
            Event::FuzzNewInput {
                target: "varint",
                edges_new: 3,
                size: 11,
            },
            Event::FuzzCrash {
                target: "planted",
                kind: crate::events::FuzzCrashKind::Timeout,
                input_hash: 0xab,
                minimized_size: 9,
            },
            Event::LogicMismatch {
                oracle: "tlp",
                engine: "crossdb".into(),
                query_hash: 0x1234,
            },
            Event::PropFailed {
                property: "a property with spaces".into(),
                seed: 42,
                shrunk_size: 5,
            },
            Event::PageChecksumFailed {
                file: "crossdb.data.16".into(),
                page: "16:1".into(),
                offset: 69632,
                problem: "misdirected".into(),
                found: Some("16:0".into()),
            },
            Event::PageTornDetected {
                file: "crossdb.data.16".into(),
                page: "16:0".into(),
                offset: 4096,
                sequence: 7,
            },
            Event::PageTornRepaired {
                file: "crossdb.data.16".into(),
                page: "16:0".into(),
                sequence: 7,
            },
            Event::PageQuarantined {
                file: "crossdb.data.20".into(),
                page: "20:0".into(),
                code: "PageChecksumMismatch".into(),
            },
            Event::PageReleased {
                file: "crossdb.data.20".into(),
                page: "20:0".into(),
                reason: "restored from backup".into(),
            },
            Event::UnicodeTables {
                unicode_version: "18.0.0",
                cldr_version: "49",
                sort_key_format: "uca-sortkey/1",
                tailorings: 13,
            },
            Event::CollationVersions {
                versions: vec![("und", "2:00ff".into())],
            },
            Event::CollationIndexStale {
                index: 3,
                collation: "sv".into(),
                recorded_version: "2:00ff".into(),
                current_version: Some("2:0100".into()),
                reason: "version-changed",
            },
            Event::WalSegmentRecycled {
                from: "crossdb.wal.0000000000000000".into(),
                to: "crossdb.wal.0000000008000000".into(),
            },
            Event::WalHoldSet {
                name: "cdc.orders".into(),
                lsn: 4096,
            },
            Event::WalHoldReleased {
                name: "cdc.orders".into(),
                lsn: 8192,
            },
            Event::WalHoldBlocking {
                name: "backup-1".into(),
                lsn: 4096,
                segments: 17,
                limit: 16,
            },
            Event::RecoveryStarted {
                checkpoint: 8256,
                start: 8192,
            },
            Event::RecoveryFinished {
                losers: 1,
                records_redone: 12,
                pages_redone: 3,
                log_bytes: 16384,
                duration_us: 840,
            },
            Event::RecoveryLoserUndone {
                txn: 7,
                clrs: 2,
                abort_lsn: 20480,
            },
            Event::CheckpointTaken {
                lsn: 24640,
                begin: 24576,
                trigger: "recovery",
                txns: 0,
                pages: 3,
            },
            Event::TxnCommit {
                txn: 24705,
                lsn: 28672,
                pages: 2,
                durability: "durable",
            },
            Event::TxnRollback {
                txn: 28801,
                clrs: 2,
                abort_lsn: 32768,
            },
            Event::TxnBusy { waited_ms: 5000 },
            Event::TxnSnapshotTooOld {
                age_ms: 900_001,
                limit_ms: 900_000,
            },
            Event::BufferSpill {
                txn: 4097,
                class: 16,
                file: "txn-4097.16".to_string(),
            },
            Event::BufferFull {
                needed: 65536,
                budget: 262_144,
                pinned: 262_144,
            },
            Event::TxnVersionStoreLarge {
                bytes: 33_554_433,
                limit: 33_554_432,
                oldest_age_ms: 60_000,
            },
            Event::MvccPruned {
                versions: 7,
                bytes: 448,
            },
            Event::OnlineBuildDone {
                index: 9,
                entries: 1_000,
                rounds: 2,
                ms: 15,
            },
            Event::OnlineBuildAbandoned {
                index: 9,
                pages: 12,
            },
            Event::BtreeSplitFallback {
                leaf: 4103,
                tree: 4097,
                splits: 1,
                forecast: true,
                per_million: 250,
            },
            Event::CsrRebuilt {
                edge_table: 21,
                direction: "out",
                first: 4,
                last: 90,
                pages_written: 2,
                pages_freed: 1,
                delta_merged: 70,
            },
            Event::Decision {
                id: 3,
                kind: "presplit",
                pages: vec![4103, 4110],
                records: 0,
                reason: "presplit-forecast",
                urgency_milli: Some(1_250),
                rate_milli: 840_000,
                error_milli: 12_500,
                lsn: 9_001,
                undoes: None,
            },
        ]
    }

    #[test]
    fn console_lines_through_telemetry_are_byte_identical_to_kv_line() {
        let out = Shared::default();
        let t = Arc::new(Telemetry::new(Config {
            flush_each_record: true,
            min_severity: Severity::Trace,
            ..Config::default()
        }));
        t.add_exporter(Arc::new(ConsoleExporter::new(out.clone(), Style::KeyValue)));
        let sink = TelemetrySink(t);
        let mut expected = String::new();
        for e in events() {
            sink.emit(&e);
            expected.push_str(&e.kv_line());
            expected.push('\n');
        }
        assert_eq!(
            String::from_utf8(out.0.lock().unwrap().clone()).unwrap(),
            expected
        );
    }

    #[test]
    fn failures_are_errors_and_carry_their_codes() {
        assert_eq!(events()[1].severity(), Severity::Error);
        assert_eq!(events()[0].severity(), Severity::Info);
        assert_eq!(events()[6].severity(), Severity::Warn);
        let all = events();
        let blocking = all
            .iter()
            .find(|e| e.name() == "wal.hold_blocking")
            .unwrap();
        assert_eq!(blocking.severity(), Severity::Warn);
        // DB 17's recovery and checkpoint events are all INFO.
        for e in all
            .iter()
            .filter(|e| e.name().starts_with("recovery.") || e.name().starts_with("checkpoint."))
        {
            assert_eq!(e.severity(), Severity::Info, "{}", e.name());
        }
        assert_eq!(
            Diagnostic::code(&StorageProblem::NoAlignment),
            Code::StorageNoAlignment
        );
        let mut f = Vec::new();
        Diagnostic::fields(&StorageProblem::Mismatch { page: 3 }, &mut f);
        assert_eq!(
            f,
            vec![Field::new("problem", "misread"), Field::new("page", 3u32)]
        );
        assert_eq!(AlignError::ZeroLength.code(), Code::InvalidArgument);
    }
}
