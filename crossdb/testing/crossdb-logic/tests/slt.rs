//! SQLite's sqllogictest scripts (decision 9): every committed script reads cleanly, and runs on SQLite with every
//! applicable record passing, and on PostgreSQL when one is configured.
//!
//! The scripts are in Git LFS. Without them (a checkout with LFS pointers only) these tests skip, unless
//! `CROSSDB_ORACLES_REQUIRED=1`.
#![forbid(unsafe_code)]
#![cfg(not(miri))]

use std::path::{Path, PathBuf};

use crossdb_logic::oracles;
use crossdb_logic::postgres::Postgres;
use crossdb_logic::slt::{self, Kind};
use crossdb_logic::sqlite::Sqlite;

const IN_TYPES: &str = "SQLite compares a text or blob value with an integer column; PostgreSQL rejects the type mismatch (in1.test: \"only runs well on SQLite and MySQL\")";
const EMPTY_IN: &str = "IN () with an empty list is SQLite syntax; the script's R-64309-54027 says most engines and SQL92 reject it";
const TRIGGERS: &str = "SQLite's CREATE and DROP TRIGGER syntax; PostgreSQL triggers call a function, which these scripts do not define";
const VIEW_WRITES: &str = "R-16775-34716: SQLite views are read-only; PostgreSQL's simple views are automatically updatable, so the write succeeds";
const REINDEX: &str =
    "REINDEX <index-name> is SQLite syntax; PostgreSQL needs REINDEX INDEX <name>";
const REPLACE: &str = "INSERT OR REPLACE and REPLACE INTO are SQLite statements (PostgreSQL uses INSERT ... ON CONFLICT); the following queries then see the old rows";
const NO_TRIGGERS: &str =
    "CrossDB has no triggers: rule 6 bans database code, so CrossQL has no CREATE or DROP TRIGGER";
const NO_VIEWS: &str = "CrossDB has no views: rule 6 bans them, so CrossQL has no CREATE or DROP VIEW and the queries on the view find no table";
const UPDATE_TWICE: &str = "R-34751-18293: SQLite takes the rightmost of repeated SET assignments; PostgreSQL rejects them (42601), so the next queries see the old rows";

/// Known mismatches between an engine and the scripts, each reviewed and approved (DB 6, 2026-12-09): engine, script,
/// line, and why. The test fails if one of these passes (the entry is stale) or if any other record fails. The
/// PostgreSQL entries are SQLite dialect in the evidence scripts, which document SQLite's own SQL (approved: all
/// scripts run on PostgreSQL, with these listed). The CrossDB entries are decision 13's skip categories (triggers,
/// views, REINDEX, REPLACE) plus the IN records PostgreSQL also rejects (DB 42, approved 2026-12-13).
const KNOWN: &[(&str, &str, usize, &str)] = &[
    (
        "sqlite",
        "slt_lang_aggfunc.test",
        480,
        "SUM of 1<<63 twice and -1 overflows: SQLite raises \"integer overflow\", as its documentation (R-08904-24719, quoted in the script's TBD-EVIDENCE comment) says it must; the script expects no rows",
    ),
    ("postgresql", "in1.test", 279, IN_TYPES),
    ("postgresql", "in1.test", 290, IN_TYPES),
    ("postgresql", "in1.test", 313, IN_TYPES),
    ("postgresql", "in1.test", 324, IN_TYPES),
    ("postgresql", "in2.test", 81, EMPTY_IN),
    ("postgresql", "in2.test", 88, EMPTY_IN),
    ("postgresql", "in2.test", 95, EMPTY_IN),
    ("postgresql", "in2.test", 102, EMPTY_IN),
    ("postgresql", "in2.test", 109, EMPTY_IN),
    ("postgresql", "in2.test", 119, EMPTY_IN),
    ("postgresql", "in2.test", 129, EMPTY_IN),
    ("postgresql", "in2.test", 139, EMPTY_IN),
    ("postgresql", "slt_lang_createtrigger.test", 24, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 39, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 42, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 45, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 80, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 83, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 86, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 89, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 92, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 95, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 191, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 194, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 197, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 200, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 203, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 206, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 209, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 212, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 215, TRIGGERS),
    ("postgresql", "slt_lang_createtrigger.test", 218, TRIGGERS),
    ("postgresql", "slt_lang_droptrigger.test", 24, TRIGGERS),
    ("postgresql", "slt_lang_droptrigger.test", 27, TRIGGERS),
    ("postgresql", "slt_lang_droptrigger.test", 44, TRIGGERS),
    ("postgresql", "slt_lang_createview.test", 69, VIEW_WRITES),
    ("postgresql", "slt_lang_createview.test", 80, VIEW_WRITES),
    ("postgresql", "slt_lang_reindex.test", 37, REINDEX),
    ("postgresql", "slt_lang_replace.test", 38, REPLACE),
    ("postgresql", "slt_lang_replace.test", 42, REPLACE),
    ("postgresql", "slt_lang_replace.test", 48, REPLACE),
    ("postgresql", "slt_lang_replace.test", 51, REPLACE),
    ("postgresql", "slt_lang_replace.test", 58, REPLACE),
    ("postgresql", "slt_lang_replace.test", 62, REPLACE),
    ("postgresql", "slt_lang_replace.test", 68, REPLACE),
    ("postgresql", "slt_lang_replace.test", 71, REPLACE),
    ("postgresql", "slt_lang_update.test", 88, UPDATE_TWICE),
    ("postgresql", "slt_lang_update.test", 98, UPDATE_TWICE),
    ("postgresql", "slt_lang_update.test", 104, UPDATE_TWICE),
    ("crossdb", "in1.test", 313, IN_TYPES),
    ("crossdb", "in1.test", 324, IN_TYPES),
    ("crossdb", "in2.test", 81, EMPTY_IN),
    ("crossdb", "in2.test", 88, EMPTY_IN),
    ("crossdb", "in2.test", 95, EMPTY_IN),
    ("crossdb", "in2.test", 102, EMPTY_IN),
    ("crossdb", "in2.test", 109, EMPTY_IN),
    ("crossdb", "in2.test", 119, EMPTY_IN),
    ("crossdb", "in2.test", 129, EMPTY_IN),
    ("crossdb", "in2.test", 139, EMPTY_IN),
    ("crossdb", "slt_lang_createtrigger.test", 24, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 39, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 42, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 45, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 80, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 83, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 86, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 89, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 92, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 95, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 191, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 194, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 197, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 200, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 203, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 206, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 209, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 212, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 215, NO_TRIGGERS),
    ("crossdb", "slt_lang_createtrigger.test", 218, NO_TRIGGERS),
    ("crossdb", "slt_lang_createview.test", 22, NO_VIEWS),
    ("crossdb", "slt_lang_createview.test", 34, NO_VIEWS),
    ("crossdb", "slt_lang_createview.test", 111, NO_VIEWS),
    ("crossdb", "slt_lang_droptrigger.test", 24, NO_TRIGGERS),
    ("crossdb", "slt_lang_droptrigger.test", 27, NO_TRIGGERS),
    ("crossdb", "slt_lang_droptrigger.test", 44, NO_TRIGGERS),
    ("crossdb", "slt_lang_dropview.test", 27, NO_VIEWS),
    ("crossdb", "slt_lang_dropview.test", 30, NO_VIEWS),
    ("crossdb", "slt_lang_dropview.test", 41, NO_VIEWS),
    ("crossdb", "slt_lang_dropview.test", 48, NO_VIEWS),
    ("crossdb", "slt_lang_dropview.test", 53, NO_VIEWS),
    ("crossdb", "slt_lang_reindex.test", 37, REINDEX),
    ("crossdb", "slt_lang_replace.test", 38, REPLACE),
    ("crossdb", "slt_lang_replace.test", 42, REPLACE),
    ("crossdb", "slt_lang_replace.test", 48, REPLACE),
    ("crossdb", "slt_lang_replace.test", 51, REPLACE),
    ("crossdb", "slt_lang_replace.test", 58, REPLACE),
    ("crossdb", "slt_lang_replace.test", 62, REPLACE),
    ("crossdb", "slt_lang_replace.test", 68, REPLACE),
    ("crossdb", "slt_lang_replace.test", 71, REPLACE),
];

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

/// Runs every script on `db` and checks the outcome against [`KNOWN`] for that engine.
fn run_all(texts: &[(PathBuf, String)], db: &mut dyn slt::SqlEngine) {
    let engine = db.slt_name();
    let mut failures = Vec::new();
    let mut known_seen = Vec::new();
    let (mut statements, mut queries, mut skipped) = (0, 0, 0);
    for (p, text) in texts {
        let records = slt::parse(text).unwrap();
        let report = slt::run(&records, db).unwrap();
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
                .find(|k| k.0 == engine && k.1 == name && Some(k.2) == line)
            {
                Some(k) => known_seen.push((k.1, k.2)),
                None => failures.push(format!("{name}: {f}")),
            }
        }
    }
    eprintln!(
        "{engine}: {statements} statements, {queries} queries, {skipped} skipped, {} known mismatches, {} failed",
        known_seen.len(),
        failures.len()
    );
    for k in KNOWN.iter().filter(|k| k.0 == engine) {
        assert!(
            known_seen.contains(&(k.1, k.2)),
            "stale entry: {} line {} now passes on {engine}; remove it from KNOWN",
            k.1,
            k.2
        );
    }
    for f in &failures {
        eprintln!("{engine} failure: {}", f.lines().next().unwrap_or(""));
    }
    assert!(
        failures.is_empty(),
        "{} failures on {engine}, first:\n{}",
        failures.len(),
        failures[..failures.len().min(8)].join("\n\n")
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
    run_all(&texts, &mut lite.expect("sqlite3 starts"));
}

#[test]
fn every_applicable_record_passes_on_postgres() {
    let Some(texts) = texts() else { return };
    let Some(pg) = Postgres::from_env() else {
        assert!(
            !oracles::pg_required(),
            "CROSSDB_PG_REQUIRED=1 but CROSSDB_PG_ADDR is not set"
        );
        eprintln!("skipped: CROSSDB_PG_ADDR is not set");
        return;
    };
    run_all(&texts, &mut pg.expect("PostgreSQL connects"));
}

#[test]
fn every_applicable_record_passes_on_crossdb() {
    let Some(texts) = texts() else { return };
    run_all(&texts, &mut crossdb_logic::crossdb::CrossDb::new());
}
