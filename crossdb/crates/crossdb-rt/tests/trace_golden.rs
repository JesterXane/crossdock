//! Rule 14 for the runtime trace (DB 3, JAM-730). Each golden workload has two committed files in
//! `golden/runtime-trace/v1/`: the binary trace (`.cdbtrace`) and its text rendering (`.cdbtrace.txt`). Both are read, both
//! are reproduced byte for byte by running the workload again, the text is the rendering of the binary, and both
//! match the digests recorded in `DIGESTS`.
//!
//! A missing golden file or `DIGESTS` line is written only when `CROSSDB_WRITE_GOLDEN=1` is set, and an existing
//! golden file is never overwritten: once committed, it is what every later version must read.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_rt::sim::workloads::{self, GOLDEN};
use crossdb_rt::trace;

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden/runtime-trace/v1")
}

fn writing() -> bool {
    std::env::var("CROSSDB_WRITE_GOLDEN").as_deref() == Ok("1")
}

/// The format policy's own `DIGESTS` lines (`<file> len=<n> xxh64=<hex>`, DB 10) are checked by
/// `crossdb-policy formats`, not here.
fn is_policy_line(line: &str) -> bool {
    line.contains(" xxh64=")
}

/// `DIGESTS`: one `<file> <digest>` line per golden file, the trace's own digests.
fn recorded_digests() -> Vec<(String, String)> {
    let text = std::fs::read_to_string(golden_dir().join("DIGESTS")).unwrap_or_default();
    text.lines()
        .filter(|l| !l.trim().is_empty() && !is_policy_line(l))
        .map(|l| {
            let (file, digest) = l.split_once(' ').expect("`<file> <digest>`");
            (file.to_string(), digest.to_string())
        })
        .collect()
}

/// Reads `file`, writing `fresh` first if it is missing and writing is enabled.
fn golden_bytes(file: &str, fresh: &[u8]) -> Vec<u8> {
    let path = golden_dir().join(file);
    if !path.exists() {
        assert!(
            writing(),
            "{file} is missing; run with CROSSDB_WRITE_GOLDEN=1 to create it"
        );
        std::fs::create_dir_all(golden_dir()).unwrap();
        std::fs::write(&path, fresh).unwrap();
    }
    std::fs::read(&path).unwrap()
}

#[test]
fn version_1_golden_traces_are_reproduced_exactly() {
    let recorded = recorded_digests();
    // Every golden file's digest, in GOLDEN order: binary, then text.
    let mut expected = Vec::new();
    for &(name, seed, cores) in GOLDEN {
        let file = workloads::golden_name(name, seed, cores);
        let text_file = format!("{file}.txt");
        let run = workloads::run_named(name, seed, cores);
        assert!(run.output.is_ok(), "{file}: {:?}", run.output.err());
        let fresh_text = run.trace.text().unwrap();

        let golden = golden_bytes(&file, run.trace.bytes());
        let (header, records) = trace::read(&golden).unwrap_or_else(|e| panic!("{file}: {e}"));
        assert_eq!(header.seed, seed, "{file}");
        assert_eq!(header.cores as usize, cores, "{file}");
        assert_eq!(records.last().unwrap().kind, trace::Kind::End);
        assert!(
            golden == run.trace.bytes(),
            "{file}: this build schedules differently from the golden trace ({} vs {})",
            trace::digest(&golden),
            run.trace.digest()
        );

        let golden_text = golden_bytes(&text_file, fresh_text.as_bytes());
        assert_eq!(
            String::from_utf8(golden_text.clone()).unwrap(),
            trace::render_text(&header, &records),
            "{text_file} is the rendering of {file}"
        );
        assert_eq!(golden_text, fresh_text.as_bytes(), "{text_file}");

        expected.push((file, trace::digest(&golden).to_string()));
        expected.push((text_file, trace::text_digest(&golden_text).to_string()));
    }
    if writing() && recorded != expected {
        // A line is only ever added: an existing line that disagrees fails below instead.
        let keep_existing = recorded
            .iter()
            .all(|(f, d)| expected.iter().any(|(ef, ed)| ef == f && ed == d));
        if keep_existing {
            let text: String = expected.iter().map(|(f, d)| format!("{f} {d}\n")).collect();
            std::fs::write(golden_dir().join("DIGESTS"), text).unwrap();
            return;
        }
    }
    assert_eq!(recorded, expected, "DIGESTS");
}

#[test]
fn every_golden_trace_decodes_to_well_formed_records() {
    for &(name, seed, cores) in GOLDEN {
        let file = workloads::golden_name(name, seed, cores);
        let Ok(golden) = std::fs::read(golden_dir().join(&file)) else {
            // Created by the other test on its first run.
            continue;
        };
        let (_, records) = trace::read(&golden).unwrap();
        let mut spawned = 0u32;
        for r in &records {
            assert!(usize::from(r.core) < cores, "{file}: {r}");
            if r.kind == trace::Kind::Spawn {
                assert_eq!(r.task, spawned, "{file}: tasks are numbered in spawn order");
                spawned += 1;
            }
        }
    }
}
