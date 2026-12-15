//! The JSON-Schema-Test-Suite against CrossDB's JSON Schema 2020-12 validator (DB 18, JAM-745, decisions 52 and 210 to
//! 217).
//!
//! The suite is pinned in `crossdb/data/json-schema-test-suite/c03f61e/` (its `validation/tests` at commit c03f61e).
//! Each test case is run when its `compatibility` includes 2020 (the README's `isCompatible` algorithm) and its tags
//! name only behaviour CrossDB provides; its `externalSchemas` are added to the registry under their retrieval URIs.
//! Every test of a run case must give the expected result.
//!
//! Not run, because CrossDB doesn't provide the behaviour (and the suite marks it optional):
//! - cases tagged `format-assertion`, and the optional files that assert formats (`optional/format-*.json`,
//!   `optional/format-assertion.json`): `format` is an annotation only (decision 212);
//! - `optional/content.json`: in 2020-12 the content keywords are annotations;
//! - `optional/cross-draft.json`: only the 2020-12 dialect is supported (decision 211);
//! - `optional/dependencies-compatibility.json`: the `dependencies` keyword of drafts before 2019-09, which 2020-12
//!   replaced with `dependentRequired` and `dependentSchemas` and which no 2020-12 vocabulary defines.

#![forbid(unsafe_code)]

mod pinned;

use std::fs;
use std::path::{Path, PathBuf};

use crossdb_exec::jsonschema::{Registry, Schema};
use crossdb_types::document::Document;

fn suite() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/json-schema-test-suite/c03f61e")
}

/// The README's `isCompatible(compatibility, versionUnderTest)`.
fn is_compatible(compatibility: Option<&str>, version: u32) -> bool {
    let Some(c) = compatibility else { return true };
    let mut valid = true;
    for constraint in c.split(',') {
        let constraint = constraint.trim();
        let (op, v) = if let Some(v) = constraint.strip_prefix("<=") {
            ("<=", v)
        } else if let Some(v) = constraint.strip_prefix('=') {
            ("=", v)
        } else {
            ("", constraint)
        };
        let v: u32 = v.parse().unwrap();
        valid = match op {
            "<=" => version <= v,
            "=" => version == v,
            _ => version >= v,
        };
        if version <= v {
            break;
        }
    }
    valid
}

const SKIPPED_FILES: &[&str] = &[
    "optional/content.json",
    "optional/cross-draft.json",
    "optional/dependencies-compatibility.json",
    "optional/format-assertion.json",
    "optional/format-regex.json",
    "optional/format-time.json",
];

fn text(v: &Document) -> Option<&str> {
    match v {
        Document::String(s) => Some(s),
        _ => None,
    }
}

fn get<'d>(v: &'d Document, key: &str) -> Option<&'d Document> {
    match v {
        Document::Object(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

#[test]
fn pinned_files_match_their_sums() {
    assert_eq!(pinned::check_sums(&suite()), 89);
}

#[test]
fn draft_2020_12_cases_pass() {
    let mut files = Vec::new();
    for dir in ["tests", "tests/optional"] {
        let mut names: Vec<PathBuf> = fs::read_dir(suite().join(dir))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        names.sort();
        files.extend(names);
    }
    let (mut cases, mut tests, mut skipped) = (0, 0, 0);
    let mut wrong = Vec::new();
    for f in &files {
        let rel = f
            .strip_prefix(suite().join("tests"))
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        if SKIPPED_FILES.contains(&rel.as_str()) {
            continue;
        }
        let doc = Document::parse(&fs::read_to_string(f).unwrap())
            .unwrap_or_else(|e| panic!("{rel}: {e}"));
        let Some(Document::Array(list)) = get(&doc, "tests") else {
            panic!("{rel}: no tests")
        };
        for case in list {
            let desc = get(case, "description").and_then(text).unwrap_or("");
            let compat = get(case, "compatibility").and_then(text);
            let tags: Vec<&str> = match get(case, "tags") {
                Some(Document::Array(t)) => t.iter().filter_map(text).collect(),
                _ => Vec::new(),
            };
            if !is_compatible(compat, 2020) || tags.contains(&"format-assertion") {
                skipped += 1;
                continue;
            }
            cases += 1;
            let mut registry = Registry::new();
            if let Some(Document::Object(ext)) = get(case, "externalSchemas") {
                for (uri, s) in ext {
                    registry.add(Some(uri), s.clone()).unwrap();
                }
            }
            let schema = get(case, "schema").unwrap();
            let compiled = match Schema::compile(schema, &registry) {
                Ok(s) => s,
                Err(e) => {
                    wrong.push(format!("{rel}: \"{desc}\": the schema was refused: {e}"));
                    continue;
                }
            };
            let Some(Document::Array(ts)) = get(case, "tests") else {
                continue;
            };
            for t in ts {
                tests += 1;
                let tdesc = get(t, "description").and_then(text).unwrap_or("");
                let data = get(t, "data").unwrap();
                let valid = get(t, "valid") == Some(&Document::Bool(true));
                match compiled.validate(data) {
                    Ok(r) if r.is_none() == valid => {}
                    Ok(r) => wrong.push(format!(
                        "{rel}: \"{desc}\" / \"{tdesc}\": expected {}, got {}",
                        if valid { "valid" } else { "invalid" },
                        match r {
                            None => "valid".to_string(),
                            Some(f) => format!("invalid: {f}"),
                        }
                    )),
                    Err(e) => wrong.push(format!("{rel}: \"{desc}\" / \"{tdesc}\": error {e}")),
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(cases >= 400, "{cases} cases");
    eprintln!(
        "JSON-Schema-Test-Suite: {cases} cases, {tests} tests pass; {skipped} cases not for 2020-12 or format-assertion"
    );
}
