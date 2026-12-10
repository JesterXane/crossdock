//! Reserved and non-reserved words (wiki: CrossDB-CrossQL-Reference, "Reserved words").
//!
//! Every keyword of the grammar is reserved unless the rule `NonReservedWord` lists it; `Identifier` includes that
//! rule, so a non-reserved word is also a name. The list is the largest one that keeps the grammar LL(1) with its
//! exceptions: [`check`] verifies that every listed word keeps the grammar clean and that adding any reserved word
//! would not, and [`compute`] finds the list. Adding a word to `Identifier` can only add conflicts, so a word that
//! conflicts once always does, and trying the keywords once each gives a list no word can be added to. Which such
//! list depends on the order (freeing `LEVEL` needs `OF` reserved): the words of `/*@ prefer-names ... */` go first,
//! in their order, then the rest in alphabetical order.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use crate::analysis::{Problem, Term, analyse, literal_term};
use crate::ebnf::{Expr, Grammar};

/// The rule that lists the non-reserved words.
pub const RULE: &str = "NonReservedWord";

/// The words the rule lists, in capitals.
pub fn non_reserved(g: &Grammar) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(r) = g.rule(RULE) {
        collect(&r.expr, &mut out);
    }
    out
}

fn collect(e: &Expr, out: &mut BTreeSet<String>) {
    match e {
        Expr::Alt(items) => items.iter().for_each(|i| collect(i, out)),
        Expr::Lit { text, .. } => {
            if let Term::Kw(k) = literal_term(text) {
                out.insert(k);
            }
        }
        _ => {}
    }
}

/// `g` with `words` as the non-reserved words.
pub fn with_words(g: &Grammar, words: &BTreeSet<String>) -> Grammar {
    let mut g = g.clone();
    if let Some(r) = g.rules.iter_mut().find(|r| r.name == RULE) {
        r.expr = Expr::Alt(
            words
                .iter()
                .map(|w| Expr::Lit {
                    text: w.clone(),
                    touch: false,
                })
                .collect(),
        );
    }
    g
}

/// The keywords of `g`: every alphabetic literal of a syntactic rule, apart from the non-reserved word list itself.
pub fn keywords(g: &Grammar) -> BTreeSet<String> {
    analyse(&with_words(g, &BTreeSet::new())).keywords()
}

/// The problems making `word` non-reserved would cause, given the words already listed in `g`.
pub fn why_reserved(g: &Grammar, word: &str) -> Vec<Problem> {
    let mut words = non_reserved(g);
    words.insert(word.to_ascii_uppercase());
    analyse(&with_words(g, &words)).problems
}

/// Problems that matter during the search: an exception that covers no conflict, or more lookahead than needed,
/// may only be needed once some word is a name, so those wait for the final check.
fn blocking(problems: Vec<Problem>) -> Vec<Problem> {
    problems
        .into_iter()
        .filter(|p| {
            !p.message.contains("covers no conflict")
                && !p.message.contains("decide every conflict")
        })
        .collect()
}

/// Whether the grammar stays clean with `words` non-reserved.
fn clean(g: &Grammar, words: &BTreeSet<String>) -> bool {
    blocking(analyse(&with_words(g, words)).problems).is_empty()
}

/// Runs `f` over `items` on all cores, keeping the order.
fn parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let chunk = items.len().div_ceil(threads).max(1);
    std::thread::scope(|s| {
        let handles: Vec<_> = items
            .chunks(chunk)
            .map(|c| s.spawn(|| c.iter().map(&f).collect::<Vec<R>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    })
}

/// Finds the largest list of non-reserved words, starting from the empty list.
pub fn compute(g: &Grammar) -> Result<BTreeSet<String>, Vec<Problem>> {
    let mut words = BTreeSet::new();
    let base = blocking(analyse(&with_words(g, &words)).problems);
    if !base.is_empty() {
        return Err(base);
    }
    let all = keywords(g);
    let mut order: Vec<String> = g
        .prefer_names
        .iter()
        .filter(|w| all.contains(*w))
        .cloned()
        .collect();
    order.extend(all.iter().filter(|w| !g.prefer_names.contains(w)).cloned());
    // Words that conflict alone stay reserved whatever the order: find them all at once, in parallel.
    let alone = parallel(&order, |w| clean(g, &BTreeSet::from([w.clone()])));
    for (w, ok) in order.iter().zip(alone) {
        if !ok {
            continue;
        }
        words.insert(w.clone());
        if !clean(g, &words) {
            words.remove(w);
        }
    }
    Ok(words)
}

/// Checks the list in `g`: it exists, names only keywords, keeps the grammar clean (checked by the caller's own
/// analysis), and no reserved word could join it.
pub fn check(g: &Grammar) -> Vec<Problem> {
    let mut problems = Vec::new();
    let problem = |message: String| Problem {
        rule: RULE.into(),
        message,
    };
    if g.rule(RULE).is_none() {
        problems.push(problem(format!("the grammar has no {RULE} rule")));
        return problems;
    }
    let listed = non_reserved(g);
    let all = keywords(g);
    for w in listed.difference(&all) {
        problems.push(problem(format!(
            "{w} is not otherwise a keyword: remove it"
        )));
    }
    let reserved: Vec<String> = all.difference(&listed).cloned().collect();
    let free = parallel(&reserved, |w| {
        let mut more = listed.clone();
        more.insert(w.clone());
        clean(g, &more)
    });
    for (w, ok) in reserved.iter().zip(free) {
        if ok {
            problems.push(problem(format!(
                "{w} can be a name without conflicts: make it non-reserved"
            )));
        }
    }
    problems
}

/// The rule's text for the grammar file, wrapped at `width` columns.
pub fn render(words: &BTreeSet<String>, width: usize) -> String {
    let head = format!("{RULE} ::= ");
    let mut out = head.clone();
    let mut line = head.len();
    for (i, w) in words.iter().enumerate() {
        let mut item = if i == 0 {
            format!("'{w}'")
        } else {
            format!(" | '{w}'")
        };
        if line + item.len() > width && i > 0 {
            // Continuation lines put `|` under the `=` of `::=`.
            out.push('\n');
            out.push_str(&" ".repeat(head.len() - 2));
            line = head.len() - 2;
            item.remove(0);
        }
        out.push_str(&item);
        line += item.len();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ebnf::parse;

    const G: &str = "/*@ start Top */ /*@ tokens IDENTIFIER */ /*@ keywords IDENTIFIER */ \
        Top ::= 'SELECT' Identifier ('AS'? Identifier)? 'FROM' Identifier \n \
        Identifier ::= IDENTIFIER | NonReservedWord \n NonReservedWord ::= 'NAME' \n \
        IDENTIFIER ::= [a-z]+";

    #[test]
    fn compute_keeps_only_words_that_cause_no_conflict() {
        let g = parse(G).unwrap();
        let words = compute(&g).unwrap();
        // AS and FROM follow a name, so they must stay reserved; SELECT starts the statement, so it can be a name.
        assert_eq!(words.into_iter().collect::<Vec<_>>(), vec!["SELECT"]);
    }

    #[test]
    fn check_reports_listed_non_keywords_and_missing_words() {
        let g = parse(G).unwrap();
        let p: Vec<String> = check(&g).iter().map(|p| p.message.clone()).collect();
        assert!(
            p.iter()
                .any(|m| m.contains("NAME is not otherwise a keyword")),
            "{p:?}"
        );
        assert!(
            p.iter().any(|m| m.contains("SELECT can be a name")),
            "{p:?}"
        );
    }

    #[test]
    fn render_wraps() {
        let w: BTreeSet<String> = ["A", "B", "C"].iter().map(|s| s.to_string()).collect();
        assert_eq!(
            render(&w, 30),
            "NonReservedWord ::= 'A' | 'B'\n                  | 'C'"
        );
    }
}
