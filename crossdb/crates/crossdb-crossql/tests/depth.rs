//! The nesting limit (user decisions 14 and 15): every construct that nests parses up to `MAX_DEPTH` levels on a
//! 4 MiB stack, and deeper input is rejected with CQ-SYN-0007 instead of overflowing the stack (rule 19: no input
//! crashes the parser). The tests run on a thread with exactly the stack callers must provide.
#![forbid(unsafe_code)]

use crossdb_crossql::error::Code;
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::{MAX_DEPTH, parse};
use crossdb_crossql::{fingerprint, print};

const STACK: usize = 4 << 20;

/// A statement nesting one construct `n` times.
struct Construct {
    name: &'static str,
    dialect: Dialect,
    make: fn(usize) -> String,
}

fn wrap(n: usize, before: &str, inner: &str, after: &str) -> String {
    format!("{}{inner}{}", before.repeat(n), after.repeat(n))
}

const CONSTRUCTS: &[Construct] = &[
    Construct {
        name: "parenthesis",
        dialect: Dialect::CrossQl1,
        make: |n| format!("SELECT {}", wrap(n, "(", "1", ")")),
    },
    Construct {
        name: "scalar subquery",
        dialect: Dialect::CrossQl1,
        make: |n| format!("SELECT {}", wrap(n, "(SELECT ", "1", ")")),
    },
    Construct {
        name: "list",
        dialect: Dialect::CrossQl1,
        make: |n| format!("SELECT {}", wrap(n, "[", "1", "]")),
    },
    Construct {
        name: "array",
        dialect: Dialect::CrossQl1,
        make: |n| format!("SELECT {}", wrap(n, "ARRAY[", "1", "]")),
    },
    Construct {
        name: "function call",
        dialect: Dialect::CrossQl1,
        make: |n| format!("SELECT {}", wrap(n, "f(", "1", ")")),
    },
    Construct {
        name: "CASE",
        dialect: Dialect::CrossQl1,
        make: |n| format!("SELECT {}", wrap(n, "CASE WHEN x THEN ", "1", " END")),
    },
    Construct {
        name: "CAST",
        dialect: Dialect::CrossQl1,
        make: |n| format!("SELECT {}", wrap(n, "CAST(", "1", " AS INTEGER)")),
    },
    Construct {
        name: "sign",
        dialect: Dialect::CrossQl1,
        make: |n| format!("SELECT {}1", "- ".repeat(n)),
    },
    Construct {
        name: "NOT",
        dialect: Dialect::CrossQl1,
        make: |n| format!("SELECT {}TRUE", "NOT ".repeat(n)),
    },
    Construct {
        name: "ROW type",
        dialect: Dialect::CrossQl1,
        make: |n| format!("SELECT CAST(x AS {})", wrap(n, "ROW(a ", "INTEGER", ")")),
    },
    Construct {
        name: "query in parentheses",
        dialect: Dialect::CrossQl1,
        make: |n| wrap(n, "(", "SELECT 1", ")"),
    },
    Construct {
        name: "derived table",
        dialect: Dialect::CrossQl1,
        make: |n| {
            format!(
                "SELECT * FROM {}",
                wrap(n, "(SELECT * FROM ", "t", ") AS t")
            )
        },
    },
    Construct {
        name: "table in parentheses",
        dialect: Dialect::CrossQl1,
        make: |n| format!("SELECT * FROM {}", wrap(n, "(", "a JOIN b ON TRUE", ")")),
    },
    Construct {
        name: "GROUPING SETS",
        dialect: Dialect::CrossQl1,
        make: |n| {
            format!(
                "SELECT a FROM t GROUP BY {}",
                wrap(n, "GROUPING SETS (", "a", ")")
            )
        },
    },
    Construct {
        name: "subpipeline",
        dialect: Dialect::CrossQl1,
        make: |n| format!("FROM t |> {}", wrap(n, "TEE (|> ", "WHERE x", ")")),
    },
    Construct {
        name: "path group",
        dialect: Dialect::Gql,
        make: |n| format!("MATCH {} RETURN 1", wrap(n, "(", "(a)-[e]->(b)", ")")),
    },
    Construct {
        name: "label group",
        dialect: Dialect::Gql,
        make: |n| format!("MATCH (a:{}) RETURN a", wrap(n, "(", "L", ")")),
    },
    Construct {
        name: "label negation",
        dialect: Dialect::Gql,
        make: |n| format!("MATCH (a:{}L) RETURN a", "!".repeat(n)),
    },
    Construct {
        name: "simplified path group",
        dialect: Dialect::Gql,
        make: |n| format!("MATCH (a)-/{}/->(b) RETURN a", wrap(n, "(", "L", ")")),
    },
    Construct {
        name: "GQL block",
        dialect: Dialect::Gql,
        make: |n| format!("MATCH (a) {}", wrap(n, "CALL { ", "RETURN 1", " }")),
    },
    Construct {
        name: "row pattern group",
        dialect: Dialect::CrossQl1,
        make: |n| {
            format!(
                "FROM t |> MATCH_RECOGNIZE (ORDER BY x PATTERN ({}) DEFINE a AS TRUE)",
                wrap(n, "(", "a", ")")
            )
        },
    },
    Construct {
        name: "JSON_TABLE NESTED",
        dialect: Dialect::CrossQl1,
        make: |n| {
            format!(
                "SELECT * FROM JSON_TABLE(d, '$' COLUMNS ({})) AS j",
                wrap(n, "NESTED PATH '$' COLUMNS (", "a INTEGER", ")")
            )
        },
    },
];

/// The first diagnostic's code, or `None` when `text` parses.
fn first_code(text: &str, d: Dialect) -> Option<Code> {
    parse(text, d).diagnostics.first().map(|g| g.code)
}

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn every_construct_parses_to_the_limit_and_no_deeper() {
    on_big_stack(|| {
        for c in CONSTRUCTS {
            let shallow = (c.make)(3);
            assert_eq!(
                first_code(&shallow, c.dialect),
                None,
                "{}: {shallow}",
                c.name
            );
            // The deepest nesting that parses: every level up to it must parse, the next is CQ-SYN-0007.
            let (mut ok, mut bad) = (3usize, MAX_DEPTH as usize + 1);
            while ok + 1 < bad {
                let mid = (ok + bad) / 2;
                match first_code(&(c.make)(mid), c.dialect) {
                    None => ok = mid,
                    Some(Code::Syn0007) => bad = mid,
                    Some(other) => panic!("{}: depth {mid} gave {other}", c.name),
                }
            }
            assert_eq!(
                first_code(&(c.make)(bad), c.dialect),
                Some(Code::Syn0007),
                "{}: depth {bad}",
                c.name
            );
            // The printer and the fingerprint walk the deepest tree on the same stack.
            let deepest = (c.make)(ok);
            let script = parse(&deepest, c.dialect);
            let st = &script.statements[0];
            let printed = print::statement(&deepest, st);
            assert_eq!(
                first_code(&printed, c.dialect),
                None,
                "{}: {printed}",
                c.name
            );
            fingerprint::of(&deepest, st);
            // Each nesting costs at most two levels, and the statement around it at most four.
            assert!(
                ok + 4 >= MAX_DEPTH as usize / 2,
                "{}: only {ok} levels parse",
                c.name
            );
        }
    });
}

#[test]
fn very_deep_input_is_rejected_without_overflowing() {
    on_big_stack(|| {
        for c in CONSTRUCTS {
            let text = (c.make)(100_000);
            let s = parse(&text, c.dialect);
            assert_eq!(
                s.diagnostics.first().map(|g| g.code),
                Some(Code::Syn0007),
                "{}",
                c.name
            );
            assert_eq!(
                s.diagnostics
                    .iter()
                    .filter(|g| g.code == Code::Syn0007)
                    .count(),
                1,
                "{}: one CQ-SYN-0007 per statement",
                c.name
            );
        }
    });
}

#[test]
fn the_limit_is_exact_and_the_next_statement_still_parses() {
    on_big_stack(|| {
        // `SELECT` and its item take one level; 255 parentheses take the rest.
        let at = format!("SELECT {}", wrap(MAX_DEPTH as usize - 1, "(", "1", ")"));
        assert_eq!(first_code(&at, Dialect::CrossQl1), None);
        let over = format!("SELECT {}", wrap(MAX_DEPTH as usize, "(", "1", ")"));
        let s = parse(&format!("{over}; SELECT 2"), Dialect::CrossQl1);
        assert_eq!(s.diagnostics.len(), 1, "{:?}", s.diagnostics);
        let d = &s.diagnostics[0];
        assert_eq!(d.code, Code::Syn0007);
        assert_eq!(d.sqlstate(), "54001");
        // At the expression that would be level 257: the `1` inside the 256th parenthesis.
        assert_eq!(d.span.start as usize, "SELECT ".len() + MAX_DEPTH as usize);
        assert_eq!(&over[d.span.start as usize..d.span.end as usize], "1");
        assert_eq!(s.statements.len(), 1);
    });
}
