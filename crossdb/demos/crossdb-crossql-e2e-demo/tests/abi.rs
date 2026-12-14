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
        "VALUES (1, 'Ada'), (2, 'Grace'), (3, 'Edsger') |> INSERT INTO customers",
    );
    run(
        conn,
        "VALUES (10, 1, 50), (11, 1, 70), (12, 2, 20) |> INSERT INTO orders",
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
            "FROM customers |> SELECT name",
            "EXPLAIN ANALYZE FROM customers |> SELECT name",
        ] {
            let f = query(c, text, &[]).unwrap_err();
            assert_eq!(f.crossql_code, "CQ-PLAN-0001", "{}", f.line());
        }
        assert!(
            !run(c, "EXPLAIN FROM customers |> SELECT name").is_empty(),
            "plain EXPLAIN is never refused"
        );
        assert_eq!(
            run(c, "FROM customers |> WHERE id = 1 |> SELECT name"),
            ["Ada"]
        );
    });
}

#[test]
fn a_query_returns_its_rows_and_columns() {
    with_conn("query", |c| {
        setup(c);
        let r = query(c, "FROM customers |> SELECT id, name |> ORDER BY id", &[]).expect("runs");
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
            "FROM customers |> WHERE id = $1 |> SELECT name",
            &[("BIGINT", "2")],
        )
        .expect("runs");
        assert_eq!(r.lines(), ["Grace"]);
        let r = query(
            c,
            "FROM customers |> WHERE id = ? |> SELECT name",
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
        let f = query(c, "FROM customers |> WHERE id = $1 |> SELECT name", &[]).unwrap_err();
        assert_eq!(f.code, "InvalidArgument", "{}", f.line());
        assert!(f.message.contains("$1"), "{}", f.message);
        let f = query(
            c,
            "FROM customers |> WHERE id = $who |> SELECT name",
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
        let pipe = run(
            c,
            "FROM customers c |> JOIN orders o ON o.customer = c.id |> AGGREGATE SUM(o.total) AS spent GROUP BY c.name \
             |> ORDER BY name",
        );
        assert_eq!(pipe, ["Ada|120", "Grace|20"]);
    });
}

#[test]
fn a_data_change_applies_and_passes_on_its_rows() {
    with_conn("change", |c| {
        setup(c);
        // With nothing after a change, no rows are returned (decision 25s).
        assert!(
            run(
                c,
                "FROM orders |> WHERE customer = 1 |> UPDATE SET total = total + 1"
            )
            .is_empty()
        );
        assert_eq!(
            run(c, "FROM orders |> ORDER BY id |> SELECT total"),
            ["51", "71", "20"]
        );
        assert_eq!(
            // A read step after a change reads the rows it changed; DELETE passes on the old ones.
            run(
                c,
                "FROM orders |> WHERE id = 12 |> DELETE |> SELECT id, customer, total"
            ),
            ["12|2|20"]
        );
        assert_eq!(run(c, "FROM orders |> AGGREGATE count(*)"), ["2"]);
    });
}

#[test]
fn explain_analyze_gives_actual_rows_and_applies_a_change() {
    with_conn("analyze", |c| {
        setup(c);
        let r = query(
            c,
            "EXPLAIN ANALYZE FROM customers |> WHERE id = 1 |> SELECT name",
            &[],
        )
        .expect("runs");
        let actual = r
            .columns
            .iter()
            .position(|(n, _)| n == "actual_rows")
            .expect("column");
        assert!(r.rows.iter().all(|row| row[actual].is_some()), "{r:?}");
        run(c, "EXPLAIN ANALYZE FROM orders |> WHERE id = 10 |> DELETE");
        assert_eq!(run(c, "FROM orders |> AGGREGATE count(*)"), ["2"]);
    });
}

#[test]
fn a_constraint_violation_is_a_located_crossql_error() {
    with_conn("violation", |c| {
        setup(c);
        let f = query(c, "VALUES (1, 'Again') |> INSERT INTO customers", &[]).unwrap_err();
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
        assert_eq!(
            run(c, "FROM customers |> WHERE id = 1 |> SELECT name"),
            ["Ada"]
        );
        run(c, "ALTER TABLE customers ADD COLUMN email TEXT");
        assert_eq!(
            run(c, "FROM customers |> WHERE id = 1 |> SELECT name, email"),
            ["Ada|NULL"]
        );
    });
}

#[test]
fn drop_refuses_a_table_with_dependents_and_cascade_drops_the_foreign_keys() {
    with_conn("cascade", |c| {
        setup(c);
        let f = query(c, "DROP TABLE customers", &[]).unwrap_err();
        assert_eq!(f.crossql_code, "CQ-DDL-0003", "{}", f.line());
        assert_eq!(f.sqlstate, "2BP01", "{}", f.line());
        // Decision 25de: CASCADE drops the table and the foreign key that references it; orders and its rows stay.
        run(c, "DROP TABLE customers CASCADE");
        assert!(query(c, "FROM customers |> SELECT id", &[]).is_err());
        run(c, "VALUES (13, 99, 5) |> INSERT INTO orders");
        assert_eq!(
            run(c, "FROM orders |> ORDER BY id |> SELECT id, customer"),
            ["10|1", "11|1", "12|2", "13|99"]
        );
    });
}
