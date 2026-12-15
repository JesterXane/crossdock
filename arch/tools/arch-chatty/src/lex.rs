//! A token-level reader of Rust source, enough to find loops, closures and method calls: identifiers, punctuation
//! and literals, with their lines. Comments are dropped from the tokens; plain `//` line comments are kept apart,
//! by line, for the allow comments and the generated `Batch API` doc lines. It never fails: text it does not
//! understand becomes punctuation, so a file that does not compile can at worst give a wrong finding, never a crash.

use std::collections::BTreeMap;

/// One token and the 1-based line it starts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: Kind,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// An identifier or keyword (a raw identifier `r#x` reads as `x`).
    Ident(String),
    /// One punctuation character. `||` is two `|` tokens.
    Punct(char),
    /// A string, character or number literal; its text is not needed.
    Literal,
    /// A lifetime or label, such as `'a`.
    Lifetime,
}

/// The tokens of a file and its line comments.
#[derive(Debug, Default)]
pub struct Lexed {
    pub tokens: Vec<Token>,
    /// The text after `//` (or `///`, `//!`) of every line comment, by line, trimmed.
    pub comments: BTreeMap<usize, Comment>,
}

/// A line comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    /// `true` for a doc comment (`///` or `//!`).
    pub doc: bool,
    pub text: String,
}

/// Reads `src` into tokens.
pub fn lex(src: &str) -> Lexed {
    let b: Vec<char> = src.chars().collect();
    let mut out = Lexed::default();
    let mut i = 0;
    let mut line = 1;
    let at = |i: usize| b.get(i).copied().unwrap_or('\0');
    while i < b.len() {
        let c = b[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else if c == '/' && at(i + 1) == '/' {
            let start = i + 2;
            let mut end = start;
            while end < b.len() && b[end] != '\n' {
                end += 1;
            }
            let raw: String = b[start..end].iter().collect();
            let (doc, text) = match raw.chars().next() {
                Some('/') if !raw.starts_with("//") => (true, &raw[1..]),
                Some('!') => (true, &raw[1..]),
                _ => (false, raw.as_str()),
            };
            out.comments.insert(
                line,
                Comment {
                    doc,
                    text: text.trim().to_string(),
                },
            );
            i = end;
        } else if c == '/' && at(i + 1) == '*' {
            let mut depth = 0usize;
            while i < b.len() {
                if b[i] == '/' && at(i + 1) == '*' {
                    depth += 1;
                    i += 2;
                } else if b[i] == '*' && at(i + 1) == '/' {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if b[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
        } else if let Some(skip) = raw_string_start(&b, i) {
            // r"..", r#".."#, br#".."#, cr".."
            let (hashes, open) = skip;
            let tok_line = line;
            i = open + 1;
            loop {
                if i >= b.len() {
                    break;
                }
                if b[i] == '"' && (0..hashes).all(|k| at(i + 1 + k) == '#') {
                    i += 1 + hashes;
                    break;
                }
                if b[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            out.tokens.push(Token {
                kind: Kind::Literal,
                line: tok_line,
            });
        } else if c == '"' || ((c == 'b' || c == 'c') && at(i + 1) == '"') {
            let tok_line = line;
            i += if c == '"' { 1 } else { 2 };
            while i < b.len() && b[i] != '"' {
                if b[i] == '\\' {
                    i += 1;
                }
                if at(i) == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i += 1;
            out.tokens.push(Token {
                kind: Kind::Literal,
                line: tok_line,
            });
        } else if c == '\'' || (c == 'b' && at(i + 1) == '\'') {
            let q = if c == 'b' { i + 1 } else { i };
            // A character literal: '\..', or one character followed by a quote. Otherwise a lifetime or label.
            if at(q + 1) == '\\' {
                i = q + 2;
                while i < b.len() && b[i] != '\'' && b[i] != '\n' {
                    i += 1;
                }
                i += 1;
                out.tokens.push(Token {
                    kind: Kind::Literal,
                    line,
                });
            } else if at(q + 2) == '\'' {
                i = q + 3;
                out.tokens.push(Token {
                    kind: Kind::Literal,
                    line,
                });
            } else if c == 'b' {
                // `b` followed by a lone quote: an identifier `b`, then the quote.
                out.tokens.push(Token {
                    kind: Kind::Ident("b".into()),
                    line,
                });
                i += 1;
            } else {
                i += 1;
                while i < b.len() && (b[i].is_alphanumeric() || b[i] == '_') {
                    i += 1;
                }
                out.tokens.push(Token {
                    kind: Kind::Lifetime,
                    line,
                });
            }
        } else if c.is_ascii_digit() {
            while i < b.len()
                && (b[i].is_alphanumeric()
                    || b[i] == '_'
                    || (b[i] == '.' && at(i + 1).is_ascii_digit()))
            {
                i += 1;
            }
            out.tokens.push(Token {
                kind: Kind::Literal,
                line,
            });
        } else if c.is_alphabetic() || c == '_' {
            if c == 'r' && at(i + 1) == '#' && (at(i + 2).is_alphabetic() || at(i + 2) == '_') {
                i += 2;
            }
            let start = i;
            while i < b.len() && (b[i].is_alphanumeric() || b[i] == '_') {
                i += 1;
            }
            out.tokens.push(Token {
                kind: Kind::Ident(b[start..i].iter().collect()),
                line,
            });
        } else {
            out.tokens.push(Token {
                kind: Kind::Punct(c),
                line,
            });
            i += 1;
        }
    }
    out
}

/// At a raw string's prefix (`r`, `br` or `cr`, then `#`s and a quote): the number of `#`s and the quote's index.
fn raw_string_start(b: &[char], i: usize) -> Option<(usize, usize)> {
    if i > 0 && (b[i - 1].is_alphanumeric() || b[i - 1] == '_') {
        return None;
    }
    let mut j = i;
    if b[j] == 'b' || b[j] == 'c' {
        j += 1;
    }
    if b.get(j) != Some(&'r') {
        return None;
    }
    j += 1;
    let mut hashes = 0;
    while b.get(j) == Some(&'#') {
        hashes += 1;
        j += 1;
    }
    (b.get(j) == Some(&'"')).then_some((hashes, j))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idents(src: &str) -> Vec<String> {
        lex(src)
            .tokens
            .into_iter()
            .filter_map(|t| match t.kind {
                Kind::Ident(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn skips_comments_strings_and_lifetimes() {
        let src = "fn a<'x>(s: &'x str) { /* for /* x */ loop */ let c = '{'; let d = '\\''; let r = r#\"for \"# ; \"loop\" } // for";
        assert_eq!(
            idents(src),
            ["fn", "a", "s", "str", "let", "c", "let", "d", "let", "r"]
        );
        let l = lex(src);
        assert_eq!(l.comments[&1].text, "for");
        assert!(!l.comments[&1].doc);
    }

    #[test]
    fn lines_and_doc_comments() {
        let l = lex("/// Batch API\n//! inner\n// arch-chatty: allow x\nfn f() {}\n");
        assert!(l.comments[&1].doc);
        assert!(l.comments[&2].doc);
        assert_eq!(l.comments[&3].text, "arch-chatty: allow x");
        assert!(!l.comments[&3].doc);
        assert_eq!(l.tokens[0].line, 4);
    }

    #[test]
    fn ranges_and_raw_identifiers() {
        assert_eq!(
            idents("for i in 0..n { r#type.x(1.5) }"),
            ["for", "i", "in", "n", "type", "x"]
        );
    }
}
