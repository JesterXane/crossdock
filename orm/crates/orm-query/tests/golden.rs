//! The checker's golden files in `golden/orm-query/v1/` (wiki ORM-Schema-Format, "The signature dump"). Every
//! `<name>.cxs` has either a `<name>.sig` (the `orm-query/1` dump) or a `<name>.error` (`<code> <line>:<column>`).
//! A `bad-<code>…` file must fail with that code; every checker code has one but `ddl-bind`, which no file the compiler
//! accepts reaches (`tests/ddl_bind.rs` covers it).
//!
//! The files in [`FROZEN`] hold SQL-form CrossQL, which CrossQL no longer parses (JAM-1057 decision 24). They stay as
//! they are (rule 14): each still reads as an `orm-schema/1` file and keeps its expected file, but only its pipe twin,
//! `<name>-pipe.cxs`, is checked (decision 25bx).
//!
//! `ORM_GOLDEN_WRITE=1` writes missing expected files from the current checker (never overwrites one), for a person
//! to review before committing.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crossdb_bind::{Session, bind_statement};
use crossdb_crossql::parse::parse;
use orm_query::{Refusal, code};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/orm-query/v1")
}

fn expect_file(path: &Path, actual: &str, write: bool, name: &str) {
    if !path.exists() && write {
        fs::write(path, actual).unwrap();
        return;
    }
    let expected =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("{name}: read {}: {e}", path.display()));
    assert_eq!(actual, expected, "{name}: {}", path.display());
}

/// CrossDB's parser needs up to 4 MiB of stack (wiki CrossDB-CrossQL-Reference, "Stack"), so the checker runs on
/// a thread with that much, as every caller must.
const STACK: usize = 4 << 20;

/// The frozen SQL-form files, each checked through its `-pipe` twin (decision 25bx).
const FROZEN: [&str; 17] = [
    "bad-policy-restricted-join",
    "bad-policy-restricted-order",
    "bad-policy-restricted-subquery",
    "bad-query-bind-column",
    "bad-query-bind-type",
    "bad-query-kind-two",
    "bad-query-params-positional",
    "bad-query-params-undeclared",
    "bad-query-params-unused",
    "bad-query-plan",
    "bad-query-returns-change",
    "bad-query-returns-columns",
    "bad-query-returns-view",
    "bad-query-scan",
    "bad-query-syntax",
    "policies",
    "queries",
];

#[test]
fn golden_files_check_to_their_signatures_or_their_error() {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(golden)
        .unwrap()
        .join()
        .unwrap();
}

fn golden() {
    let write = std::env::var_os("ORM_GOLDEN_WRITE").is_some();
    let mut names: Vec<String> = fs::read_dir(dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|n| n.strip_suffix(".cxs").map(str::to_string))
        .collect();
    names.sort();
    let mut codes_seen = BTreeSet::new();
    for name in &names {
        let bytes = fs::read(dir().join(format!("{name}.cxs"))).unwrap();
        if FROZEN.contains(&name.as_str()) {
            orm_schema::read(&bytes).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let expected = ["sig", "error"].map(|x| dir().join(format!("{name}.{x}")).exists());
            assert!(expected.iter().any(|e| *e), "{name}: no expected file");
            assert!(
                names.contains(&format!("{name}-pipe")),
                "{name}: no pipe twin"
            );
            continue;
        }
        match orm_query::check_source(&bytes) {
            Ok(checked) => {
                assert!(
                    !name.starts_with("bad-"),
                    "{name}: checked, but a bad- file must fail"
                );
                let dump = orm_query::dump(&checked.signatures);
                expect_file(&dir().join(format!("{name}.sig")), &dump, write, name);
                // Every run text binds against the schema-qualified catalog, to the same columns.
                for q in checked.signatures.queries() {
                    let script = parse(&q.run);
                    assert!(script.is_ok(), "{name}.{}: {:?}", q.name, script.primary());
                    let given: Vec<_> = q
                        .params
                        .iter()
                        .map(|p| (format!("${}", p.name), p.ty.clone()))
                        .collect();
                    let st = bind_statement(
                        &q.run,
                        &script.statements[0],
                        &checked.qualified,
                        &mut Session::default(),
                        &given,
                    )
                    .unwrap_or_else(|e| {
                        panic!("{name}.{}: the run text doesn't bind: {e:?}", q.name)
                    });
                    let cols: Vec<_> = st
                        .results
                        .first()
                        .map(|r| {
                            st.tree.rels[r.0 as usize]
                                .columns
                                .iter()
                                .map(|c| c.ty.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    if q.statement == orm_query::StatementKind::Query {
                        let want: Vec<_> = q.columns.iter().map(|c| c.ty.clone()).collect();
                        assert_eq!(cols, want, "{name}.{}: run text columns", q.name);
                    }
                }
            }
            Err(Refusal::Compile(e)) => {
                panic!("{name}: refused before checking: {}", e.located(name))
            }
            Err(Refusal::Check(e)) => {
                assert!(name.starts_with("bad-"), "{name}: {}", e.located(name));
                assert!(
                    name.starts_with(&format!("bad-{}", e.code)),
                    "{name}: the file name must start with bad-{} ({})",
                    e.code,
                    e.located(name)
                );
                codes_seen.insert(e.code);
                let actual = format!("{} {}\n", e.code, e.pos);
                expect_file(&dir().join(format!("{name}.error")), &actual, write, name);
            }
        }
    }
    let all: BTreeSet<&str> = code::ALL
        .iter()
        .copied()
        .filter(|c| *c != code::DDL_BIND)
        .collect();
    assert_eq!(
        codes_seen, all,
        "every checker code has a failing golden file"
    );
}
