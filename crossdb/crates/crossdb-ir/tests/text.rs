//! crossdb-ir-text/2 (wiki CrossDB-IR-Text-Format): the golden files cover every operator and function, the
//! writer's options, and located read errors; every version 1 golden file still reads, and prints as the version 2
//! file of the same name.

#![forbid(unsafe_code)]

use crossdb_ir::Func;
use crossdb_ir::op::Op;
use crossdb_ir::text::{self, WriteOptions};
use std::collections::BTreeSet;
use std::path::PathBuf;

fn golden_dir() -> PathBuf {
    version_dir(2)
}

fn version_dir(v: u32) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("golden/crossdb-ir-text/v{v}"))
}

fn goldens() -> Vec<(String, String)> {
    goldens_in(golden_dir())
}

fn goldens_in(dir: PathBuf) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = std::fs::read_dir(dir)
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

/// Every version 1 file reads, and the writer prints it as the version 2 file of the same name (wiki "Reading
/// version 1"). With `CROSSDB_WRITE_GOLDEN=1`, a missing version 2 file is written from its version 1 file.
#[test]
fn every_version_1_file_reads_and_prints_as_its_version_2_file() {
    let v1 = goldens_in(version_dir(1));
    assert!(v1.len() >= 40, "{} version 1 files", v1.len());
    let write = std::env::var_os("CROSSDB_WRITE_GOLDEN").is_some();
    for (name, t) in &v1 {
        let ir = text::read(t).unwrap_or_else(|e| panic!("v1 {name}: {e}"));
        let out = text::write(&ir, WriteOptions::default());
        let path = version_dir(2).join(name);
        if write && !path.exists() {
            std::fs::write(&path, &out).unwrap();
        }
        let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("v2 {name}: {e}"));
        assert_eq!(out, want, "v1 {name} prints differently from v2 {name}");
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
    let h = "crossdb-ir-text 2\n";
    let cases: &[(&str, usize, &str)] = &[
        ("crossdb-ir-text 3\n", 1, "first line"),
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
        (
            "col #1 \"a\" INT64 not-null\ncol #2 \"s\" INT64 null\n%1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = Window %1 funcs(#2 := sum(#1) over(partition() order() frame(rows, current-row, sideways)))\nreturn %2\n",
            5,
            "expected a frame bound",
        ),
        (
            "col #1 \"a\" INT64 not-null\ncol #2 \"m\" INT64 null\n%1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = MatchRecognize %1 partition() order(#1 asc nulls-last) measures(#2 := match_number<INT64>()) rows(one) skip('PAST LAST ROW') pattern(a{3,1}) define(a := is_true(lit(BOOLEAN, true)))\nreturn %2\n",
            5,
            "reversed",
        ),
        (
            "col #1 \"a\" INT64 not-null\ncol #2 \"m\" INT64 null\n%1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = MatchRecognize %1 partition() order(#1 asc nulls-last) measures(#2 := match_number<INT64>()) rows(one) skip('PAST LAST ROW') pattern(a) define(b := is_true(lit(BOOLEAN, true)))\nreturn %2\n",
            5,
            "define names b",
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

/// The revised forms (DB 37 decisions 26 to 30) are checked when read: each case is one line 3 that fails.
#[test]
fn revised_forms_are_checked() {
    let head = "crossdb-ir-text 2\ncol #1 \"d\" DOCUMENT not-null\ncol #2 \"n\" NODE not-null\ncol #3 \"m\" NODE not-null\n\
                col #4 \"e\" EDGE not-null\ncol #5 \"x\" TEXT null\n";
    let doc = "%1 = Values cols(#1) rows((cast(lit(TEXT, '{}'), DOCUMENT)))\n";
    let cases: &[(&str, &str)] = &[
        // `@` only inside a path filter.
        (
            "%2 = Filter %1 pred(is_json(@, object))\n",
            "only inside a path filter",
        ),
        // A function's signature: a word where a value belongs, and an unknown word.
        (
            "%2 = Filter %1 pred(is_json(#1, objects))\n",
            "one of the words",
        ),
        (
            "%2 = Project %1 out(#5 := extract<TEXT>(#1, year))\n",
            "one of the words",
        ),
        (
            "%2 = Project %1 out(#5 := trim<TEXT>(both, #1, lit(TEXT, ' '), lit(TEXT, 'x')))\n",
            "unexpected argument",
        ),
        // A path has a step, and its filter is BOOLEAN.
        ("%2 = Filter %1 pred(has(#1, lax, ))\n", "expected a path"),
        (
            "%2 = Filter %1 pred(has(#1, lax, .a[* where @]))\n",
            "BOOLEAN",
        ),
        (
            "%2 = Filter %1 pred(has(#1, lax, .a[lit(INT32, 1)]))\n",
            "INT64",
        ),
    ];
    for (i, (line, needle)) in cases.iter().enumerate() {
        let src = format!("{head}{doc}{line}return %2\n");
        let (l, _, msg) = read_err(&src);
        assert_eq!(l, 8, "case {i}: {msg}");
        assert!(msg.contains(needle), "case {i}: {msg}");
    }
    let graph: &[(&str, &str)] = &[
        (
            "%1 = Match graph(g) pattern((#2) | (#3) |+| (#2))\n",
            "don't mix",
        ),
        (
            "%1 = Match graph(g) pattern((#2){1,2})\n",
            "quantifier goes on an edge",
        ),
        (
            "%1 = Match graph(g) pattern((#2)-[#4]->{3,1}(#3))\n",
            "max below min",
        ),
        (
            "%1 = Match graph(g) pattern((#2)-[#4]=>(#3))\n",
            "end of the edge",
        ),
        (
            "%1 = Match graph(g) pattern((#2 where(lit(INT64, 1))))\n",
            "not BOOLEAN",
        ),
        (
            "%1 = Match graph(g) pattern((#2)) keep(fastest)\n",
            "path prefix",
        ),
        // A path count is an INT64 literal at least 0, or an INT64 parameter (decision 35).
        (
            "%1 = Match graph(g) pattern(any lit(INT64, -1) (#2))\n",
            "path count",
        ),
        (
            "%1 = Match graph(g) pattern((#2)) keep(shortest lit(INT32, 2))\n",
            "path count",
        ),
    ];
    for (i, (line, needle)) in graph.iter().enumerate() {
        let src = format!("{head}{line}return %1\n");
        let (l, _, msg) = read_err(&src);
        assert_eq!(l, 7, "graph case {i}: {msg}");
        assert!(msg.contains(needle), "graph case {i}: {msg}");
    }
    let changes: &[(&str, &str)] = &[
        (
            "%2 = GraphChange %1 graph(g) action(set) items(#2.p := lit(INT64, 1)) detach\n",
            "detach goes only with delete",
        ),
        (
            "%2 = GraphChange %1 graph(g) action(insert) items((#3)<-[#4]->(#2))\n",
            "an inserted edge",
        ),
        (
            "%2 = GraphChange %1 graph(g) action(remove) items(#2 := {})\n",
            "expected `.property`",
        ),
    ];
    for (i, (line, needle)) in changes.iter().enumerate() {
        let src = format!("{head}%1 = Match graph(g) pattern((#2))\n{line}return %2\n");
        let (l, _, msg) = read_err(&src);
        assert_eq!(l, 8, "change case {i}: {msg}");
        assert!(msg.contains(needle), "change case {i}: {msg}");
    }
    // The graph steps (decision 25az): BOOLEAN filters, counts, non-empty steps, padded columns nullable,
    // and a repetition's local columns are not outputs.
    let steps: &[(&str, &str)] = &[
        (
            "%2 = Expand %1 graph(g) from(#2) edge(%, out) to(#3) edge-where(lit(INT64, 1))\n",
            "BOOLEAN",
        ),
        (
            "%2 = PathSearch %1 graph(g) from(#2) edge(%, out) hops(3..1) mode(walk) select(all) to(#3) path(#6)\n",
            "minimum is above the maximum",
        ),
        (
            "%2 = PathSearch %1 graph(g) from(#2) edge(%, out) hops(1..2) mode(walk) select(any lit(INT32, 1)) to(#3) path(#6)\n",
            "path count",
        ),
        (
            "%2 = PathSearch %1 graph(g) from(#2) edge(%, out) hops(1..2) mode(walk) select(all) to(#3) path(#6) optional\n",
            "pads it with null",
        ),
        (
            "%2 = PathSearch %1 graph(g) from(#2) edge(%, out) hops(1..2) mode(walk) select(all) to(#3) path(#6) each-node(#7, lit(TEXT, 'x'))\n",
            "BOOLEAN",
        ),
    ];
    let paths = "col #6 \"p\" PATH not-null\ncol #7 \"v\" NODE not-null\n";
    for (i, (line, needle)) in steps.iter().enumerate() {
        let src = format!("{head}{paths}%1 = NodeScan graph(g) node(#2)\n{line}return %2\n");
        let (l, _, msg) = read_err(&src);
        assert_eq!(l, 10, "step case {i}: {msg}");
        assert!(msg.contains(needle), "step case {i}: {msg}");
    }
    let local = format!(
        "{head}{paths}%1 = NodeScan graph(g) node(#2)\n\
         %2 = PathSearch %1 graph(g) from(#2) edge(%, out) hops(1..2) mode(walk) select(all) to(#3) path(#6) \
         each-node(#7, eq(#7, #2))\n%3 = Filter %2 pred(eq(#7, #3))\nreturn %3\n"
    );
    let (l, _, msg) = read_err(&local);
    // The Filter reads #7 as an outer reference, so the statement's return refuses it.
    assert_eq!(
        (l, msg.contains("no node provides")),
        (12, true),
        "a local column used after its PathSearch: {msg}"
    );
    let table =
        "%1 = JsonTable ctx(lit(JSON, '{}')) path(lit(TEXT, '$')) cols(#5 exists on-empty(null))\n";
    let (l, _, msg) = read_err(&format!("{head}{table}return %1\n"));
    assert_eq!(
        (l, msg.contains("exists column takes only on-error")),
        (7, true),
        "{msg}"
    );
}

#[test]
fn parameter_markers_quote_only_the_names_that_need_it() {
    let ok = golden("relational-12.cxir");
    assert!(ok.contains("param $\"Customer\" UUID"));
    let needless = ok.replace("param $min ", "param $\"min\" ");
    let (line, _, m) = read_err(&needless);
    assert_eq!(line, 5);
    assert!(m.contains("needs no quotes"), "{m}");
    let zero = ok.replace("param $2 ", "param $02 ");
    let (_, _, m) = read_err(&zero);
    assert!(m.contains("parameter marker"), "{m}");
    let upper = ok.replace("param $min ", "param $Min ");
    let (_, _, m) = read_err(&upper);
    assert!(m.contains("parameter marker"), "{m}");
    let undeclared = ok.replace("eq(#1, $\"Customer\")", "eq(#1, $\"Client\")");
    let (_, _, m) = read_err(&undeclared);
    assert!(m.contains("$\"Client\" is not declared"), "{m}");
}
