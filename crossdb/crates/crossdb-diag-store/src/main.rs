//! `crossdb-diag`: reads CrossDB's diagnostic files (DB 11, JAM-738).
//!
//! - `crossdb-diag dump <path>`: prints an OTLP file (`*.cdbotlp`), a quarantine log (`*.cdbq`), or every one of
//!   them in a directory, one key=value line per record.
//! - `crossdb-diag quarantine list <dir>`: the units quarantined now in the database directory `<dir>`. It only
//!   reads, so it is safe while an engine has the directory open.
//! - `crossdb-diag quarantine release <dir> <file> <unit> <reason>`: releases a unit (an operator's command, after
//!   repairing or rebuilding it). It takes the directory's DB 17a lock first, so it is refused with
//!   `DirectoryInUse` while an engine has the directory open; a running engine releases through its own API.
//!
//! Exit codes: 0 success, 1 an error (printed as `<Code> (<SQLSTATE>): <message>`), 2 a usage error.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use crossdb_diag::Error;
use crossdb_diag::console::quote;
use crossdb_diag::metrics::MetricValue;
use crossdb_diag::otlp::{Attribute, decode_logs, decode_metrics, decode_spans};
use crossdb_diag_store::otlp_file::{self, Signal};
use crossdb_diag_store::quarantine::{self, Kind};

fn attrs(line: &mut String, a: &[Attribute]) {
    for x in a {
        line.push_str(&format!(" {}={}", x.key, quote(&x.value.to_string())));
    }
}

fn dump_otlp(path: &Path) -> Result<(), Error> {
    let bytes = std::fs::read(path)?;
    let c = otlp_file::read(path, &bytes)?;
    println!(
        "file={} format=otlp-file/1 sequence={} created_unix_nano={} records={} tail_bytes={}",
        quote(&path.display().to_string()),
        c.header.sequence,
        c.header.created_unix_nano,
        c.records.len(),
        c.tail
    );
    for (signal, payload) in &c.records {
        match signal {
            Signal::Logs => {
                for l in decode_logs(payload)?.1 {
                    let mut line = if l.event_name.is_empty() {
                        format!("  log={}", quote(&l.body))
                    } else {
                        format!("  event={}", l.event_name)
                    };
                    if let Some(s) = l.severity {
                        line.push_str(&format!(" severity={}", s.text()));
                    }
                    attrs(&mut line, &l.attributes);
                    if let Some(t) = l.trace {
                        line.push_str(&format!(" trace_id={} span_id={}", t.trace_id, t.span_id));
                    }
                    println!("{line}");
                }
            }
            Signal::Traces => {
                for s in decode_spans(payload)?.1 {
                    let mut line = format!(
                        "  span={} trace_id={} span_id={} duration_ns={} status={}",
                        quote(&s.name),
                        s.trace_id,
                        s.span_id,
                        s.end_unix_nano.saturating_sub(s.start_unix_nano),
                        ["unset", "ok", "error"]
                            .get(s.status.0 as usize)
                            .unwrap_or(&"unknown")
                    );
                    if let Some(p) = s.parent_span_id {
                        line.push_str(&format!(" parent={p}"));
                    }
                    attrs(&mut line, &s.attributes);
                    println!("{line}");
                }
            }
            Signal::Metrics => {
                for m in decode_metrics(payload)?.1 {
                    let hist = |count: u64, sum: u64, min: Option<u64>, max: Option<u64>| {
                        let show = |v: Option<u64>| v.map_or("-".to_string(), |v| v.to_string());
                        format!(
                            "count={count} sum={sum} min={} max={}",
                            show(min),
                            show(max)
                        )
                    };
                    let value = match &m.value {
                        MetricValue::Counter(v) => format!("value={v}"),
                        MetricValue::Gauge(v) => format!("value={v}"),
                        MetricValue::Histogram(h) => {
                            format!("{} scale={}", hist(h.count, h.sum, h.min, h.max), h.scale)
                        }
                        MetricValue::Explicit(h) => {
                            format!(
                                "{} buckets={}",
                                hist(h.count, h.sum, h.min, h.max),
                                h.counts.len()
                            )
                        }
                    };
                    let mut series = String::new();
                    attrs(&mut series, &m.attributes);
                    println!(
                        "  metric={}{series} unit={} {value}",
                        m.name,
                        quote(&m.unit)
                    );
                }
            }
        }
    }
    Ok(())
}

fn dump_quarantine(path: &Path) -> Result<(), Error> {
    let bytes = std::fs::read(path)?;
    let c = quarantine::read(path, &bytes)?;
    println!(
        "file={} format=quarantine-log/1 records={} tail_bytes={}",
        quote(&path.display().to_string()),
        c.entries.len(),
        c.tail
    );
    for e in &c.entries {
        println!(
            "  {} file={} unit={} code={} time_unix_nano={} reason={}",
            if e.kind == Kind::Quarantine {
                "quarantine"
            } else {
                "release"
            },
            quote(&e.file),
            e.unit,
            e.code,
            e.time_unix_nano,
            quote(&e.reason)
        );
    }
    Ok(())
}

fn dump(path: &Path) -> Result<(), Error> {
    if path.is_dir() {
        let q = path.join(quarantine::FILE_NAME);
        if q.exists() {
            dump_quarantine(&q)?;
        }
        for (_, p) in otlp_file::list(path)? {
            dump_otlp(&p)?;
        }
        return Ok(());
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some("cdbq") => dump_quarantine(path),
        _ => dump_otlp(path),
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn run(args: &[String]) -> Result<bool, Error> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["dump", path] => dump(Path::new(path)).map(|()| true),
        ["quarantine", "list", dir] => {
            let q = quarantine::list(Path::new(dir))?;
            println!("quarantined={}", q.len());
            for e in q {
                println!(
                    "  file={} unit={} code={} reason={}",
                    quote(&e.file),
                    e.unit,
                    e.code,
                    quote(&e.reason)
                );
            }
            Ok(true)
        }
        ["quarantine", "release", dir, file, unit, reason] => {
            let unit: u64 = unit.parse().map_err(|_| {
                Error::new(
                    crossdb_diag::Code::FormatFieldInvalid,
                    format!("unit '{unit}' is not a number"),
                )
            })?;
            quarantine::release_offline(Path::new(dir), file, unit, reason, now())?;
            println!("released file={} unit={unit}", quote(file));
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            eprintln!(
                "usage: crossdb-diag dump <path>\n       crossdb-diag quarantine list <dir>\n       \
                 crossdb-diag quarantine release <dir> <file> <unit> <reason>"
            );
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
