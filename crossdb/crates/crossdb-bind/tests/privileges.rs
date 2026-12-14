//! `SELECT` privileges name only the columns a statement reads (JAM-1057 decision 25ca): `FROM t` makes every
//! column visible, but needs `SELECT` only on the ones later steps read, or on the table alone when its rows are
//! read and no column is.

#![forbid(unsafe_code)]

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::{Action, ObjectRef};
use crossdb_bind::script::bind_script;
use crossdb_catalog::MemoryCatalog;

const SETUP: &str = "CREATE TABLE t (id INT32 PRIMARY KEY, a TEXT, b INT32, c INT32);\n\
                     CREATE TABLE u (id INT32 PRIMARY KEY, t_id INT32, d TEXT);\n";

/// The statement's privileges, as `SELECT t(a)` or `SELECT t` (no columns), sorted.
fn needs(query: &str) -> Vec<String> {
    let query = query.to_owned();
    std::thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(move || {
            let src = format!("{SETUP}{query}");
            let mut cat = MemoryCatalog::new();
            let mut session = Session::default();
            let mut sts = bind_script(&src, &mut cat, &mut session, &[], &AllowAll)
                .unwrap_or_else(|e| panic!("{query}: {}", e.code()));
            let st = sts.pop().expect("the statement");
            let mut out: Vec<String> = st
                .privileges
                .iter()
                .map(|p| {
                    let ObjectRef::Table(t) = &p.object else {
                        return format!("{:?} {:?}", p.action, p.object);
                    };
                    let action = match p.action {
                        Action::Select => "SELECT",
                        Action::Insert => "INSERT",
                        Action::Update => "UPDATE",
                        Action::Delete => "DELETE",
                        a => return format!("{a:?} {t}"),
                    };
                    if p.columns.is_empty() {
                        format!("{action} {t}")
                    } else {
                        format!("{action} {t}({})", p.columns.join(", "))
                    }
                })
                .collect();
            out.sort();
            out
        })
        .unwrap()
        .join()
        .unwrap()
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[test]
fn from_alone_reads_every_column() {
    assert_eq!(
        needs("FROM t"),
        s(&["SELECT t(a)", "SELECT t(b)", "SELECT t(c)", "SELECT t(id)"])
    );
}

#[test]
fn a_projection_reads_only_its_columns() {
    assert_eq!(needs("FROM t |> SELECT a"), s(&["SELECT t(a)"]));
    assert_eq!(
        needs("FROM t |> SELECT a, b + 1 AS x"),
        s(&["SELECT t(a)", "SELECT t(b)"])
    );
}

#[test]
fn predicates_keys_and_counts_are_read() {
    assert_eq!(
        needs("FROM t |> WHERE b > 1 |> SELECT a"),
        s(&["SELECT t(a)", "SELECT t(b)"])
    );
    assert_eq!(
        needs("FROM t |> ORDER BY c |> SELECT a"),
        s(&["SELECT t(a)", "SELECT t(c)"])
    );
    assert_eq!(
        needs("FROM t |> AGGREGATE sum(b) GROUP BY a"),
        s(&["SELECT t(a)", "SELECT t(b)"])
    );
}

#[test]
fn rows_read_with_no_column_need_the_table() {
    assert_eq!(needs("FROM t |> AGGREGATE count(*)"), s(&["SELECT t"]));
    assert_eq!(needs("FROM t |> SELECT 1 AS one"), s(&["SELECT t"]));
}

#[test]
fn a_later_step_reads_through_an_extend() {
    assert_eq!(
        needs("FROM t |> EXTEND b * 2 AS x |> SELECT x"),
        s(&["SELECT t(b)"])
    );
    assert_eq!(
        needs("FROM t |> EXTEND b * 2 AS x |> SELECT a"),
        s(&["SELECT t(a)"])
    );
}

#[test]
fn a_join_reads_its_condition_and_the_columns_used() {
    assert_eq!(
        needs("FROM t |> JOIN (FROM u) AS v ON v.t_id = t.id |> SELECT t.a, v.d"),
        s(&[
            "SELECT t(a)",
            "SELECT t(id)",
            "SELECT u(d)",
            "SELECT u(t_id)"
        ])
    );
}

#[test]
fn a_subquery_reads_what_it_names() {
    assert_eq!(
        needs("FROM t |> WHERE id IN (FROM u |> SELECT t_id) |> SELECT a"),
        s(&["SELECT t(a)", "SELECT t(id)", "SELECT u(t_id)"])
    );
}

#[test]
fn a_change_reads_only_what_it_names() {
    assert_eq!(
        needs("FROM t |> WHERE id = 1 |> UPDATE SET a = 'x'"),
        s(&["SELECT t(id)", "UPDATE t(a)"])
    );
    assert_eq!(
        needs("FROM t |> WHERE b = 1 |> DELETE"),
        s(&["DELETE t", "SELECT t(b)"])
    );
    assert_eq!(needs("FROM t |> DELETE"), s(&["DELETE t"]));
}

#[test]
fn an_insert_from_a_query_reads_the_source() {
    assert_eq!(
        needs("FROM u |> SELECT id, d AS a, t_id AS b, t_id AS c |> INSERT INTO t"),
        s(&[
            "INSERT t(id, a, b, c)",
            "SELECT u(d)",
            "SELECT u(id)",
            "SELECT u(t_id)"
        ])
    );
}
