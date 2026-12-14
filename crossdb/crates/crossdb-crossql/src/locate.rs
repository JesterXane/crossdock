//! Where in a statement an error is, for the C ABI's error record (wiki CrossDB-C-ABI, "Errors"; JAM-1057 decisions
//! 10, 25cd and 25ce): the pipe step that holds a position, and the model a catalogue code belongs to.

use crate::lex::lex_script;
use crate::token::{P, Tok};

/// A pipe step: its number in its pipe, from 1, and its name (empty when the words after `|>` are no step).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub index: u32,
    pub name: &'static str,
}

/// The step of the innermost pipe that holds byte `offset` of `text`. Steps are the `|>` tokens inside the same
/// brackets, before `offset`, counted from 1; a pipe's source is no step. When the innermost brackets hold no `|>`
/// before `offset`, the next pipe out is used. `None` when no step holds it.
pub fn pipe_step_at(text: &str, offset: u32) -> Option<Step> {
    let tokens = lex_script(text);
    // One level per open bracket: the last step seen at that level.
    let mut levels: Vec<Option<Step>> = vec![None];
    for (i, t) in tokens.iter().enumerate() {
        if t.span.start >= offset || t.kind == Tok::Eof {
            break;
        }
        match t.kind {
            Tok::Punct(P::LParen | P::LBracket | P::LBrace) => levels.push(None),
            Tok::Punct(P::RParen | P::RBracket | P::RBrace) => {
                if levels.len() > 1 {
                    levels.pop();
                }
            }
            // A statement ends at `;`: the next one starts with no step.
            Tok::Punct(P::Semi) => levels = vec![None],
            Tok::Punct(P::PipeGt) => {
                let top = levels.last_mut().expect("the outermost level stays");
                let index = top.map_or(1, |s| s.index + 1);
                let words: Vec<&'static str> = tokens[i + 1..]
                    .iter()
                    .take(3)
                    .map_while(|t| match t.kind {
                        Tok::Kw(k) => Some(k.text()),
                        _ => None,
                    })
                    .collect();
                *top = Some(Step {
                    index,
                    name: step_name(&words),
                });
            }
            _ => {}
        }
    }
    levels.into_iter().rev().flatten().next()
}

/// A step's name from the words after its `|>`: modifiers such as `LEFT`, `OPTIONAL`, `OUTER` and `ALL` are left out,
/// and two-word steps keep both words.
fn step_name(words: &[&'static str]) -> &'static str {
    let Some((&first, rest)) = words.split_first() else {
        return "";
    };
    match first {
        "OPTIONAL" | "OUTER" => step_name(rest),
        "INNER" | "CROSS" | "NATURAL" | "RIGHT" | "JOIN" => "JOIN",
        // `LEFT [OUTER] JOIN` or `LEFT [OUTER] UNION ...`.
        "LEFT" | "FULL" => match rest.iter().find(|w| **w != "OUTER") {
            Some(&w @ ("UNION" | "INTERSECT" | "EXCEPT")) => w,
            _ => "JOIN",
        },
        "ORDER" => "ORDER BY",
        "RECURSIVE" => "RECURSIVE UNION",
        "CREATE" => "CREATE TABLE",
        "EXPORT" => "EXPORT DATA",
        "ADD" => "ADD NODE",
        "REMOVE" => "REMOVE NODE",
        w if STEPS.contains(&w) => w,
        _ => "",
    }
}

/// The steps named by their first word.
const STEPS: &[&str] = &[
    "SELECT",
    "EXTEND",
    "SET",
    "DROP",
    "RENAME",
    "AS",
    "WHERE",
    "AGGREGATE",
    "DISTINCT",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "LIMIT",
    "TABLESAMPLE",
    "WITH",
    "PIVOT",
    "UNPIVOT",
    "MATCH_RECOGNIZE",
    "UNNEST",
    "ANCESTORS",
    "DESCENDANTS",
    "ASSERT",
    "DESCRIBE",
    "IF",
    "TEE",
    "FORK",
    "FINISH",
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "UPSERT",
    "MATCH",
    "FOLLOW",
    "REACH",
    "USE",
    "CONNECT",
    "CHANGE",
    "DISCONNECT",
];

/// The CrossQL 1 error catalogue, the one source of each code's model.
const CATALOGUE: &str = include_str!("../grammar/errors-1.txt");

/// The model the catalogue gives `code` (`relational`, `graph`, `document` or `hierarchy`), or `None` for `-` and for a
/// code the catalogue doesn't have.
pub fn model_of(code: &str) -> Option<&'static str> {
    CATALOGUE
        .lines()
        .filter(|l| !l.starts_with('#'))
        .find_map(|l| {
            let mut f = l.split(' ');
            (f.next() == Some(code)).then(|| f.nth(2))?
        })
        .filter(|m| *m != "-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keywords::Kw;

    fn at(text: &str, marker: &str) -> Option<(u32, &'static str)> {
        let offset = text.find(marker).expect("the marker") as u32;
        pipe_step_at(text, offset).map(|s| (s.index, s.name))
    }

    #[test]
    fn steps_are_counted_in_their_pipe() {
        let q = "FROM t |> WHERE a > 1 |> SELECT zz";
        assert_eq!(at(q, "FROM"), None);
        assert_eq!(at(q, "t |>"), None);
        assert_eq!(at(q, "a > 1"), Some((1, "WHERE")));
        assert_eq!(at(q, "zz"), Some((2, "SELECT")));
    }

    #[test]
    fn the_innermost_pipe_with_a_step_wins() {
        let q = "FROM t |> WHERE id IN (FROM u |> SELECT zz) |> LIMIT 1";
        assert_eq!(at(q, "zz"), Some((1, "SELECT")));
        // The subquery's source is no step: the outer WHERE holds it.
        assert_eq!(at(q, "u |>"), Some((1, "WHERE")));
        assert_eq!(at(q, "1"), Some((2, "LIMIT")));
    }

    #[test]
    fn modifiers_are_left_out_of_the_name() {
        assert_eq!(
            at("FROM t |> LEFT OUTER JOIN u ON x", "x"),
            Some((1, "JOIN"))
        );
        assert_eq!(
            at("FROM t |> CROSS JOIN u |> ORDER BY x", "x"),
            Some((2, "ORDER BY"))
        );
        assert_eq!(
            at("FROM t |> UNION ALL (FROM u) |> SELECT x", "x"),
            Some((2, "SELECT"))
        );
        assert_eq!(at("FROM t |> UNION ALL (FROM x)", "x"), Some((1, "UNION")));
        assert_eq!(
            at("FROM t |> LEFT OUTER UNION (FROM x)", "x"),
            Some((1, "UNION"))
        );
        assert_eq!(
            at("MATCH ON g NODE c |> OPTIONAL FOLLOW OUT L TO x", "x"),
            Some((1, "FOLLOW"))
        );
        assert_eq!(
            at("FROM t |> OUTER UNNEST a AS x", "x"),
            Some((1, "UNNEST"))
        );
        assert_eq!(
            at("FROM t |> CREATE TABLE x", "x"),
            Some((1, "CREATE TABLE"))
        );
        assert_eq!(
            at("FROM t |> RECURSIVE UNION ALL (x)", "x"),
            Some((1, "RECURSIVE UNION"))
        );
        assert_eq!(at("FROM t |> REMOVE NODE x", "x"), Some((1, "REMOVE NODE")));
    }

    #[test]
    fn words_that_are_no_step_count_with_no_name() {
        assert_eq!(at("FROM t |> FROB x |> SELECT y", "x"), Some((1, "")));
        assert_eq!(at("FROM t |> FROB x |> SELECT y", "y"), Some((2, "SELECT")));
    }

    #[test]
    fn a_new_statement_starts_with_no_step() {
        assert_eq!(at("FROM t |> SELECT a; FROM u", "u"), None);
    }

    #[test]
    fn every_listed_step_is_a_keyword() {
        for w in STEPS {
            assert!(
                Kw::lookup(w).is_some_and(|k| k.text() == *w),
                "{w} is a keyword"
            );
        }
    }

    #[test]
    fn models_come_from_the_catalogue() {
        assert_eq!(model_of("CQ-DML-0001"), Some("relational"));
        assert_eq!(model_of("CQ-AUTH-0001"), None);
        assert_eq!(model_of("CQ-NOPE-9999"), None);
        assert!(CATALOGUE.lines().any(|l| l.contains(" graph ")));
        assert!(model_of("CQ-GRAPH-0001").is_some_and(|m| m == "graph"));
    }
}
