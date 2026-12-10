//! A grammar-driven recognizer (test-only): it decides whether a token sequence is a sentence of the syntactic
//! grammar, using the decisions of the LL(1) analysis, and K tokens of lookahead at the listed exceptions. It
//! builds no tree. Its only job is to check the corpus against the grammar file, and later to be DB 35's
//! differential oracle.
//!
//! Strong LL(1) never consumes a token that can't continue a sentence, so the first token the recognizer can't
//! accept is where the input stops being a prefix of a sentence: that is the error position the corpus records.
#![forbid(unsafe_code)]

use crate::analysis::{Analysis, Decision, Node, NodeId, TermId};
use crate::lex::Token;

/// Why the recognizer stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    /// The index of the token it could not accept.
    pub token: usize,
    pub message: String,
}

/// The deepest nesting the recognizer follows before it gives up, so hostile input can't overflow the stack.
pub const MAX_DEPTH: usize = 2000;

struct Run<'a> {
    a: &'a Analysis,
    toks: &'a [Token],
    pos: usize,
    depth: usize,
}

impl Run<'_> {
    fn la(&self, k: usize) -> TermId {
        self.toks.get(self.pos + k).map_or(self.a.eof, |t| t.term)
    }

    fn fail<T>(&self, message: String) -> Result<T, SyntaxError> {
        Err(SyntaxError {
            token: self.pos.min(self.toks.len().saturating_sub(1)),
            message,
        })
    }

    fn expected(&self, set: &std::collections::BTreeSet<TermId>) -> String {
        let mut names: Vec<String> = set.iter().map(|&t| self.a.term(t).to_string()).collect();
        names.truncate(12);
        let got = self.a.term(self.la(0)).to_string();
        format!("unexpected {got}; expected one of {}", names.join(", "))
    }

    fn node(&mut self, id: NodeId) -> Result<(), SyntaxError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return self.fail("nesting too deep".into());
        }
        let r = self.node_inner(id);
        self.depth -= 1;
        r
    }

    /// How many of the next tokens `seq` matches.
    fn matched(&self, seq: &[TermId]) -> usize {
        seq.iter()
            .enumerate()
            .take_while(|&(i, &t)| self.la(i) == t)
            .count()
    }

    fn predicts(&self, seqs: &std::collections::BTreeSet<Vec<TermId>>) -> bool {
        seqs.iter().any(|s| self.matched(s) == s.len())
    }

    fn enter(&self, id: NodeId) -> bool {
        match self.a.decisions.get(&id) {
            Some(Decision::Ll1(p)) => p[0].contains(&self.la(0)),
            Some(Decision::Llk(p)) => self.predicts(&p[0]),
            None => false,
        }
    }

    fn node_inner(&mut self, id: NodeId) -> Result<(), SyntaxError> {
        match &self.a.nodes[id] {
            Node::Seq(items) => {
                for &i in items {
                    self.node(i)?;
                }
                Ok(())
            }
            Node::Term { term, touch } => {
                if self.la(0) != *term {
                    let want = std::collections::BTreeSet::from([*term]);
                    return self.fail(self.expected(&want));
                }
                if *touch && !self.toks[self.pos].touches {
                    return self.fail(format!(
                        "{} must touch the token before it",
                        self.a.term(*term)
                    ));
                }
                self.pos += 1;
                Ok(())
            }
            Node::Rule(r) => {
                let name = &self.a.rule_names[*r];
                let body = self.a.rule_node[name];
                self.node(body)
            }
            Node::Opt(b) => {
                if self.enter(id) {
                    self.node(*b)?;
                }
                Ok(())
            }
            Node::Star(b) => {
                while self.enter(id) {
                    let before = self.pos;
                    self.node(*b)?;
                    if self.pos == before {
                        break;
                    }
                }
                Ok(())
            }
            Node::Plus(b) => {
                self.node(*b)?;
                while self.enter(id) {
                    let before = self.pos;
                    self.node(*b)?;
                    if self.pos == before {
                        break;
                    }
                }
                Ok(())
            }
            Node::Alt(items) => {
                let la0 = self.la(0);
                let pick = match self.a.decisions.get(&id) {
                    Some(Decision::Ll1(p)) => p.iter().position(|s| s.contains(&la0)),
                    Some(Decision::Llk(p)) => p.iter().position(|s| self.predicts(s)),
                    None => None,
                };
                match pick {
                    Some(i) => self.node(items[i]),
                    None => {
                        // At a K-token decision, the tokens that some branch's sequence starts with are acceptable:
                        // the error is the first token no sequence accepts.
                        if let Some(Decision::Llk(p)) = self.a.decisions.get(&id) {
                            let m = p
                                .iter()
                                .flatten()
                                .map(|s| self.matched(s))
                                .max()
                                .unwrap_or(0);
                            if m > 0 {
                                let after = self.a.term(self.la(m - 1)).to_string();
                                let got = self.a.term(self.la(m)).to_string();
                                self.pos += m;
                                let r = self.fail(format!("unexpected {got} after {after}"));
                                self.pos -= m;
                                return r;
                            }
                        }
                        let all: std::collections::BTreeSet<TermId> =
                            match self.a.decisions.get(&id) {
                                Some(Decision::Ll1(p)) => p.iter().flatten().copied().collect(),
                                Some(Decision::Llk(p)) => p
                                    .iter()
                                    .flatten()
                                    .filter_map(|s| s.first().copied())
                                    .collect(),
                                None => Default::default(),
                            };
                        self.fail(self.expected(&all))
                    }
                }
            }
        }
    }
}

/// Recognizes `toks` (ending with the end-of-input token) as a sentence of the start rule, or of `rule`.
pub fn recognize(a: &Analysis, toks: &[Token], rule: Option<&str>) -> Result<(), SyntaxError> {
    let start = match rule {
        Some(r) => a.rule_node.get(r).copied(),
        None => a.start,
    };
    let Some(start) = start else {
        return Err(SyntaxError {
            token: 0,
            message: "no start rule".into(),
        });
    };
    let mut run = Run {
        a,
        toks,
        pos: 0,
        depth: 0,
    };
    run.node(start)?;
    if run.la(0) != a.eof {
        let eof = std::collections::BTreeSet::from([a.eof]);
        return run.fail(run.expected(&eof));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::analyse;
    use crate::ebnf::parse;
    use crate::lex::{Lexer, Props};

    const G: &str = r#"
/*@ start Query */
/*@ tokens IDENT */
/*@ keywords IDENT */
/*@ skip WS */
/*@ ll2 Item: 'a' 'b' vs 'a' 'c' */
Query ::= 'FROM' IDENT ('|>' Step)* Edge?
Step ::= 'WHERE' IDENT | Item
Item ::= 'a' 'b' | 'a' 'c'
Edge ::= '-' ^'[' IDENT ^']' ^'-' ^'>'
IDENT ::= [a-z]+
WS ::= #x20+
"#;

    fn check(input: &str) -> Result<(), (usize, String)> {
        let g = parse(G).unwrap();
        let a = analyse(&g);
        assert!(a.problems.is_empty(), "{:?}", a.problems);
        let toks = Lexer::new(&g, &a, Props::pinned())
            .unwrap()
            .tokenize(input, None)
            .unwrap();
        recognize(&a, &toks, None).map_err(|e| (toks[e.token].start, e.message))
    }

    #[test]
    fn accepts_sentences_and_uses_two_tokens_at_exceptions() {
        assert_eq!(check("from t |> where x |> a b |> a c"), Ok(()));
        assert_eq!(check("from t -[e]->"), Ok(()));
    }

    #[test]
    fn stops_at_the_first_token_that_cannot_continue() {
        let (at, msg) = check("from t |> where |> x").unwrap_err();
        assert_eq!(at, 16, "{msg}");
        // At the two-token exception, `a` can start a branch, so the error is `d`.
        let (at, _) = check("from t |> a d").unwrap_err();
        assert_eq!(at, 12);
        let (at, _) = check("from t x").unwrap_err();
        assert_eq!(at, 7);
    }

    #[test]
    fn touching_terminals_must_touch() {
        let (at, msg) = check("from t - [e]->").unwrap_err();
        assert_eq!(at, 9);
        assert!(msg.contains("must touch"), "{msg}");
    }
}
