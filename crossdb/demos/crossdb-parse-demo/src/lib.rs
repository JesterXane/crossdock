//! The DB 35 visual demo (user decision 10): the CrossQL parser (`crossdb-crossql`) in four scenes and a REPL.
//!
//! 1. [`TREE_QUERY`], a query over tables, a property graph and documents, parsed into one typed tree; every node
//!    is shown with its kind and its exact span, nested by the spans ([`tree`]).
//! 2. [`SAME_SHAPE`], three spellings of one query, share a fingerprint; [`OTHER_SHAPE`] does not ([`fingerprints`]).
//! 3. [`MISTAKES`], a script with a mistake in most statements: each is reported with its code, SQLSTATE, span,
//!    caret, what was expected and a hint, and the parser recovers to parse the statement that is right.
//! 4. The conformance corpus through the parser, with every valid query printed and parsed back ([`corpus`]).
//!
//! `--repl` reads statements and shows each one's tree, canonical text and fingerprint, or its errors
//! ([`describe`]). The parser needs 4 MiB of stack (user decision 15), so the binary runs on a thread with that much.
#![forbid(unsafe_code)]

use std::cmp::Reverse;
use std::path::Path;

use crossdb_crossql::ast::Node;
use crossdb_crossql::error::either;
use crossdb_crossql::fingerprint::{self, Fingerprint};
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::{ParsedStatement, Script, parse};
use crossdb_crossql::print;
use crossdb_crossql::span::LineIndex;
use crossdb_crossql_corpus::check::{self, Run};
use crossdb_crossql_corpus::{catalogue, gates};

/// The stack the parser needs (`crossdb_crossql::parse::MAX_DEPTH`).
pub const STACK: usize = 4 << 20;

/// Scene 1: relational, graph and document in one statement.
pub const TREE_QUERY: &str = "FROM orders AS o
|> JOIN GRAPH_TABLE (supply
     MATCH (w:Warehouse)-[:SHIPS_TO]->(c:Customer)
     COLUMNS (c.id AS customer, w.city AS city)) AS g
   ON g.customer = o.customer_id
|> WHERE JSON_VALUE(o.details, '$.priority') = 'high'
|> SELECT o.id, g.city";

/// Scene 2: one shape, three spellings: other literals and parameters, list lengths, case, spacing and comments.
pub const SAME_SHAPE: [&str; 3] = [
    "SELECT id, total FROM orders WHERE customer_id = 42 AND status IN ('open', 'held')",
    "select ID, Total from Orders where Customer_Id = $customer and STATUS in ('open')",
    "SELECT id,total FROM orders /* nightly */ WHERE customer_id=7 AND status IN ('open','held','late')",
];

/// Scene 2: a different shape (`OR` for `AND`).
pub const OTHER_SHAPE: &str =
    "SELECT id, total FROM orders WHERE customer_id = 42 OR status IN ('open', 'held')";

/// Scene 3: one statement is right; each of the others has one mistake.
pub const MISTAKES: &str = "SELECT id, total FORM orders;
SELECT id FROM orders WHERE total > 100 ORDER BY total DESC;
FROM orders |> WHERE total > |> SELECT id;
SELECT order FROM shipments;
MATCH (w:Warehouse)- >(c:Customer) RETURN c;
SELECT TOP 5 id FROM orders";

/// One node of the tree: how deep it is, its kind, its `line:column` span and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub depth: usize,
    pub kind: String,
    pub at: String,
    pub text: String,
}

/// A node's kind: its type, and its variant when the type is an enum (`Expr::Binary`).
pub fn kind(node: &Node) -> String {
    let debug = format!("{node:?}");
    let word = |s: &str| -> String {
        s.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect()
    };
    let outer = word(&debug);
    let inner = debug.get(outer.len() + 1..).map(word).unwrap_or_default();
    if inner.is_empty() || inner == outer {
        outer
    } else {
        format!("{outer}::{inner}")
    }
}

/// The statement's nodes nested by their spans: a node is inside the nearest earlier node whose span contains its
/// own. Nodes with the same span keep the parser's order, outer first.
pub fn tree(src: &str, st: &ParsedStatement) -> Vec<TreeRow> {
    let spans = st.ast.spans();
    let nodes = st.ast.nodes();
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    // Children are pushed before their parents, so the later of two equal spans is the outer one.
    order.sort_by_key(|&i| (spans[i].start, Reverse(spans[i].end), Reverse(i)));
    let lines = LineIndex::new(src);
    let mut open: Vec<usize> = Vec::new();
    let mut rows = Vec::with_capacity(order.len());
    for i in order {
        let s = spans[i];
        while let Some(&top) = open.last() {
            let t = spans[top];
            if t.start <= s.start && s.end <= t.end {
                break;
            }
            open.pop();
        }
        rows.push(TreeRow {
            depth: open.len(),
            kind: kind(&nodes[i]),
            at: lines.format(s),
            text: s.text(src).split_whitespace().collect::<Vec<_>>().join(" "),
        });
        open.push(i);
    }
    rows
}

/// The fingerprint of each query, which must each be one statement that parses.
pub fn fingerprints(queries: &[&str]) -> Result<Vec<Fingerprint>, String> {
    queries
        .iter()
        .map(|q| {
            let s = parse(q, Dialect::CrossQl1);
            match (s.is_ok(), s.statements.as_slice()) {
                (true, [st]) => Ok(fingerprint::of(q, st)),
                _ => Err(format!("{q}: {:?}", s.diagnostics)),
            }
        })
        .collect()
}

/// The script's errors, each rendered with its caret, suggestion and hint, then what was expected.
pub fn report(src: &str, s: &Script) -> Vec<String> {
    s.diagnostics
        .iter()
        .map(|d| {
            let mut r = d.render(src);
            if !d.expected.is_empty() {
                r.push_str(&format!("  expected: {}\n", either(&d.expected)));
            }
            r
        })
        .collect()
}

/// Scene 4: `check-parser` over the corpus in the workspace at `root`.
pub fn corpus(root: &Path) -> Result<Run, Vec<String>> {
    let errors = root.join("crates/crossdb-crossql/grammar/errors-1.txt");
    let text =
        std::fs::read_to_string(&errors).map_err(|e| vec![format!("{}: {e}", errors.display())])?;
    let cat = catalogue::read(&text).map_err(|e| vec![e])?;
    let mut problems = Vec::new();
    let files = check::load(&root.join(check::GOLDEN), &mut problems);
    if !problems.is_empty() {
        return Err(problems);
    }
    gates::parser(&cat, &files)
}

/// What the REPL shows for `text`: for each statement its canonical text, fingerprint and tree; or the errors.
pub fn describe(text: &str, session: Dialect) -> String {
    let s = parse(text, session);
    let mut out = String::new();
    if !s.is_ok() {
        for r in report(text, &s) {
            out.push_str(&r);
        }
        out.push_str(&format!(
            "{} of the script's statements parsed\n",
            s.statements.len()
        ));
        return out;
    }
    for st in &s.statements {
        let f = fingerprint::of(text, st);
        out.push_str(&format!("canonical    {}\n", print::statement(text, st)));
        out.push_str(&format!(
            "fingerprint  {:016x}  {}  {}\n",
            f.hash,
            st.dialect.name(),
            f.text
        ));
        for r in tree(text, st) {
            out.push_str(&format!(
                "  {}{} {} {}\n",
                "  ".repeat(r.depth),
                r.kind,
                r.at,
                r.text
            ));
        }
    }
    out
}
