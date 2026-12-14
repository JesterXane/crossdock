//! The ordinary calls that replace SQL's keyword-argument forms (JAM-1057 decision 25z): `substring`, `trim`,
//! `overlay`, `date_part` and `position(sub, x)`, and the refusals of the removed forms; and decision 25ac's one name
//! per function.

#![forbid(unsafe_code)]

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::script::bind_script;
use crossdb_catalog::MemoryCatalog;
use crossdb_types::ty::Type;

const SETUP: &str = "CREATE TABLE t (id INT32 PRIMARY KEY, s TEXT, ts TIMESTAMP, n INT32);\n";

/// The first result column's type, or the error's catalogue code.
fn bind(query: &str) -> Result<Type, String> {
    let query = query.to_owned();
    std::thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(move || {
            let src = format!("{SETUP}{query}");
            let mut cat = MemoryCatalog::new();
            let mut session = Session::default();
            let mut sts = bind_script(&src, &mut cat, &mut session, &[], &AllowAll)
                .map_err(|e| e.code().to_owned())?;
            let st = sts.pop().expect("the query");
            let root = st.root.expect("a query");
            Ok(st.tree.rels[root.0 as usize].columns[0].ty.clone())
        })
        .unwrap()
        .join()
        .unwrap()
}

fn ty(expr: &str) -> Type {
    bind(&format!("FROM t |> SELECT {expr}")).unwrap_or_else(|e| panic!("{expr}: {e:?}"))
}

fn code(expr: &str) -> String {
    bind(&format!("FROM t |> SELECT {expr}")).expect_err(expr)
}

#[test]
fn the_calls_bind_with_their_result_types() {
    assert_eq!(ty("substring(s, 2)"), Type::Text);
    assert_eq!(ty("substring(s, 2, 3)"), Type::Text);
    assert_eq!(ty("trim(s)"), Type::Text);
    assert_eq!(ty("trim(s, 'xy')"), Type::Text);
    assert_eq!(ty("overlay(s, 'ab', 2)"), Type::Text);
    assert_eq!(ty("overlay(s, 'ab', 2, 1)"), Type::Text);
    assert_eq!(ty("date_part('year', ts)"), Type::Int32);
    assert_eq!(ty("DATE_PART('Month', ts)"), Type::Int32);
    assert_eq!(
        ty("date_part('second', ts)"),
        Type::Decimal {
            precision: 9,
            scale: 7
        }
    );
    assert_eq!(ty("position('a', s)"), Type::Int64);
}

#[test]
fn wrong_arguments_are_refused() {
    assert_eq!(code("substring(s)"), "CQ-NAME-0004");
    assert_eq!(code("trim(s, 'a', 'b')"), "CQ-NAME-0004");
    assert_eq!(code("overlay(s, 'a')"), "CQ-NAME-0004");
    assert_eq!(code("substring(DISTINCT s, 1)"), "CQ-NAME-0004");
    // date_part's field is a string literal naming a field, and its operand a datetime or an interval.
    assert_eq!(code("date_part('week', ts)"), "CQ-TYPE-0001");
    assert_eq!(code("date_part(s, ts)"), "CQ-TYPE-0001");
    assert_eq!(code("date_part('year', n)"), "CQ-TYPE-0001");
}

#[test]
fn the_keyword_forms_are_gone() {
    // POSITION(a IN b) is now an ordinary call with one boolean argument, which no overload takes.
    assert_eq!(code("position('a' IN s)"), "CQ-NAME-0004");
    for q in [
        "substring(s FROM 2)",
        "trim(BOTH 'x' FROM s)",
        "overlay(s PLACING 'a' FROM 2)",
        "extract(YEAR FROM ts)",
    ] {
        let e = bind(&format!("FROM t |> SELECT {q}")).expect_err(q);
        assert!(e.starts_with("CQ-SYN-"), "{q}: {e}");
    }
}

#[test]
fn each_function_has_one_name() {
    // Decision 25ac: ceil, char_length, string_agg and bool_and stay; their second names are gone.
    assert_eq!(ty("ceil(n)"), Type::Int32);
    assert_eq!(ty("char_length(s)"), Type::Int64);
    for gone in ["ceiling(n)", "character_length(s)"] {
        assert_eq!(code(gone), "CQ-NAME-0004", "{gone}");
    }
    let agg = |q: &str| bind(&format!("FROM t |> AGGREGATE {q}"));
    assert_eq!(agg("string_agg(s, ',')"), Ok(Type::Text));
    assert_eq!(agg("bool_and(n > 0)"), Ok(Type::Boolean));
    for gone in ["listagg(s, ',')", "every(n > 0)"] {
        assert_eq!(agg(gone), Err("CQ-NAME-0004".to_owned()), "{gone}");
    }
}
