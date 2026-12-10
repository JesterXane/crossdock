//! Tokens (wiki: CrossDB-CrossQL-Reference, "Lexical structure").

use std::fmt;

use crate::keywords::Kw;
use crate::span::Span;

/// Punctuation: every non-word terminal of the syntactic grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum P {
    Bang,
    BangEq,
    Dollar,
    Percent,
    Amp,
    LParen,
    RParen,
    Star,
    Plus,
    Comma,
    Minus,
    Dot,
    Slash,
    Colon,
    ColonColon,
    Semi,
    Lt,
    LtEq,
    LtGt,
    Eq,
    Gt,
    GtEq,
    Question,
    At,
    LBracket,
    RBracket,
    Caret,
    LBrace,
    Pipe,
    PipeGt,
    PipePipe,
    RBrace,
    Tilde,
}

impl P {
    /// Every punctuation token, longest first, the order the lexer tries them in.
    pub const ALL: [P; 33] = [
        P::BangEq,
        P::ColonColon,
        P::LtEq,
        P::LtGt,
        P::GtEq,
        P::PipeGt,
        P::PipePipe,
        P::Bang,
        P::Dollar,
        P::Percent,
        P::Amp,
        P::LParen,
        P::RParen,
        P::Star,
        P::Plus,
        P::Comma,
        P::Minus,
        P::Dot,
        P::Slash,
        P::Colon,
        P::Semi,
        P::Lt,
        P::Eq,
        P::Gt,
        P::Question,
        P::At,
        P::LBracket,
        P::RBracket,
        P::Caret,
        P::LBrace,
        P::Pipe,
        P::RBrace,
        P::Tilde,
    ];

    pub fn text(self) -> &'static str {
        match self {
            P::Bang => "!",
            P::BangEq => "!=",
            P::Dollar => "$",
            P::Percent => "%",
            P::Amp => "&",
            P::LParen => "(",
            P::RParen => ")",
            P::Star => "*",
            P::Plus => "+",
            P::Comma => ",",
            P::Minus => "-",
            P::Dot => ".",
            P::Slash => "/",
            P::Colon => ":",
            P::ColonColon => "::",
            P::Semi => ";",
            P::Lt => "<",
            P::LtEq => "<=",
            P::LtGt => "<>",
            P::Eq => "=",
            P::Gt => ">",
            P::GtEq => ">=",
            P::Question => "?",
            P::At => "@",
            P::LBracket => "[",
            P::RBracket => "]",
            P::Caret => "^",
            P::LBrace => "{",
            P::Pipe => "|",
            P::PipeGt => "|>",
            P::PipePipe => "||",
            P::RBrace => "}",
            P::Tilde => "~",
        }
    }
}

/// The lexical errors of the catalogue (`errors-1.txt`, stage `lex`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LexErrorKind {
    /// `CQ-LEX-0001`: a character string with no closing quote.
    UnterminatedString,
    /// `CQ-LEX-0002`: a delimited identifier with no closing quote.
    UnterminatedIdentifier,
    /// `CQ-LEX-0003`: no token starts with this character.
    NoToken,
}

/// What a token is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tok {
    /// A word whose text, in capitals, is a keyword.
    Kw(Kw),
    /// `IDENTIFIER`: a regular identifier that is not a keyword.
    Ident,
    /// `DELIMITED_IDENTIFIER` (or GQL's): `"..."`, and `` `...` `` under `DIALECT GQL`.
    Delimited,
    /// `UNICODE_DELIMITED_IDENTIFIER`: `U&"..."`.
    UnicodeDelimited,
    /// `CHARACTER_STRING` (or GQL's): `'...'`.
    String,
    /// `NATIONAL_STRING`: `N'...'`.
    NationalString,
    /// `UNICODE_STRING`: `U&'...'`.
    UnicodeString,
    /// `BINARY_STRING`: `X'...'`.
    BinaryString,
    /// `EXACT_NUMBER` (or GQL's).
    Exact,
    /// `APPROXIMATE_NUMBER` (or GQL's).
    Approx,
    /// `PARAMETER` (or GQL's): `$name`, `$1`, and `$$name` under `DIALECT GQL`.
    Param,
    Punct(P),
    /// Text no token rule matches; the lexer goes on after it.
    Error(LexErrorKind),
    /// The end of the input.
    Eof,
}

impl Tok {
    /// How a message names this kind of token.
    pub fn describe(self) -> String {
        match self {
            Tok::Kw(k) => k.text().to_string(),
            Tok::Ident | Tok::Delimited | Tok::UnicodeDelimited => "a name".into(),
            Tok::String | Tok::NationalString | Tok::UnicodeString | Tok::BinaryString => {
                "a string".into()
            }
            Tok::Exact | Tok::Approx => "a number".into(),
            Tok::Param => "a parameter".into(),
            Tok::Punct(p) => p.text().to_string(),
            Tok::Error(_) => "an invalid character".into(),
            Tok::Eof => "end of input".into(),
        }
    }
}

/// One token: what it is, where it is, and whether it touches the token before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub kind: Tok,
    pub span: Span,
    /// No whitespace or comment between this token and the one before it.
    pub touches: bool,
    /// Lexed with the GQL rules (`DIALECT GQL`).
    pub gql: bool,
}

impl fmt::Display for Tok {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}
