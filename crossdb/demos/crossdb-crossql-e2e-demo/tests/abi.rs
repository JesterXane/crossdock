//! CrossQL statements end to end through the C ABI (JAM-1057).

#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_crossql_e2e_demo::{Conn, Db, query};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("crossdb-e2e-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Runs `f` on a fresh database's connection, on a thread with room for the parser.
fn with_conn(name: &str, f: impl FnOnce(&Conn) + Send) {
    let dir = scratch(name);
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(32 << 20)
            .spawn_scoped(s, || {
                let db = Db::open(&dir).expect("opens");
                let conn = db.connect().expect("connects");
                f(&conn);
                conn.disconnect().expect("disconnects");
                db.close().expect("closes");
            })
            .expect("spawns")
            .join()
            .expect("no panic");
    });
    let _ = std::fs::remove_dir_all(&dir);
}

fn run(conn: &Conn, text: &str) -> Vec<String> {
    query(conn, text, &[])
        .unwrap_or_else(|f| panic!("{text}: {}", f.line()))
        .lines()
}

fn setup(conn: &Conn) {
    run(
        conn,
        "CREATE TABLE customers (id BIGINT PRIMARY KEY, name TEXT NOT NULL)",
    );
    run(
        conn,
        "CREATE TABLE orders (id BIGINT PRIMARY KEY, customer BIGINT NOT NULL REFERENCES customers (id), total BIGINT NOT NULL)",
    );
    run(conn, "CREATE INDEX orders_customer ON orders (customer)");
    run(
        conn,
        "INSERT INTO customers VALUES (1, 'Ada'), (2, 'Grace'), (3, 'Edsger')",
    );
    run(
        conn,
        "INSERT INTO orders VALUES (10, 1, 50), (11, 1, 70), (12, 2, 20)",
    );
    // The tests' ad hoc queries scan whole tables; a session forbids that by default.
    run(conn, "SET SESSION SCAN POLICY ALLOW");
}

#[test]
fn the_default_scan_policy_refuses_a_full_scan_and_its_analyze() {
    with_conn("policy", |c| {
        setup(c);
        run(c, "SET SESSION SCAN POLICY FORBID");
        for text in [
            "SELECT name FROM customers",
            "EXPLAIN ANALYZE SELECT name FROM customers",
        ] {
            let f = query(c, text, &[]).unwrap_err();
            assert_eq!(f.crossql_code, "CQ-PLAN-0001", "{}", f.line());
        }
        assert!(
            !run(c, "EXPLAIN SELECT name FROM customers").is_empty(),
            "plain EXPLAIN is never refused"
        );
        assert_eq!(run(c, "SELECT name FROM customers WHERE id = 1"), ["Ada"]);
    });
}

#[test]
fn a_query_returns_its_rows_and_columns() {
    with_conn("query", |c| {
        setup(c);
        let r = query(c, "SELECT id, name FROM customers ORDER BY id", &[]).expect("runs");
        assert_eq!(
            r.columns,
            vec![
                ("id".to_string(), "INT64".to_string()),
                ("name".to_string(), "TEXT".to_string())
            ]
        );
        assert_eq!(r.lines(), ["1|Ada", "2|Grace", "3|Edsger"]);
    });
}

#[test]
fn parameters_are_bound_by_number() {
    with_conn("params", |c| {
        setup(c);
        let r = query(
            c,
            "SELECT name FROM customers WHERE id = $1",
            &[("BIGINT", "2")],
        )
        .expect("runs");
        assert_eq!(r.lines(), ["Grace"]);
        let r = query(
            c,
            "SELECT name FROM customers WHERE id = ?",
            &[("BIGINT", "3")],
        )
        .expect("runs");
        assert_eq!(r.lines(), ["Edsger"]);
    });
}

#[test]
fn an_unbound_or_named_parameter_is_refused_at_execute() {
    with_conn("unbound", |c| {
        setup(c);
        let f = query(c, "SELECT name FROM customers WHERE id = $1", &[]).unwrap_err();
        assert_eq!(f.code, "InvalidArgument", "{}", f.line());
        assert!(f.message.contains("$1"), "{}", f.message);
        let f = query(
            c,
            "SELECT name FROM customers WHERE id = $who",
            &[("BIGINT", "1")],
        )
        .unwrap_err();
        assert_eq!(f.code, "InvalidArgument", "{}", f.line());
        assert!(f.message.contains("$who"), "{}", f.message);
    });
}

#[test]
fn a_join_and_pipe_steps_give_one_result() {
    with_conn("join", |c| {
        setup(c);
        let sql = run(
            c,
            "SELECT c.name, SUM(o.total) AS spent FROM customers c JOIN orders o ON o.customer = c.id \
             GROUP BY c.name ORDER BY c.name",
        );
        assert_eq!(sql, ["Ada|120", "Grace|20"]);
        let pipe = run(
            c,
            "FROM customers c JOIN orders o ON o.customer = c.id |> AGGREGATE SUM(o.total) AS spent GROUP BY c.name \
             |> ORDER BY name",
        );
        assert_eq!(pipe, sql);
    });
}

#[test]
fn a_data_change_applies_and_gives_no_rows() {
    with_conn("change", |c| {
        setup(c);
        assert!(run(c, "UPDATE orders SET total = total + 1 WHERE customer = 1").is_empty());
        assert_eq!(
            run(c, "SELECT total FROM orders ORDER BY id"),
            ["51", "71", "20"]
        );
        assert!(run(c, "DELETE FROM orders WHERE id = 12").is_empty());
        assert_eq!(run(c, "SELECT count(*) FROM orders"), ["2"]);
    });
}

#[test]
fn explain_analyze_gives_actual_rows_and_applies_a_change() {
    with_conn("analyze", |c| {
        setup(c);
        let r = query(
            c,
            "EXPLAIN ANALYZE SELECT name FROM customers WHERE id = 1",
            &[],
        )
        .expect("runs");
        let actual = r
            .columns
            .iter()
            .position(|(n, _)| n == "actual_rows")
            .expect("column");
        assert!(r.rows.iter().all(|row| row[actual].is_some()), "{r:?}");
        run(c, "EXPLAIN ANALYZE DELETE FROM orders WHERE id = 10");
        assert_eq!(run(c, "SELECT count(*) FROM orders"), ["2"]);
    });
}

#[test]
fn a_constraint_violation_is_a_located_crossql_error() {
    with_conn("violation", |c| {
        setup(c);
        let f = query(c, "INSERT INTO customers VALUES (1, 'Again')", &[]).unwrap_err();
        assert_eq!(f.sqlstate, "23505", "{}", f.line());
        assert!(!f.crossql_code.is_empty(), "{}", f.line());
    });
}

#[test]
fn a_failed_alter_leaves_the_catalog_and_rows_as_they_were() {
    with_conn("alter", |c| {
        setup(c);
        let f = query(
            c,
            "ALTER TABLE customers ADD COLUMN email TEXT NOT NULL",
            &[],
        )
        .unwrap_err();
        assert_eq!(f.sqlstate, "23502", "{}", f.line());
        assert_eq!(run(c, "SELECT name FROM customers WHERE id = 1"), ["Ada"]);
        run(c, "ALTER TABLE customers ADD COLUMN email TEXT");
        assert_eq!(
            run(c, "SELECT name, email FROM customers WHERE id = 1"),
            ["Ada|NULL"]
        );
    });
}
