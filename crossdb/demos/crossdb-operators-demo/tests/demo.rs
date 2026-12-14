//! The demo's scenes and REPL: what each scene checks holds, on the same tables the binary uses.
#![forbid(unsafe_code)]

use crossdb_operators_demo::{
    CHANGES, DAYS, Db, GROUPING, HASH_JOIN, ITEMS, LINES, MARK, MERGE_JOIN, RECOMPUTED, Repl,
    STACK, WINDOW, oracles, sorted, uses,
};

/// Runs `f` on a thread with the parser's stack, with the demo's tables; spill files go to a fresh directory.
fn with_db(name: &str, f: impl FnOnce(&mut Db) + Send + 'static) {
    let root = std::env::temp_dir().join(format!(
        "crossdb-operators-demo-test-{name}-{}",
        std::process::id()
    ));
    let r = root.clone();
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || f(&mut Db::new(r, 4).unwrap()))
        .unwrap()
        .join()
        .unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_tables_start_full() {
    with_db("tables", |db| {
        let t = db.tables();
        let count = |n: &str| t.iter().find(|x| x.0 == n).map(|x| x.1);
        assert_eq!(count("items"), Some(ITEMS as u64));
        assert_eq!(count("order_lines"), Some(LINES as u64));
        assert_eq!(count("stock_days"), Some(DAYS as u64));
    });
}

#[test]
fn the_merge_join_and_the_hash_join_agree() {
    with_db("joins", |db| {
        let m = db.run(MERGE_JOIN).unwrap();
        let h = db.run(HASH_JOIN).unwrap();
        assert!(uses(&m, "MergeJoin"), "{:?}", m.plan);
        assert!(
            !uses(&h, "MergeJoin") && !uses(&h, "IndexNestedLoopJoin"),
            "{:?}",
            h.plan
        );
        assert_eq!(sorted(&m.rows), sorted(&h.rows));
        // Every line with an item joins: LINES less the lines with no item.
        assert_eq!(m.rows.len() as i64, LINES - LINES / 97);
        assert!(m.ops["merge join"].merge_runs > 0);
        assert!(h.ops["hash join"].hash_entries > 0);
    });
}

#[test]
fn grouping_sets_give_every_level() {
    with_db("grouping", |db| {
        let rollup = db.run(GROUPING[0].1).unwrap();
        assert_eq!(rollup.rows.len(), 13);
        assert_eq!(
            rollup.rows.last().unwrap()[..3],
            ["NULL".to_owned(), "NULL".to_owned(), "3".to_owned()]
        );
        let cube = db.run(GROUPING[1].1).unwrap();
        let counts: Vec<&str> = cube.rows.iter().map(|r| r[1].as_str()).collect();
        assert_eq!(counts, ["9", "3", "3", "1"]);
        let sets = db.run(GROUPING[2].1).unwrap();
        assert_eq!(sets.rows.last().unwrap(), &["NULL", &LINES.to_string()]);
    });
}

#[test]
fn the_mark_apply_is_three_valued() {
    with_db("mark", |db| {
        let o = db.run(MARK).unwrap();
        assert_eq!(o.rows.len() as i64, ITEMS);
        // Items 11 and 12 are never ordered: IN (over items that aren't NULL) is false, NOT IN unknown (a big line
        // has a NULL item), EXISTS false.
        for r in &o.rows[10..] {
            assert_eq!(r[1..], ["false", "NULL", "false"], "{r:?}");
        }
        assert!(o.rows.iter().all(|r| r[2] != "true"));
    });
}

#[test]
fn the_segment_trees_match_the_recomputation() {
    with_db("window", |db| {
        let w = db.run(WINDOW).unwrap();
        let r = db.run(RECOMPUTED).unwrap();
        assert_eq!(w.rows.len() as i64, DAYS);
        assert_eq!(w.rows, r.rows);
        assert_eq!(w.ops["window"].segment_trees, 2);
    });
}

#[test]
fn the_changes_and_their_errors_behave() {
    with_db("changes", |db| {
        for (what, sql, fails) in CHANGES {
            let before = db.tables();
            match (db.run(sql), fails) {
                (Ok(_), None) => {}
                (Err(e), Some(state)) => {
                    assert_eq!(e.sqlstate.as_deref(), Some(*state), "{what}");
                    assert_eq!(
                        db.tables(),
                        before,
                        "{what}: a failed statement changes nothing"
                    );
                }
                (r, f) => panic!("{what}: {r:?}, expected failure {f:?}"),
            }
        }
        let items = db
            .run("FROM items |> WHERE id IN (1, 2, 100, 200) |> SELECT id, price, with_tax |> ORDER BY id")
            .unwrap();
        // SKU-001 and SKU-002 took the feed's prices; item 100 the default; item 200 was inserted, then deleted.
        assert_eq!(
            items.rows,
            [["1", "10", "11"], ["2", "20", "22"], ["100", "100", "110"]]
        );
    });
}

#[test]
fn returning_reads_the_rows_as_written() {
    with_db("returning", |db| {
        let o = db
            .run("FROM items |> WHERE id = 3 |> UPDATE SET price = 200")
            .unwrap();
        assert_eq!(o.affected, Some(1));
        assert_eq!(o.rows.len(), 1);
        assert!(o.rows[0].contains(&"200".to_owned()) && o.rows[0].contains(&"220".to_owned()));
        assert_eq!(o.written.get("update"), Some(&1));
        let d = db.run("FROM stock_days |> WHERE d <= 2 |> DELETE").unwrap();
        assert_eq!(d.rows.len(), 2);
        let i = db.run("VALUES ('x', 1) |> INSERT INTO price_feed").unwrap();
        assert_eq!(i.rows, [["x", "1"]]);
    });
}

#[test]
fn the_repl_keeps_its_tables_between_statements() {
    with_db("repl", |db| {
        let db = std::mem::replace(db, Db::empty(std::env::temp_dir(), 1));
        let mut r = Repl::new(db);
        assert!(
            r.statement("CREATE TABLE t (id INT64 PRIMARY KEY, v INT64)")
                .contains("ok")
        );
        assert!(
            r.statement("VALUES (1, 10), (2, 20) |> INSERT INTO t")
                .contains("2 rows changed")
        );
        let out = r.statement("FROM t |> AGGREGATE SUM(v)");
        assert!(out.contains("30"), "{out}");
        assert!(out.contains("plan:"), "{out}");
        assert!(
            r.statement("VALUES (1, 0) |> INSERT INTO t")
                .contains("23505")
        );
        assert!(r.command("\\tables").unwrap().contains("t: 2 rows"));
        assert_eq!(r.command("\\plan").unwrap(), "plans off");
        assert!(!r.statement("FROM t |> SELECT v").contains("plan:"));
        assert_eq!(r.command("\\q"), None);
    });
}

#[test]
fn the_oracles_find_no_mismatch() {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(|| {
            for r in oracles(30) {
                if let Some(res) = r.result {
                    assert!(res.is_ok(), "{}: {res:?}", r.name);
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
