//! Rule 14 for the runtime trace (DB 3, JAM-730): the version-1 golden traces in `golden/trace/v1/` are read, are
//! reproduced byte for byte by running their workloads again, and match the digests recorded in `DIGESTS`.
//!
//! A missing golden file is written only when `CROSSDB_WRITE_GOLDEN=1` is set, and an existing one is never
//! overwritten: a golden file, once committed, is what every later version must read.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_rt::sim::workloads::{self, GOLDEN};
use crossdb_rt::trace;

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden/trace/v1")
}

fn writing() -> bool {
    std::env::var("CROSSDB_WRITE_GOLDEN").as_deref() == Ok("1")
}

/// `DIGESTS`: one `<file> <digest>` line per golden file.
fn recorded_digests() -> Vec<(String, String)> {
    let text = std::fs::read_to_string(golden_dir().join("DIGESTS")).unwrap_or_default();
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (file, digest) = l.split_once(' ').expect("`<file> <digest>`");
            (file.to_string(), digest.to_string())
        })
        .collect()
}

#[test]
fn version_1_golden_traces_are_reproduced_exactly() {
    let dir = golden_dir();
    let mut digests = recorded_digests();
    let mut wrote = false;
    for &(name, seed, cores) in GOLDEN {
        let file = workloads::golden_name(name, seed, cores);
        let path = dir.join(&file);
        let run = workloads::run_named(name, seed, cores);
        assert!(run.output.is_ok(), "{file}: {:?}", run.output.err());
        if !path.exists() {
            assert!(
                writing(),
                "{file} is missing; run with CROSSDB_WRITE_GOLDEN=1 to create it"
            );
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, run.trace.bytes()).unwrap();
            if !digests.iter().any(|(f, _)| f == &file) {
                digests.push((file.clone(), run.trace.digest().to_string()));
            }
            wrote = true;
        }
        let golden = std::fs::read(&path).unwrap();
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
        let recorded = digests
            .iter()
            .find(|(f, _)| f == &file)
            .unwrap_or_else(|| panic!("{file} has no line in DIGESTS"));
        assert_eq!(recorded.1, trace::digest(&golden).to_string(), "{file}");
    }
    if wrote {
        let text: String = digests.iter().map(|(f, d)| format!("{f} {d}\n")).collect();
        std::fs::write(dir.join("DIGESTS"), text).unwrap();
    }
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
