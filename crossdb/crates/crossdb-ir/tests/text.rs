//! crossdb-ir-text/1 (wiki CrossDB-IR-Text-Format): the golden files cover every operator and function, the
//! writer's options, and located read errors.

#![forbid(unsafe_code)]

use crossdb_ir::Func;
use crossdb_ir::op::Op;
use crossdb_ir::text::{self, WriteOptions};
use std::collections::BTreeSet;
use std::path::PathBuf;

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden/crossdb-ir-text/v1")
}

fn goldens() -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = std::fs::read_dir(golden_dir())
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".cxir"))
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read_to_string(e.path()).unwrap(),
            )
        })
        .collect();
    v.sort();
    v
}

fn golden(name: &str) -> String {
    std::fs::read_to_string(golden_dir().join(name)).unwrap()
}

#[test]
fn every_golden_file_is_canonical() {
    let files = goldens();
    assert!(files.len() >= 40, "{} golden files", files.len());
    for (name, t) in &files {
        text::read_canonical(t).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn the_golden_files_cover_every_operator() {
    let mut seen = BTreeSet::new();
    for (_, t) in goldens() {
        let ir = text::read(&t).unwrap();
        for (_, n) in ir.nodes() {
            seen.insert(n.op.name());
        }
    }
    let missing: Vec<_> = Op::NAMES.iter().filter(|n| !seen.contains(*n)).collect();
    assert!(missing.is_empty(), "no golden file uses {missing:?}");
}

#[test]
fn the_golden_files_cover_every_function() {
    // A call is a lowercase name followed by `(` or `<`, outside quotes.
    let mut seen = BTreeSet::new();
    for (_, t) in goldens() {
        for line in t.lines().filter(|l| l.starts_with('%')) {
            let mut word = String::new();
            let mut quote = None;
            for ch in line.chars() {
                if let Some(q) = quote {
                    if ch == q {
                        quote = None;
                    }
                    continue;
                }
                match ch {
                    '\'' | '"' => {
                        quote = Some(ch);
                        word.clear();
                    }
                    'a'..='z' | '_' | '.' | '0'..='9' => word.push(ch),
                    '(' | '<' => {
                        if let Some(f) = Func::from_name(&word) {
                            seen.insert(f.name());
                        }
                        word.clear();
                    }
                    _ => word.clear(),
                }
            }
        }
    }
    let missing: Vec<_> = Func::BUILT_IN
        .iter()
        .map(Func::name)
        .filter(|n| !seen.contains(n))
        .collect();
    assert!(missing.is_empty(), "no golden file calls {missing:?}");
    assert!(
        seen.iter().any(|n| n.starts_with("fn.")),
        "no golden file calls a named function"
    );
    for f in Func::BUILT_IN {
        assert_eq!(Func::from_name(&f.name()), Some(f.clone()));
    }
}

#[test]
fn no_names_prints_empty_column_names_and_reads_back() {
    let ir = text::read(&golden("relational-01.cxir")).unwrap();
    let out = text::write(
        &ir,
        WriteOptions {
            names: false,
            props: true,
        },
    );
    let cols: Vec<&str> = out.lines().filter(|l| l.starts_with("col ")).collect();
    assert_eq!(cols.len(), 3);
    for c in cols {
        assert!(c.contains(" \"\" "), "{c}");
    }
    let again = text::read_canonical(&out).unwrap();
    assert_eq!(
        text::write(
            &again,
            WriteOptions {
                names: false,
                props: true
            }
        ),
        out
    );
}

#[test]
fn without_property_lines_the_file_still_reads() {
    let full = golden("relational-02.cxir");
    let ir = text::read(&full).unwrap();
    let bare = text::write(
        &ir,
        WriteOptions {
            names: true,
            props: false,
        },
    );
    assert!(!bare.contains("\n  {"));
    let again = text::read(&bare).unwrap();
    assert_eq!(text::write(&again, WriteOptions::default()), full);
    // Not canonical: the canonical form has the property lines.
    assert!(text::read_canonical(&bare).is_err());
}

fn read_err(src: &str) -> (usize, usize, String) {
    let e = text::read(src).map(|_| ()).unwrap_err();
    (e.line, e.col, e.message)
}

#[test]
fn a_wrong_property_line_names_the_derived_one() {
    let t = golden("relational-01.cxir").replace(
        "card: 0..1; nonnull: #1, #2, #3",
        "card: 0..2; nonnull: #1, #2, #3",
    );
    let (line, _, msg) = read_err(&t);
    assert_eq!(line, 9);
    assert!(
        msg.contains("the derived properties are `{keys: (); card: 0..1;"),
        "{msg}"
    );
}

#[test]
fn read_errors_are_located() {
    let h = "crossdb-ir-text 1\n";
    let cases: &[(&str, usize, &str)] = &[
        ("crossdb-ir-text 2\n", 1, "first line"),
        (
            "col #1 \"a\" INT64 not-null\n%1 = Values cols(#1) rows((lit(INT64, 1)))\nreturn %1\n",
            1,
            "first line",
        ),
        ("col #1 \"a\" INT65 not-null\n", 2, "not a type"),
        (
            "col #1 \"a\" INT64 not-null\nreturn %1\n",
            3,
            "node %1 is not defined",
        ),
        (
            "col #1 \"a\" INT64 not-null\n%1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = Filter %1 pred(eq(#2, #1))\nreturn %2\n",
            4,
            "column #2 is not declared",
        ),
        (
            "col #1 \"a\" INT64 not-null\n%1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = Bogus %1\nreturn %2\n",
            4,
            "`Bogus` is not an operator",
        ),
        (
            "col #1 \"a\" INT64 not-null\n%1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = Filter %1 pred(add<INT64>(#1, #1))\nreturn %2\n",
            4,
            "not BOOLEAN",
        ),
        (
            "col #1 \"a\" INT64 not-null\n%1 = Values cols(#1) rows((lit(INT64, 1)))\n",
            3,
            "missing `return`",
        ),
    ];
    for (i, (body, line, needle)) in cases.iter().enumerate() {
        let src = if i < 2 {
            body.to_string()
        } else {
            format!("{h}{body}")
        };
        let (l, c, msg) = read_err(&src);
        assert_eq!(l, *line, "case {i}: {l}:{c}: {msg}");
        assert!(c >= 1, "case {i}");
        assert!(msg.contains(needle), "case {i}: {msg}");
    }
}

#[test]
fn renumbered_input_is_not_canonical() {
    let t = golden("relational-01.cxir");
    let ir = text::read(&t).unwrap();
    assert_eq!(text::write(&ir, WriteOptions::default()), t);
    // Swap two columns' numbers, without property lines: still a valid file, but not in canonical order.
    let bare = text::write(
        &ir,
        WriteOptions {
            names: true,
            props: false,
        },
    );
    let swapped = bare
        .replace("#1", "#X")
        .replace("#3", "#1")
        .replace("#X", "#3");
    let ir2 = text::read(&swapped).unwrap();
    assert_eq!(text::write(&ir2, WriteOptions::default()), t);
    let e = text::read_canonical(&swapped).unwrap_err();
    assert!(e.message.contains("not in canonical form"), "{e}");
}
