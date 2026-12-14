//! JAM-1057's visual demo: CrossQL end to end through CrossDB's C ABI. Every statement goes through the library's
//! `extern "C"` exports (prepare, bind, execute, fetch, `crossdb_changes`), as a C or C# caller's would. `main.rs`
//! prints the scenes and runs the interactive REPL; the `scenes` test runs every scene and checks each step.

#![forbid(unsafe_code)]

pub use crossdb_ffi_demo::{Batch, Conn, Db, Failure, Param, table};

/// `CROSSDB_LANG_CROSSQL`.
pub const CROSSQL: u32 = crossdb::abi::CROSSDB_LANG_CROSSQL;

/// Runs one CrossQL statement with `params` (type name and canonical text each) and gives its rows, each value as
/// its canonical text.
pub fn query(conn: &Conn, text: &str, params: &[(&str, &str)]) -> Result<Rows, Box<Failure>> {
    run(conn, text, params).map(|(rows, _)| rows)
}

/// As [`query`], with the number of rows the statement changed (`crossdb_changes`).
pub fn run(conn: &Conn, text: &str, params: &[(&str, &str)]) -> Result<(Rows, u64), Box<Failure>> {
    let params: Vec<Param> = params
        .iter()
        .map(|(t, v)| Param::new(t, v).expect("a valid parameter"))
        .collect();
    let (batches, changes) = conn.run_counted(CROSSQL, text, &params)?;
    let columns = batches
        .first()
        .map(|b| b.columns.clone())
        .unwrap_or_default();
    let shown = table(&batches, 14);
    let rows = batches.into_iter().flat_map(|b| b.rows).collect();
    Ok((
        Rows {
            columns,
            rows,
            shown,
        },
        changes,
    ))
}

/// A statement's result: its columns (name and type) and its rows.
#[derive(Debug, Default, PartialEq)]
pub struct Rows {
    pub columns: Vec<(String, String)>,
    pub rows: Vec<Vec<Option<String>>>,
    /// The batches as a table, for printing.
    pub shown: Vec<String>,
}

impl Rows {
    /// The rows as text, `NULL` for SQL NULL, values joined by `|`.
    pub fn lines(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|r| {
                r.iter()
                    .map(|v| v.clone().unwrap_or_else(|| "NULL".into()))
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect()
    }

    /// The values of the column `name`, if there is one.
    pub fn column(&self, name: &str) -> Option<Vec<Option<String>>> {
        let i = self.columns.iter().position(|(n, _)| n == name)?;
        Some(self.rows.iter().map(|r| r[i].clone()).collect())
    }
}

/// What a scene's step must do.
#[derive(Debug, Clone, Copy)]
pub enum Expect {
    /// Succeed, returning no rows, and change this many rows.
    Changes(u64),
    /// Succeed with exactly these rows, in order (values joined by `|`).
    Rows(&'static [&'static str]),
    /// Succeed with an `actual_rows` value on every plan row.
    Analyzed,
    /// Fail with this CrossQL code at this span.
    Error {
        code: &'static str,
        span: &'static str,
    },
}

/// One statement of a scene.
#[derive(Debug, Clone, Copy)]
pub struct Step {
    /// What the step shows, one line.
    pub note: &'static str,
    pub text: &'static str,
    pub params: &'static [(&'static str, &'static str)],
    pub expect: Expect,
}

const fn step(note: &'static str, text: &'static str, expect: Expect) -> Step {
    Step {
        note,
        text,
        params: &[],
        expect,
    }
}

/// One scene: a title and its steps, run in order on one connection.
pub struct Scene {
    pub title: &'static str,
    pub steps: &'static [Step],
}

/// The tables every scene after the first reads: scene 1 creates them.
pub const SCHEMA: &[Step] = &[
    step(
        "a table with a primary key",
        "CREATE TABLE customers (id BIGINT PRIMARY KEY, name TEXT NOT NULL, city TEXT NOT NULL)",
        Expect::Changes(0),
    ),
    step(
        "a table with a foreign key to it, and an index on that key",
        "CREATE TABLE orders (id BIGINT PRIMARY KEY, customer BIGINT NOT NULL REFERENCES customers (id), \
         total DECIMAL(9,2) NOT NULL, status TEXT NOT NULL)",
        Expect::Changes(0),
    ),
    step(
        "",
        "CREATE INDEX orders_customer ON orders (customer)",
        Expect::Changes(0),
    ),
    step(
        "rows come from a VALUES source, piped into INSERT; crossdb_changes counts them",
        "VALUES (1, 'Ada', 'York'), (2, 'Grace', 'Leeds'), (3, 'Edsger', 'York') |> INSERT INTO customers",
        Expect::Changes(3),
    ),
    step(
        "",
        "VALUES (10, 1, 50.00, 'shipped'), (11, 1, 70.50, 'open'), (12, 2, 20.00, 'open'), \
         (13, 3, 99.99, 'shipped') |> INSERT INTO orders",
        Expect::Changes(4),
    ),
];

pub const SCENES: &[Scene] = &[
    Scene {
        title: "1. Tables and rows, through the C ABI",
        steps: SCHEMA,
    },
    Scene {
        title: "2. Pipe steps and a join: one combined result",
        steps: &[
            step(
                "an index lookup: the session's default scan policy allows it",
                "FROM customers |> WHERE id = 2 |> SELECT name, city",
                Expect::Rows(&["Grace|Leeds"]),
            ),
            Step {
                note: "a parameter, bound by number",
                text: "FROM orders |> WHERE customer = $1 |> SELECT id, total |> ORDER BY id",
                params: &[("BIGINT", "1")],
                expect: Expect::Rows(&["10|50.00", "11|70.50"]),
            },
            step(
                "ad hoc queries below scan whole tables, so this session allows full scans",
                "SET SESSION SCAN POLICY ALLOW",
                Expect::Changes(0),
            ),
            step(
                "a join, then an aggregate, then a sort: each step reads the one before it",
                "FROM customers c |> JOIN orders o ON o.customer = c.id \
                 |> AGGREGATE count(*) AS orders, sum(o.total) AS spent GROUP BY c.city |> ORDER BY city",
                Expect::Rows(&["Leeds|1|20.00", "York|3|220.49"]),
            ),
            step(
                "a change passes on the rows it changed to the steps after it",
                "FROM orders |> WHERE status = 'open' |> UPDATE SET status = 'held' |> SELECT id, status \
                 |> ORDER BY id",
                Expect::Rows(&["11|held", "12|held"]),
            ),
        ],
    },
    Scene {
        title: "3. EXPLAIN ANALYZE: each plan node's actual rows",
        steps: &[
            step("", "SET SESSION SCAN POLICY ALLOW", Expect::Changes(0)),
            step(
                "the statement runs, and every node reports the rows it produced",
                "EXPLAIN ANALYZE FROM customers c |> JOIN orders o ON o.customer = c.id \
                 |> WHERE o.total > 30 |> SELECT c.name, o.total",
                Expect::Analyzed,
            ),
            step(
                "a change under ANALYZE is applied, as in PostgreSQL",
                "EXPLAIN ANALYZE FROM orders |> WHERE id = 13 |> DELETE",
                Expect::Analyzed,
            ),
            step(
                "",
                "FROM orders |> AGGREGATE count(*) AS left",
                Expect::Rows(&["3"]),
            ),
        ],
    },
    Scene {
        title: "4. The scan policy",
        steps: &[
            step(
                "back to the default, which forbids full scans",
                "SET SESSION SCAN POLICY FORBID",
                Expect::Changes(0),
            ),
            step(
                "a query with no index path is refused",
                "FROM customers |> WHERE city = 'York' |> SELECT name",
                Expect::Error {
                    code: "CQ-PLAN-0001",
                    span: "1:1-1:53",
                },
            ),
            step(
                "EXPLAIN ANALYZE is refused exactly when the statement alone would be",
                "EXPLAIN ANALYZE FROM customers |> WHERE city = 'York' |> SELECT name",
                Expect::Error {
                    code: "CQ-PLAN-0001",
                    span: "1:1-1:69",
                },
            ),
            step(
                "a lookup through the foreign key's index runs",
                "FROM orders |> WHERE customer = 1 |> SELECT id |> ORDER BY id",
                Expect::Rows(&["10", "11"]),
            ),
        ],
    },
    Scene {
        title: "5. Errors point at their text",
        steps: &[
            step("", "SET SESSION SCAN POLICY ALLOW", Expect::Changes(0)),
            step(
                "a run-time error points at the expression that raised it, in its pipe step",
                "FROM orders |> SELECT id, total / (id - 10) AS share",
                Expect::Error {
                    code: "CQ-RUN-0001",
                    span: "1:27-1:44",
                },
            ),
            step(
                "a key violation points at the VALUES row that broke it",
                "VALUES (4, 'Barbara', 'Hull'), (1, 'Ada', 'York') |> INSERT INTO customers",
                Expect::Error {
                    code: "CQ-DML-0003",
                    span: "1:32-1:50",
                },
            ),
            step(
                "a NOT NULL violation points at the NULL it was given",
                "VALUES (5, NULL, 'Hull') |> INSERT INTO customers",
                Expect::Error {
                    code: "CQ-DML-0002",
                    span: "1:12-1:16",
                },
            ),
            step(
                "a construct whose ticket isn't built yet is refused, naming the ticket",
                "START TRANSACTION",
                Expect::Error {
                    code: "CQ-EXEC-0006",
                    span: "1:1-1:18",
                },
            ),
            step(
                "a bind error points at the name the step's input doesn't have",
                "FROM customers |> SELECT nmae",
                Expect::Error {
                    code: "CQ-PIPE-0002",
                    span: "1:26-1:30",
                },
            ),
        ],
    },
];

/// What one step did.
pub struct Outcome {
    /// Whether it did what the step expects.
    pub ok: bool,
    /// The lines to print: the result table, the change count or the error.
    pub lines: Vec<String>,
    /// For an error: the step, model and message; for a check that failed, why.
    pub detail: Option<String>,
}

/// Runs `s` on `conn` and checks it.
pub fn run_step(conn: &Conn, s: &Step) -> Outcome {
    match (run(conn, s.text, s.params), s.expect) {
        (Ok((rows, changes)), Expect::Changes(n)) => Outcome {
            ok: changes == n && rows.rows.is_empty(),
            lines: vec![format!("{changes} rows changed")],
            detail: (changes != n).then(|| format!("expected {n} rows changed")),
        },
        (Ok((rows, _)), Expect::Rows(want)) => Outcome {
            ok: rows.lines() == want,
            detail: (rows.lines() != want).then(|| format!("expected {want:?}")),
            lines: rows.shown,
        },
        (Ok((rows, _)), Expect::Analyzed) => {
            let ok = rows
                .column("actual_rows")
                .is_some_and(|c| !c.is_empty() && c.iter().all(Option::is_some));
            Outcome {
                ok,
                detail: (!ok).then(|| "expected an actual_rows value on every plan row".into()),
                lines: rows.shown,
            }
        }
        (Err(f), Expect::Error { code, span }) => {
            let ok = f.crossql_code == code && f.span == span;
            Outcome {
                ok,
                lines: vec![f.line()],
                detail: Some(if ok {
                    error_detail(&f)
                } else {
                    format!("expected {code} at {span}")
                }),
            }
        }
        (Ok((rows, changes)), Expect::Error { code, span }) => Outcome {
            ok: false,
            lines: rows.shown,
            detail: Some(format!(
                "expected {code} at {span}, but it ran ({changes} rows changed)"
            )),
        },
        (Err(f), _) => Outcome {
            ok: false,
            lines: vec![f.line()],
            detail: Some("expected it to run".into()),
        },
    }
}

/// An error's pipe step and model, as C ABI 1.1 reports them.
pub fn error_detail(f: &Failure) -> String {
    let step = if f.pipe_step == 0 {
        "no pipe step".to_string()
    } else {
        format!("pipe step {} ({})", f.pipe_step, f.pipe_step_keyword)
    };
    let model = if f.model.is_empty() {
        "no model".to_string()
    } else {
        format!("model {}", f.model)
    };
    format!("{step}, {model}, SQLSTATE {}", f.sqlstate)
}

/// The REPL's help text.
pub const HELP: &str = "Type CrossQL statements; end each with ';'. Every statement goes through the C ABI.\n\
Scene 1's tables are there: customers (id, name, city) and orders (id, customer, total, status), with an index on\n\
orders (customer). The session forbids full scans, as every session does by default: SET SESSION SCAN POLICY\n\
ALLOW; allows them. \\help shows this, \\q quits.";

/// A REPL session's output for a statement: its rows, the rows it changed, or its error.
pub fn repl_statement(conn: &Conn, text: &str) -> Vec<String> {
    match run(conn, text, &[]) {
        Ok((rows, changes)) => {
            let mut out = rows.shown;
            if out.is_empty() || changes > 0 {
                out.push(format!("{changes} rows changed"));
            }
            out
        }
        Err(f) => vec![f.line(), format!("  {}", error_detail(&f))],
    }
}
