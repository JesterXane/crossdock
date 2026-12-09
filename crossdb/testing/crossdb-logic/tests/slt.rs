//! SQLite's sqllogictest scripts (decision 9): every committed script reads cleanly, and runs on SQLite with every
//! applicable record passing.
//!
//! The scripts are in Git LFS. Without them (a checkout with LFS pointers only) these tests skip, unless
//! `CROSSDB_ORACLES_REQUIRED=1`.
#![forbid(unsafe_code)]
#![cfg(not(miri))]

use std::path::{Path, PathBuf};

use crossdb_logic::oracles;
use crossdb_logic::slt::{self, Kind};
use crossdb_logic::sqlite::Sqlite;

/// Known mismatches between an engine and the scripts, each reviewed and approved (DB 6, 2026-12-09): engine, script,
/// line, and why. The test fails if one of these passes (the entry is stale) or if any other record fails.
const KNOWN: &[(&str, &str, usize, &str)] = &[(
    "sqlite",
    "slt_lang_aggfunc.test",
    480,
    "SUM of 1<<63 twice and -1 overflows: SQLite raises \"integer overflow\", as its documentation (R-08904-24719, quoted in the script's TBD-EVIDENCE comment) says it must; the script expects no rows",
)];

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("data/sqllogictest")
}

/// The 17 committed scripts, in a fixed order.
fn scripts() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = (1..=5)
        .map(|i| data().join(format!("test/select{i}.test")))
        .collect();
    let mut ev: Vec<PathBuf> = std::fs::read_dir(data().join("test/evidence"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    ev.sort();
    v.extend(ev);
    v
}

/// The scripts' text, or `None` when only LFS pointers are checked out.
fn texts() -> Option<Vec<(PathBuf, String)>> {
    let mut out = Vec::new();
    for p in scripts() {
        let text = std::fs::read_to_string(&p).unwrap();
        if text.starts_with("version https://git-lfs.github.com/spec/") {
            assert!(
                !oracles::required(),
                "CROSSDB_ORACLES_REQUIRED=1 but {} is an LFS pointer (git lfs pull)",
                p.display()
            );
            eprintln!("skipped: the sqllogictest scripts are LFS pointers (git lfs pull)");
            return None;
        }
        out.push((p, text));
    }
    Some(out)
}

#[test]
fn every_script_reads_cleanly() {
    let Some(texts) = texts() else { return };
    assert_eq!(texts.len(), 17, "select1-5 and the 12 evidence scripts");
    let (mut records, mut hashed) = (0, 0);
    for (p, text) in &texts {
        let r = slt::parse(text).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        records += r.len();
        hashed += r
            .iter()
            .filter(|r| {
                matches!(
                    r.kind,
                    Kind::Query {
                        expected: slt::Expected::Hash { .. },
                        ..
                    }
                )
            })
            .count();
    }
    eprintln!("{records} records, {hashed} with hashed results");
    assert_eq!(
        hashed, 7_393,
        "the hashed results counted when the scripts were chosen"
    );
}

#[test]
fn every_applicable_record_passes_on_sqlite() {
    let Some(texts) = texts() else { return };
    let Some(lite) = Sqlite::from_env() else {
        assert!(
            !oracles::required(),
            "CROSSDB_ORACLES_REQUIRED=1 but sqlite3 is not built"
        );
        eprintln!("skipped: sqlite3 is not built");
        return;
    };
    let mut lite = lite.expect("sqlite3 starts");
    let mut failures = Vec::new();
    let mut known_seen = Vec::new();
    let (mut statements, mut queries, mut skipped) = (0, 0, 0);
    for (p, text) in &texts {
        let records = slt::parse(text).unwrap();
        let report = slt::run(&records, &mut lite).unwrap();
        statements += report.statements;
        queries += report.queries;
        skipped += report.skipped;
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        for f in report.failures {
            let line: Option<usize> = f
                .strip_prefix("line ")
                .and_then(|r| r.split(':').next())
                .and_then(|n| n.parse().ok());
            match KNOWN
                .iter()
                .find(|k| k.0 == "sqlite" && k.1 == name && Some(k.2) == line)
            {
                Some(k) => known_seen.push(k.2),
                None => failures.push(format!("{name}: {f}")),
            }
        }
    }
    eprintln!(
        "sqlite: {statements} statements, {queries} queries, {skipped} skipped, {} known mismatches, {} failed",
        known_seen.len(),
        failures.len()
    );
    for k in KNOWN.iter().filter(|k| k.0 == "sqlite") {
        assert!(
            known_seen.contains(&k.2),
            "stale entry: {} line {} now passes on SQLite; remove it from KNOWN",
            k.1,
            k.2
        );
    }
    assert!(
        failures.is_empty(),
        "{} failures, first:\n{}",
        failures.len(),
        failures[..failures.len().min(5)].join("\n\n")
    );
}
