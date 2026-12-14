//! The generator's `rust-name` refusals (decisions 19 and 21), each located at the table or query that causes it.

#![forbid(unsafe_code)]

fn refuse(src: &str) -> String {
    let src = src.as_bytes().to_vec();
    std::thread::Builder::new()
        .stack_size(orm_codegen::STACK)
        .spawn(move || match orm_codegen::generate_source(&src) {
            Ok(_) => panic!("generated"),
            Err(r) => {
                assert_eq!(r.code(), orm_codegen::RUST_NAME, "{}", r.located("t.cxs"));
                r.located("t.cxs")
            }
        })
        .unwrap()
        .join()
        .unwrap()
}

const HEAD: &str = "format 1\n\nschema s\n\n";

#[test]
fn a_table_named_queries_clashes_with_the_queries_module() {
    let e = refuse(&format!("{HEAD}table queries {{\n  id  uuid  key\n}}\n"));
    assert!(e.starts_with("t.cxs:5:7: error[rust-name]: "), "{e}");
    assert!(e.contains("both become `queries`"), "{e}");
}

#[test]
fn a_getter_clashes_with_a_setter() {
    let e = refuse(&format!(
        "{HEAD}table t {{\n  id     uuid  key\n  x      text\n  set_x  text\n}}\n"
    ));
    assert!(e.starts_with("t.cxs:5:7: "), "{e}");
    assert!(
        e.contains("the getter of column set_x and the setter of column x"),
        "{e}"
    );
}

#[test]
fn a_result_column_needs_a_name() {
    let e = refuse(&format!(
        "{HEAD}table t {{\n  id    uuid  key\n  name  text\n}}\n\nquery shout(id uuid) = `FROM t |> WHERE id = $id |> SELECT upper(name)`\n"
    ));
    assert!(e.starts_with("t.cxs:10:7: "), "{e}");
    assert!(
        e.contains("result column 1 of query shout has no name"),
        "{e}"
    );
}

#[test]
fn result_columns_need_distinct_names() {
    let e = refuse(&format!(
        "{HEAD}table t {{\n  id    uuid  key\n  name  text\n}}\n\nquery twice(id uuid) = `FROM t |> WHERE id = $id |> SELECT name, name`\n"
    ));
    assert!(e.contains("result column 2 (name)"), "{e}");
}

#[test]
fn a_check_refusal_keeps_its_own_code() {
    let src = format!(
        "{HEAD}table t {{\n  id  uuid  key\n}}\n\nquery q(id uuid) = `FROM t |> WHERE id = $id |> SELECT nope`\n"
    );
    let src = src.into_bytes();
    let code = std::thread::Builder::new()
        .stack_size(orm_codegen::STACK)
        .spawn(move || orm_codegen::generate_source(&src).unwrap_err().code())
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(code, "query-bind");
}
