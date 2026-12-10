//! The compiler's golden files in `golden/orm-compile/v1/` (wiki ORM-Schema-Format, "Compiler golden files"). Every
//! `<name>.cxs` has either a `<name>.model` (the model dump) and a `<name>.ddl` (the CrossQL DDL), or a `<name>.error`
//! (`<code> <rule> <line>:<column>`).
//!
//! `ORM_GOLDEN_WRITE=1` writes missing expected files from the current compiler (never overwrites one), for a person
//! to review before committing.
#![forbid(unsafe_code)]

use orm_compile::{Refusal, code};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/orm-compile/v1")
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

#[test]
fn golden_files_compile_to_their_model_and_ddl_or_their_error() {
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
        match orm_compile::compile_source(&bytes) {
            Ok(model) => {
                assert!(
                    !name.starts_with("bad-"),
                    "{name}: compiled, but a bad- file must fail"
                );
                let dump = orm_compile::dump::dump(&model);
                expect_file(&dir().join(format!("{name}.model")), &dump, write, name);
                let ddl = orm_compile::ddl::emit(&model);
                expect_file(&dir().join(format!("{name}.ddl")), &ddl, write, name);
            }
            Err(Refusal::Parse(e)) => panic!("{name}: the parser refused it: {e}"),
            Err(Refusal::Compile(e)) => {
                assert!(name.starts_with("bad-"), "{name}: {e}");
                assert!(
                    name.starts_with(&format!("bad-{}", e.code)),
                    "{name}: the file name must start with bad-{}",
                    e.code
                );
                codes_seen.insert(e.code);
                let actual = format!("{} {} {}\n", e.code, e.rule, e.pos);
                expect_file(&dir().join(format!("{name}.error")), &actual, write, name);
            }
        }
    }
    let all: BTreeSet<&str> = code::ALL.iter().map(|(c, _)| *c).collect();
    assert_eq!(
        codes_seen, all,
        "every compiler code has a failing golden file"
    );
}
