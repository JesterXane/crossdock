//! The C# generator's `csharp-name` refusals (JAM-963 decision 9; wiki ORM-CSharp-Output, "Naming"), each located at
//! the table or query that causes it, and its MSBuild-format errors (decision 8).

#![forbid(unsafe_code)]

fn generate(src: &str, ns: &str) -> Result<String, orm_codegen::Refusal> {
    orm_codegen::generate_csharp_file(src.as_bytes().to_vec(), ns).unwrap()
}

fn refuse(src: &str) -> String {
    match generate(src, "T.Orm") {
        Ok(_) => panic!("generated"),
        Err(r) => {
            assert_eq!(r.code(), orm_codegen::CSHARP_NAME, "{}", r.msbuild("t.cxs"));
            r.msbuild("t.cxs")
        }
    }
}

const HEAD: &str = "format 1\n\nschema s\n\n";

#[test]
fn a_table_clashes_with_the_queries_class() {
    let e = refuse(&format!("{HEAD}table s_queries {{\n  id  uuid  key\n}}\n"));
    assert!(e.starts_with("t.cxs(5,7): error ORM-csharp-name: "), "{e}");
    assert!(e.contains("both become `SQueries`"), "{e}");
}

#[test]
fn a_table_clashes_with_another_tables_view() {
    let e = refuse(&format!(
        "{HEAD}table item {{\n  id  uuid  key\n}}\n\ntable item_view {{\n  id  uuid  key\n}}\n"
    ));
    assert!(e.starts_with("t.cxs(9,7): "), "{e}");
    assert!(e.contains("both become `ItemView`"), "{e}");
}

#[test]
fn a_column_named_like_its_table_is_refused() {
    let e = refuse(&format!(
        "{HEAD}table item {{\n  id    uuid  key\n  item  text\n}}\n"
    ));
    assert!(
        e.contains("the property of column item and the type's own name"),
        "{e}"
    );
}

#[test]
fn a_column_named_state_clashes_with_state() {
    let e = refuse(&format!(
        "{HEAD}table t {{\n  id     uuid  key\n  state  text\n}}\n"
    ));
    assert!(e.contains("both become `State`"), "{e}");
}

#[test]
fn a_column_named_rt_clashes_with_the_runtime_alias() {
    let e = refuse(&format!(
        "{HEAD}table t {{\n  id  uuid  key\n  rt  text\n}}\n"
    ));
    assert!(e.contains("both become `_rt`"), "{e}");
}

#[test]
fn a_getter_clashes_with_a_string_method() {
    let e = refuse(&format!(
        "{HEAD}table t {{\n  id           uuid  key\n  name         text\n  name_string  text\n}}\n"
    ));
    assert!(e.contains("both become `NameString`"), "{e}");
}

#[test]
fn a_parameter_named_exec_is_refused() {
    let e = refuse(&format!(
        "{HEAD}table t {{\n  id  uuid  key\n}}\n\nquery q(exec uuid) returns t = `SELECT * FROM t WHERE id = $exec`\n"
    ));
    assert!(e.starts_with("t.cxs(9,7): "), "{e}");
    assert!(
        e.contains("parameter exec and the executor parameter"),
        "{e}"
    );
}

#[test]
fn an_unnamed_result_column_is_refused() {
    let e = refuse(&format!(
        "{HEAD}table t {{\n  id  uuid  key\n  n   int32\n}}\n\nquery q(id uuid) = `SELECT n + 1 FROM t WHERE id = $id`\n"
    ));
    assert!(e.contains("has no name: give it one with AS"), "{e}");
}

#[test]
fn a_bad_namespace_is_refused() {
    let src = format!("{HEAD}table t {{\n  id  uuid  key\n}}\n");
    let e = generate(&src, "T.class").unwrap_err().msbuild("t.cxs");
    assert_eq!(
        e,
        "t.cxs(1,1): error ORM-csharp-name: `T.class` is not a C# namespace name"
    );
}

#[test]
fn a_keyword_parameter_gets_an_at_sign() {
    let src = format!(
        "{HEAD}table t {{\n  id     uuid  key\n  class  text\n\n  path by_class (class)\n}}\n\nquery q(class text) returns t = `SELECT * FROM t WHERE class = $class`\n"
    );
    let code = generate(&src, "T.Orm").unwrap();
    assert!(code.contains("string @class"), "{code}");
    assert!(code.contains("_rt.OrmParam.Text(@class)"), "{code}");
    assert!(code.contains("public string Class"), "{code}");
}

#[test]
fn checker_errors_print_in_msbuild_format() {
    let e = generate(
        &format!("{HEAD}table t {{\n  id  uuid  key\n}}\n\nquery q(id uuid) returns t = `SELECT * FROM t WHERE nope = $id`\n"),
        "T.Orm",
    )
    .unwrap_err()
    .msbuild("t.cxs");
    assert!(e.starts_with("t.cxs(9,"), "{e}");
    assert!(e.contains("): error ORM-query-bind: CQ-"), "{e}");
}
