//! The DB 11 (JAM-738) visual demo, in three scenes. `main.rs` prints them; the tests here check each scene's
//! outcome.
//!
//! 1. [`corruption`]: a file of checksummed pages, one byte flipped, the read reported as `PageChecksumMismatch`
//!    (SQLSTATE `XX001`) with its file, page and checksums, the page quarantined, a second read refused with
//!    `PageQuarantined`, and the quarantine still there after reopening the log.
//! 2. [`telemetry`]: a small workload under an incoming W3C `traceparent`: console key=value lines, counters, an
//!    exponential histogram and nested spans sharing the caller's trace id, written to an OTLP file and read back.
//! 3. [`registry`]: the error-code registry, and the check that refuses a renamed code.
#![forbid(unsafe_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crossdb_diag::console::{ConsoleExporter, Style};
use crossdb_diag::error::Field;
use crossdb_diag::otlp::{Origin, decode_logs, decode_metrics, decode_spans};
use crossdb_diag::telemetry::{Config, Severity};
use crossdb_diag::{Code, Error, SpanKind, Telemetry, TraceContext};
use crossdb_diag_store::otlp_file::{self, OtlpFileExporter, Rotation};
use crossdb_diag_store::quarantine::QuarantineLog;
use crossdb_prims::format::{Checksum, PagePrefix};

/// The page size of the demo's data file.
pub const PAGE: usize = 4096;
/// A page type used only by this demo; engine page types start with DB 13.
pub const DEMO_PAGE_TYPE: u16 = 0xD11;
/// The data file, relative to the database directory.
pub const DATA_FILE: &str = "orders.cdb";

/// Writes `pages` checksummed pages, each filled with its own number.
pub fn write_data_file(dir: &Path, pages: u32) -> std::io::Result<PathBuf> {
    let mut bytes = vec![0u8; PAGE * pages as usize];
    for (n, page) in bytes.as_chunks_mut::<PAGE>().0.iter_mut().enumerate() {
        page[16..].fill(n as u8 ^ 0x5a);
        PagePrefix {
            page_type: DEMO_PAGE_TYPE,
            version: 1,
            len: PAGE as u32,
        }
        .write(page, Checksum::Crc32c);
    }
    let path = dir.join(DATA_FILE);
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// Flips one bit of byte `at` of page `page`.
pub fn damage(path: &Path, page: u32, at: usize) -> std::io::Result<()> {
    let mut b = std::fs::read(path)?;
    b[page as usize * PAGE + at] ^= 0x01;
    std::fs::write(path, b)
}

/// Reads page `page`: refused if quarantined; checked against its checksum; quarantined if it fails.
pub fn read_page(
    dir: &Path,
    log: &mut QuarantineLog,
    telemetry: &Telemetry,
    page: u32,
) -> Result<Vec<u8>, Error> {
    if log.is_quarantined(DATA_FILE, u64::from(page)) {
        return Err(Error::new(
            Code::PageQuarantined,
            format!("{DATA_FILE} page {page} is quarantined"),
        )
        .with_field("file", DATA_FILE)
        .with_field("page", page));
    }
    let bytes = std::fs::read(dir.join(DATA_FILE))?;
    let base = u64::from(page) * PAGE as u64;
    let unit = &bytes[base as usize..base as usize + PAGE];
    match PagePrefix::read(unit, Checksum::Crc32c, base) {
        Ok(_) => Ok(unit.to_vec()),
        Err(fe) => {
            let stored = u64::from_le_bytes(unit[0..8].try_into().unwrap_or([0; 8]));
            let computed = Checksum::Crc32c.compute(unit, 0);
            let e = Error::new(
                Code::PageChecksumMismatch,
                format!("{DATA_FILE} page {page} failed its checksum: {fe}"),
            )
            .with_field("file", DATA_FILE)
            .with_field("page", page)
            .with_field("stored", format!("{stored:#010x}"))
            .with_field("computed", format!("{computed:#010x}"));
            telemetry.error(&e, None);
            log.quarantine(
                DATA_FILE,
                u64::from(page),
                e.code(),
                &fe.to_string(),
                telemetry.now(),
            )?;
            telemetry.event(
                Severity::Warn,
                "page.quarantined",
                vec![Field::new("file", DATA_FILE), Field::new("page", page)],
                None,
            );
            Err(e)
        }
    }
}

/// What scene 1 saw.
#[derive(Debug)]
pub struct Corruption {
    pub first_read: Error,
    pub second_read: Error,
    pub healthy_page_ok: bool,
    pub quarantined_after_reopen: bool,
}

/// Scene 1, in `dir`, with console output through `telemetry`.
pub fn corruption(dir: &Path, telemetry: &Telemetry) -> Result<Corruption, Error> {
    let path = write_data_file(dir, 4)?;
    damage(&path, 2, 100)?;
    let mut log = QuarantineLog::open(dir, Some(telemetry))?;
    let healthy_page_ok = read_page(dir, &mut log, telemetry, 1).is_ok();
    let first_read = read_page(dir, &mut log, telemetry, 2)
        .err()
        .ok_or_else(|| Error::new(Code::InternalError, "page 2 read clean"))?;
    let second_read = read_page(dir, &mut log, telemetry, 2)
        .err()
        .ok_or_else(|| Error::new(Code::InternalError, "page 2 read clean"))?;
    drop(log);
    let reopened = QuarantineLog::open(dir, Some(telemetry))?;
    Ok(Corruption {
        first_read,
        second_read,
        healthy_page_ok,
        quarantined_after_reopen: reopened.is_quarantined(DATA_FILE, 2),
    })
}

/// A writer the demo can hand to an exporter and still print from.
#[derive(Clone, Default)]
pub struct Captured(pub Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    pub fn take(&self) -> String {
        let mut v = self.0.lock().unwrap_or_else(|p| p.into_inner());
        String::from_utf8_lossy(&std::mem::take(&mut *v)).into_owned()
    }
}

/// What scene 2 wrote and read back.
#[derive(Debug)]
pub struct TelemetryScene {
    /// The console's key=value lines.
    pub console: String,
    /// The OTLP file written.
    pub file: PathBuf,
    /// `(signal, item count)` per record of the file, read back.
    pub records: Vec<(&'static str, usize)>,
    /// The trace ids of the spans read back.
    pub span_trace_ids: Vec<String>,
    /// The metric names read back.
    pub metrics: Vec<String>,
}

/// Scene 2: a workload under `traceparent`, written to the console and an OTLP file in `dir`.
pub fn telemetry(dir: &Path, traceparent: &str) -> Result<TelemetryScene, Error> {
    let console = Captured::default();
    let t = Telemetry::new(Config {
        shards: 2,
        ..Config::default()
    });
    t.add_exporter(Arc::new(
        ConsoleExporter::new(console.clone(), Style::KeyValue).with_metrics(),
    ));
    let otlp_dir = dir.join("telemetry");
    t.add_exporter(Arc::new(OtlpFileExporter::new(
        &otlp_dir,
        Origin::crossdb("demo-1"),
        Rotation::default(),
        || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0)
        },
    )?));

    let incoming = TraceContext::parse(traceparent);
    let pages = t
        .metrics()
        .counter("crossdb.pages.read", "{page}", "Pages read.");
    let latency = t.metrics().histogram(
        "crossdb.page.read.duration",
        "ns",
        "Time to read and check one page.",
        3,
    );
    let mut query = t.span("orders.scan", SpanKind::Server, incoming.as_ref());
    let path = write_data_file(dir, 8)?;
    for page in 0..8u32 {
        let mut s = t.span("page.read", SpanKind::Internal, Some(query.context()));
        s.field("page", page);
        let started = std::time::Instant::now();
        let bytes = std::fs::read(&path)?;
        let unit = &bytes[page as usize * PAGE..(page as usize + 1) * PAGE];
        PagePrefix::read(unit, Checksum::Crc32c, 0)
            .map_err(|e| Error::new(Code::PageChecksumMismatch, e.to_string()))?;
        latency.record(page as usize, started.elapsed().as_nanos() as u64);
        pages.add(page as usize, 1);
        s.ok();
    }
    query.field("pages", 8u64);
    query.ok();
    let ctx = *query.context();
    query.end();
    t.event(
        Severity::Info,
        "orders.scan.done",
        vec![Field::new("pages", 8u64)],
        Some(&ctx),
    );
    t.flush();

    let files = otlp_file::list(&otlp_dir)?;
    let file = files
        .last()
        .map(|f| f.1.clone())
        .ok_or_else(|| Error::new(Code::InternalError, "no OTLP file"))?;
    let c = otlp_file::read(&file, &std::fs::read(&file)?)?;
    let mut records = Vec::new();
    let (mut span_trace_ids, mut metrics) = (Vec::new(), Vec::new());
    for (signal, payload) in &c.records {
        let n = match signal {
            otlp_file::Signal::Logs => decode_logs(payload)?.1.len(),
            otlp_file::Signal::Traces => {
                let spans = decode_spans(payload)?.1;
                span_trace_ids.extend(spans.iter().map(|s| s.trace_id.to_string()));
                spans.len()
            }
            otlp_file::Signal::Metrics => {
                let m = decode_metrics(payload)?.1;
                metrics.extend(m.iter().map(|m| m.name.clone()));
                m.len()
            }
        };
        records.push((signal.name(), n));
    }
    Ok(TelemetryScene {
        console: console.take(),
        file,
        records,
        span_trace_ids,
        metrics,
    })
}

/// What scene 3 found.
#[derive(Debug)]
pub struct RegistryScene {
    pub codes: usize,
    pub classes: usize,
    /// The registry row of `PageChecksumMismatch`.
    pub row: String,
    /// What the history check says after renaming `PageChecksumMismatch`.
    pub rename_problems: Vec<String>,
}

/// Scene 3: the committed registry, and the check after renaming one code.
pub fn registry(errors_txt: &str) -> Result<RegistryScene, String> {
    let fmt = |p: Vec<crossdb_errgen::Problem>| {
        p.iter()
            .map(|p| format!("line {}: {}", p.line, p.message))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let base = crossdb_errgen::parse(errors_txt).map_err(fmt)?;
    let row = errors_txt
        .lines()
        .find(|l| l.starts_with("PageChecksumMismatch "))
        .unwrap_or_default()
        .to_string();
    let renamed_text = errors_txt.replace("PageChecksumMismatch XX001", "PageCrcMismatch XX001");
    let renamed = crossdb_errgen::parse(&renamed_text).map_err(fmt)?;
    Ok(RegistryScene {
        codes: base.codes.len(),
        classes: base.classes.len(),
        row,
        rename_problems: crossdb_errgen::check_history(&base, &renamed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("crossdb-diag-demo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn scene_1_reports_quarantines_and_refuses() {
        let dir = tmp("s1");
        let t = Telemetry::new(Config::default());
        let c = corruption(&dir, &t).unwrap();
        assert!(c.healthy_page_ok);
        assert_eq!(c.first_read.code(), Code::PageChecksumMismatch);
        assert_eq!(c.first_read.sqlstate(), "XX001");
        assert_eq!(c.second_read.code(), Code::PageQuarantined);
        assert!(c.quarantined_after_reopen);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scene_2_keeps_the_callers_trace_and_reads_the_file_back() {
        let dir = tmp("s2");
        let s = telemetry(
            &dir,
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        )
        .unwrap();
        assert_eq!(s.records, [("logs", 1), ("traces", 9), ("metrics", 2)]);
        assert!(
            s.span_trace_ids
                .iter()
                .all(|t| t == "0af7651916cd43dd8448eb211c80319c")
        );
        assert!(
            s.console
                .contains("span=orders.scan trace_id=0af7651916cd43dd8448eb211c80319c")
        );
        assert!(s.console.contains("metric=crossdb.pages.read value=8"));
        assert_eq!(
            s.metrics,
            ["crossdb.pages.read", "crossdb.page.read.duration"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scene_3_refuses_a_renamed_code() {
        let s = registry(include_str!("../../../errors.txt")).unwrap();
        assert!(s.row.starts_with("PageChecksumMismatch XX001 no"));
        assert!(s.rename_problems[0].contains("PageChecksumMismatch was removed or renamed"));
    }
}
