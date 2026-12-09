//! Lexing a whole script with the dialect of each statement (wiki: CrossDB-CrossQL-Reference, "Dialects").
//!
//! A statement lexes in the session's dialect unless it starts with a header, `DIALECT GQL` or `DIALECT CROSSQL 1`,
//! which applies to that statement only. `SET SESSION DIALECT ...` changes the session's dialect from the next
//! statement on. `;` ends a statement. Only the GQL dialect has lexical rules of its own (the grammar's `gql` mode);
//! T-SQL comes with DB 50, so a T-SQL statement can't be lexed yet.
#![forbid(unsafe_code)]

use crate::analysis::{Analysis, Term, TermId};
use crate::lex::{LexError, Lexer, Token};

/// A dialect a statement can be lexed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    CrossQl1,
    Gql,
    Tsql,
}

impl Dialect {
    /// From a corpus `dialect` name.
    pub fn from_corpus(name: &str) -> Option<Dialect> {
        match name {
            "crossql-1" => Some(Dialect::CrossQl1),
            "gql" => Some(Dialect::Gql),
            "tsql" => Some(Dialect::Tsql),
            _ => None,
        }
    }

    fn mode(self) -> Option<&'static str> {
        match self {
            Dialect::Gql => Some("gql"),
            Dialect::CrossQl1 | Dialect::Tsql => None,
        }
    }
}

struct Terms {
    semicolon: Option<TermId>,
    dialect: Option<TermId>,
    gql: Option<TermId>,
    crossql: Option<TermId>,
    tsql: Option<TermId>,
    set: Option<TermId>,
    session: Option<TermId>,
}

impl Terms {
    fn new(a: &Analysis) -> Terms {
        let kw = |k: &str| a.term_id(&Term::Kw(k.into()));
        Terms {
            semicolon: a.term_id(&Term::Punct(";".into())),
            dialect: kw("DIALECT"),
            gql: kw("GQL"),
            crossql: kw("CROSSQL"),
            tsql: kw("TSQL"),
            set: kw("SET"),
            session: kw("SESSION"),
        }
    }

    fn named(&self, t: TermId) -> Option<Dialect> {
        if Some(t) == self.gql {
            Some(Dialect::Gql)
        } else if Some(t) == self.crossql {
            Some(Dialect::CrossQl1)
        } else if Some(t) == self.tsql {
            Some(Dialect::Tsql)
        } else {
            None
        }
    }
}

/// Lexes `text` as a script whose session dialect is `session`. The tokens end with the end-of-input token.
pub fn lex(
    lexer: &Lexer<'_>,
    a: &Analysis,
    text: &str,
    session: Dialect,
) -> Result<Vec<Token>, LexError> {
    let terms = Terms::new(a);
    let mut cursor = lexer.cursor(text);
    let mut session = session;
    let mut pending: Option<Dialect> = None;
    let mut current = session;
    // The tokens of the statement so far (only the first four matter).
    let mut head: Vec<TermId> = Vec::new();
    let mut out = Vec::new();
    loop {
        if current == Dialect::Tsql {
            let at = cursor.next(None)?;
            return Err(LexError {
                start: at.start,
                line: at.line,
                column: at.column,
                message: "T-SQL statements can't be lexed until DB 50".into(),
            });
        }
        let t = cursor.next(current.mode())?;
        let term = t.term;
        let end = term == a.eof;
        out.push(t);
        if end {
            return Ok(out);
        }
        if Some(term) == terms.semicolon {
            if let Some(d) = pending.take() {
                session = d;
            }
            current = session;
            head.clear();
            continue;
        }
        if head.len() < 4 {
            head.push(term);
        }
        match head.as_slice() {
            [d, name] if Some(*d) == terms.dialect => {
                if let Some(dialect) = terms.named(*name) {
                    current = dialect;
                }
            }
            [s, ss, d, name]
                if Some(*s) == terms.set
                    && Some(*ss) == terms.session
                    && Some(*d) == terms.dialect =>
            {
                pending = terms.named(*name);
            }
            _ => {}
        }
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
/*@ tokens IDENTIFIER STRING EXACT_NUMBER */
/*@ keywords IDENTIFIER */
/*@ skip WS */
/*@ mode gql STRING=GQL_STRING */
WS ::= [#x20#xA]+
IDENTIFIER ::= [a-zA-Z]+
EXACT_NUMBER ::= [0-9]+
STRING ::= "'" [^']* "'"
GQL_STRING ::= "'" ([^'#x5C] | #x5C [^#xA])* "'"
Script ::= Statement? (';' Statement?)*
Statement ::= ('DIALECT' ('GQL' | 'CROSSQL' EXACT_NUMBER | 'TSQL'))? ('SELECT' STRING | 'SET' 'SESSION' 'DIALECT' ('GQL' | 'CROSSQL' EXACT_NUMBER))
"#;

    fn texts(src: &str, d: Dialect) -> Result<Vec<String>, String> {
        let g = parse(G).unwrap();
        let a = analyse(&g);
        assert!(a.problems.is_empty(), "{:?}", a.problems);
        let lx = Lexer::new(&g, &a, Props::pinned()).unwrap();
        lex(&lx, &a, src, d)
            .map(|t| t.into_iter().map(|t| t.text).collect())
            .map_err(|e| e.message)
    }

    #[test]
    fn a_header_switches_one_statement() {
        // In SQL, a backslash is text and the string ends at the second quote; in GQL, \' is an escaped quote.
        let src = r"DIALECT GQL SELECT 'a\'b'; SELECT 'c\'";
        let t = texts(src, Dialect::CrossQl1).unwrap();
        assert!(t.contains(&r"'a\'b'".to_string()), "{t:?}");
        assert!(t.contains(&r"'c\'".to_string()), "{t:?}");
    }

    #[test]
    fn set_session_dialect_applies_from_the_next_statement() {
        let src = r"SET SESSION DIALECT GQL; SELECT 'a\'b'; DIALECT CROSSQL 1 SELECT 'c\'";
        let t = texts(src, Dialect::CrossQl1).unwrap();
        assert!(t.contains(&r"'a\'b'".to_string()), "{t:?}");
        assert!(t.contains(&r"'c\'".to_string()), "{t:?}");
    }

    #[test]
    fn tsql_is_not_lexed_yet() {
        let e = texts("DIALECT TSQL SELECT 'x'", Dialect::CrossQl1).unwrap_err();
        assert!(e.contains("DB 50"), "{e}");
    }
}
