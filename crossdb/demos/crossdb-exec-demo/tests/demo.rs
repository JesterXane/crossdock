//! The demo's scenes and REPL, on a smaller `order_lines` (60,000 rows) so the debug build runs them quickly.
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use crossdb_exec_demo::{
    BIG_SORT, Demo, OPERATORS, PLENTY, Repl, Run, SMALL, SPILLS, STACK, same_rows,
};

const LINES: i32 = 60_000;

/// Runs `f` on a thread with the parser's stack, with a demo whose spill files go to a fresh directory.
fn with_demo(name: &str, f: impl FnOnce(Arc<Demo>) + Send + 'static) {
    let root = std::env::temp_dir().join(format!(
        "crossdb-exec-demo-test-{name}-{}",
        std::process::id()
    ));
    let r = root.clone();
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || f(Arc::new(Demo::sized(r, LINES).unwrap())))
        .unwrap()
        .join()
        .unwrap();
    let _ = std::fs::remove_dir_all(root);
}

fn workers(n: usize) -> Run {
    Run {
        memory: PLENTY,
        workers: n,
        timeout: None,
    }
}

#[test]
fn every_operator_runs_on_several_workers() {
    with_demo("ops", |demo| {
        for (what, sql) in OPERATORS {
            let o = demo.run(sql, workers(4));
            let (_, rows) = o.result.as_ref().unwrap_or_else(|e| panic!("{what}: {e}"));
            assert!(!rows.is_empty(), "{what}");
            assert!(o.per_worker.iter().sum::<u64>() > 0, "{what}");
            assert_eq!((o.held_after, o.files_after), (0, 0), "{what}");
        }
        // The window and MATCH_RECOGNIZE results.
        let (_, rows) = demo.run(OPERATORS[4].1, workers(4)).result.unwrap();
        let first: Vec<String> = rows[2].iter().map(crossdb_exec_demo::cell).collect();
        assert_eq!(first, ["3", "35", "127", "22"]);
        let (names, rows) = demo.run(OPERATORS[5].1, workers(4)).result.unwrap();
        assert_eq!(names, ["top", "bottom", "recovered"]);
        let got: Vec<Vec<String>> = rows
            .iter()
            .map(|r| r.iter().map(crossdb_exec_demo::cell).collect())
            .collect();
        assert_eq!(
            got,
            [
                ["1", "4", "7"],
                ["8", "10", "14"],
                ["15", "17", "20"],
                ["21", "23", "24"]
            ]
        );
        // The big scan is spread over the workers.
        let o = demo.run("SELECT COUNT(*) FROM order_lines", workers(2));
        assert_eq!(o.per_worker.len(), 2);
    });
}

#[test]
fn the_spill_queries_spill_and_match_the_in_memory_results() {
    with_demo("spill", |demo| {
        for (what, sql) in SPILLS {
            let big = demo.run(sql, workers(4));
            let small = demo.run(
                sql,
                Run {
                    memory: SMALL,
                    ..workers(4)
                },
            );
            let a = &big.result.as_ref().unwrap().1;
            let b = &small.result.as_ref().unwrap().1;
            assert!(same_rows(a, b), "{what}");
            assert_eq!(big.total().spill_files, 0, "{what}");
            assert!(small.total().spill_files > 0, "{what}");
            let op = match *what {
                "hash join" => "hash join",
                "hash aggregation" => "hash aggregate",
                _ => "sort",
            };
            assert!(
                small.ops.iter().any(|(n, s)| n == op && s.spill_files > 0),
                "{what}: {:?}",
                small.ops
            );
            assert!(small.peak <= SMALL, "{what}");
            assert_eq!((small.held_after, small.files_after), (0, 0), "{what}");
        }
    });
}

#[test]
fn progress_is_readable_while_the_query_runs() {
    with_demo("progress", |demo| {
        let running = demo.start(
            BIG_SORT,
            Run {
                memory: SMALL,
                ..workers(4)
            },
        );
        let o = running.handle.join().unwrap();
        assert_eq!(o.result.unwrap().1.len(), LINES as usize);
        let sort = running
            .progress
            .pipelines()
            .into_iter()
            .find(|p| p.name == "sort")
            .unwrap();
        assert_eq!(sort.morsels_done(), sort.morsels);
        assert_eq!(sort.rows(), LINES as u64);
    });
}

#[test]
fn cancellation_and_deadlines_free_grants_and_files() {
    with_demo("cancel", |demo| {
        let o = demo.run_cancelled(
            BIG_SORT,
            Run {
                memory: SMALL,
                ..workers(4)
            },
            "order_lines",
            1,
        );
        let e = o.result.unwrap_err();
        assert_eq!((e.code, e.sqlstate), ("CQ-EXEC-0001", "57014"));
        assert_eq!((o.held_after, o.files_after), (0, 0));
        let o = demo.run(
            BIG_SORT,
            Run {
                timeout: Some(Duration::ZERO),
                ..workers(4)
            },
        );
        assert_eq!(o.result.unwrap_err().code, "CQ-EXEC-0001");
        assert_eq!((o.held_after, o.files_after), (0, 0));
    });
}

#[test]
fn the_repl_runs_queries_and_commands() {
    with_demo("repl", |demo| {
        let mut r = Repl::new(demo);
        assert!(r.command("\\tables").unwrap().contains("order_lines"));
        assert!(r.command("\\memory 262144").unwrap().contains("256.0 KiB"));
        assert!(r.command("\\workers 2").unwrap().contains("workers 2"));
        let out = r.query("SELECT id, note FROM order_lines ORDER BY note, id");
        assert!(out.contains("(60000 rows)"), "{out}");
        assert!(out.contains("spilled: sort:"), "{out}");
        assert!(
            out.contains("after the query: 0 B granted, 0 spill files"),
            "{out}"
        );
        let out = r.query("SELECT nope FROM order_lines");
        assert!(out.contains("CQ-NAME-0002"), "{out}");
        assert!(r.command("\\timeout 0").unwrap().contains("timeout 0 ms"));
        assert!(r.query(BIG_SORT).contains("CQ-EXEC-0001"));
        assert!(r.command("\\timeout off").unwrap().contains("timeout off"));
        assert!(
            r.command("\\memory lots")
                .unwrap()
                .starts_with("not a number")
        );
        assert!(r.command("\\bogus").unwrap().starts_with("unknown command"));
        assert!(r.command("\\quit").is_none());
    });
}
