//! What a path or inverted index can answer (DB 18 decisions 280, 281 and 287): the member-and-wildcard chains a
//! path is made of, the `P ? (@ op literal)` filter a `JSON_EXISTS` predicate tests, and the stored leaf paths a
//! lax chain can match.
//!
//! An inverted index stores each leaf of a document under its path with array positions collapsed: `$`, `.name`
//! (or `."name"` when the name isn't an identifier) and `[*]` per array level (decision 205). A strict chain matches
//! one stored path, itself. A lax chain matches more, because lax mode unwraps arrays (decision 287, tested against
//! this crate's evaluator in `crossdb-exec`'s `jsonpath` tests):
//!
//! - a member step `.name` applied to an array applies to each element, so one `[*]` may come before it;
//! - a `[*]` step applied to a value that isn't an array gives the value itself, so it may stand for no level;
//! - the filter applies to each element of an array, and the comparison then unwraps one more level, so up to two
//!   `[*]` may come at the end.

use std::fmt::Write as _;

use crossdb_types::document::Document;

use crate::parse::{Cmp, Expr, Path, Pred};

/// One step of a chain: a member by name, or every element of an array.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Member(String),
    Array,
}

/// The steps of `e` when it is `$` followed only by member and `[*]` steps.
pub fn chain(e: &Expr) -> Option<Vec<Step>> {
    let mut out = Vec::new();
    let mut e = e;
    loop {
        match e {
            Expr::Root => break,
            Expr::Member(x, name) => {
                out.push(Step::Member(name.clone()));
                e = x;
            }
            Expr::AnyIndex(x) => {
                out.push(Step::Array);
                e = x;
            }
            _ => return None,
        }
    }
    out.reverse();
    Some(out)
}

/// The stored path text of `steps`: `$`, then `.name` or `."name"` and `[*]` (decision 205).
pub fn leaf_text(steps: &[Step]) -> String {
    let mut out = String::from("$");
    for s in steps {
        match s {
            Step::Member(n) => push_member(&mut out, n),
            Step::Array => out.push_str("[*]"),
        }
    }
    out
}

/// Appends a member step to a stored path: `.name` when the name is an identifier (an ASCII letter, `_` or `$`,
/// then ASCII letters, digits, `_` or `$`), else `.` and the name as a JSON string.
pub fn push_member(path: &mut String, name: &str) {
    let mut chars = name.chars();
    let ident = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    path.push('.');
    if ident {
        path.push_str(name);
    } else {
        let _ = write!(path, "{}", Document::String(name.to_string()).to_text());
    }
}

/// A comparison an index can seek on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Op {
    /// The same comparison with its operands swapped: `lit < @` is `@ > lit`.
    fn flipped(self) -> Op {
        match self {
            Op::Eq => Op::Eq,
            Op::Lt => Op::Gt,
            Op::Le => Op::Ge,
            Op::Gt => Op::Lt,
            Op::Ge => Op::Le,
        }
    }
}

/// `P ? (@ op literal)`: the chain P, the mode, the comparison and the literal as a JSON scalar (a string, a number
/// or a boolean).
#[derive(Clone, Debug, PartialEq)]
pub struct FilterPath {
    pub strict: bool,
    pub steps: Vec<Step>,
    pub op: Op,
    pub literal: Document,
}

/// Reads `path` as `P ? (@ op literal)` with P a chain, op one of `==`, `<`, `<=`, `>` and `>=` (either operand
/// order) and the literal a string, a number or a boolean; `None` for any other path.
pub fn filter_path(path: &Path) -> Option<FilterPath> {
    let Expr::Filter(target, pred) = &path.expr else {
        return None;
    };
    let steps = chain(target)?;
    let Pred::Cmp(cmp, a, b) = pred.as_ref() else {
        return None;
    };
    let op = match cmp {
        Cmp::Eq => Op::Eq,
        Cmp::Lt => Op::Lt,
        Cmp::Le => Op::Le,
        Cmp::Gt => Op::Gt,
        Cmp::Ge => Op::Ge,
        Cmp::Ne => return None,
    };
    let (op, lit) = match (a.as_ref(), b.as_ref()) {
        (Expr::Current, l) => (op, l),
        (l, Expr::Current) => (op.flipped(), l),
        _ => return None,
    };
    let literal = match lit {
        Expr::Str(s) => Document::String(s.clone()),
        Expr::Num(n) => Document::Number(n.to_json()),
        Expr::Bool(b) => Document::Bool(*b),
        _ => return None,
    };
    Some(FilterPath {
        strict: path.strict,
        steps,
        op,
        literal,
    })
}

/// The most distinct stored paths a lax chain is expanded to before the index is no longer used (decision 287).
pub const MAX_SEEKS: usize = 64;

/// The distinct stored leaf paths a `P ? (…)` filter on the chain `steps` can match, in the order the plan's
/// `seeks` column lists them; `None` when there would be more than [`MAX_SEEKS`]. Strict mode gives the chain
/// itself. In lax mode each slot has its choices in order of fewer `[*]` first: an optional `[*]` before each member
/// step, none or one level for each `[*]` step, and none, one or two `[*]` at the end. The combinations are taken
/// with the first slot varying slowest, and a path that an earlier combination already gave is left out.
pub fn leaf_paths(strict: bool, steps: &[Step]) -> Option<Vec<String>> {
    if strict {
        return Some(vec![leaf_text(steps)]);
    }
    // Each slot: the `[*]` counts it may add, and the step that follows it (None at the end).
    let mut slots: Vec<(&[usize], Option<&Step>)> = Vec::new();
    for s in steps {
        match s {
            Step::Member(_) => slots.push((&[0, 1], Some(s))),
            Step::Array => slots.push((&[0, 1], None)),
        }
    }
    slots.push((&[0, 1, 2], None));
    // Distinct paths never outnumber combinations; past this many combinations there are too many to list.
    let count = slots
        .iter()
        .try_fold(1usize, |n, (c, _)| n.checked_mul(c.len()))
        .filter(|n| *n <= MAX_SEEKS * MAX_SEEKS)?;
    let mut out: Vec<String> = Vec::with_capacity(count);
    let mut pick = vec![0usize; slots.len()];
    loop {
        let mut text = String::from("$");
        for (i, (choices, step)) in slots.iter().enumerate() {
            for _ in 0..choices[pick[i]] {
                text.push_str("[*]");
            }
            if let Some(Step::Member(n)) = step {
                push_member(&mut text, n);
            }
        }
        if !out.contains(&text) {
            out.push(text);
        }
        // The next pick: the last slot varies fastest.
        let mut i = slots.len();
        loop {
            if i == 0 {
                return (out.len() <= MAX_SEEKS).then_some(out);
            }
            i -= 1;
            pick[i] += 1;
            if pick[i] < slots[i].0.len() {
                break;
            }
            pick[i] = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    #[test]
    fn a_filter_path_reads_its_chain_comparison_and_literal() {
        let f = filter_path(&parse("$.lines[*].sku ? (@ == \"A-1\")").unwrap()).unwrap();
        assert!(!f.strict);
        assert_eq!(
            f.steps,
            vec![
                Step::Member("lines".into()),
                Step::Array,
                Step::Member("sku".into())
            ]
        );
        assert_eq!((f.op, f.literal), (Op::Eq, Document::String("A-1".into())));
        let f = filter_path(&parse("strict $.qty ? (10 < @)").unwrap()).unwrap();
        assert!(f.strict);
        assert_eq!(f.op, Op::Gt);
        for p in [
            "$.a ? (@ != 1)",
            "$.a ? (@.b == 1)",
            "$.a ? (@ == $x)",
            "$.* ? (@ == 1)",
            "$.a[0] ? (@ == 1)",
            "$.a",
            "$.a ? (@ == 1 && @ == 2)",
        ] {
            assert!(filter_path(&parse(p).unwrap()).is_none(), "{p}");
        }
    }

    #[test]
    fn a_member_that_is_not_an_identifier_is_a_json_string() {
        let steps = chain(&parse("$.\"unit price\".a1").unwrap().expr).unwrap();
        assert_eq!(leaf_text(&steps), "$.\"unit price\".a1");
    }

    #[test]
    fn a_strict_chain_is_one_stored_path() {
        let steps = chain(&parse("$.a.b").unwrap().expr).unwrap();
        assert_eq!(leaf_paths(true, &steps).unwrap(), vec!["$.a.b"]);
    }

    #[test]
    fn a_lax_chain_expands_in_slot_order() {
        let steps = chain(&parse("$.a").unwrap().expr).unwrap();
        assert_eq!(
            leaf_paths(false, &steps).unwrap(),
            vec![
                "$.a",
                "$.a[*]",
                "$.a[*][*]",
                "$[*].a",
                "$[*].a[*]",
                "$[*].a[*][*]"
            ]
        );
        let steps = chain(&parse("$.a[*]").unwrap().expr).unwrap();
        assert_eq!(
            leaf_paths(false, &steps).unwrap(),
            vec![
                "$.a",
                "$.a[*]",
                "$.a[*][*]",
                "$.a[*][*][*]",
                "$[*].a",
                "$[*].a[*]",
                "$[*].a[*][*]",
                "$[*].a[*][*][*]"
            ]
        );
    }

    #[test]
    fn a_lax_chain_counts_its_seeks_against_the_cap() {
        let n = |p: &str| {
            let steps = chain(&parse(p).unwrap().expr).unwrap();
            leaf_paths(false, &steps).map(|v| v.len())
        };
        assert_eq!(n("$.lines[*].sku"), Some(18));
        assert_eq!(n("$.a.b.c.d"), Some(48));
        assert_eq!(n("$.a.b.c.d.e"), None);
    }
}
