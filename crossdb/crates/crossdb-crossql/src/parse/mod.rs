//! The CrossQL 1 parser: hand-written recursive descent over `grammar/crossql-1.ebnf`, one function per rule or
//! small group of rules, choosing branches by one token except at the grammar's listed `llK` exceptions (wiki:
//! CrossDB-CrossQL-Reference, "LL(1) exceptions").
//!
//! Errors: the first error of a statement is reported with its catalogue code and exact span. The parser then
//! resynchronises at a pipe step (`|>`), a clause keyword of a `SELECT`, or the next statement (`;`), and reports
//! later independent errors too, up to [`MAX_ERRORS`]. Every error lists what the grammar expected at that point:
//! the parser notes each token or class it tests for at the current position ([`Exp`]), and the notes are cleared
//! when a token is consumed, so on failure they are the predict set of the decision that failed.

mod ddl;
mod expr;
mod gql;
mod graph;
mod json;
mod pipe;
mod query;
mod types;

use crate::ast::*;
use crate::error::{Code, Diagnostic, either};
use crate::keywords::Kw;
use crate::lex::{Dialect, lex_script};
use crate::span::Span;
use crate::suggest;
use crate::token::{LexErrorKind, P, Tok, Token};

/// The most errors reported for one script.
pub const MAX_ERRORS: usize = 20;

/// The deepest nesting a statement may have (user decisions 14 and 15). Each nesting construct is one level: a
/// parenthesis, subquery, bracketed list, function call or CASE (each is an expression inside another), a sign or
/// NOT before an operand, a parenthesized table or query, a type, a pipe subpipeline, a GQL block, a path, label or
/// row-pattern group, a GROUPING SETS group and a JSON_TABLE NESTED column list. Deeper statements are rejected with
/// CQ-SYN-0007, so recursion is bounded: the parser needs at most 4 MiB of stack, which callers must provide
/// (`tests/depth.rs` checks every construct at this depth on a 4 MiB thread).
pub const MAX_DEPTH: u32 = 256;

/// A parsed statement.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedStatement {
    /// From its first token to its last (without the `;`).
    pub span: Span,
    /// The dialect it was read in: its header's, or the session's.
    pub dialect: Dialect,
    pub ast: Ast,
    pub root: Id<Statement>,
}

/// A parsed script: the statements without errors, and every error, the primary one first.
#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub statements: Vec<ParsedStatement>,
    pub diagnostics: Vec<Diagnostic>,
}

impl Script {
    /// The primary error: the first lexical error if there is one (the text is lexed before it is parsed), else
    /// the first parse error.
    pub fn primary(&self) -> Option<&Diagnostic> {
        self.diagnostics.first()
    }

    pub fn is_ok(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// Parses `text` as a script whose session dialect is `session`.
pub fn parse(text: &str, session: Dialect) -> Script {
    let toks = lex_script(text, session);
    let mut lex_errors = Vec::new();
    for t in &toks {
        if let Tok::Error(kind) = t.kind {
            lex_errors.push(lex_diagnostic(text, t, kind));
        }
    }
    let mut p = Parser::new(text, &toks, None);
    let statements = p.script(session);
    let mut parse_errors = p.diags;
    let max = MAX_ERRORS.saturating_sub(lex_errors.len());
    parse_errors.truncate(max);
    lex_errors.truncate(MAX_ERRORS);
    let mut diagnostics = lex_errors;
    diagnostics.extend(parse_errors);
    for d in &mut diagnostics {
        // A curated hint is more specific than a generic one set while parsing.
        if let Some(h) = suggest::hint(text, &toks, d) {
            d.hint = Some(h);
        }
    }
    Script {
        statements,
        diagnostics,
    }
}

fn lex_diagnostic(text: &str, t: &Token, kind: LexErrorKind) -> Diagnostic {
    let found = t.span.text(text).chars().next().unwrap_or(' ');
    let (code, message) = match kind {
        LexErrorKind::UnterminatedString => (
            Code::Lex0001,
            "the character string has no closing quote".to_string(),
        ),
        LexErrorKind::UnterminatedIdentifier => (
            Code::Lex0002,
            "the delimited identifier has no closing quote".to_string(),
        ),
        LexErrorKind::NoToken => (
            Code::Lex0003,
            format!(
                "no token starts with {} (U+{:04X})",
                quote_char(found),
                found as u32
            ),
        ),
    };
    Diagnostic {
        code,
        span: t.span,
        message,
        expected: Vec::new(),
        suggestion: None,
        hint: None,
    }
}

fn quote_char(c: char) -> String {
    if c == '\'' {
        "\"'\"".to_string()
    } else {
        format!("'{c}'")
    }
}

/// What the parser tested for at a position, for the expected set of an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Exp {
    Kw(Kw),
    P(P),
    Name,
    Expr,
    Number,
    String,
    Param,
    Type,
    Statement,
    EndOfStatement,
}

impl Exp {
    fn describe(self) -> String {
        match self {
            Exp::Kw(k) => k.text().to_string(),
            Exp::P(p) => p.text().to_string(),
            Exp::Name => "a name".into(),
            Exp::Expr => "an expression".into(),
            Exp::Number => "a number".into(),
            Exp::String => "a string".into(),
            Exp::Param => "a parameter".into(),
            Exp::Type => "a type".into(),
            Exp::Statement => "a statement".into(),
            Exp::EndOfStatement => "end of statement".into(),
        }
    }
}

/// A failure that has been reported; parsing unwinds to a recovery point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fail;

pub(crate) type R<T> = Result<T, Fail>;

/// The SYN-0004 decision for a reserved word where a name could go (user decision 12, recorded in the proof).
#[derive(Debug, Clone, Copy)]
struct ReservedCandidate {
    diag: usize,
    token: usize,
}

pub(crate) struct Parser<'s> {
    src: &'s str,
    toks: &'s [Token],
    pos: usize,
    expected: Vec<Exp>,
    pub(crate) diags: Vec<Diagnostic>,
    /// The token index each diagnostic is at.
    diag_tokens: Vec<usize>,
    candidates: Vec<ReservedCandidate>,
    /// Read this token as a name: the re-parse for the SYN-0004 decision.
    as_name: Option<usize>,
    pub(crate) ast: Ast,
    /// The current nesting depth ([`MAX_DEPTH`]).
    depth: u32,
    /// The statement is too deep: no recovery inside it.
    too_deep: bool,
}

/// Tokens that start a clause of a SELECT query or what may follow it: where clause-level recovery resumes.
const CLAUSE_SYNC: &[Kw] = &[
    Kw::From,
    Kw::Where,
    Kw::Group,
    Kw::Having,
    Kw::Window,
    Kw::Order,
    Kw::Limit,
    Kw::Offset,
    Kw::Fetch,
    Kw::Union,
    Kw::Except,
    Kw::Intersect,
];

impl<'s> Parser<'s> {
    fn new(src: &'s str, toks: &'s [Token], as_name: Option<usize>) -> Parser<'s> {
        Parser {
            src,
            toks,
            pos: 0,
            expected: Vec::new(),
            diags: Vec::new(),
            diag_tokens: Vec::new(),
            candidates: Vec::new(),
            as_name,
            ast: Ast::new(),
            depth: 0,
            too_deep: false,
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Tokens

    fn tok_at(&self, i: usize) -> Tok {
        let i = i.min(self.toks.len() - 1);
        if self.as_name == Some(i) {
            return Tok::Ident;
        }
        self.toks[i].kind
    }

    pub(crate) fn peek(&self) -> Tok {
        self.tok_at(self.pos)
    }

    /// The token `n` after the current one.
    pub(crate) fn nth(&self, n: usize) -> Tok {
        self.tok_at(self.pos + n)
    }

    pub(crate) fn token(&self) -> Token {
        self.toks[self.pos.min(self.toks.len() - 1)]
    }

    pub(crate) fn span(&self) -> Span {
        self.token().span
    }

    /// The end of the last token consumed.
    pub(crate) fn prev_end(&self) -> u32 {
        if self.pos == 0 {
            0
        } else {
            self.toks[self.pos - 1].span.end
        }
    }

    /// A span from `start` to the end of the last token consumed.
    pub(crate) fn since(&self, start: u32) -> Span {
        Span::new(start, self.prev_end().max(start))
    }

    pub(crate) fn bump(&mut self) -> Span {
        let s = self.span();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        self.expected.clear();
        s
    }

    pub(crate) fn note(&mut self, e: Exp) {
        if !self.expected.contains(&e) {
            self.expected.push(e);
        }
    }

    pub(crate) fn at_kw(&mut self, k: Kw) -> bool {
        if self.peek() == Tok::Kw(k) {
            return true;
        }
        self.note(Exp::Kw(k));
        false
    }

    pub(crate) fn at_p(&mut self, p: P) -> bool {
        if self.peek() == Tok::Punct(p) {
            return true;
        }
        self.note(Exp::P(p));
        false
    }

    pub(crate) fn eat_kw(&mut self, k: Kw) -> bool {
        let at = self.at_kw(k);
        if at {
            self.bump();
        }
        at
    }

    pub(crate) fn eat_p(&mut self, p: P) -> bool {
        let at = self.at_p(p);
        if at {
            self.bump();
        }
        at
    }

    pub(crate) fn expect_kw(&mut self, k: Kw) -> R<Span> {
        if self.at_kw(k) {
            Ok(self.bump())
        } else {
            Err(self.fail())
        }
    }

    pub(crate) fn expect_p(&mut self, p: P) -> R<Span> {
        if self.at_p(p) {
            Ok(self.bump())
        } else {
            Err(self.fail())
        }
    }

    /// The first of `kws` at the current token, consumed.
    pub(crate) fn eat_one_of(&mut self, kws: &[Kw]) -> Option<Kw> {
        kws.iter().copied().find(|&k| self.eat_kw(k))
    }

    pub(crate) fn expect_one_of(&mut self, kws: &[Kw]) -> R<Kw> {
        match self.eat_one_of(kws) {
            Some(k) => Ok(k),
            None => Err(self.fail()),
        }
    }

    /// A terminal that must touch the token before it (`^'x'` in the grammar): a non-touching one is CQ-SYN-0003.
    pub(crate) fn expect_touch(&mut self, p: P) -> R<Span> {
        if self.eat_touch(p)? {
            Ok(self.prev_span())
        } else {
            Err(self.fail())
        }
    }

    /// An optional terminal that must touch: absent is `false`; present without touching is CQ-SYN-0003.
    pub(crate) fn eat_touch(&mut self, p: P) -> R<bool> {
        self.eat_touch_in(p, "a graph arrow")
    }

    /// [`Self::eat_touch`] for an arrow other than a graph arrow; `arrow` names it in the message.
    pub(crate) fn eat_touch_in(&mut self, p: P, arrow: &str) -> R<bool> {
        if !self.at_p(p) {
            return Ok(false);
        }
        if !self.token().touches {
            let span = self.span();
            return Err(self.report(
                Code::Syn0003,
                span,
                format!(
                    "the characters of {arrow} must touch: remove the space before {}",
                    p.text()
                ),
                None,
            ));
        }
        self.bump();
        Ok(true)
    }

    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }

    /// Whether `t` can be an `Identifier`.
    pub(crate) fn is_name(t: Tok) -> bool {
        match t {
            Tok::Ident | Tok::Delimited | Tok::UnicodeDelimited => true,
            Tok::Kw(k) => !k.is_reserved(),
            _ => false,
        }
    }

    pub(crate) fn at_name(&mut self) -> bool {
        if Self::is_name(self.peek()) {
            return true;
        }
        self.note(Exp::Name);
        false
    }

    /// `Identifier`.
    pub(crate) fn ident(&mut self) -> R<Ident> {
        if !self.at_name() {
            return Err(self.fail());
        }
        let t = self.token();
        let kind = self.peek();
        self.bump();
        Ok(self.make_ident(t, kind))
    }

    /// `Identifier - 'TYPE'` (and the other words given).
    pub(crate) fn ident_except(&mut self, except: &[Kw]) -> R<Ident> {
        if let Tok::Kw(k) = self.peek()
            && except.contains(&k)
        {
            self.note(Exp::Name);
            return Err(self.fail());
        }
        self.ident()
    }

    pub(crate) fn make_ident(&self, t: Token, kind: Tok) -> Ident {
        let text = t.span.text(self.src);
        let (value, quoted) = match kind {
            Tok::Delimited => (unquote(text), true),
            Tok::UnicodeDelimited => (unicode_unquote(text), true),
            _ => (text.to_string(), false),
        };
        Ident {
            span: t.span,
            value: value.into_boxed_str(),
            quoted,
        }
    }

    /// `IdentifierList`.
    pub(crate) fn ident_list(&mut self) -> R<Vec<Ident>> {
        let mut v = vec![self.ident()?];
        while self.eat_p(P::Comma) {
            v.push(self.ident()?);
        }
        Ok(v)
    }

    /// `'(' IdentifierList ')'`.
    pub(crate) fn paren_ident_list(&mut self) -> R<Vec<Ident>> {
        self.expect_p(P::LParen)?;
        let v = self.ident_list()?;
        self.expect_p(P::RParen)?;
        Ok(v)
    }

    /// `Name`.
    pub(crate) fn name(&mut self) -> R<Name> {
        let first = self.ident()?;
        let start = first.span.start;
        let mut parts = vec![first];
        while self.eat_p(P::Dot) {
            parts.push(self.ident()?);
        }
        Ok(Name {
            span: self.since(start),
            parts,
        })
    }

    /// `CatalogName ::= Name | '/' Identifier ('/' Identifier)*`.
    pub(crate) fn catalog_name(&mut self) -> R<CatalogRef> {
        if self.at_p(P::Slash) {
            let start = self.bump().start;
            let mut parts = vec![self.ident()?];
            while self.eat_p(P::Slash) {
                parts.push(self.ident()?);
            }
            return Ok(CatalogRef::Path {
                span: self.since(start),
                parts,
            });
        }
        Ok(CatalogRef::Name(self.name()?))
    }

    /// `GraphReference`.
    pub(crate) fn graph_reference(&mut self) -> R<CatalogRef> {
        for k in [
            Kw::CurrentGraph,
            Kw::CurrentPropertyGraph,
            Kw::HomeGraph,
            Kw::HomePropertyGraph,
        ] {
            if self.at_kw(k) {
                let span = self.bump();
                return Ok(CatalogRef::Special { span, word: k });
            }
        }
        self.catalog_name()
    }

    /// `SchemaPath ::= '/' (Identifier ('/' Identifier)*)?`.
    pub(crate) fn schema_path(&mut self) -> R<Vec<Ident>> {
        self.expect_p(P::Slash)?;
        let mut parts = Vec::new();
        if self.at_name() {
            parts.push(self.ident()?);
            while self.eat_p(P::Slash) {
                parts.push(self.ident()?);
            }
        }
        Ok(parts)
    }

    /// `SchemaReference ::= SchemaPath | 'HOME_SCHEMA' | 'CURRENT_SCHEMA'`.
    pub(crate) fn schema_reference(&mut self) -> R<CatalogRef> {
        for k in [Kw::HomeSchema, Kw::CurrentSchema] {
            if self.at_kw(k) {
                let span = self.bump();
                return Ok(CatalogRef::Special { span, word: k });
            }
        }
        let start = self.span().start;
        let parts = self.schema_path()?;
        Ok(CatalogRef::Path {
            span: self.since(start),
            parts,
        })
    }

    /// `StringLiteral ::= CHARACTER_STRING+`.
    pub(crate) fn string_literal(&mut self) -> R<Literal> {
        if self.peek() != Tok::String {
            self.note(Exp::String);
            return Err(self.fail());
        }
        let mut parts = Vec::new();
        while self.peek() == Tok::String {
            parts.push(self.bump());
        }
        Ok(Literal {
            kind: LiteralKind::String,
            parts,
        })
    }

    /// A `PARAMETER` token.
    pub(crate) fn parameter(&mut self) -> R<Param> {
        if self.peek() != Tok::Param {
            self.note(Exp::Param);
            return Err(self.fail());
        }
        let text = self.bump().text(self.src);
        Ok(param_of(text))
    }

    /// `EXACT_NUMBER`.
    pub(crate) fn exact_number(&mut self) -> R<Span> {
        if self.peek() != Tok::Exact {
            self.note(Exp::Number);
            return Err(self.fail());
        }
        Ok(self.bump())
    }

    /// `Literal`, if the current token starts one.
    pub(crate) fn literal_opt(&mut self) -> R<Option<Literal>> {
        let kind = match self.peek() {
            Tok::String => return self.string_literal().map(Some),
            Tok::NationalString => LiteralKind::National,
            Tok::UnicodeString => LiteralKind::Unicode,
            Tok::BinaryString => LiteralKind::Binary,
            Tok::Exact => LiteralKind::Exact,
            Tok::Approx => LiteralKind::Approximate,
            Tok::Kw(Kw::True) => LiteralKind::True,
            Tok::Kw(Kw::False) => LiteralKind::False,
            Tok::Kw(Kw::Unknown) => LiteralKind::Unknown,
            Tok::Kw(Kw::Null) => LiteralKind::Null,
            _ => {
                for k in [Kw::True, Kw::False, Kw::Unknown, Kw::Null] {
                    self.note(Exp::Kw(k));
                }
                self.note(Exp::String);
                self.note(Exp::Number);
                return Ok(None);
            }
        };
        let s = self.bump();
        Ok(Some(Literal {
            kind,
            parts: vec![s],
        }))
    }

    pub(crate) fn literal(&mut self) -> R<Literal> {
        match self.literal_opt()? {
            Some(l) => Ok(l),
            None => Err(self.fail()),
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Errors and recovery

    /// Reports a diagnostic at the current token from what was expected there.
    pub(crate) fn fail(&mut self) -> Fail {
        let t = self.token();
        let kind = self.peek();
        let mut expected: Vec<String> = Vec::new();
        for e in &self.expected {
            let d = e.describe();
            if !expected.contains(&d) {
                expected.push(d);
            }
        }
        if let Tok::Error(_) = kind {
            // Already reported by the lexer.
            return self.report_silent();
        }
        let found = match kind {
            Tok::Eof => "end of input".to_string(),
            Tok::Kw(_) | Tok::Punct(_) => t.span.text(self.src).to_string(),
            _ => format!("{} {}", kind.describe(), t.span.text(self.src)),
        };
        let (code, span) = match kind {
            Tok::Eof => (Code::Syn0002, Span::at(t.span.start)),
            _ => (Code::Syn0001, t.span),
        };
        let summary = summarize(&self.expected);
        let message = if summary.is_empty() {
            format!("unexpected {found}")
        } else {
            format!("expected {}, found {found}", either(&summary))
        };
        let suggestion = suggest::keyword(t.span.text(self.src), kind, &self.expected);
        // A name is also an expression, so a reserved word where an expression could start is a candidate too.
        let name_expected = self
            .expected
            .iter()
            .any(|e| matches!(e, Exp::Name | Exp::Expr));
        // Rule (b) of decision 12: after AS only a name can follow.
        let after_as = self.pos > 0 && self.toks[self.pos - 1].kind == Tok::Kw(Kw::As);
        let only_name = after_as && self.expected.iter().all(|e| *e == Exp::Name);
        let diag = Diagnostic {
            code,
            span,
            message,
            expected,
            suggestion,
            hint: None,
        };
        let f = self.push(diag);
        if let Tok::Kw(k) = kind
            && k.is_reserved()
            && name_expected
        {
            let i = self.diags.len() - 1;
            if only_name {
                self.make_reserved(i, k);
            } else {
                self.candidates.push(ReservedCandidate {
                    diag: i,
                    token: self.pos,
                });
            }
        }
        f
    }

    fn make_reserved(&mut self, i: usize, k: Kw) {
        let d = &mut self.diags[i];
        d.code = Code::Syn0004;
        d.message = format!(
            "{} is a reserved word and can't be a name unless it is quoted",
            k.text()
        );
        d.suggestion = Some(format!("\"{}\"", d.span.text(self.src)));
    }

    pub(crate) fn report(
        &mut self,
        code: Code,
        span: Span,
        message: String,
        hint: Option<String>,
    ) -> Fail {
        let expected = self.expected.iter().map(|e| e.describe()).collect();
        self.push(Diagnostic {
            code,
            span,
            message,
            expected,
            suggestion: None,
            hint,
        })
    }

    fn push(&mut self, d: Diagnostic) -> Fail {
        // One error per token: recovery can reach the same failure twice.
        if self.diag_tokens.last() != Some(&self.pos) {
            self.diags.push(d);
            self.diag_tokens.push(self.pos);
        }
        Fail
    }

    fn report_silent(&mut self) -> Fail {
        if self.diag_tokens.last() != Some(&self.pos) {
            self.diag_tokens.push(self.pos);
            self.diags.push(Diagnostic {
                code: Code::Lex0003,
                span: Span::at(u32::MAX),
                message: String::new(),
                expected: Vec::new(),
                suggestion: None,
                hint: None,
            });
        }
        Fail
    }

    /// Whether more errors may be reported. Not inside a statement that is too deep: its unwinding goes straight to the
    /// statement's end.
    pub(crate) fn can_recover(&self) -> bool {
        self.diags.len() < MAX_ERRORS && !self.too_deep
    }

    /// Runs `f` one nesting level deeper; past [`MAX_DEPTH`] reports CQ-SYN-0007 instead.
    pub(crate) fn nest<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        if self.depth >= MAX_DEPTH {
            self.too_deep = true;
            let span = self.span();
            return Err(self.push(Diagnostic {
                code: Code::Syn0007,
                span,
                message: format!("the statement nests more than {MAX_DEPTH} levels deep"),
                expected: Vec::new(),
                suggestion: None,
                hint: Some(
                    "split the statement, or name its inner parts with WITH or pipe steps"
                        .to_string(),
                ),
            }));
        }
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }

    /// Skips to a token in `stop` (keywords or punctuation) at nesting depth 0, or to `;`, the end, or a closing
    /// bracket of an enclosing construct. Returns whether it stopped at one of `stop`.
    pub(crate) fn skip_to(&mut self, stop_kw: &[Kw], stop_p: &[P]) -> bool {
        let mut depth = 0i32;
        loop {
            let t = self.peek();
            match t {
                Tok::Eof => return false,
                Tok::Punct(P::Semi) if depth == 0 => return false,
                Tok::Punct(P::LParen | P::LBracket | P::LBrace) => depth += 1,
                Tok::Punct(P::RParen | P::RBracket | P::RBrace) => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                Tok::Kw(k) if depth == 0 && stop_kw.contains(&k) => return true,
                Tok::Punct(p) if depth == 0 && stop_p.contains(&p) => return true,
                _ => {}
            }
            self.pos += 1;
            self.expected.clear();
        }
    }

    /// Recovery inside a SELECT query: skip to the next clause and go on.
    pub(crate) fn recover_clause(&mut self) -> R<()> {
        if !self.can_recover() {
            return Err(Fail);
        }
        self.skip_to(CLAUSE_SYNC, &[P::PipeGt]);
        Ok(())
    }

    // -----------------------------------------------------------------------------------------------------------
    // Scripts and statements

    /// `Script ::= Statement? (';' Statement?)*`.
    fn script(&mut self, session: Dialect) -> Vec<ParsedStatement> {
        let mut out = Vec::new();
        let mut session = session;
        loop {
            while self.peek() == Tok::Punct(P::Semi) {
                self.bump();
            }
            if self.peek() == Tok::Eof {
                return out;
            }
            let errors_before = self.diags.len();
            let start_tok = self.pos;
            self.ast = Ast::new();
            self.depth = 0;
            self.too_deep = false;
            let start = self.span().start;
            let result = self.statement(session);
            // After an error, recovery may stop at a closing bracket the statement opened before the error: the
            // resync below skips it, so it is not a second error.
            let at_open_close = self.diags.len() > errors_before
                && matches!(self.peek(), Tok::Punct(P::RParen | P::RBracket | P::RBrace))
                && self.open_brackets(start_tok) > 0;
            if result.is_ok() && !self.at_statement_end() && !at_open_close {
                self.note(Exp::EndOfStatement);
                self.note(Exp::P(P::Semi));
                self.fail();
            }
            let failed = self.diags.len() > errors_before || result.is_err();
            if failed {
                self.resolve_candidates(start_tok, errors_before, session);
            }
            if let Ok((root, dialect, next)) = result
                && !failed
            {
                let span = self.since(start);
                out.push(ParsedStatement {
                    span,
                    dialect,
                    ast: std::mem::take(&mut self.ast),
                    root,
                });
                if let Some(d) = next {
                    session = d;
                }
            }
            self.too_deep = false;
            if !self.can_recover() {
                return out;
            }
            // Resynchronise at the next statement.
            loop {
                self.skip_to(&[], &[]);
                match self.peek() {
                    Tok::Eof => return out,
                    Tok::Punct(P::Semi) => break,
                    _ => {}
                }
                // A closing bracket. It closes a bracket the failed statement opened before its error: skip it.
                if self.open_brackets(start_tok) > 0 {
                    self.bump();
                    continue;
                }
                // It closes nothing.
                self.expected.clear();
                self.note(Exp::P(P::Semi));
                self.fail();
                self.bump();
                if !self.can_recover() {
                    return out;
                }
            }
        }
    }

    /// The brackets opened and not closed between token `from` and the current one.
    fn open_brackets(&self, from: usize) -> i32 {
        self.toks[from..self.pos]
            .iter()
            .map(|t| match t.kind {
                Tok::Punct(P::LParen | P::LBracket | P::LBrace) => 1,
                Tok::Punct(P::RParen | P::RBracket | P::RBrace) => -1,
                _ => 0,
            })
            .sum()
    }

    fn at_statement_end(&self) -> bool {
        matches!(self.peek(), Tok::Eof | Tok::Punct(P::Semi))
    }

    /// Settles SYN-0004 for this statement's reserved-word candidates: re-parse the statement with the word read as
    /// a name, and report 0004 if the token after it is then accepted and is not the end of the statement.
    fn resolve_candidates(&mut self, start_tok: usize, errors_before: usize, session: Dialect) {
        let cands: Vec<ReservedCandidate> = self
            .candidates
            .drain(..)
            .filter(|c| c.diag >= errors_before)
            .collect();
        let mut converted_end = usize::MAX;
        for c in cands {
            let next = c.token + 1;
            let next_kind = self.toks[next.min(self.toks.len() - 1)].kind;
            if matches!(next_kind, Tok::Eof | Tok::Punct(P::Semi)) {
                continue;
            }
            let mut q = Parser::new(self.src, self.toks, Some(c.token));
            q.pos = start_tok;
            let _ = q.statement(session);
            if !q.at_statement_end() && q.diags.is_empty() {
                q.note(Exp::EndOfStatement);
                q.fail();
            }
            let blocked = q
                .diag_tokens
                .iter()
                .zip(&q.diags)
                .find(|(t, _)| **t >= c.token)
                .is_some_and(|(t, _)| *t <= next);
            if c.diag < converted_end
                && !blocked
                && let Tok::Kw(k) = self.toks[c.token].kind
            {
                self.make_reserved(c.diag, k);
                // Later errors in this statement came from reading the word as a keyword: the re-parse's own
                // errors after the word replace them.
                self.diags.truncate(c.diag + 1);
                self.diag_tokens.truncate(c.diag + 1);
                for (t, d) in q.diag_tokens.iter().zip(q.diags) {
                    if *t > c.token && d.span.start != u32::MAX {
                        self.diags.push(d);
                        self.diag_tokens.push(*t);
                    }
                }
                converted_end = c.diag + 1;
            }
        }
        // Lexical errors already have their diagnostics.
        let mut i = errors_before;
        while i < self.diags.len() {
            if self.diags[i].span.start == u32::MAX {
                self.diags.remove(i);
                self.diag_tokens.remove(i);
            } else {
                i += 1;
            }
        }
    }

    /// `Statement ::= ('DIALECT' DialectName)? StatementBody`. Returns the root, the statement's dialect, and the
    /// session dialect from the next statement on when it is `SET SESSION DIALECT`.
    fn statement(&mut self, session: Dialect) -> R<(Id<Statement>, Dialect, Option<Dialect>)> {
        let start = self.span().start;
        let mut dialect = session;
        let header = if self.at_kw(Kw::Dialect) {
            let s = self.bump().start;
            let (d, version) = self.dialect_name()?;
            dialect = d;
            Some(DialectHeader {
                span: self.since(s),
                dialect: d,
                version,
            })
        } else {
            None
        };
        let mut next = None;
        let body = self.statement_body(&mut next)?;
        let root = self.ast.push(Statement { header, body }, self.since(start));
        Ok((root, dialect, next))
    }

    /// `DialectName ::= 'CROSSQL' EXACT_NUMBER | 'GQL' | 'TSQL'`.
    fn dialect_name(&mut self) -> R<(Dialect, Option<Span>)> {
        if self.eat_kw(Kw::Crossql) {
            let v = self.exact_number()?;
            return Ok((Dialect::CrossQl1, Some(v)));
        }
        if self.eat_kw(Kw::Gql) {
            return Ok((Dialect::Gql, None));
        }
        self.expect_kw(Kw::Tsql)?;
        Ok((Dialect::Tsql, None))
    }

    fn statement_body(&mut self, next: &mut Option<Dialect>) -> R<StatementBody> {
        let t = self.peek();
        if self.starts_query() {
            return Ok(StatementBody::Query(self.query()?));
        }
        if self.starts_gql_top() {
            return Ok(StatementBody::Gql(self.gql_top()?));
        }
        match t {
            Tok::Kw(Kw::Insert) => {
                let start = self.bump().start;
                if self.eat_kw(Kw::Into) {
                    return self.sql_insert_rest();
                }
                let part = self.insert_graph_body(start)?;
                Ok(StatementBody::Gql(self.gql_after_first(start, part)?))
            }
            Tok::Kw(Kw::Set) => {
                let start = self.bump().start;
                if self.eat_kw(Kw::Session) {
                    return self.session_settings(next);
                }
                if self.eat_kw(Kw::Transaction) {
                    return Ok(StatementBody::SetTransaction(self.transaction_modes()?));
                }
                let part = self.set_graph_items(start)?;
                Ok(StatementBody::Gql(self.gql_after_first(start, part)?))
            }
            Tok::Kw(Kw::Delete) => {
                let start = self.bump().start;
                if self.eat_kw(Kw::From) {
                    return self.sql_delete_rest();
                }
                let part = self.delete_items_part(start, None)?;
                Ok(StatementBody::Gql(self.gql_after_first(start, part)?))
            }
            Tok::Kw(Kw::Update) => self.update(),
            Tok::Kw(Kw::Merge) => self.merge(),
            Tok::Kw(Kw::Truncate) => {
                self.bump();
                self.eat_kw(Kw::Table);
                Ok(StatementBody::Truncate(self.name()?))
            }
            Tok::Kw(Kw::Create) => self.create(),
            Tok::Kw(Kw::Alter) => self.alter(),
            Tok::Kw(Kw::Drop) => self.drop(),
            Tok::Kw(Kw::Start) => self.start_transaction(),
            Tok::Kw(Kw::Commit) => self.commit(),
            Tok::Kw(Kw::Rollback) => self.rollback(),
            Tok::Kw(Kw::Savepoint) => {
                self.bump();
                Ok(StatementBody::Savepoint(self.ident()?))
            }
            Tok::Kw(Kw::Release) => {
                self.bump();
                self.eat_kw(Kw::Savepoint);
                Ok(StatementBody::Release(self.ident()?))
            }
            Tok::Kw(Kw::Session) => self.session_statement(),
            _ => {
                for k in [
                    Kw::Insert,
                    Kw::Set,
                    Kw::Delete,
                    Kw::Update,
                    Kw::Merge,
                    Kw::Truncate,
                    Kw::Create,
                    Kw::Alter,
                    Kw::Drop,
                    Kw::Start,
                    Kw::Commit,
                    Kw::Rollback,
                    Kw::Savepoint,
                    Kw::Release,
                    Kw::Session,
                ] {
                    self.note(Exp::Kw(k));
                }
                // A statement start nothing matched: name the class rather than all 40 words.
                self.expected
                    .retain(|e| !matches!(e, Exp::Kw(_) | Exp::P(_)));
                self.note(Exp::Statement);
                Err(self.fail())
            }
        }
    }
}

/// Operators and postfix forms that may continue an expression: named as one class in messages.
const OPERATORS: &[Exp] = &[
    Exp::P(P::Dot),
    Exp::P(P::LBracket),
    Exp::Kw(Kw::At),
    Exp::Kw(Kw::Collate),
    Exp::Kw(Kw::Navigate),
    Exp::P(P::Star),
    Exp::P(P::Slash),
    Exp::P(P::Percent),
    Exp::P(P::Plus),
    Exp::P(P::Minus),
    Exp::P(P::PipePipe),
    Exp::P(P::Eq),
    Exp::P(P::LtGt),
    Exp::P(P::BangEq),
    Exp::P(P::Lt),
    Exp::P(P::Gt),
    Exp::P(P::LtEq),
    Exp::P(P::GtEq),
    Exp::Kw(Kw::Is),
    Exp::Kw(Kw::Not),
    Exp::Kw(Kw::Between),
    Exp::Kw(Kw::In),
    Exp::Kw(Kw::Like),
    Exp::Kw(Kw::Similar),
    Exp::Kw(Kw::LikeRegex),
    Exp::Kw(Kw::Has),
    Exp::P(P::Colon),
    Exp::Kw(Kw::Overlaps),
];

/// The logical operators: part of the operator class when OR is expected, named alone otherwise (BETWEEN's AND).
const LOGICAL: &[Exp] = &[Exp::Kw(Kw::And), Exp::Kw(Kw::Xor), Exp::Kw(Kw::Or)];

const JOINS: &[Exp] = &[
    Exp::Kw(Kw::Cross),
    Exp::Kw(Kw::Natural),
    Exp::Kw(Kw::Inner),
    Exp::Kw(Kw::Left),
    Exp::Kw(Kw::Right),
    Exp::Kw(Kw::Full),
    Exp::Kw(Kw::Join),
];

const SET_OPERATORS: &[Exp] = &[
    Exp::Kw(Kw::Intersect),
    Exp::Kw(Kw::Union),
    Exp::Kw(Kw::Except),
];

const GQL_PARTS: &[Exp] = &[
    Exp::Kw(Kw::Use),
    Exp::Kw(Kw::Match),
    Exp::Kw(Kw::Optional),
    Exp::Kw(Kw::Let),
    Exp::Kw(Kw::For),
    Exp::Kw(Kw::Filter),
    Exp::Kw(Kw::Return),
    Exp::Kw(Kw::Finish),
    Exp::Kw(Kw::Remove),
    Exp::Kw(Kw::Detach),
    Exp::Kw(Kw::Nodetach),
    Exp::Kw(Kw::Call),
    Exp::P(P::LBrace),
    Exp::Kw(Kw::Insert),
    Exp::Kw(Kw::Set),
    Exp::Kw(Kw::Delete),
];

/// The expected set as a message names it: long runs of operators, joins, set operators and GQL statements become
/// one class each, at the place of their first member, and `;` goes when end of statement is listed.
fn summarize(expected: &[Exp]) -> Vec<String> {
    let has = |set: &[Exp], min: usize| set.iter().filter(|e| expected.contains(e)).count() >= min;
    let logical_in_class = expected.contains(&Exp::Kw(Kw::Or));
    let classes: [(&[Exp], usize, &str); 4] = [
        (OPERATORS, 4, "an operator"),
        (JOINS, 3, "a join"),
        (SET_OPERATORS, 2, "a set operator"),
        (GQL_PARTS, 8, "a GQL statement"),
    ];
    let mut out: Vec<String> = Vec::new();
    for e in expected {
        let mut name = None;
        for (set, min, class) in classes {
            let member =
                set.contains(e) || (set == OPERATORS && logical_in_class && LOGICAL.contains(e));
            if member && has(set, min) {
                name = Some(class.to_string());
                break;
            }
        }
        if *e == Exp::P(P::Semi) && expected.contains(&Exp::EndOfStatement) {
            continue;
        }
        let name = name.unwrap_or_else(|| e.describe());
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// The text between the quotes of a delimited identifier, with its escapes resolved.
fn unquote(text: &str) -> String {
    if let Some(rest) = text.strip_prefix('@') {
        let q = rest.chars().next().unwrap_or('"');
        let inner = &rest[1..rest.len() - 1];
        return inner.replace(&format!("{q}{q}"), &q.to_string());
    }
    let q = text.chars().next().unwrap_or('"');
    let inner = &text[1..text.len() - 1];
    let doubled = format!("{q}{q}");
    if !inner.contains('\\') {
        return inner.replace(&doubled, &q.to_string());
    }
    // GQL escapes (only GQL-mode tokens contain a backslash escape that the lexer accepted; in SQL mode a
    // backslash is ordinary, and it is kept below unless it starts a valid GQL escape).
    let mut out = String::new();
    let mut it = inner.chars().peekable();
    while let Some(c) = it.next() {
        if c == q && it.peek() == Some(&q) {
            it.next();
            out.push(q);
        } else {
            out.push(c);
        }
    }
    out
}

/// `U&"..."` with `\XXXX`, `\+XXXXXX` and a doubled escape character, and an optional `UESCAPE 'c'`.
fn unicode_unquote(text: &str) -> String {
    let body_end = text.rfind('"').unwrap_or(text.len());
    let escape = text[body_end + 1..]
        .rsplit('\'')
        .nth(1)
        .and_then(|s| s.chars().next())
        .unwrap_or('\\');
    let inner = text[3..body_end].replace("\"\"", "\"");
    let chars: Vec<char> = inner.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c != escape {
            out.push(c);
            i += 1;
            continue;
        }
        if chars.get(i + 1) == Some(&escape) {
            out.push(escape);
            i += 2;
            continue;
        }
        let (start, n) = if chars.get(i + 1) == Some(&'+') {
            (i + 2, 6)
        } else {
            (i + 1, 4)
        };
        let hex: String = chars.iter().skip(start).take(n).collect();
        match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
            Some(ch) if hex.len() == n => {
                out.push(ch);
                i = start + n;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// A parameter from its token text (`$name`, `$1`, `$$name`).
pub fn param_of(text: &str) -> Param {
    let rest = &text[1..];
    let (substituted, rest) = match rest.strip_prefix('$') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let name = if rest.starts_with('"') || rest.starts_with('`') {
        unquote(rest)
    } else {
        rest.to_string()
    };
    Param::Named {
        name: name.into_boxed_str(),
        substituted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquoting() {
        assert_eq!(unquote("\"a\"\"b\""), "a\"b");
        assert_eq!(unquote("`a``b`"), "a`b");
        assert_eq!(unquote("@\"C:\\x\""), "C:\\x");
        assert_eq!(unicode_unquote("U&\"d\\0061t\\+000061\""), "data");
        assert_eq!(unicode_unquote("U&\"d!0061\" UESCAPE '!'"), "da");
    }
}
