//! The heading anchors of a wiki page, as GitHub derives them, so the corpus's `spec <page>#<anchor>` lines can be
//! checked.
//!
//! GitHub's documented rules ("Basic writing and formatting syntax", section "Section links",
//! <https://docs.github.com/en/get-started/writing-on-github/getting-started-with-writing-and-formatting-on-github/basic-writing-and-formatting-syntax>):
//! letters are converted to lower case; spaces are replaced by hyphens and any other whitespace or punctuation is
//! removed; leading and trailing whitespace is removed; markup is removed, leaving its contents; a heading whose
//! anchor repeats an earlier one gets a hyphen and an incrementing integer. The page doesn't say what happens to a
//! hyphen or an underscore already in the heading text, and its own example keeps a capital Greek letter although
//! it says letters are lower-cased. So hyphens are kept here, as on every heading of this wiki, and a heading with
//! an underscore (outside emphasis markers) or a non-ASCII letter gets no anchor: a case can't rely on a guess.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

/// The anchors of every heading of `markdown`, outside fenced code blocks.
pub fn anchors(markdown: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut fence: Option<&str> = None;
    for line in markdown.lines() {
        let t = line.trim_start();
        let marker = if t.starts_with("```") {
            Some("```")
        } else if t.starts_with("~~~") {
            Some("~~~")
        } else {
            None
        };
        if let Some(m) = marker {
            match fence {
                None => fence = Some(m),
                Some(f) if f == m => fence = None,
                Some(_) => {}
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let Some(text) = heading(line) else {
            continue;
        };
        let Some(base) = slug(text) else {
            continue;
        };
        let n = seen.entry(base.clone()).or_insert(0);
        let anchor = if *n == 0 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        *n += 1;
        out.insert(anchor);
    }
    out
}

/// The text of an ATX heading line (`#` to `######`, then a space).
fn heading(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &line[hashes..];
    if !rest.starts_with(' ') {
        return None;
    }
    Some(rest.trim().trim_end_matches('#').trim_end())
}

/// Removes inline markup: code spans keep their text, links keep their text, and `*`/`_` emphasis markers go.
fn strip_markup(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '`' => {
                let end = chars[i + 1..].iter().position(|&c| c == '`')? + i + 1;
                out.extend(&chars[i + 1..end]);
                i = end + 1;
            }
            '[' => {
                let close = chars[i + 1..].iter().position(|&c| c == ']')? + i + 1;
                out.extend(&chars[i + 1..close]);
                i = close + 1;
                if chars.get(i) == Some(&'(') {
                    i = chars[i..].iter().position(|&c| c == ')')? + i + 1;
                }
            }
            '*' => i += 1,
            '_' => {
                // Emphasis only at a word edge; an underscore inside a word is text, which the rules don't cover.
                let before = i > 0 && chars[i - 1].is_alphanumeric();
                let after = chars.get(i + 1).is_some_and(|c| c.is_alphanumeric());
                if before && after {
                    return None;
                }
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(out)
}

/// The anchor of one heading's text, or `None` where the documented rules don't decide it.
pub fn slug(text: &str) -> Option<String> {
    let plain = strip_markup(text)?;
    if plain.contains('_') || plain.chars().any(|c| c.is_alphabetic() && !c.is_ascii()) {
        return None;
    }
    let mut out = String::new();
    for c in plain.trim().chars() {
        if c == ' ' || c == '-' {
            out.push('-');
        } else if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_githubs_documented_rules() {
        // GitHub's example without its Greek letter, which the page itself leaves unclear.
        assert_eq!(
            slug("This'll be a _Helpful_ Section About the Greek Letter!").as_deref(),
            Some("thisll-be-a-helpful-section-about-the-greek-letter")
        );
        assert_eq!(slug("Letter Θ"), None);
    }

    #[test]
    fn numbers_duplicates_and_skips_code_blocks() {
        let md = "# Title\n## Pipe steps\n```\n# not a heading\n```\n## Pipe steps\n### `NAVIGATE` and [HAS](x.md)\n";
        let a: Vec<String> = anchors(md).into_iter().collect();
        assert_eq!(
            a,
            vec!["navigate-and-has", "pipe-steps", "pipe-steps-1", "title"]
        );
    }

    #[test]
    fn an_underscore_inside_a_word_gives_no_anchor() {
        assert_eq!(slug("JSON_TABLE"), None);
        assert_eq!(slug("`JSON_TABLE`"), None);
    }
}
