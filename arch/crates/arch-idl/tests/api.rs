//! The snapshot printer and the version-bump grader: wiki ARCH-Contract-IDL-Format, "Snapshots and version bumps".
#![forbid(unsafe_code)]

use std::path::PathBuf;

use arch_idl::api::{self, Bump};
use arch_idl::{File, canonical, check, parse, read_case};

fn golden() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden/idl/v1")
}

/// Parses one package from source.
fn pkg(src: &str) -> File {
    parse(src.as_bytes()).unwrap_or_else(|e| panic!("{e:?}\n{src}"))
}

/// Grades `new` against `old`, both packages written out in full.
fn grade(old: &str, new: &str) -> (Bump, String) {
    let g = api::grade(&pkg(old), &pkg(new));
    (g.bump, g.reason)
}

const BASE: &str = r#"@owner(team: "t")
package p 1.2.3;

/// A const.
const max: int32 = 10;

/// A record.
record R {
  /// A field.
  1: a: int32;
  2: b: text?;
  reserved 5;
}

enum E {
  1: one;
  2: two;
}

service S {
  const limit: int32 = 3;
  @cache(max_age: 60s)
  get(1: id: int32) -> R ! E;
  put(1: r: R) -> R;
}
"#;

fn with(from: &str, to: &str) -> String {
    assert!(BASE.contains(from), "{from}");
    BASE.replacen(from, to, 1)
}

#[test]
fn every_valid_golden_package_prints_to_a_snapshot_that_reads_back_to_the_same_model() {
    for name in [
        "sample",
        "sample-crlf",
        "kernel",
        "minimal",
        "wiki-example",
        "sample_base",
    ] {
        let model = read_case(&golden(), name).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let file = &model.files[0];
        let printed = api::print(file);
        assert!(printed.starts_with(&api::header(&file.name.text)), "{name}");
        let again = pkg(&printed);
        // Printing is a fixed point, and the snapshot checks to the same canonical model.
        assert_eq!(api::print(&again), printed, "{name}");
        let mut files = model.files.clone();
        files[0] = again;
        let back = check(files).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(
            canonical(&back, &back.files[0]),
            canonical(&model, &model.files[0]),
            "{name}"
        );
        assert_eq!(api::grade(file, &back.files[0]).bump, Bump::None, "{name}");
    }
}

#[test]
fn no_difference_needs_no_bump() {
    assert_eq!(grade(BASE, BASE).0, Bump::None);
    // `@owner` and `use` lines are not part of the surface, nor is the version itself.
    assert_eq!(
        grade(BASE, &with("team: \"t\"", "team: \"u\"")).0,
        Bump::None
    );
    assert_eq!(grade(BASE, &with("1.2.3", "9.9.9")).0, Bump::None);
}

#[test]
fn doc_comments_and_new_reserved_numbers_are_a_patch() {
    assert_eq!(
        grade(BASE, &with("/// A field.", "/// The field.")).0,
        Bump::Patch
    );
    assert_eq!(
        grade(BASE, &with("/// A const.", "/// The const.")).0,
        Bump::Patch
    );
    assert_eq!(
        grade(BASE, &with("reserved 5;", "reserved 5, 6;")).0,
        Bump::Patch
    );
}

#[test]
fn additions_and_cache_changes_are_a_minor() {
    for (from, to) in [
        ("2: b: text?;", "2: b: text?;\n  3: c: int32?;"),
        ("2: two;", "2: two;\n  3: three;"),
        ("enum E {", "record N {\n  1: x: int32;\n}\n\nenum E {"),
        (
            "put(1: r: R) -> R;",
            "put(1: r: R) -> R;\n  del(1: id: int32) -> R;",
        ),
        (
            "const max: int32 = 10;",
            "const max: int32 = 10;\nconst min: int32 = 1;",
        ),
        ("get(1: id: int32)", "get(1: id: int32, 2: hint: text?)"),
        ("@cache(max_age: 60s)", "@cache(max_age: 2m)"),
        ("  @cache(max_age: 60s)\n", ""),
    ] {
        let (bump, reason) = grade(BASE, &with(from, to));
        assert_eq!(bump, Bump::Minor, "{to}: {reason}");
    }
}

#[test]
fn breaking_changes_are_a_major_with_the_first_change_named() {
    for (from, to, reason) in [
        (
            "  2: b: text?;\n",
            "",
            "field 2 `b` of record `R` was removed",
        ),
        (
            "2: b: text?;",
            "3: b: text?;",
            "field 2 `b` of record `R` was removed",
        ),
        (
            "1: a: int32;",
            "1: a: int64;",
            "the type of field `a` of record `R` changed",
        ),
        (
            "1: a: int32;",
            "1: a: int32?;",
            "the type of field `a` of record `R` changed",
        ),
        (
            "1: a: int32;",
            "1: z: int32;",
            "field 1 of record `R` was renamed from `a` to `z`",
        ),
        (
            "2: b: text?;",
            "2: b: text?;\n  3: c: int32;",
            "required field 3 `c` was added to record `R`",
        ),
        (
            "2: two;",
            "2: deux;",
            "value 2 of enum `E` was renamed from `two` to `deux`",
        ),
        ("reserved 5;", "", "a reserved number of `R` was removed"),
        (
            "const max: int32 = 10;",
            "const max: int32 = 11;",
            "the type or value of constant `max` of package changed",
        ),
        (
            "const max: int32 = 10;",
            "const max: int64 = 10;",
            "the type or value of constant `max` of package changed",
        ),
        (
            "const limit: int32 = 3;",
            "",
            "constant `limit` of service `S` was removed",
        ),
        (
            "-> R ! E;",
            "-> R;",
            "the error type of method `S.get` changed",
        ),
        (
            "put(1: r: R) -> R;",
            "@command\n  put(1: r: R) -> R;",
            "`@command` was added to or removed from method `S.put`",
        ),
        (
            "get(1: id: int32)",
            "get(1: id: int32, 2: hint: text)",
            "required parameter 2 `hint` was added to method `S.get`",
        ),
        ("record R {", "record Q {", "`R` was removed"),
    ] {
        let g = api::grade(&pkg(BASE), &pkg(&with(from, to)));
        assert_eq!((g.bump, g.reason.as_str()), (Bump::Major, reason), "{to}");
    }
}

#[test]
fn the_next_version_of_each_size() {
    let v = [1, 2, 3];
    assert_eq!(api::next_version(v, Bump::None), [1, 2, 3]);
    assert_eq!(api::next_version(v, Bump::Patch), [1, 2, 4]);
    assert_eq!(api::next_version(v, Bump::Minor), [1, 3, 0]);
    assert_eq!(api::next_version(v, Bump::Major), [2, 0, 0]);
    assert_eq!(api::version_text([2, 0, 0]), "2.0.0");
}
