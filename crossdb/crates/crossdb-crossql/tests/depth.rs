//! The nesting limit (user decisions 14 and 15): every construct that nests parses up to `MAX_DEPTH` levels on a
//! 4 MiB stack, and deeper input is rejected with CQ-SYN-0007 instead of overflowing the stack (rule 19: no input
//! crashes the parser). The tests run on a thread with exactly the stack callers must provide.
#![forbid(unsafe_code)]

use crossdb_crossql::error::Code;
use crossdb_crossql::parse::{MAX_DEPTH, parse};
use crossdb_crossql::{fingerprint, print};

const STACK: usize = 4 << 20;

/// A statement nesting one construct `n` times.
struct Construct {
    name: &'static str,
    make: fn(usize) -> String,
}

fn wrap(n: usize, before: &str, inner: &str, after: &str) -> String {
    format!("{}{inner}{}", before.repeat(n), after.repeat(n))
}

const CONSTRUCTS: &[Construct] = &[
    Construct {
        name: "parenthesis",
        make: |n| format!("VALUES ({})", wrap(n, "(", "1", ")")),
    },
    Construct {
        name: "scalar subquery",
        make: |n| format!("VALUES ({})", wrap(n, "(VALUES (", "1", "))")),
    },
    Construct {
        name: "list",
        make: |n| format!("VALUES ({})", wrap(n, "[", "1", "]")),
    },
    Construct {
        name: "record",
        make: |n| format!("VALUES ({})", wrap(n, "{a: ", "1", "}")),
    },
    Construct {
        name: "array",
        make: |n| format!("VALUES ({})", wrap(n, "ARRAY[", "1", "]")),
    },
    Construct {
        name: "function call",
        make: |n| format!("VALUES ({})", wrap(n, "f(", "1", ")")),
    },
    Construct {
        name: "CASE",
        make: |n| format!("VALUES ({})", wrap(n, "CASE WHEN x THEN ", "1", " END")),
    },
    Construct {
        name: "CAST",
        make: |n| format!("VALUES ({})", wrap(n, "CAST(", "1", " AS INTEGER)")),
    },
    Construct {
        name: "sign",
        make: |n| format!("VALUES ({}1)", "- ".repeat(n)),
    },
    Construct {
        name: "NOT",
        make: |n| format!("VALUES ({}TRUE)", "NOT ".repeat(n)),
    },
    Construct {
        name: "ROW type",
        make: |n| format!("VALUES (CAST(x AS {}))", wrap(n, "ROW(a ", "INTEGER", ")")),
    },
    Construct {
        name: "derived table",
        make: |n| format!("FROM {}", wrap(n, "(FROM ", "t", ") AS t")),
    },
    Construct {
        name: "LATERAL",
        make: |n| {
            format!(
                "FROM t {}",
                wrap(n, "|> JOIN LATERAL (FROM u ", "", ") AS v")
            )
        },
    },
    Construct {
        name: "GROUPING SETS",
        make: |n| {
            format!(
                "FROM t |> AGGREGATE count(*) GROUP BY {}",
                wrap(n, "GROUPING SETS (", "a", ")")
            )
        },
    },
    Construct {
        name: "subpipeline",
        make: |n| format!("FROM t |> {}", wrap(n, "TEE (|> ", "WHERE x", ")")),
    },
    Construct {
        name: "label group",
        make: |n| format!("MATCH ON g NODE a IS {}", wrap(n, "(", "L", ")")),
    },
    Construct {
        name: "label negation",
        make: |n| format!("MATCH ON g NODE a IS {}L", "NOT ".repeat(n)),
    },
    Construct {
        name: "row pattern group",
        make: |n| {
            format!(
                "FROM t |> MATCH_RECOGNIZE (ORDER BY x PATTERN ({}) DEFINE a AS TRUE)",
                wrap(n, "(", "a", ")")
            )
        },
    },
];

/// The first diagnostic's code, or `None` when `text` parses.
fn first_code(text: &str) -> Option<Code> {
    parse(text).diagnostics.first().map(|g| g.code)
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
            assert_eq!(first_code(&shallow), None, "{}: {shallow}", c.name);
            // The deepest nesting that parses: every level up to it must parse, the next is CQ-SYN-0007.
            let (mut ok, mut bad) = (3usize, MAX_DEPTH as usize + 1);
            while ok + 1 < bad {
                let mid = (ok + bad) / 2;
                match first_code(&(c.make)(mid)) {
                    None => ok = mid,
                    Some(Code::Syn0007) => bad = mid,
                    Some(other) => panic!("{}: depth {mid} gave {other}", c.name),
                }
            }
            assert_eq!(
                first_code(&(c.make)(bad)),
                Some(Code::Syn0007),
                "{}: depth {bad}",
                c.name
            );
            // The printer and the fingerprint walk the deepest tree on the same stack.
            let deepest = (c.make)(ok);
            let script = parse(&deepest);
            let st = &script.statements[0];
            let printed = print::statement(&deepest, st);
            assert_eq!(first_code(&printed), None, "{}: {printed}", c.name);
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
            let s = parse(&text);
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
        // The query takes one level and each expression one: the row's item and the 254 expressions in parentheses
        // inside it take the rest.
        let at = format!("VALUES ({})", wrap(MAX_DEPTH as usize - 2, "(", "1", ")"));
        assert_eq!(first_code(&at), None);
        let over = format!("VALUES ({})", wrap(MAX_DEPTH as usize - 1, "(", "1", ")"));
        let s = parse(&format!("{over}; VALUES (2)"));
        assert_eq!(s.diagnostics.len(), 1, "{:?}", s.diagnostics);
        let d = &s.diagnostics[0];
        assert_eq!(d.code, Code::Syn0007);
        assert_eq!(d.sqlstate(), "54001");
        // At the expression that would be level 257: the `1` inside the 255th parenthesis.
        assert_eq!(
            d.span.start as usize,
            "VALUES (".len() + MAX_DEPTH as usize - 1
        );
        assert_eq!(&over[d.span.start as usize..d.span.end as usize], "1");
        assert_eq!(s.statements.len(), 1);
    });
}
