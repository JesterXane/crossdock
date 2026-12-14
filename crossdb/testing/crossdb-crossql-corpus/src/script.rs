//! Lexing a whole script (wiki: CrossDB-CrossQL-Reference, "Lexical structure").
//!
//! Since CrossQL's redesign (JAM-1057, decision 25) there is one dialect, CrossQL 1, and no `DIALECT` header. A
//! version 1 corpus file may still name the old dialects on its cases; those cases are withdrawn, and a live case
//! that names one is a corpus error.
#![forbid(unsafe_code)]

use crate::analysis::Analysis;
use crate::lex::{LexError, Lexer, Token};

/// Lexes `text` as a script. The tokens end with the end-of-input token.
pub fn lex(lexer: &Lexer<'_>, a: &Analysis, text: &str) -> Result<Vec<Token>, LexError> {
    let mut cursor = lexer.cursor(text);
    let mut out = Vec::new();
    loop {
        let t = cursor.next(None)?;
        let end = t.term == a.eof;
        out.push(t);
        if end {
            return Ok(out);
        }
    }
}

/// Whether a live case may name dialect `name`: only CrossQL 1, the default, remains.
pub fn live_dialect(name: &str) -> Result<(), String> {
    if name == "crossql-1" {
        Ok(())
    } else {
        Err(format!(
            "dialect {name} no longer exists (decision 25): withdraw the case"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::analyse;
    use crate::ebnf::parse;
    use crate::lex::Props;

    const G: &str = r#"
/*@ start Script */
/*@ tokens IDENTIFIER STRING */
/*@ keywords IDENTIFIER */
/*@ skip WS */
WS ::= [#x20#xA]+
IDENTIFIER ::= [a-zA-Z]+
STRING ::= "'" [^']* "'"
Script ::= Statement? (';' Statement?)*
Statement ::= 'SELECT' STRING
"#;

    #[test]
    fn a_script_lexes_to_the_end() {
        let g = parse(G).unwrap();
        let a = analyse(&g);
        assert!(a.problems.is_empty(), "{:?}", a.problems);
        let lx = Lexer::new(&g, &a, Props::pinned()).unwrap();
        let t: Vec<String> = lex(&lx, &a, "SELECT 'a'; SELECT 'b'")
            .unwrap()
            .into_iter()
            .map(|t| t.text)
            .collect();
        assert!(
            t.contains(&"'a'".to_string()) && t.contains(&"'b'".to_string()),
            "{t:?}"
        );
    }

    #[test]
    fn only_crossql_1_is_a_live_dialect() {
        assert!(live_dialect("crossql-1").is_ok());
        assert!(live_dialect("gql").is_err());
        assert!(live_dialect("tsql").is_err());
    }
}
