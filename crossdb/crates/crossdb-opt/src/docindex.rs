//! What an inverted index can answer (DB 18 decisions 281 and 287; JAM-1057 decision 25dl): the member-and-`[*]`
//! chains a `HAS` filter's path is made of, and the stored leaf paths a lax chain can match.
//!
//! An inverted index stores each leaf of a document under its path with array positions collapsed: `$`, `.name`
//! (or `."name"` when the name isn't an identifier) and `[*]` per array level (decision 205). A strict chain matches
//! one stored path, itself. A lax chain matches more, because lax mode unwraps arrays (tested against `NAVIGATE`'s
//! evaluator in `crossdb-exec`'s `doc_index` tests):
//!
//! - a member step `.name` applied to an array applies to each element, so one `[*]` may come before it;
//! - a `[*]` step applied to a value that isn't an array gives the value itself, so it may stand for no level.

use std::fmt::Write as _;

use crossdb_types::document::Document;

/// One step of a chain: a member by name, or every element of an array.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Member(String),
    Array,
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

/// The most distinct stored paths a lax chain is expanded to before the index is no longer used (decision 287).
pub const MAX_SEEKS: usize = 64;

/// The distinct stored leaf paths a `HAS` filter on the chain `steps` (its filter's `[*]` included) can match, in
/// the order the plan's `seeks` column lists them; `None` when there would be more than [`MAX_SEEKS`]. Strict mode
/// gives the chain itself. In lax mode each slot has its choices in order of fewer `[*]` first: an optional `[*]`
/// before each member step, and none or one level for each `[*]` step. The combinations are taken with the first
/// slot varying slowest, and a path that an earlier combination already gave is left out.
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

    fn m(n: &str) -> Step {
        Step::Member(n.into())
    }

    #[test]
    fn a_member_that_is_not_an_identifier_is_a_json_string() {
        assert_eq!(
            leaf_text(&[m("unit price"), m("a1")]),
            "$.\"unit price\".a1"
        );
    }

    #[test]
    fn a_strict_chain_is_one_stored_path() {
        assert_eq!(
            leaf_paths(true, &[m("a"), m("b"), Step::Array]).unwrap(),
            vec!["$.a.b[*]"]
        );
    }

    #[test]
    fn a_lax_chain_expands_in_slot_order() {
        assert_eq!(
            leaf_paths(false, &[m("a"), Step::Array]).unwrap(),
            vec!["$.a", "$.a[*]", "$[*].a", "$[*].a[*]"]
        );
        assert_eq!(
            leaf_paths(false, &[m("a"), Step::Array, Step::Array]).unwrap(),
            vec![
                "$.a",
                "$.a[*]",
                "$.a[*][*]",
                "$[*].a",
                "$[*].a[*]",
                "$[*].a[*][*]"
            ]
        );
    }

    #[test]
    fn a_lax_chain_counts_its_seeks_against_the_cap() {
        let n = |steps: &[Step]| leaf_paths(false, steps).map(|v| v.len());
        let a = Step::Array;
        assert_eq!(n(&[m("lines"), a.clone(), m("sku"), a.clone()]), Some(12));
        assert_eq!(
            n(&[m("a"), m("b"), m("c"), m("d"), m("e"), a.clone()]),
            Some(64)
        );
        assert_eq!(
            n(&[m("a"), m("b"), m("c"), m("d"), m("e"), m("f"), a]),
            None
        );
    }
}
